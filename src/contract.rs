use rivalhub_uploader::InputError;
use serde::Serialize;
use std::{
    io::{self, Write},
    process::ExitCode,
};

pub const SCHEMA: &str = "rivalhub-uploader-result/1";

pub fn emit<T: Serialize>(result: T, exit: u8) -> ExitCode {
    ExitCode::from(if write(result).is_ok() { exit } else { 6 })
}

pub fn write<T: Serialize>(result: T) -> io::Result<()> {
    #[derive(Serialize)]
    struct Envelope<T> {
        #[serde(rename = "resultSchema")]
        schema: &'static str,
        #[serde(flatten)]
        result: T,
    }

    let mut out = io::stdout().lock();
    serde_json::to_writer(
        &mut out,
        &Envelope {
            schema: SCHEMA,
            result,
        },
    )?;
    out.write_all(b"\n")?;
    out.flush()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub command: &'static str,
    status: &'static str,
    stage: &'static str,
    code: &'static str,
    retryable: bool,
    next_action: &'static str,
}

impl Problem {
    pub fn argument(command: &'static str) -> Self {
        Self {
            command,
            status: "blocked",
            stage: "arguments",
            code: "INVALID_ARGUMENT",
            retryable: false,
            next_action: "See rivalhub-uploader --help.",
        }
    }

    pub fn input(command: &'static str, error: InputError) -> Self {
        let (code, next_action) = match error {
            InputError::Unavailable => ("INPUT_UNAVAILABLE", "Choose a readable CS2DF ZIP."),
            InputError::NotAFile => ("INPUT_NOT_A_FILE", "Choose a CS2DF ZIP file."),
            InputError::TooLarge => ("INPUT_TOO_LARGE", "See schema for the local ZIP limit."),
        };
        Self {
            command,
            status: "blocked",
            stage: "input",
            code,
            retryable: false,
            next_action,
        }
    }
    pub fn export(
        command: &'static str,
        error: rivalhub_uploader::exporter::ExportError,
    ) -> (Self, u8) {
        use rivalhub_uploader::exporter::ExportError::*;
        let (code, next_action, exit) = match error {
            UnsupportedPlatform => (
                "EXPORTER_PLATFORM_UNSUPPORTED",
                "Use a supported official CS2DF release.",
                2,
            ),
            UntrustedExporter => (
                "EXPORTER_UNTRUSTED",
                "Select the official CS2DF 6.2.0 executable.",
                2,
            ),
            InputUnavailable => ("INPUT_UNAVAILABLE", "Choose a readable DEM.", 2),
            InputTooLarge => ("INPUT_TOO_LARGE", "See schema for local DEM limits.", 2),
            TemporaryUnavailable => (
                "EXPORT_TEMP_UNAVAILABLE",
                "Check local temporary storage.",
                6,
            ),
            LaunchFailed => (
                "EXPORT_LAUNCH_FAILED",
                "Check local execution permissions.",
                6,
            ),
            TimedOut => ("EXPORT_TIMEOUT", "Retry the export locally.", 4),
            Cancelled => ("CANCELLED", "Retry the original input.", 130),
            ExportFailed => ("EXPORT_FAILED", "Check the original Demo.", 2),
            OutputInvalid => ("EXPORT_OUTPUT_INVALID", "Check the original Demo.", 2),
            SourceChanged => ("DEMO_IDENTITY_MISMATCH", "Recheck the original Demo.", 2),
        };
        (
            Self {
                command,
                status: if exit == 130 { "cancelled" } else { "blocked" },
                stage: "export",
                code,
                retryable: exit == 4,
                next_action,
            },
            exit,
        )
    }

    pub fn job(command: &'static str, error: rivalhub_uploader::job::JobError) -> (Self, u8) {
        use rivalhub_uploader::job::JobError::*;
        let (code, next_action, exit) = match error {
            InvalidRoot => (
                "JOB_ROOT_INVALID",
                "Choose a dedicated private application-data directory.",
                2,
            ),
            InvalidBinding => (
                "JOB_BINDING_INVALID",
                "Verify the actual site and active pairing identifier.",
                2,
            ),
            ArchivePruned => (
                "JOB_ARCHIVE_RETENTION_ENDED",
                "Use status for the retained receipts, or cleanup to finish removing the local copy.",
                3,
            ),
            InvalidId => (
                "JOB_ID_INVALID",
                "Choose a committed 64-character job ID.",
                2,
            ),
            NotFound => (
                "JOB_NOT_FOUND",
                "Locate the prepared job in its original job directory.",
                2,
            ),
            Input(e) => return (Self::input(command, e), 2),
            Export(e) => return Self::export(command, e),
            UntrustedAnalysis => ("JOB_SOURCE_UNTRUSTED", "Review the source via analyze.", 3),
            InvalidDirectory => (
                "INVALID_DIRECTORY",
                "Choose a valid local RivalHub catalog.",
                2,
            ),
            Materialize(_) => (
                "JOB_EVIDENCE_UNAVAILABLE",
                "Recheck plan and evidence for the selected target.",
                3,
            ),
            InvalidRequest => (
                "JOB_REQUEST_INVALID",
                "Recheck the selected target and analysis.",
                2,
            ),
            Integrity => (
                "JOB_INTEGRITY_MISMATCH",
                "Keep the existing job and review its original inputs.",
                5,
            ),
            Storage => (
                "JOB_STORAGE_FAILED",
                "Check the local private job directory.",
                6,
            ),
        };
        (
            Self {
                command,
                status: "blocked",
                stage: "job",
                code,
                retryable: false,
                next_action,
            },
            exit,
        )
    }
}
