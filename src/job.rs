//! Local, immutable prepared jobs. No credentials or network writes.
mod claim;
pub mod cleanup;
mod existing;
pub mod preview;
pub use existing::{LivePreparation, PreparationReview};
mod desktop_index;
pub mod state;
use crate::{
    AnalysisResult, AnalysisSession, Request,
    analysis::read_file_bounded,
    evidence::{
        Directory, MAX_DIRECTORY_BYTES, MaterializeError, PreparedRequest, Selection, Target,
        materialize_session, prepare_request,
    },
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
    ArchivePruned,
    InvalidBinding,
    InvalidId,
    Input(crate::InputError),
    Export(ExportError),
    UntrustedAnalysis,
    InvalidRequest,
    InvalidDirectory,
    Materialize(MaterializeError),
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
        crate::auth::Site::parse(&self.site_origin)
            .is_ok_and(|site| site.origin() == self.site_origin)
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
pub struct ExistingImport {
    pub target: Target,
    pub import_id: String,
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
    pub archive_exporter_header: String,
    pub archive_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_import: Option<ExistingImport>,
}

pub struct PreparedJob {
    id: String,
    manifest: JobManifest,
    // Keep validated bytes separate from even the public manifest view.
    request: Option<PreparedRequest>,
    target: Target,
    archive: PathBuf,
    validated_archive: Option<Vec<u8>>,
    local_archive: cleanup::LocalArchive,
}

impl PreparedJob {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn manifest(&self) -> &JobManifest {
        &self.manifest
    }
    pub fn request_body(&self) -> &[u8] {
        self.request.as_ref().map_or(&[], |r| &r.body)
    }
    pub fn request(&self) -> Option<&PreparedRequest> {
        self.request.as_ref()
    }
    pub fn archive_path(&self) -> &Path {
        &self.archive
    }
    pub fn local_archive(&self) -> cleanup::LocalArchive {
        self.local_archive
    }
}

/// Caller supplies the app's dedicated per-user local state directory, not
/// a shared export folder. Only committed 64-hex job IDs are resumable.
pub struct JobStore {
    root: PathBuf,
}

pub struct PreparedMap {
    // Fields drop in declaration order: cancel/expiry must finish deleting
    // the private stage before releasing its external sidecar lease.
    directory: tempfile::TempDir,
    preview_lease: Option<File>,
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
        self.prepare_zip_bytes(bytes)
    }

    fn prepare_zip_bytes(&self, bytes: Vec<u8>) -> Result<PreparedMap, JobError> {
        let directory = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&self.root)
            .map_err(|_| JobError::Storage)?;
        write_new(&directory.path().join("map.zip"), &bytes)?;
        let session = cs2_demo_analysis::reader::analyze_session(&bytes, Request::Full);
        Ok(PreparedMap {
            preview_lease: None,
            directory,
            session,
        })
    }

    pub fn prepare_dem(&self, demo: &Path, exporter: &Path) -> Result<PreparedMap, JobError> {
        self.prepare_dem_cancellable(demo, exporter, &std::sync::atomic::AtomicBool::new(false))
    }

    fn prepare_dem_cancellable(
        &self,
        demo: &Path,
        exporter: &Path,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<PreparedMap, JobError> {
        let prepared = exporter::prepare_dem_in(demo, exporter, &self.root, cancelled)
            .map_err(JobError::Export)?;
        Ok(PreparedMap {
            preview_lease: None,
            directory: prepared.directory,
            session: prepared.session,
        })
    }

    /// Derive V1 using the one prepared map session, then freeze exact bytes.
    pub fn freeze(
        &self,
        map: PreparedMap,
        binding: JobBinding,
        catalog: &Directory,
        selection: Selection<'_>,
    ) -> Result<PreparedJob, JobError> {
        if !binding.valid() {
            return Err(JobError::InvalidBinding);
        }
        let request = materialize_session(map.session(), catalog, selection)
            .map_err(JobError::Materialize)?;
        self.commit(map, binding, request)
    }

    /// Persist only a fully trusted analysis and its already frozen V1
    /// request. No payload is regenerated when the job is reopened.
    fn commit(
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
        let exporter_header = format!(
            "{}/{}",
            provenance
                .exporter_name
                .as_deref()
                .ok_or(JobError::UntrustedAnalysis)?,
            provenance.exporter_version
        );
        if request_source.demo != demo
            || request_source.schema != provenance.schema_version
            || request_source.exporter != exporter_header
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
            match_map_id: target.match_map_id.clone(),
            evidence_revision: target.evidence_revision.clone(),
            demo_sha256: demo.into(),
            archive_sha256: archive_hash,
            source_schema_version: provenance.schema_version.clone(),
            source_exporter_version: provenance.exporter_version.clone(),
            archive_exporter_header: exporter_header,
            archive_bytes,
            request_digest: Some(request.digest.clone()),
            request_bytes: Some(request.body.len() as u64),
            idempotency_key: Some(request.idempotency_key.clone()),
            existing_import: None,
        };
        self.publish(
            map.directory,
            manifest,
            target,
            Some(request),
            map.preview_lease,
        )
    }

    fn publish(
        &self,
        directory: tempfile::TempDir,
        manifest: JobManifest,
        target: Target,
        request: Option<PreparedRequest>,
        preview_lease: Option<File>,
    ) -> Result<PreparedJob, JobError> {
        let bytes = serde_json::to_vec(&manifest).map_err(|_| JobError::Integrity)?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(JobError::InvalidRequest);
        }
        let id = hash(&bytes);
        if let Some(r) = &request {
            write_new(&directory.path().join("request.json"), &r.body)?;
        }
        write_new(&directory.path().join("job.json"), &bytes)?;
        // Keep the external lease through the final rename; cleanup must not
        // acquire directory handles while this publication is active.
        let _preview_lease = preview_lease;
        let final_path = self.root.join(&id);
        let job = PreparedJob {
            id,
            manifest,
            request,
            target,
            archive: final_path.join("map.zip"),
            validated_archive: None,
            local_archive: cleanup::LocalArchive::Retained,
        };
        if job.manifest.existing_import.is_some() {
            state::JobState::initialize_archive_only(&job, directory.path())?;
        }
        sync_directory(directory.path())?;
        // Valid persisted jobs are nonempty directories. Never replace one.
        // A concurrent identical complete job can be reused after verification.
        if fs::symlink_metadata(&final_path).is_ok() {
            return self.resume(&job.id);
        }
        match fs::rename(directory.path(), &final_path) {
            Ok(()) => {
                sync_directory(&self.root)?;
                Ok(job)
            }
            Err(_) if fs::symlink_metadata(&final_path).is_ok() => self.resume(&job.id),
            Err(_) => Err(JobError::Storage),
        }
    }

    pub fn resume_for(&self, id: &str, binding: &JobBinding) -> Result<PreparedJob, JobError> {
        self.read_job(id, Some(binding))?
            .verify_recoverable_archive(false)
    }

    /// Reopen without exporter, DAK reanalysis, credentials or website writes.
    /// Does not promote or delete interrupted staging directories.
    pub fn resume(&self, id: &str) -> Result<PreparedJob, JobError> {
        self.read_job(id, None)?.verify_recoverable_archive(false)
    }

    fn read_job(&self, id: &str, expected: Option<&JobBinding>) -> Result<PreparedJob, JobError> {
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
        let read = |name: &str, limit| read_private(&directory.join(name), limit);
        Self::read_job_with(id, expected, &directory, read)
    }

    fn read_job_with(
        id: &str,
        expected: Option<&JobBinding>,
        directory: &Path,
        read: impl Fn(&str, u64) -> Result<Vec<u8>, JobError>,
    ) -> Result<PreparedJob, JobError> {
        let header = read("job.json", MAX_MANIFEST_BYTES)?;
        if hash(&header) != id {
            return Err(JobError::Integrity);
        }
        let manifest: JobManifest =
            serde_json::from_slice(&header).map_err(|_| JobError::Integrity)?;
        if manifest.schema != JOB_SCHEMA
            || !manifest.binding.valid()
            || !valid_digest(&manifest.demo_sha256)
            || !valid_digest(&manifest.archive_sha256)
            || serde_json::to_vec(&manifest).map_err(|_| JobError::Integrity)? != header
        {
            return Err(JobError::Integrity);
        }
        if expected.is_some_and(|binding| binding != &manifest.binding) {
            return Err(JobError::InvalidBinding);
        }
        let (target, request) = if let Some(existing) = &manifest.existing_import {
            if !crate::evidence::valid_guid(&existing.import_id)
                || manifest.request_digest.is_some()
                || manifest.request_bytes.is_some()
                || manifest.idempotency_key.is_some()
            {
                return Err(JobError::Integrity);
            }
            (existing.target.clone(), None)
        } else {
            let body = read("request.json", MAX_REQUEST_BYTES)?;
            let (target, source, canonical) =
                validate_request(&body).map_err(|_| JobError::Integrity)?;
            if source.demo != manifest.demo_sha256
                || source.schema != manifest.source_schema_version
                || source.exporter != manifest.archive_exporter_header
                || canonical.body != body
                || Some(&canonical.digest) != manifest.request_digest.as_ref()
                || Some(&canonical.idempotency_key) != manifest.idempotency_key.as_ref()
                || Some(body.len() as u64) != manifest.request_bytes
            {
                return Err(JobError::Integrity);
            }
            (target, Some(canonical))
        };
        if target.match_map_id != manifest.match_map_id
            || target.evidence_revision != manifest.evidence_revision
        {
            return Err(JobError::Integrity);
        }
        Ok(PreparedJob {
            id: id.into(),
            manifest,
            request,
            target,
            archive: directory.join("map.zip"),
            validated_archive: None,
            local_archive: cleanup::LocalArchive::Retained,
        })
    }
}

