//! Explicit invocation of an official, byte-pinned CS2DF exporter.
use crate::{AnalysisSession, Request, analyze, max_zip_bytes};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub const EXPORTER_VERSION: &str = "6.2.0";
pub const EXPORTER_SCHEMA: &str = "cs2-demo-format/3.2";
const MAX_PROGRAM_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_DEM_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportError {
    UnsupportedPlatform,
    UntrustedExporter,
    InputUnavailable,
    InputTooLarge,
    TemporaryUnavailable,
    LaunchFailed,
    TimedOut,
    Cancelled,
    ExportFailed,
    OutputInvalid,
    SourceChanged,
}

pub fn expected_exporter_sha256() -> Result<&'static str, ExportError> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => {
            Ok("d7fcbcd75c34ece6f784e1a917f73e02e195e398b5efcac49fca779aee6ef04f")
        }
        ("macos", "aarch64") => {
            Ok("f3f69799520f0d49ec948d51629a2beb276ea9e83a533f6d13698fe4e51941fc")
        }
        ("linux", "x86_64") => {
            Ok("1660d30504a5d355509ce579ea17216765bf18d0747923473280eed44ad288a3")
        }
        _ => Err(ExportError::UnsupportedPlatform),
    }
}

fn check_file(path: &Path, limit: u64) -> Result<File, ExportError> {
    let meta = path.metadata().map_err(|_| ExportError::InputUnavailable)?;
    if !meta.is_file() {
        return Err(ExportError::InputUnavailable);
    }
    if meta.len() > limit {
        return Err(ExportError::InputTooLarge);
    }
    let file = File::open(path).map_err(|_| ExportError::InputUnavailable)?;
    if !file
        .metadata()
        .map_err(|_| ExportError::InputUnavailable)?
        .is_file()
    {
        return Err(ExportError::InputUnavailable);
    }
    Ok(file)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn trusted_bytes(path: &Path) -> Result<Vec<u8>, ExportError> {
    let expected = expected_exporter_sha256()?;
    let mut bytes = Vec::new();
    check_file(path, MAX_PROGRAM_BYTES)
        .map_err(|_| ExportError::UntrustedExporter)?
        .take(MAX_PROGRAM_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ExportError::UntrustedExporter)?;
    if bytes.len() as u64 > MAX_PROGRAM_BYTES || hex(&Sha256::digest(&bytes)) != expected {
        return Err(ExportError::UntrustedExporter);
    }
    Ok(bytes)
}

pub fn verify_exporter(path: &Path) -> Result<(), ExportError> {
    trusted_bytes(path).map(|_| ())
}

pub fn analyze_dem(
    demo: &Path,
    exporter: &Path,
    request: Request,
) -> Result<AnalysisSession, ExportError> {
    analyze_dem_cancellable(demo, exporter, request, &AtomicBool::new(false))
}

pub fn analyze_dem_cancellable(
    demo: &Path,
    exporter: &Path,
    request: Request,
    cancelled: &AtomicBool,
) -> Result<AnalysisSession, ExportError> {
    analyze_dem_with_timeout(demo, exporter, request, TIMEOUT, cancelled)
        .map(|prepared| prepared.session)
}

pub(crate) struct PreparedExport {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) session: AnalysisSession,
}

pub(crate) fn prepare_dem_in(
    demo: &Path,
    exporter: &Path,
    root: &Path,
    cancelled: &AtomicBool,
) -> Result<PreparedExport, ExportError> {
    let directory = tempfile::Builder::new()
        .prefix(".pending-")
        .tempdir_in(root)
        .map_err(|_| ExportError::TemporaryUnavailable)?;
    export_into(demo, exporter, Request::Full, TIMEOUT, directory, cancelled)
}

