mod batch;
mod contract;

use contract::{Problem, emit};
use rivalhub_uploader::auth::{self, AuthError, PairingState, Site};
use rivalhub_uploader::evidence::{
    DIRECTORY_SCHEMA, Disposition, EVIDENCE_SCHEMA, MAX_DIRECTORY_BYTES, MaterializeError,
    PlanInputError, Selection, materialize_file, plan_file,
};
use rivalhub_uploader::job::{
    self, JobBinding, JobStore, LivePreparation, PreparationReview, PreparedJob,
    state::{Action, JobState, StateError},
};
use rivalhub_uploader::{
    ANALYSIS_SCHEMA, ANALYSIS_VERSION, AnalysisResult, AnalysisSession, Request, SEMANTIC_PROFILE,
    Severity, analyze,
    exporter::{self, verify_exporter},
    inspect, max_zip_bytes,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::Path,
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
};

static CANCELLED: AtomicBool = AtomicBool::new(false);
type Outcome = (Value, u8);

fn cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}

fn emit_outcome((report, exit): Outcome) -> ExitCode {
    emit(report, exit)
}

fn cancellation(command: &'static str, stage: &'static str, next: &'static str) -> Outcome {
    (
        json!({"command":command,"status":"cancelled","stage":stage,"code":"CANCELLED",
        "retryable":true,"nextAction":next}),
        130,
    )
}

const HELP: &str = "\
Usage: rivalhub-uploader <command>

  version [--json]                         Show app and analysis versions.
  schema [--json]                          Show the JSON protocol and ZIP limit.
  inspect <file.zip> [--json]               Read the CS2DF manifest and list streams.
  analyze <file.zip> [--request full|combat] [--json]
                                            Analyze one map offline (default: full).

  plan <file.zip> --directory <catalog.json> [--map-id ID --revision REV] [--json]
                                            Plan offline against a saved directory.

  exporter <cs2df> [--json]               Verify an official CS2DF 6.2.0 binary.
  analyze <file.dem> --exporter <cs2df> [--json]
                                           Export once and analyze offline.
  evidence <file.zip> --directory <catalog.json> --map-id ID --revision REV [--json]
                                            Materialize a new Evidence V1 request offline.
  prepare <file.zip|file.dem> --directory <catalog.json> --map-id ID --revision REV
      --job-root DIR --origin HTTPS --active-pairing-id GUID [--exporter <cs2df>] [--json]
                                            Freeze a local job (no website writes).
  prepare <file.zip|file.dem> --site LOOPBACK --map-id ID --revision REV
      --job-root DIR [--exporter <cs2df>] --isolated [--json]
                                            Preflight live without website writes; prepare only what is missing.
  status <job-id> --job-root DIR [--json]     Verify the prepared job.
  resume <job-id> --job-root DIR [--json]     Reopen the exact frozen job offline.
  cleanup <job-id> --job-root DIR [--apply] [--json]
                                            Preview or remove one expired, confirmed local ZIP copy.
  cleanup-preview <staging-id> --job-root DIR [--apply] [--json]
                                            Preview or reclaim one expired unpublished preview ZIP.
  submit <job-id> --job-root DIR --site LOOPBACK --isolated [--json]
                                            Submit the frozen job to the isolated site.
  resume <job-id> --job-root DIR --site LOOPBACK --isolated [--json]
                                            Reconcile an attempted isolated submission.
  archive retry <job-id> --job-root DIR --site LOOPBACK --isolated [--json]
                                            Recheck and retry only the original archive.

  batch <file.ndjson> --job-root DIR --site LOOPBACK --isolated --ndjson
                                            Process explicit jobs serially, with one JSON result per line.

  pair start|poll|revoke|forget-local --site <origin> [--json]
                                           Manage the local credential and authorization intent.
  targets --site <origin> [--json]          Read the authorized RivalHub directory.

Except for help and explicit NDJSON batch, commands write one JSON object to stdout.
";

#[derive(Serialize)]
struct Report<T> {
    command: &'static str,
    status: &'static str,
    report: T,
}

fn inspect_command(path: &Path) -> ExitCode {
    match inspect(path) {
        Ok(report) => {
            let (status, exit) = if report.issues.iter().any(|i| i.severity == Severity::Error) {
                ("blocked", 2)
            } else {
                ("ok", 0)
            };
            emit(
                Report {
                    command: "inspect",
                    status,
                    report,
                },
                exit,
            )
        }
        Err(error) => emit(Problem::input("inspect", error), 2),
    }
}

