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
        let root = root.canonicalize().map_err(|_| JobError::InvalidRoot)?;
        #[cfg(windows)]
        {
            // Per-user application state, not an arbitrary shared directory.
            let local = std::env::var_os("LOCALAPPDATA").ok_or(JobError::InvalidRoot)?;
            let local = PathBuf::from(local)
                .canonicalize()
                .map_err(|_| JobError::InvalidRoot)?;
            if root == local || !root.starts_with(&local) {
                return Err(JobError::InvalidRoot);
            }
        }
        Ok(Self { root })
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
        if fs::symlink_metadata(&final_path).is_ok() {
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
            Err(_) if fs::symlink_metadata(&final_path).is_ok() => self.resume(&id),
            Err(_) => Err(JobError::Storage),
        }
    }

    pub fn resume_for(&self, id: &str, binding: &JobBinding) -> Result<PreparedJob, JobError> {
        self.resume_checked(id, Some(binding))
    }

    /// Reopen without exporter, DAK reanalysis, credentials or website writes.
    /// Does not promote or delete interrupted staging directories.
    pub fn resume(&self, id: &str) -> Result<PreparedJob, JobError> {
        self.resume_checked(id, None)
    }

    fn resume_checked(
        &self,
        id: &str,
        expected: Option<&JobBinding>,
    ) -> Result<PreparedJob, JobError> {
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
        if expected.is_some_and(|binding| binding != &manifest.binding) {
            return Err(JobError::InvalidBinding);
        }
        let body = read_private(&directory.join("request.json"), MAX_REQUEST_BYTES)?;
        let (target, source, canonical) =
            validate_request(&body).map_err(|_| JobError::Integrity)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "uses the pinned public fixture; the request is a storage-layer test vector"]
    fn committed_job_reopens_and_detects_mutation() {
        let root = tempfile::tempdir().unwrap();
        let store = JobStore::open(root.path()).unwrap();
        let path = PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
        let map = store.prepare_zip(&path).unwrap();
        let AnalysisResult::Ok { report, .. } = map.session().result() else {
            panic!("expected full map")
        };
        let source = report.provenance.as_ref().unwrap();
        let catalog: Value =
            serde_json::from_str(include_str!("../tests/fixtures/directory-v1.json")).unwrap();
        let target: Target =
            serde_json::from_value(catalog["events"][0]["series"][0]["maps"][0]["target"].clone())
                .unwrap();
        let artifact = json!({
            "contract":{"contractVersion":"rivalhub-demo-evidence/1","semanticProfile":"dak-stable/3"},
            "target":target,
            "source":{"demoSha256":source.declared_demo_sha256,"sourceSchemaVersion":source.schema_version,
                      "exporterVersion":format!("cs2df/{}",source.exporter_version)}
        });
        let binding = JobBinding {
            site_origin: "https://example.invalid".into(),
            pairing_id: "11111111-1111-4111-8111-111111111111".into(),
        };
        let frozen = prepare_request(&target, &artifact).unwrap();
        let body = frozen.body.clone();
        let duplicate_map = store.prepare_zip(&path).unwrap();
        let duplicate_request = prepare_request(&target, &artifact).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (job, duplicate) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                store.commit(map, binding.clone(), frozen).unwrap()
            });
            let second = scope.spawn(|| {
                barrier.wait();
                store
                    .commit(duplicate_map, binding.clone(), duplicate_request)
                    .unwrap()
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(job.id(), duplicate.id());
        let id = job.id().to_owned();
        let archive_sha = job.manifest().archive_sha256.clone();
        assert_eq!(
            archive_sha,
            "f08227f253fab13466e6f91c83cda5f7578d7313c7936519d6111b6767ae49be"
        );
        // A fresh process/store has no original analysis session.
        drop(store);
        let reopened = JobStore::open(root.path()).unwrap();
        let restored = reopened.resume_for(&id, &binding).unwrap();
        assert_eq!(restored.request_body(), body);
        assert_eq!(restored.manifest(), job.manifest());
        let other = JobBinding {
            pairing_id: "22222222-2222-4222-8222-222222222222".into(),
            ..binding.clone()
        };
        assert!(matches!(
            reopened.resume_for(&id, &other),
            Err(JobError::InvalidBinding)
        ));

        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);

        let archive = restored.archive_path();
        let original = fs::read(archive).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(archive)
            .unwrap()
            .write_all(b"extra")
            .unwrap();
        assert!(matches!(reopened.resume(&id), Err(JobError::Integrity)));
        fs::write(archive, original).unwrap();
        let request_path = archive.with_file_name("request.json");
        fs::write(&request_path, b"{}").unwrap();
        assert!(reopened.resume(&id).is_err());
        fs::write(&request_path, &body).unwrap();
        assert_eq!(reopened.resume(&id).unwrap().request_body(), body);
        let record_path = archive.with_file_name("job.json");
        let mut record = fs::read(&record_path).unwrap();
        record.push(b' ');
        fs::write(&record_path, record).unwrap();
        assert!(matches!(reopened.resume(&id), Err(JobError::Integrity)));

        // No unfinished stage can be mistaken for a resumable job.
        let pending = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(root.path())
            .unwrap();
        let pending_name = pending.path().file_name().unwrap().to_str().unwrap();
        assert!(matches!(
            reopened.resume(pending_name),
            Err(JobError::InvalidId)
        ));
    }
}
