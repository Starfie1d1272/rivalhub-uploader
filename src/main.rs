mod contract;

use contract::{Problem, emit};
use rivalhub_uploader::{
    ANALYSIS_SCHEMA, ANALYSIS_VERSION, AnalysisResult, Request, SEMANTIC_PROFILE, Severity,
    analyze, inspect, max_zip_bytes,
};
use serde::Serialize;
use serde_json::json;
use std::{ffi::OsString, path::Path, process::ExitCode};

const HELP: &str = "\
Usage: rivalhub-uploader <command>

  version [--json]                         Show app and analysis versions.
  schema [--json]                          Show the JSON protocol and ZIP limit.
  inspect <file.zip> [--json]               Read the CS2DF manifest and list streams.
  analyze <file.zip> [--request full|combat] [--json]
                                            Analyze one map offline (default: full).

Every command except --help writes one JSON object to stdout.
Pass raw DEMs through the official CS2DF exporter before analyzing.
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

fn analyze_command(path: &Path, request: Request) -> ExitCode {
    match analyze(path, request) {
        Ok(session) => {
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
        Err(error) => emit(Problem::input("analyze", error), 2),
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Interpret command syntax as text; pass original OS-native paths through.
    let (command, rest) = args
        .split_first()
        .map_or((None, &[][..]), |(command, rest)| (command.to_str(), rest));
    let rest = match rest.split_last() {
        Some((flag, head)) if flag == "--json" => head,
        _ => rest,
    };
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
                "commands": ["version", "schema", "inspect", "analyze"],
                "reports": { "inspect": "cs2dak-inspect/1", "analyze": ANALYSIS_SCHEMA },
                "input": { "format": "cs2df-zip", "maxBytes": max_zip_bytes() },
                "exitCodes": { "0": "complete", "2": "bad_arguments_or_input",
                    "3": "requested_full_but_partial", "6": "output_error" },
            }),
            0,
        ),
        (Some("inspect"), [path]) => inspect_command(Path::new(path)),
        (Some("analyze"), [path]) => analyze_command(Path::new(path), Request::Full),
        (Some("analyze"), [path, flag, mode]) if flag == "--request" => match mode.to_str() {
            Some("full") => analyze_command(Path::new(path), Request::Full),
            Some("combat") => analyze_command(Path::new(path), Request::Combat),
            _ => emit(Problem::argument("analyze"), 2),
        },
        (Some(command @ ("analyze" | "inspect" | "schema" | "version")), _) => {
            // Only a fixed command name is emitted, never supplied paths or arguments.
            let known = match command {
                "analyze" => "analyze",
                "inspect" => "inspect",
                "schema" => "schema",
                _ => "version",
            };
            emit(Problem::argument(known), 2)
        }
        _ => emit(Problem::argument("cli"), 2),
    }
}