fn emit_analysis(session: AnalysisSession, request: Request) -> ExitCode {
    let report = session.result();
    let (status, exit) = match report {
        AnalysisResult::Ok { .. } => ("ok", 0),
        AnalysisResult::Partial { .. } if request == Request::Combat => ("partial", 0),
        AnalysisResult::Partial { .. } => ("partial", 3),
        AnalysisResult::Blocked { .. } => ("blocked", 2),
    };
    emit(
        Report {
            command: "analyze",
            status,
            report,
        },
        exit,
    )
}

fn analyze_command(path: &Path, request: Request) -> ExitCode {
    let result = analyze(path, request);
    if cancelled() {
        return emit_outcome(cancellation("analyze", "analysis", "retry_input"));
    }
    match result {
        Ok(session) => emit_analysis(session, request),
        Err(error) => emit(Problem::input("analyze", error), 2),
    }
}

fn plan_command(path: &Path, directory: &Path, fixed: Option<Selection<'_>>) -> ExitCode {
    match plan_file(path, directory, fixed) {
        Ok(report) => {
            let (status, exit) = match report.disposition {
                Disposition::Selected | Disposition::Existing => ("ok", 0),
                Disposition::DirectoryVersionUnsupported => ("blocked", 2),
                _ => ("review", 3),
            };
            emit(
                Report {
                    command: "plan",
                    status,
                    report,
                },
                exit,
            )
        }
        Err(PlanInputError::Archive(error)) => emit(Problem::input("plan", error), 2),
        Err(error) => {
            let (code, next_action) = match error {
                PlanInputError::Directory(_) | PlanInputError::InvalidDirectory => (
                    "INVALID_DIRECTORY",
                    "Provide a valid local RivalHub directory snapshot.",
                ),
                PlanInputError::BlockedAnalysis => {
                    ("PLAN_NO_OBSERVATIONS", "Check the source ZIP with analyze.")
                }
                PlanInputError::Archive(_) => unreachable!(),
            };
            emit(
                json!({ "command": "plan", "status": "error", "code": code,
                "retryable": false, "nextAction": next_action }),
                2,
            )
        }
    }
}

fn evidence_command(path: &Path, directory: &Path, fixed: Selection<'_>) -> ExitCode {
    match materialize_file(path, directory, fixed) {
        Ok(request) => {
            let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
                return emit(
                    json!({ "command": "evidence", "status": "error",
                    "code": "REQUEST_ENCODING_FAILED" }),
                    6,
                );
            };
            emit(
                json!({
                    "command": "evidence", "status": "ok",
                    "requestDigest": request.digest, "idempotencyKey": request.idempotency_key,
                    "payload": payload,
                }),
                0,
            )
        }
        Err(error) => {
            let (exit, next_action) = match error {
                MaterializeError::InputUnavailable => {
                    (2, "Check the local ZIP and directory paths.")
                }
                MaterializeError::TargetNeedsReview => (3, "Recheck the candidate using plan."),
                _ => (3, "Verify the source through analyze before retrying."),
            };
            emit(
                json!({ "command": "evidence", "status": "blocked", "code": error,
                "retryable": false, "nextAction": next_action }),
                exit,
            )
        }
    }
}

fn auth_problem(command: &'static str, error: AuthError) -> ExitCode {
    emit_outcome(auth_outcome(command, error))
}

fn auth_outcome(command: &'static str, error: AuthError) -> Outcome {
    let next_action = match error {
        AuthError::InvalidSite if cfg!(feature = "private-candidate") => {
            "Use an isolated origin on 127.0.0.1 or [::1]."
        }
        AuthError::InvalidSite => "Use an HTTPS site origin or a loopback development server.",
        AuthError::MutationRequiresLoopback => {
            "Use the isolated loopback site; production submission is not enabled."
        }
        AuthError::NoPairingIntent => "Run pair start for this site.",
        AuthError::NoCredential | AuthError::Http { status: 401, .. } => {
            "Authorize this origin with pair start and pair poll."
        }
        AuthError::CredentialUnsupported => "Use Windows Credential Manager or macOS Keychain.",
        AuthError::NoPairingIdentity => {
            "Reauthorize on a compatible site, or manage this device in RivalHub."
        }
        AuthError::CredentialUnavailable => "Check access to the system credential store.",
        _ => "Recheck the selected site and try again if the error is temporary.",
    };
    let exit = if error.retryable() {
        4
    } else if matches!(
        error,
        AuthError::InvalidSite | AuthError::MutationRequiresLoopback
    ) {
        2
    } else {
        3
    };
    (
        json!({ "command": command, "status": "blocked", "code": error.code(),
        "httpStatus": error.http_status(), "retryAfterSeconds": error.retry_after(),
        "retryable": error.retryable(), "nextAction": next_action }),
        exit,
    )
}