impl PreparedJob {
    fn verify_recoverable_archive(self, retain_archive: bool) -> Result<Self, JobError> {
        if cleanup::has_cleanup_intent(&self)? {
            return Err(JobError::ArchivePruned);
        }
        self.verify_archive(retain_archive)
    }

    fn verify_archive(mut self, retain_archive: bool) -> Result<Self, JobError> {
        let manifest = &self.manifest;
        let target = &self.target;
        let archive_bytes = read_private(&self.archive, max_zip_bytes())?;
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
            || format!(
                "{}/{}",
                provenance
                    .exporter_name
                    .as_deref()
                    .ok_or(JobError::Integrity)?,
                provenance.exporter_version
            ) != manifest.archive_exporter_header
            || archive_bytes.len() as u64 != manifest.archive_bytes
            || (manifest.existing_import.is_some()
                && inspected.map_name.as_deref() != Some(target.expected_map_name.as_str()))
        {
            return Err(JobError::Integrity);
        }
        if retain_archive && archive_bytes.len() <= crate::auth::MAX_ARCHIVE_BYTES {
            self.validated_archive = Some(archive_bytes);
        }
        Ok(self)
    }
}

/// CLI/desktop entry: bind the actual explicit target and an already
/// verified active pairing identifier without reading a secret.
pub fn prepare_file(
    job_root: &Path,
    source: &Path,
    exporter: Option<&Path>,
    snapshot: &Path,
    binding: JobBinding,
    selection: Selection<'_>,
) -> Result<PreparedJob, JobError> {
    prepare_file_cancellable(
        job_root,
        source,
        exporter,
        snapshot,
        binding,
        selection,
        &std::sync::atomic::AtomicBool::new(false),
    )
}

