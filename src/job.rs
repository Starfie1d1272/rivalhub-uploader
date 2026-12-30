//! Local, immutable prepared jobs. No credentials or network writes.
use crate::{
    AnalysisResult, AnalysisSession, Request,
    analysis::read_file_bounded,
    evidence::{PreparedRequest, Target, prepare_request},
    exporter::{self, ExportError},
    max_zip_bytes,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const JOB_SCHEMA: &str = "rivalhub-uploader-job/1";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
const MAX_REQUEST_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobError {
    InvalidRoot,
    InvalidBinding,
    InvalidId,
    Input(crate::InputError),
    Export(ExportError),
    UntrustedAnalysis,
    InvalidRequest,
    Integrity,
    Storage,
    NotFound,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobBinding {
    // Identity metadata, never a bearer token or pairing code.
    pub site_origin: String,
    pub pairing_id: String,
}

impl JobBinding {
    fn valid(&self) -> bool {
        let Some(origin) = self.site_origin.strip_prefix("https://") else {
            return false;
        };
        let (host, port) = origin
            .split_once(':')
            .map_or((origin, None), |(h, p)| (h, Some(p)));
        !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            && port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n != 0))
            && self.pairing_id.len() == 36
            && self.pairing_id.as_bytes().iter().enumerate().all(|(i, b)| {
                if [8, 13, 18, 23].contains(&i) {
                    *b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobManifest {
    pub schema: String,
    pub binding: JobBinding,
    pub match_map_id: String,
    pub evidence_revision: String,
    pub demo_sha256: String,
    pub archive_sha256: String,
    pub source_schema_version: String,
    pub source_exporter_version: String,
    pub archive_bytes: u64,
    pub request_digest: String,
    pub request_bytes: u64,
    pub idempotency_key: String,
}

#[derive(Debug)]
pub struct PreparedJob {
    id: String,
    manifest: JobManifest,
    // Keep validated bytes separate from even the public manifest view.
    body: Vec<u8>,
    archive: PathBuf,
}

impl PreparedJob {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn manifest(&self) -> &JobManifest {
        &self.manifest
    }
    pub fn request_body(&self) -> &[u8] {
        &self.body
    }
    pub fn archive_path(&self) -> &Path {
        &self.archive
    }
}

/// Caller supplies the app's dedicated per-user local state directory, not
/// a shared export folder. Only committed 64-hex job IDs are resumable.
pub struct JobStore {
    root: PathBuf,
}

pub struct PreparedMap {
    directory: tempfile::TempDir,
    session: AnalysisSession,
}

impl PreparedMap {
    pub fn session(&self) -> &AnalysisSession {
        &self.session
    }
}

impl JobStore {
    pub fn open(root: &Path) -> Result<Self, JobError> {
        let metadata = fs::symlink_metadata(root).map_err(|_| JobError::InvalidRoot)?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(JobError::InvalidRoot);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(JobError::InvalidRoot);
            }
        }
        Ok(Self {
            root: root.canonicalize().map_err(|_| JobError::InvalidRoot)?,
        })
    }

    pub fn prepare_zip(&self, path: &Path) -> Result<PreparedMap, JobError> {
        let bytes = read_file_bounded(path, max_zip_bytes()).map_err(JobError::Input)?;
        let directory = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&self.root)
            .map_err(|_| JobError::Storage)?;
        write_new(&directory.path().join("map.zip"), &bytes)?;
        let session = cs2_demo_analysis::reader::analyze_session(&bytes, Request::Full);
        Ok(PreparedMap { directory, session })
    }

    pub fn prepare_dem(&self, demo: &Path, exporter: &Path) -> Result<PreparedMap, JobError> {
        let prepared =
            exporter::prepare_dem_in(demo, exporter, &self.root).map_err(JobError::Export)?;
        Ok(PreparedMap {
            directory: prepared.directory,
            session: prepared.session,
        })
    }

    /// Persist only a fully trusted analysis and its already frozen V1
    /// request. No payload is regenerated when the job is reopened.
    pub(crate) fn commit(
        &self,
        map: PreparedMap,
        binding: JobBinding,
        request: PreparedRequest,
    ) -> Result<PreparedJob, JobError> {
        if map.directory.path().parent() != Some(self.root.as_path()) || !binding.valid() {
            return Err(JobError::InvalidBinding);
        }
        let AnalysisResult::Ok { report, .. } = map.session.result() else {
            return Err(JobError::UntrustedAnalysis);
        };
        let provenance = report
            .provenance
            .as_ref()
            .ok_or(JobError::UntrustedAnalysis)?;
        let demo = provenance
            .declared_demo_sha256
            .as_deref()
            .filter(|s| valid_digest(s))
            .ok_or(JobError::UntrustedAnalysis)?;
        let archive = provenance
            .archive_sha256
            .as_deref()
            .filter(|s| valid_digest(s))
            .ok_or(JobError::UntrustedAnalysis)?;
        let (target, request_source, canonical) = validate_request(&request.body)?;
        if request_source.demo != demo
            || request_source.schema != provenance.schema_version
            || !request_source
                .exporter
                .ends_with(&format!("/{}", provenance.exporter_version))
            || canonical != request
        {
            return Err(JobError::Integrity);
        }
        let path = map.directory.path().join("map.zip");
        let (archive_hash, archive_bytes) = hash_file(&path, max_zip_bytes())?;
        if archive_hash != archive {
            return Err(JobError::Integrity);
        }
        File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.sync_all())
            .map_err(|_| JobError::Storage)?;
        let manifest = JobManifest {
            schema: JOB_SCHEMA.into(),
            binding,
            match_map_id: target.match_map_id,
            evidence_revision: target.evidence_revision,
            demo_sha256: demo.into(),
            archive_sha256: archive_hash,
            source_schema_version: provenance.schema_version.clone(),
            source_exporter_version: provenance.exporter_version.clone(),
            archive_bytes,
            request_digest: request.digest,
            request_bytes: request.body.len() as u64,
            idempotency_key: request.idempotency_key,
        };
        self.publish(map.directory, manifest, request.body)
    }

    fn publish(
        &self,
        directory: tempfile::TempDir,
        manifest: JobManifest,
        body: Vec<u8>,
    ) -> Result<PreparedJob, JobError> {
        let bytes = serde_json::to_vec(&manifest).map_err(|_| JobError::Integrity)?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(JobError::InvalidRequest);
        }
        let id = hash(&bytes);
        write_new(&directory.path().join("request.json"), &body)?;
        write_new(&directory.path().join("job.json"), &bytes)?;
        sync_directory(directory.path())?;
        let final_path = self.root.join(&id);
        // Valid persisted jobs are nonempty directories. Never replace one.
        // A concurrent identical complete job can be reused after verification.
        if final_path.exists() {
            return self.resume(&id);
        }
        match fs::rename(directory.path(), &final_path) {
            Ok(()) => {
                sync_directory(&self.root)?;
                Ok(PreparedJob {
                    id,
                    manifest,
                    body,
                    archive: final_path.join("map.zip"),
                })
            }
            Err(_) if final_path.exists() => self.resume(&id),
            Err(_) => Err(JobError::Storage),
        }
    }

    pub fn resume_for(&self, id: &str, binding: &JobBinding) -> Result<PreparedJob, JobError> {
        let job = self.resume(id)?;
        if &job.manifest.binding != binding {
            return Err(JobError::InvalidBinding);
        }
        Ok(job)
    }

    /// Reopen without exporter, DAK reanalysis, credentials or website writes.
    /// Does not promote or delete interrupted staging directories.
    pub fn resume(&self, id: &str) -> Result<PreparedJob, JobError> {
        if !valid_digest(id) {
            return Err(JobError::InvalidId);
        }
        let directory = self.root.join(id);
        let metadata = fs::symlink_metadata(&directory).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                JobError::NotFound
            } else {
                JobError::Storage
            }
        })?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(JobError::Integrity);
        }
        let header = read_private(&directory.join("job.json"), MAX_MANIFEST_BYTES)?;
        if hash(&header) != id {
            return Err(JobError::Integrity);
        }
        let manifest: JobManifest =
            serde_json::from_slice(&header).map_err(|_| JobError::Integrity)?;
        if manifest.schema != JOB_SCHEMA
            || !manifest.binding.valid()
            || !valid_digest(&manifest.demo_sha256)
            || !valid_digest(&manifest.archive_sha256)
            || !valid_digest(&manifest.request_digest)
            || serde_json::to_vec(&manifest).map_err(|_| JobError::Integrity)? != header
        {
            return Err(JobError::Integrity);
        }
        let body = read_private(&directory.join("request.json"), MAX_REQUEST_BYTES)?;
        let (target, source, canonical) = validate_request(&body)?;
        if target.match_map_id != manifest.match_map_id
            || target.evidence_revision != manifest.evidence_revision
            || source.demo != manifest.demo_sha256
            || source.schema != manifest.source_schema_version
            || !source
                .exporter
                .ends_with(&format!("/{}", manifest.source_exporter_version))
            || canonical.body != body
            || canonical.digest != manifest.request_digest
            || canonical.idempotency_key != manifest.idempotency_key
            || body.len() as u64 != manifest.request_bytes
        {
            return Err(JobError::Integrity);
        }
        let archive = directory.join("map.zip");
        let archive_bytes = read_private(&archive, max_zip_bytes())?;
        let inspected = cs2_demo_analysis::reader::inspect_zip(&archive_bytes);
        let provenance = inspected.provenance.ok_or(JobError::Integrity)?;
        if inspected
            .issues
            .iter()
            .any(|issue| issue.severity == crate::Severity::Error)
            || provenance.archive_sha256.as_deref() != Some(&manifest.archive_sha256)
            || provenance.declared_demo_sha256.as_deref() != Some(&manifest.demo_sha256)
            || provenance.schema_version != manifest.source_schema_version
            || provenance.exporter_version != manifest.source_exporter_version
            || archive_bytes.len() as u64 != manifest.archive_bytes
        {
            return Err(JobError::Integrity);
        }
        Ok(PreparedJob {
            id: id.into(),
            manifest,
            body,
            archive,
        })
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        } // reparse point
    }
    false
}