fn auth_command(command: &'static str, action: &str, raw: &str) -> ExitCode {
    let site = match Site::parse(raw) {
        Ok(s) => s,
        Err(error) => return auth_problem(command, error),
    };
    match action {
        "start" => match auth::start(site) {
            Ok(info) => emit(
                json!({ "command": command, "status": "authorization_required",
                "pairing": info, "nextAction": "Open the authorization link and then run pair poll." }),
                3,
            ),
            Err(error) => auth_problem(command, error),
        },
        "poll" => match auth::poll(site) {
            Ok(state) => {
                let exit = if matches!(state, PairingState::Authorized { .. }) {
                    0
                } else {
                    3
                };
                emit(
                    json!({ "command": command, "status": "ok", "pairing": state }),
                    exit,
                )
            }
            Err(error) => auth_problem(command, error),
        },
        "revoke" => match auth::revoke(site) {
            Ok(outcome) => {
                let cleared = outcome.local_credential_removed;
                emit(
                    json!({
                        "command": command,
                        "status": if cleared { "ok" } else { "attention" },
                        "revoked": outcome.revoked,
                        "localCredentialRemoved": cleared,
                        "nextAction": (!cleared).then_some("Run pair forget-local for this origin."),
                    }),
                    if cleared { 0 } else { 4 },
                )
            }
            Err(error) => auth_problem(command, error),
        },
        "forget-local" => match auth::forget_locally(&site) {
            Ok(()) => emit(
                json!({ "command": command, "status": "ok", "forgotLocalCredential": true,
                "serverRevocationPerformed": false }),
                0,
            ),
            Err(error) => auth_problem(command, error),
        },
        "targets" => match auth::targets(site) {
            Ok(mut value) => {
                value["command"] = json!("targets");
                value["status"] = json!("ok");
                emit(value, 0)
            }
            Err(error) => auth_problem(command, error),
        },
        _ => emit(Problem::argument(command), 2),
    }
}

fn job_result(command: &'static str, result: Result<PreparedJob, job::JobError>) -> ExitCode {
    emit_outcome(job_outcome(command, result, cancelled()))
}

fn job_outcome(
    command: &'static str,
    result: Result<PreparedJob, job::JobError>,
    stopped: bool,
) -> Outcome {
    match result {
        Ok(job) => {
            let manifest = job.manifest();
            let mut report = json!({
                "command":command, "status":"ok", "jobState":"prepared",
                "jobId":job.id(), "jobSchema":manifest.schema,
                "jobKind":if manifest.existing_import.is_some() { "archive_only" } else { "evidence" },
                "nextAction": if manifest.existing_import.is_some() { "archive_retry" } else { "submit" },
                "existingImport":manifest.existing_import,
                "matchMapId":manifest.match_map_id, "evidenceRevision":manifest.evidence_revision,
                "demoSha256":manifest.demo_sha256, "archiveSha256":manifest.archive_sha256,
                "archiveBytes":manifest.archive_bytes, "requestDigest":manifest.request_digest,
                "requestBytes":manifest.request_bytes, "idempotencyKey":manifest.idempotency_key,
            });
            if stopped {
                report["status"] = json!("cancelled");
                report["stage"] = json!("prepare");
                report["code"] = json!("CANCELLED");
                report["retryable"] = json!(true);
            }
            (report, if stopped { 130 } else { 0 })
        }
        Err(error) => {
            let (problem, exit) = Problem::job(command, error);
            (json!(problem), exit)
        }
    }
}

