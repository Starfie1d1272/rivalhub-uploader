use crate::{
    CANCELLED, Outcome, Problem, auth_outcome, cancellation, cancelled, contract, emit_outcome,
    execution_outcome, live_preparation_outcome, state_problem, valid_job_id,
};
use rivalhub_uploader::{
    auth::{AuthError, AuthorizedTransport, Site},
    evidence::Selection,
    job::{
        JobStore, LivePreparation,
        state::{Action, StateError},
    },
};
use serde::Deserialize;
use serde_json::json;
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

pub const MAX_LINE_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Row {
    PrepareSubmit {
        source: PathBuf,
        map_id: String,
        revision: String,
        exporter: Option<PathBuf>,
    },
    Submit {
        job_id: String,
    },
    Resume {
        job_id: String,
    },
    ArchiveRetry {
        job_id: String,
    },
}

fn problem(code: &'static str, next: &'static str) -> Outcome {
    (
        json!({"command":"batch","status":"blocked","stage":"input","code":code,
            "retryable":false,"nextAction":next}),
        2,
    )
}

fn bad_row() -> Outcome {
    problem(
        "BATCH_INVALID_ROW",
        "Use one explicit source/target or frozen job action per line.",
    )
}

fn execute(
    row: Row,
    store: &JobStore,
    site: &Site,
    pinned: &mut Option<AuthorizedTransport>,
) -> Outcome {
    if cancelled() {
        return cancellation("batch", "input", "retry_input");
    }
    // The first eligible row pins the same identity for the whole invocation.
    match &row {
        Row::PrepareSubmit {
            source,
            map_id,
            revision,
            exporter,
        } if source.as_os_str().is_empty()
            || map_id.is_empty()
            || revision.is_empty()
            || exporter
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty()) =>
        {
            return bad_row();
        }
        Row::Submit { job_id } | Row::Resume { job_id } | Row::ArchiveRetry { job_id }
            if !valid_job_id(job_id) =>
        {
            return bad_row();
        }
        _ => {}
    }
    if pinned.is_none() {
        match AuthorizedTransport::isolated(site.clone()) {
            Ok(client) => *pinned = Some(client),
            Err(error) => {
                return match &row {
                    Row::Submit { job_id }
                    | Row::Resume { job_id }
                    | Row::ArchiveRetry { job_id } => {
                        execution_outcome("batch", store, job_id, Err(StateError::Auth(error)))
                    }
                    Row::PrepareSubmit { .. } => auth_outcome("batch", error),
                };
            }
        }
    }
    let client = pinned.as_ref().expect("initialized isolated session");
    let (action, job_id) = match row {
        Row::PrepareSubmit {
            source,
            map_id,
            revision,
            exporter,
        } => {
            match store.prepare_bound(
                &source,
                exporter.as_deref(),
                client,
                Selection {
                    match_map_id: &map_id,
                    revision: &revision,
                },
                &CANCELLED,
            ) {
                Ok(LivePreparation::Prepared(job)) => (
                    if job.manifest().existing_import.is_some() {
                        Action::SubmitPreparedArchive
                    } else {
                        Action::Submit
                    },
                    job.id().to_owned(),
                ),
                other => return live_preparation_outcome("batch", other),
            }
        }
        Row::Submit { job_id } => (Action::Submit, job_id),
        Row::Resume { job_id } => (Action::Resume, job_id),
        Row::ArchiveRetry { job_id } => (Action::ArchiveRetry, job_id),
    };
    execution_outcome(
        "batch",
        store,
        &job_id,
        store.execute_bound(&job_id, client, action, &CANCELLED),
    )
}

