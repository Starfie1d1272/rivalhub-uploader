use rivalhub_uploader::InputError;
use serde::Serialize;
use std::{
    io::{self, Write},
    process::ExitCode,
};

pub const SCHEMA: &str = "rivalhub-uploader-result/1";

pub fn emit<T: Serialize>(result: T, exit: u8) -> ExitCode {
    #[derive(Serialize)]
    struct Envelope<T> {
        #[serde(rename = "resultSchema")]
        schema: &'static str,
        #[serde(flatten)]
        result: T,
    }

    let mut out = io::stdout().lock();
    if serde_json::to_writer(
        &mut out,
        &Envelope {
            schema: SCHEMA,
            result,
        },
    )
    .is_err()
        || out.write_all(b"\n").is_err()
        || out.flush().is_err()
    {
        return ExitCode::from(6);
    }
    ExitCode::from(exit)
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
            ExportFailed => ("EXPORT_FAILED", "Check the original Demo.", 2),
            OutputInvalid => ("EXPORT_OUTPUT_INVALID", "Check the original Demo.", 2),
            SourceChanged => ("DEMO_IDENTITY_MISMATCH", "Recheck the original Demo.", 2),
        };
        (
            Self {
                command,
                status: "blocked",
                stage: "export",
                code,
                retryable: exit == 4,
                next_action,
            },
            exit,
        )
    }
}