fn prepare_command(args: &[OsString]) -> ExitCode {
    let Some((source, options)) = args.split_first() else {
        return emit(Problem::argument("prepare"), 2);
    };
    let mut values = std::collections::BTreeMap::new();
    let (options, isolated) = match options.split_last() {
        Some((flag, rest)) if flag == "--isolated" => (rest, true),
        _ => (options, false),
    };
    let (pairs, remainder) = options.as_chunks::<2>();
    for pair in pairs {
        let Some(flag) = pair[0].to_str() else {
            return emit(Problem::argument("prepare"), 2);
        };
        if !matches!(
            flag,
            "--directory"
                | "--map-id"
                | "--revision"
                | "--job-root"
                | "--origin"
                | "--site"
                | "--active-pairing-id"
                | "--exporter"
        ) || values.insert(flag, pair[1].as_os_str()).is_some()
        {
            return emit(Problem::argument("prepare"), 2);
        }
    }
    if !remainder.is_empty() {
        return emit(Problem::argument("prepare"), 2);
    }
    if isolated {
        if ["--directory", "--origin", "--active-pairing-id"]
            .iter()
            .any(|key| values.contains_key(key))
        {
            return emit(Problem::argument("prepare"), 2);
        }
        let (Some(raw), Some(id), Some(revision), Some(root)) = (
            values.get("--site").and_then(|s| s.to_str()),
            values
                .get("--map-id")
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty()),
            values
                .get("--revision")
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty()),
            values.get("--job-root"),
        ) else {
            return emit(Problem::argument("prepare"), 2);
        };
        let site = match Site::parse(raw) {
            Ok(site) => site,
            Err(error) => return auth_problem("prepare", error),
        };
        let result = JobStore::open(Path::new(root))
            .map_err(StateError::Job)
            .and_then(|store| {
                store.prepare_isolated_cancellable(
                    Path::new(source),
                    values.get("--exporter").map(Path::new),
                    site,
                    Selection {
                        match_map_id: id,
                        revision,
                    },
                    &CANCELLED,
                )
            });
        return emit_outcome(live_preparation_outcome("prepare", result));
    }
    if values.contains_key("--site") {
        return emit(Problem::argument("prepare"), 2);
    }
    let (Some(directory), Some(id), Some(revision), Some(root), Some(origin), Some(pairing_id)) = (
        values.get("--directory"),
        values.get("--map-id").and_then(|s| s.to_str()),
        values.get("--revision").and_then(|s| s.to_str()),
        values.get("--job-root"),
        values.get("--origin").and_then(|s| s.to_str()),
        values.get("--active-pairing-id").and_then(|s| s.to_str()),
    ) else {
        return emit(Problem::argument("prepare"), 2);
    };
    if id.is_empty() || revision.is_empty() {
        return emit(Problem::argument("prepare"), 2);
    }
    let site = match Site::parse(origin) {
        Ok(site) => site,
        Err(_) => return emit(Problem::argument("prepare"), 2),
    };
    job_result(
        "prepare",
        job::prepare_file_cancellable(
            Path::new(root),
            Path::new(source),
            values.get("--exporter").map(Path::new),
            Path::new(directory),
            JobBinding {
                site_origin: site.origin().into(),
                pairing_id: pairing_id.into(),
            },
            Selection {
                match_map_id: id,
                revision,
            },
            &CANCELLED,
        ),
    )
}

fn live_preparation_outcome(
    command: &'static str,
    result: Result<LivePreparation, StateError>,
) -> Outcome {
    if cancelled() && !matches!(&result, Ok(LivePreparation::Prepared(_))) {
        return cancellation(command, "prepare", "retry_input");
    }
    match result {
        Ok(LivePreparation::Prepared(job)) => job_outcome(command, Ok(*job), cancelled()),
        Ok(LivePreparation::Existing {
            import_id,
            match_map_id,
            revision,
            demo_sha256,
            synced,
        }) => (
            json!({"command":command,"status":if synced {"ok"} else {"review"},
                    "code":if synced {"ALREADY_SYNCED"} else {"EXISTING_IMPORT_NEEDS_ATTENTION"},
                    "evidence":{"phase":"observed","importId":import_id,
                        "current":if synced {"synced"} else {"needs_attention"}},
                    "archive":{"phase":"present_on_site"},"matchMapId":match_map_id,
                    "evidenceRevision":revision,"demoSha256":demo_sha256,
                    "retryable":false,"nextAction":if synced {"complete"} else {"review"}}),
            if synced { 0 } else { 3 },
        ),
        Ok(LivePreparation::Review(code)) => (
            json!({"command":command,"status":"review","code":code,
                    "retryable":matches!(code, PreparationReview::ArchiveStatusUnknown | PreparationReview::ArchivePreconditionUnsupported),
                    "nextAction":"review"}),
            3,
        ),
        Err(error) => state_problem(command, error),
    }
}