fn analyze_dem_with_timeout(
    demo: &Path,
    exporter: &Path,
    request: Request,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<PreparedExport, ExportError> {
    let directory = tempfile::Builder::new()
        .prefix("rivalhub-uploader-")
        .tempdir()
        .map_err(|_| ExportError::TemporaryUnavailable)?;
    export_into(demo, exporter, request, timeout, directory, cancelled)
}

fn export_into(
    demo: &Path,
    exporter: &Path,
    request: Request,
    timeout: Duration,
    dir: tempfile::TempDir,
    cancelled: &AtomicBool,
) -> Result<PreparedExport, ExportError> {
    let demo = demo
        .canonicalize()
        .map_err(|_| ExportError::InputUnavailable)?;
    export_zip(&demo, exporter, timeout, dir.path(), cancelled)?;
    let session =
        analyze(&dir.path().join("map.zip"), request).map_err(|_| ExportError::OutputInvalid)?;
    check_cancelled(cancelled)?;
    let report = match session.result() {
        crate::AnalysisResult::Ok { report, .. }
        | crate::AnalysisResult::Partial { report, .. }
        | crate::AnalysisResult::Blocked { report } => report,
    };
    if let Some(source) = &report.provenance {
        if source.declared_demo_sha256.as_deref() != Some(demo_hash(&demo, cancelled)?.as_str()) {
            return Err(ExportError::SourceChanged);
        }
        if source.schema_version != EXPORTER_SCHEMA || source.exporter_version != EXPORTER_VERSION {
            return Err(ExportError::OutputInvalid);
        }
    }
    Ok(PreparedExport {
        directory: dir,
        session,
    })
}

pub(crate) fn export_archive_in(
    demo: &Path,
    exporter: &Path,
    dir: &Path,
    cancelled: &AtomicBool,
) -> Result<(), ExportError> {
    export_zip(demo, exporter, TIMEOUT, dir, cancelled)
}

fn export_zip(
    demo: &Path,
    exporter: &Path,
    timeout: Duration,
    dir: &Path,
    cancelled: &AtomicBool,
) -> Result<(), ExportError> {
    check_cancelled(cancelled)?;
    let demo = demo
        .canonicalize()
        .map_err(|_| ExportError::InputUnavailable)?;
    check_file(&demo, MAX_DEM_BYTES)?;
    let binary = trusted_bytes(exporter)?;
    let executable = dir.join(if cfg!(windows) { "cs2df.exe" } else { "cs2df" });
    let mut target =
        File::create_new(&executable).map_err(|_| ExportError::TemporaryUnavailable)?;
    target
        .write_all(&binary)
        .map_err(|_| ExportError::TemporaryUnavailable)?;
    drop(target);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
            .map_err(|_| ExportError::TemporaryUnavailable)?;
    }
    let zip = dir.join("map.zip");
    let mut cmd = Command::new(&executable);
    cmd.arg("export")
        .arg(&demo)
        .arg("-o")
        .arg(&zip)
        .args(["--research", "--compress-level", "3", "--quiet"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear();
    // The official Windows executable requires its standard system root.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    check_cancelled(cancelled)?;
    let child = cmd.spawn().map_err(|_| ExportError::LaunchFailed)?;
    wait_for_output(child, &zip, timeout, cancelled)?;
    fs::remove_file(&executable).map_err(|_| ExportError::TemporaryUnavailable)?;
    Ok(())
}

pub(crate) fn demo_hash(demo: &Path, cancelled: &AtomicBool) -> Result<String, ExportError> {
    let mut file = check_file(demo, MAX_DEM_BYTES)?.take(MAX_DEM_BYTES + 1);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        check_cancelled(cancelled)?;
        let n = file
            .read(&mut buffer)
            .map_err(|_| ExportError::InputUnavailable)?;
        if n == 0 {
            break;
        }
        len += n as u64;
        hasher.update(&buffer[..n]);
    }
    if len > MAX_DEM_BYTES {
        return Err(ExportError::InputTooLarge);
    }
    Ok(hex(&hasher.finalize()))
}

pub(crate) fn check_cancelled(cancelled: &AtomicBool) -> Result<(), ExportError> {
    if cancelled.load(Ordering::Relaxed) {
        Err(ExportError::Cancelled)
    } else {
        Ok(())
    }
}

fn wait_for_output(
    mut child: Child,
    zip: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<(), ExportError> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(ExportError::ExportFailed)
                };
            }
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ExportError::ExportFailed);
            }
        }
        let error = if cancelled.load(Ordering::Relaxed) {
            Some(ExportError::Cancelled)
        } else if start.elapsed() >= timeout {
            Some(ExportError::TimedOut)
        } else if fs::metadata(zip).is_ok_and(|metadata| metadata.len() > max_zip_bytes()) {
            Some(ExportError::OutputInvalid)
        } else {
            None
        };
        if let Some(error) = error {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a locally authorized real DEM and the official release binary"]
    fn actual_export_timeout_and_invalid_dem() {
        let demo = std::env::var_os("UPLOADER_REAL_DEM").unwrap();
        let exporter = std::env::var_os("UPLOADER_OFFICIAL_EXPORTER").unwrap();
        let existing = || {
            fs::read_dir(std::env::temp_dir())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("rivalhub-uploader-")
                })
                .map(|entry| entry.file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = existing();
        let timed = analyze_dem_with_timeout(
            Path::new(&demo),
            Path::new(&exporter),
            Request::Full,
            Duration::ZERO,
            &AtomicBool::new(false),
        );
        assert!(matches!(timed, Err(ExportError::TimedOut)));
        assert_eq!(existing(), before);
        let fixture = tempfile::tempdir().unwrap();
        let bad = fixture.path().join("bad demo.dem");
        fs::write(&bad, b"invalid DEM").unwrap();
        let invalid = analyze_dem(&bad, Path::new(&exporter), Request::Full);
        assert!(matches!(invalid, Err(ExportError::ExportFailed)));
        assert_eq!(existing(), before);
    }
}