fn assert_private_file(path: &Path, limit: u64) -> Result<File, JobError> {
    let meta = fs::symlink_metadata(path).map_err(|_| JobError::Integrity)?;
    if !meta.is_file() || is_link(&meta) || meta.len() > limit {
        return Err(JobError::Integrity);
    }
    let file = File::open(path).map_err(|_| JobError::Integrity)?;
    if !file.metadata().map_err(|_| JobError::Integrity)?.is_file() {
        return Err(JobError::Integrity);
    }
    Ok(file)
}

fn read_private(path: &Path, limit: u64) -> Result<Vec<u8>, JobError> {
    let mut bytes = Vec::new();
    assert_private_file(path, limit)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| JobError::Integrity)?;
    if bytes.len() as u64 > limit {
        return Err(JobError::Integrity);
    }
    Ok(bytes)
}

fn hash_file(path: &Path, limit: u64) -> Result<(String, u64), JobError> {
    let mut file = assert_private_file(path, limit)?.take(limit + 1);
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|_| JobError::Integrity)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            return Err(JobError::Integrity);
        }
        digest.update(&buffer[..n]);
    }
    Ok((hex(&digest.finalize()), total))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), JobError> {
    let mut file = File::create_new(path).map_err(|_| JobError::Storage)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| JobError::Storage)
}