fn state_problem(command: &'static str, error: StateError) -> Outcome {
    let (code, next, exit) = match error {
        StateError::Job(error) => {
            let (problem, exit) = Problem::job(command, error);
            return (json!(problem), exit);
        }
        StateError::Auth(error) => return auth_outcome(command, error),
        StateError::Interrupted => return cancellation(command, "prepare", "retry_input"),
        StateError::EarlierEvidence(id) | StateError::StaleEvidence(id) => {
            let stale = matches!(error, StateError::StaleEvidence(_));
            return (
                json!({"command":command,"status":if stale {"review"} else {"pending"},
            "code":if stale {"JOB_NEEDS_RECONCILE"} else {"EARLIER_EVIDENCE_UNRESOLVED"},
            "stage":"reconcile","retryable":!stale,"jobId":String::from_utf8_lossy(&id),
            "nextAction":if stale {"review"} else {"inspect_original_job"}}),
                if stale { 3 } else { 4 },
            );
        }
        StateError::Busy => ("JOB_BUSY", "wait", 4),
        StateError::Integrity => ("JOB_STATE_INTEGRITY_MISMATCH", "review", 5),
        StateError::Storage => ("JOB_STATE_STORAGE_FAILED", "review", 6),
        StateError::UseSubmit => ("JOB_NOT_SENT", "submit", 2),
        StateError::UseResume => ("JOB_ALREADY_ATTEMPTED", "resume", 2),
        StateError::NoReceipt => ("ARCHIVE_EVIDENCE_RECEIPT_REQUIRED", "resume", 3),
    };
    (
        json!({"command":command,"status":"blocked","code":code,"nextAction":next,
        "retryable":exit==4}),
        exit,
    )
}

fn job_state_result(
    command: &'static str,
    live: bool,
    result: Result<(PreparedJob, JobState), StateError>,
) -> Outcome {
    match result {
        Ok((job, state)) => {
            let manifest = job.manifest();
            let needs_reconcile = state.needs_reconcile();
            let exit = if live && state.interrupted {
                130
            } else if live {
                state.execution_exit()
            } else {
                0
            };
            let status = match exit {
                0 if needs_reconcile => "review",
                0 => "ok",
                3 => "review",
                4 => "pending",
                130 => "cancelled",
                _ => "blocked",
            };
            let mut report = json!({"command":command,"status":status,"jobState":"prepared","jobId":job.id(),
                "jobKind":if manifest.existing_import.is_some() { "archive_only" } else { "evidence" },
                "jobSchema":manifest.schema,"stateSchema":state.schema,"localArchive":job.local_archive(),
                "matchMapId":manifest.match_map_id,"evidenceRevision":manifest.evidence_revision,
                "demoSha256":manifest.demo_sha256,"archiveSha256":manifest.archive_sha256,
                "archiveBytes":manifest.archive_bytes,"requestDigest":manifest.request_digest,
                "requestBytes":manifest.request_bytes,"idempotencyKey":manifest.idempotency_key,
                "evidence":state.evidence,"archive":state.archive,"nextAction":state.next_action(),
            });
            if needs_reconcile {
                report["code"] = json!("JOB_NEEDS_RECONCILE");
                report["retryable"] = json!(false);
            }
            if state.interrupted {
                report["interrupted"] = json!(true);
            }
            if exit == 130 {
                report["stage"] = json!("execution");
                report["code"] = json!("CANCELLED");
                report["retryable"] = json!(matches!(
                    state.next_action(),
                    "submit" | "resume" | "archive_retry" | "wait"
                ));
            }
            (report, exit)
        }
        Err(error) => state_problem(command, error),
    }
}

fn valid_job_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn execution_outcome(
    command: &'static str,
    store: &JobStore,
    id: &str,
    result: Result<(PreparedJob, JobState), StateError>,
) -> Outcome {
    let Err(error) = result else {
        return job_state_result(command, true, result);
    };
    let mut problem = state_problem(command, error);
    if matches!(error, StateError::EarlierEvidence(_)) {
        return problem;
    }
    if !valid_job_id(id) {
        return problem;
    }
    problem.0["jobId"] = json!(id);
    // Failed follow-up reads (including a failed binding recheck) do not erase
    // the state already synced to disk before the operation returned.
    let Ok((job, state)) = store.status(id) else {
        return problem;
    };
    let recovery = state.next_action();
    let (mut report, _) = job_state_result(command, false, Ok((job, state)));
    let (fields, exit) = problem;
    report
        .as_object_mut()
        .expect("job report is an object")
        .extend(fields.as_object().expect("problem is an object").clone());
    report["recoveryAction"] = json!(recovery);
    report["nextAction"] = json!(match error {
        StateError::Busy => "wait",
        StateError::Integrity | StateError::Storage => "review",
        StateError::Job(job::JobError::InvalidBinding)
        | StateError::Auth(
            AuthError::NoCredential
            | AuthError::NoPairingIdentity
            | AuthError::Http {
                status: 401 | 403, ..
            },
        ) => "restore_pairing",
        StateError::Auth(auth_error) if !auth_error.retryable() => "review",
        _ => recovery,
    });
    if exit == 4 && matches!(recovery, "resume" | "archive_retry" | "wait") {
        report["status"] = json!("pending");
    }
    if cancelled() && !matches!(error, StateError::Storage | StateError::Integrity) {
        report["status"] = json!("cancelled");
        report["stage"] = json!("execution");
        report["code"] = json!("CANCELLED");
        return (report, 130);
    }
    (report, exit)
}