pub fn run(path: &Path, root: &Path, raw_site: &OsStr) -> ExitCode {
    let Some(raw) = raw_site.to_str() else {
        return emit_outcome((json!(Problem::argument("batch")), 2));
    };
    let site = match Site::parse(raw) {
        Ok(site) if site.is_loopback() => site,
        Ok(_) => return emit_outcome(auth_outcome("batch", AuthError::MutationRequiresLoopback)),
        Err(error) => return emit_outcome(auth_outcome("batch", error)),
    };
    // A local file has a definite EOF; do not block indefinitely on stdin or a named pipe.
    let file = (|| -> io::Result<File> {
        if path.metadata()?.is_file() {
            let file = File::open(path)?;
            if file.metadata()?.is_file() {
                return Ok(file);
            }
        }
        Err(io::ErrorKind::InvalidInput.into())
    })();
    let Ok(file) = file else {
        return emit_outcome(problem(
            "BATCH_INPUT_UNAVAILABLE",
            "Choose a readable UTF-8 NDJSON file.",
        ));
    };
    let store = match JobStore::open(root) {
        Ok(store) => store,
        Err(error) => return emit_outcome(state_problem("batch", StateError::Job(error))),
    };

    let mut reader = BufReader::new(file);
    let mut bytes = Vec::with_capacity(MAX_LINE_BYTES);
    let mut line = 0u64;
    let mut aggregate = 0;
    let mut pinned = None;
    loop {
        let next = read_line(&mut reader, &mut bytes);
        if cancelled() {
            let (mut report, exit) = cancellation("batch", "input", "resume_remaining_rows");
            report["line"] = json!(line + 1);
            report["exitCode"] = json!(exit);
            return emit_outcome((report, exit));
        }
        let overflow = match next {
            Ok(Some(overflow)) => overflow,
            Ok(None) if line == 0 => {
                return emit_outcome(problem("BATCH_EMPTY", "Provide at least one job row."));
            }
            Ok(None) => return ExitCode::from(aggregate),
            Err(_) => {
                let (mut report, exit) =
                    problem("BATCH_INPUT_UNAVAILABLE", "Check the local batch file.");
                report["line"] = json!(line + 1);
                return emit_outcome((report, aggregate.max(exit)));
            }
        };
        line += 1;
        let _ = writeln!(io::stderr(), "batch: processing line {line}");
        let (mut report, exit) = if overflow {
            problem(
                "BATCH_ROW_TOO_LARGE",
                "Keep each line within the schema's batch limit.",
            )
        } else {
            serde_json::from_slice(&bytes).map_or_else(
                |_| bad_row(),
                |row| execute(row, &store, &site, &mut pinned),
            )
        };
        report["line"] = json!(line);
        report["exitCode"] = json!(exit);
        if report["stage"].is_null() {
            report["stage"] = json!(if report["jobId"].is_string() {
                "execution"
            } else {
                "preflight"
            });
        }
        if report["code"].is_null() {
            report["code"] = report["archive"]["lastFailure"]["code"]
                .as_str()
                .or_else(|| report["archive"]["failure"]["code"].as_str())
                .or_else(|| report["evidence"]["lastFailure"]["code"].as_str())
                .or_else(|| report["evidence"]["failure"]["code"].as_str())
                .map_or_else(
                    || {
                        json!(match exit {
                            0 => "JOB_COMPLETE",
                            3 => "JOB_REVIEW_REQUIRED",
                            4 => "JOB_PENDING",
                            _ => "JOB_BLOCKED",
                        })
                    },
                    |code| json!(code),
                );
        }
        if report["retryable"].is_null() {
            report["retryable"] = json!(exit == 4);
        }
        if contract::write(report).is_err() {
            return ExitCode::from(6);
        }
        if exit == 130 {
            return ExitCode::from(130);
        }
        aggregate = aggregate.max(exit);
    }
}

// Retain at most one bounded row; drain oversized rows in fixed-size chunks.
fn read_line(reader: &mut impl BufRead, row: &mut Vec<u8>) -> io::Result<Option<bool>> {
    row.clear();
    let mut overflow = false;
    while !cancelled() {
        let data = reader.fill_buf()?;
        if data.is_empty() {
            return Ok((overflow || !row.is_empty()).then_some(overflow));
        }
        let newline = data.iter().position(|b| *b == b'\n');
        let payload_len = newline.unwrap_or(data.len());
        if payload_len > MAX_LINE_BYTES - row.len() {
            overflow = true;
        }
        if !overflow {
            row.extend_from_slice(&data[..payload_len]);
        }
        reader.consume(payload_len + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(overflow));
        }
    }
    Ok(None)
}