pub fn prepare_file_cancellable(
    job_root: &Path,
    source: &Path,
    exporter: Option<&Path>,
    snapshot: &Path,
    binding: JobBinding,
    selection: Selection<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<PreparedJob, JobError> {
    if !binding.valid() {
        return Err(JobError::InvalidBinding);
    }
    exporter::check_cancelled(cancelled).map_err(JobError::Export)?;
    let store = JobStore::open(job_root)?;
    let bytes =
        read_file_bounded(snapshot, MAX_DIRECTORY_BYTES).map_err(|_| JobError::InvalidDirectory)?;
    let catalog: Directory =
        serde_json::from_slice(&bytes).map_err(|_| JobError::InvalidDirectory)?;
    let map = match exporter {
        Some(path) => store.prepare_dem_cancellable(source, path, cancelled)?,
        None => store.prepare_zip(source)?,
    };
    exporter::check_cancelled(cancelled).map_err(JobError::Export)?;
    store.freeze(map, binding, &catalog, selection)
}

pub(crate) fn is_link(metadata: &fs::Metadata) -> bool {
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
    read_job_bytes(assert_private_file(path, limit)?, limit)
}

fn read_job_bytes(reader: impl Read, limit: u64) -> Result<Vec<u8>, JobError> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| JobError::Integrity)?;
    if bytes.len() as u64 > limit {
        return Err(JobError::Integrity);
    }
    Ok(bytes)
}

fn hash_file(path: &Path, limit: u64) -> Result<(String, u64), JobError> {
    hash_reader(assert_private_file(path, limit)?, limit)
}