fn offline_reopen(command: &'static str, root: &Path, id: &str) -> Outcome {
    if command == "resume" && cancelled() {
        return cancellation(command, "read", "resume");
    }
    let result = JobStore::open(root)
        .map_err(StateError::Job)
        .and_then(|store| store.status(id))
        .and_then(|(job, state)| {
            if command == "resume" && job.local_archive() != job::cleanup::LocalArchive::Retained {
                return Err(job::JobError::ArchivePruned.into());
            }
            Ok((job, state))
        });
    let (mut report, exit) = job_state_result(command, false, result);
    if command == "resume" && cancelled() {
        report["status"] = json!("cancelled");
        report["code"] = json!("CANCELLED");
        report["stage"] = json!("read");
        report["retryable"] = json!(true);
        return (report, 130);
    }
    (report, exit)
}

fn cleanup_command(id: &OsString, root: &OsString, apply: bool) -> ExitCode {
    let Some(id) = id.to_str() else {
        return emit(Problem::argument("cleanup"), 2);
    };
    match JobStore::open(Path::new(root))
        .map_err(StateError::Job)
        .and_then(|store| store.cleanup_archive(id, apply))
    {
        Ok(report) => emit(
            json!({"command":"cleanup","status":"ok","cleanupSchema":job::cleanup::SCHEMA,
                "mode":if apply {"apply"} else {"preview"},"jobId":id,"report":report}),
            0,
        ),
        Err(error) => emit_outcome(state_problem("cleanup", error)),
    }
}

fn cleanup_preview_command(id: &OsString, root: &OsString, apply: bool) -> ExitCode {
    const COMMAND: &str = "cleanup-preview";
    let Some(id) = id.to_str() else {
        return emit(Problem::argument(COMMAND), 2);
    };
    match JobStore::open(Path::new(root))
        .map_err(StateError::Job)
        .and_then(|store| store.cleanup_preview(id, apply))
    {
        Ok(report) => emit(
            json!({"command":COMMAND,"status":"ok","cleanupSchema":job::cleanup::preview::SCHEMA,
                "mode":if apply {"apply"} else {"preview"},"stagingId":id,"report":report}),
            0,
        ),
        Err(error) => emit_outcome(state_problem(COMMAND, error)),
    }
}