fn sync_directory(path: &Path) -> Result<(), JobError> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| JobError::Storage)?;
    #[cfg(not(unix))]
    let _ = path; // Windows prepared files are flushed before same-volume rename.
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct RequestSource {
    demo: String,
    schema: String,
    exporter: String,
}
fn validate_request(body: &[u8]) -> Result<(Target, RequestSource, PreparedRequest), JobError> {
    if body.len() as u64 > MAX_REQUEST_BYTES {
        return Err(JobError::InvalidRequest);
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| JobError::InvalidRequest)?;
    let target: Target = serde_json::from_value(
        value
            .get("target")
            .cloned()
            .ok_or(JobError::InvalidRequest)?,
    )
    .map_err(|_| JobError::InvalidRequest)?;
    let demo = value
        .pointer("/source/demoSha256")
        .and_then(Value::as_str)
        .filter(|s| valid_digest(s))
        .ok_or(JobError::InvalidRequest)?
        .to_owned();
    let required = |key| {
        value
            .pointer(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or(JobError::InvalidRequest)
    };
    let source = RequestSource {
        demo,
        schema: required("/source/sourceSchemaVersion")?,
        exporter: required("/source/exporterVersion")?,
    };
    let request = prepare_request(&target, &value).map_err(|_| JobError::InvalidRequest)?;
    if request.body != body {
        return Err(JobError::Integrity);
    }
    Ok((target, source, request))
}