fn hash_reader(reader: impl Read, limit: u64) -> Result<(String, u64), JobError> {
    let mut file = reader.take(limit + 1);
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
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn test_root() -> tempfile::TempDir {
        #[cfg(windows)]
        return tempfile::tempdir_in(std::env::var_os("LOCALAPPDATA").unwrap()).unwrap();
        #[cfg(not(windows))]
        tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap()
    }
    pub(super) fn binding() -> JobBinding {
        JobBinding {
            site_origin: "http://127.0.0.1:9".into(),
            pairing_id: "11111111-1111-4111-8111-111111111111".into(),
        }
    }

    pub(super) fn catalog_for(map: &PreparedMap) -> (Directory, Target) {
        let catalog = fixture_catalog(map);
        let target =
            serde_json::from_value(catalog["events"][0]["series"][0]["maps"][0]["target"].clone())
                .unwrap();
        (serde_json::from_value(catalog).unwrap(), target)
    }

    pub(crate) fn fixture_catalog(map: &PreparedMap) -> Value {
        let AnalysisResult::Ok { facts, .. } = map.session().result() else {
            panic!("expected full map")
        };
        let obs = serde_json::to_value(&facts.combat).unwrap();
        let mut catalog: Value =
            serde_json::from_str(include_str!("../tests/fixtures/directory-v1.json")).unwrap();
        let event = &mut catalog["events"][0];
        let mut lineup = Vec::new();
        for (index, team_key) in ["teamB", "teamA"].into_iter().enumerate() {
            let team = &mut event["teams"][index];
            let players = obs["players"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["team"] == team_key);
            for (member, player) in team["players"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .zip(players)
            {
                member["steamId64"] = player["steamId64"].clone();
                lineup.push(member.clone());
            }
        }
        let official = &mut event["series"][0]["maps"][0];
        official["scoreA"] = obs["match"]["teamBScore"].clone();
        official["scoreB"] = obs["match"]["teamAScore"].clone();
        official["lineup"] = json!(lineup);
        catalog
    }

    #[test]
    #[ignore = "supply the pinned public fixture in UPLOADER_PUBLIC_FIXTURE"]
    fn committed_job_reopens_and_detects_mutation() {
        let root = test_root();
        let store = JobStore::open(root.path()).unwrap();
        let path = PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
        let map = store.prepare_zip(&path).unwrap();
        let (catalog, target) = catalog_for(&map);
        let selection = || Selection {
            match_map_id: &target.match_map_id,
            revision: &target.evidence_revision,
        };
        let binding = binding();
        let duplicate_map = store.prepare_zip(&path).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (job, duplicate) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                store
                    .freeze(map, binding.clone(), &catalog, selection())
                    .unwrap()
            });
            let second = scope.spawn(|| {
                barrier.wait();
                store
                    .freeze(duplicate_map, binding.clone(), &catalog, selection())
                    .unwrap()
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(job.id(), duplicate.id());
        assert_eq!(job.request_body(), duplicate.request_body());
        assert_eq!(job.manifest().archive_exporter_header, "cs2df/3.0.4");
        let id = job.id().to_owned();
        let body = job.request_body().to_vec();
        assert_eq!(
            job.manifest().archive_sha256,
            "f08227f253fab13466e6f91c83cda5f7578d7313c7936519d6111b6767ae49be"
        );
        drop(store);
        let reopened = JobStore::open(root.path()).unwrap();
        let restored = reopened.resume_for(&id, &binding).unwrap();
        assert_eq!(restored.request_body(), body);
        assert_eq!(restored.manifest(), job.manifest());
        let other = JobBinding {
            pairing_id: "22222222-2222-4222-8222-222222222222".into(),
            ..binding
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
        assert!(matches!(reopened.resume(&id), Err(JobError::Integrity)));
        fs::write(&request_path, &body).unwrap();
        assert_eq!(reopened.resume(&id).unwrap().request_body(), body);
        let record_path = archive.with_file_name("job.json");
        let mut record = fs::read(&record_path).unwrap();
        record.push(b' ');
        fs::write(&record_path, record).unwrap();
        assert!(matches!(reopened.resume(&id), Err(JobError::Integrity)));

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

    #[test]
    #[ignore = "requires authorized local DEM and official exporter"]
    fn actual_dem_job_uses_one_owned_export() {
        let root = test_root();
        let store = JobStore::open(root.path()).unwrap();
        let demo = PathBuf::from(std::env::var_os("UPLOADER_REAL_DEM").unwrap());
        let exporter = PathBuf::from(std::env::var_os("UPLOADER_OFFICIAL_EXPORTER").unwrap());
        let map = store.prepare_dem(&demo, &exporter).unwrap();
        let (catalog, target) = catalog_for(&map);
        let archive = hash_file(&map.directory.path().join("map.zip"), max_zip_bytes()).unwrap();
        let job = store
            .freeze(
                map,
                binding(),
                &catalog,
                Selection {
                    match_map_id: &target.match_map_id,
                    revision: &target.evidence_revision,
                },
            )
            .unwrap();
        assert_eq!(
            (&job.manifest().archive_sha256, job.manifest().archive_bytes),
            (&archive.0, archive.1)
        );
        assert_eq!(job.manifest().source_schema_version, "cs2-demo-format/3.2");
        assert_eq!(job.manifest().source_exporter_version, "6.2.0");
        let mut archive = zip::ZipArchive::new(File::open(job.archive_path()).unwrap()).unwrap();
        assert!(archive.by_name("duels.json").unwrap().size() > 0);
        drop(archive);
        assert_eq!(
            fs::read_dir(job.archive_path().parent().unwrap())
                .unwrap()
                .count(),
            3
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        let reopened = JobStore::open(root.path())
            .unwrap()
            .resume(job.id())
            .unwrap();
        assert_eq!(reopened.request_body(), job.request_body());
    }
}