fn isolated_command(
    command: &'static str,
    id: &OsString,
    root: &OsString,
    site: &OsString,
    action: Action,
) -> ExitCode {
    let (Some(id), Some(raw)) = (id.to_str(), site.to_str()) else {
        return emit(Problem::argument(command), 2);
    };
    let site = match Site::parse(raw) {
        Ok(site) => site,
        Err(error) => return auth_problem(command, error),
    };
    let store = match JobStore::open(Path::new(root)) {
        Ok(store) => store,
        Err(error) => return emit_outcome(state_problem(command, StateError::Job(error))),
    };
    let result = store.execute_isolated_cancellable(id, site, action, &CANCELLED);
    emit_outcome(execution_outcome(command, &store, id, result))
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Interpret command syntax as text; pass original OS-native paths through.
    let (command, rest) = args
        .split_first()
        .map_or((None, &[][..]), |(command, rest)| (command.to_str(), rest));
    let rest = match rest.split_last() {
        Some((flag, head)) if flag == "--json" && command != Some("batch") => head,
        _ => rest,
    };
    if matches!(
        command,
        Some("prepare" | "submit" | "resume" | "archive" | "batch" | "analyze")
    ) && ctrlc::set_handler(|| CANCELLED.store(true, Ordering::Relaxed)).is_err()
    {
        return emit(
            json!({"command":command,"status":"error","code":"SIGNAL_HANDLER_UNAVAILABLE","retryable":false, "stage":"startup", "nextAction":"Restart the command."}),
            6,
        );
    }
    match (command, rest) {
        (Some("--help" | "-h" | "help"), []) => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        (Some("version"), []) => emit(
            json!({
                "command": "version", "status": "ok",
                "version": env!("CARGO_PKG_VERSION"), "analysisVersion": ANALYSIS_VERSION,
                "semanticProfile": SEMANTIC_PROFILE,
            }),
            0,
        ),
        (Some("schema"), []) => emit(
            json!({
                "command": "schema", "status": "ok",
                "commands": ["version", "schema", "inspect", "analyze", "plan", "exporter", "evidence", "pair", "targets", "prepare", "status", "resume", "submit", "archive retry", "batch", "cleanup", "cleanup-preview"],
                "cleanup":{"schema":job::cleanup::SCHEMA,"retentionSeconds":job::cleanup::RETENTION_SECONDS},
                "cleanupPreview":{"schema":job::cleanup::preview::SCHEMA,"retentionSeconds":job::cleanup::preview::RETENTION_SECONDS},
                "batch":{"mode":"ndjson","maxLineBytes":batch::MAX_LINE_BYTES},
                "jobSchema":job::JOB_SCHEMA, "stateSchema":job::state::STATE_SCHEMA,
                "directory": { "schema": DIRECTORY_SCHEMA, "maxBytes": MAX_DIRECTORY_BYTES },
                "evidenceSchema": EVIDENCE_SCHEMA,
                "reports": { "inspect": "cs2dak-inspect/1", "analyze": ANALYSIS_SCHEMA },
                "input": { "format": "cs2df-zip", "maxBytes": max_zip_bytes(),
                    "dem": {"maxBytes": exporter::MAX_DEM_BYTES, "exporterVersion": exporter::EXPORTER_VERSION, "exportSchema": exporter::EXPORTER_SCHEMA, "archiveMode": "research", "compressionLevel": 3} },
                "exitCodes": { "0": "complete", "2": "bad_arguments_or_input",
                    "3": "review_or_requested_full_but_partial", "4": "retryable_failure", "5": "integrity_rejection", "6": "internal_or_output_error", "130": "cancelled" },
            }),
            0,
        ),
        (Some("pair"), [action, flag, site]) if flag == "--site" => {
            match (action.to_str(), site.to_str()) {
                (Some(action @ ("start" | "poll" | "revoke" | "forget-local")), Some(raw)) => {
                    auth_command("pair", action, raw)
                }
                _ => emit(Problem::argument("pair"), 2),
            }
        }
        (Some("targets"), [flag, site]) if flag == "--site" => match site.to_str() {
            Some(raw) => auth_command("targets", "targets", raw),
            None => emit(Problem::argument("targets"), 2),
        },
        (Some("pair"), _) => emit(Problem::argument("pair"), 2),
        (Some("targets"), _) => emit(Problem::argument("targets"), 2),
        (Some("prepare"), args) => prepare_command(args),
        (Some("cleanup"), [id, flag, root]) if flag == "--job-root" => {
            cleanup_command(id, root, false)
        }
        (Some("cleanup"), [id, flag, root, apply])
            if flag == "--job-root" && apply == "--apply" =>
        {
            cleanup_command(id, root, true)
        }
        (Some("cleanup"), _) => emit(Problem::argument("cleanup"), 2),
        (Some("cleanup-preview"), [id, flag, root]) if flag == "--job-root" => {
            cleanup_preview_command(id, root, false)
        }
        (Some("cleanup-preview"), [id, flag, root, apply])
            if flag == "--job-root" && apply == "--apply" =>
        {
            cleanup_preview_command(id, root, true)
        }
        (Some("cleanup-preview"), _) => emit(Problem::argument("cleanup-preview"), 2),
        (Some("batch"), [file, root_flag, root, site_flag, site, isolated, ndjson])
            if root_flag == "--job-root"
                && site_flag == "--site"
                && isolated == "--isolated"
                && ndjson == "--ndjson" =>
        {
            batch::run(Path::new(file), Path::new(root), site)
        }
        (Some("batch"), _) => emit(Problem::argument("batch"), 2),
        (Some("submit"), [id, root_flag, root, site_flag, site, isolated])
            if root_flag == "--job-root" && site_flag == "--site" && isolated == "--isolated" =>
        {
            isolated_command("submit", id, root, site, Action::Submit)
        }
        (Some("resume"), [id, root_flag, root, site_flag, site, isolated])
            if root_flag == "--job-root" && site_flag == "--site" && isolated == "--isolated" =>
        {
            isolated_command("resume", id, root, site, Action::Resume)
        }
        (Some("archive"), [retry, id, root_flag, root, site_flag, site, isolated])
            if retry == "retry"
                && root_flag == "--job-root"
                && site_flag == "--site"
                && isolated == "--isolated" =>
        {
            isolated_command("archive_retry", id, root, site, Action::ArchiveRetry)
        }
        (Some("submit"), _) => emit(Problem::argument("submit"), 2),
        (Some("archive"), _) => emit(Problem::argument("archive_retry"), 2),
        (Some(command @ ("resume" | "status")), [id, flag, root]) if flag == "--job-root" => {
            let command = if command == "resume" {
                "resume"
            } else {
                "status"
            };
            let Some(id) = id.to_str() else {
                return emit(Problem::argument(command), 2);
            };
            emit_outcome(offline_reopen(command, Path::new(root), id))
        }
        (Some(command @ ("resume" | "status")), _) => emit(
            Problem::argument(if command == "resume" {
                "resume"
            } else {
                "status"
            }),
            2,
        ),
        (Some("exporter"), [path]) => match verify_exporter(Path::new(path)) {
            Ok(()) => emit(
                json!({"command": "exporter", "status": "ok",
                "version": exporter::EXPORTER_VERSION, "exportSchema": exporter::EXPORTER_SCHEMA,
                "sha256": exporter::expected_exporter_sha256().ok()}),
                0,
            ),
            Err(error) => {
                let (problem, exit) = Problem::export("exporter", error);
                emit(problem, exit)
            }
        },
        (Some("analyze"), [path, flag, binary]) if flag == "--exporter" => {
            match exporter::analyze_dem_cancellable(
                Path::new(path),
                Path::new(binary),
                Request::Full,
                &CANCELLED,
            ) {
                Ok(_) if cancelled() => {
                    emit_outcome(cancellation("analyze", "export", "retry_input"))
                }
                Ok(session) => emit_analysis(session, Request::Full),
                Err(error) => {
                    let (problem, exit) = Problem::export("analyze", error);
                    emit(problem, exit)
                }
            }
        }
        (Some("inspect"), [path]) => inspect_command(Path::new(path)),
        (Some("analyze"), [path]) => analyze_command(Path::new(path), Request::Full),
        (Some("analyze"), [path, flag, mode]) if flag == "--request" => match mode.to_str() {
            Some("full") => analyze_command(Path::new(path), Request::Full),
            Some("combat") => analyze_command(Path::new(path), Request::Combat),
            _ => emit(Problem::argument("analyze"), 2),
        },
        (Some("plan"), [path, flag, snapshot]) if flag == "--directory" => {
            plan_command(Path::new(path), Path::new(snapshot), None)
        }
        (
            Some(command @ ("plan" | "evidence")),
            [path, flag, snapshot, id_flag, id, rev_flag, rev],
        ) if flag == "--directory" && id_flag == "--map-id" && rev_flag == "--revision" => {
            match (id.to_str(), rev.to_str()) {
                (Some(match_map_id), Some(revision))
                    if !match_map_id.is_empty() && !revision.is_empty() =>
                {
                    let fixed = Selection {
                        match_map_id,
                        revision,
                    };
                    if command == "evidence" {
                        evidence_command(Path::new(path), Path::new(snapshot), fixed)
                    } else {
                        plan_command(Path::new(path), Path::new(snapshot), Some(fixed))
                    }
                }
                _ => emit(
                    Problem::argument(if command == "evidence" {
                        "evidence"
                    } else {
                        "plan"
                    }),
                    2,
                ),
            }
        }
        (
            Some(
                command @ ("analyze" | "inspect" | "plan" | "evidence" | "schema" | "version"
                | "exporter"),
            ),
            _,
        ) => {
            // Only a fixed command name is emitted, never supplied paths or arguments.
            let known = match command {
                "analyze" => "analyze",
                "inspect" => "inspect",
                "schema" => "schema",
                "plan" => "plan",
                "exporter" => "exporter",
                "evidence" => "evidence",
                _ => "version",
            };
            emit(Problem::argument(known), 2)
        }
        _ => emit(Problem::argument("cli"), 2),
    }
}
