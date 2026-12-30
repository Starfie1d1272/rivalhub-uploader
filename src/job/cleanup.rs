//! Explicit retention for locally owned copies with exact, durable receipts.
use super::{
    JobError, JobStore, PreparedJob,
    claim::TargetClaim,
    hash_reader, is_link, read_job_bytes, read_private,
    state::{
        ArchiveProgress, CurrentEvidence, EvidenceProgress, JobState, MAX_STATE_BYTES, StateError,
        parse_state, read_state,
    },
};
pub mod preview;
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const SCHEMA: &str = "rivalhub-uploader-job-cleanup/1";
pub const RETENTION_SECONDS: u64 = 7 * 24 * 60 * 60;
const INTENT: &str = "archive-cleanup.json";
const ZIP: &str = "map.zip";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalArchive {
    Retained,
    CleanupPending,
    Pruned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    RecoveryRequired,
    WithinRetention,
    Eligible,
    CleanupPending,
    Pruned,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    pub disposition: Disposition,
    pub eligible_at_unix: Option<u64>,
    pub archive_bytes: u64,
    pub reclaimed_bytes: u64,
}

fn directory(job: &PreparedJob) -> &Path {
    job.archive.parent().expect("job archive has a parent")
}

fn intent(job: &PreparedJob) -> Vec<u8> {
    // Binds the durable intent to exactly one immutable manifest and archive.
    serde_json::to_vec(&serde_json::json!({
        "schema": SCHEMA, "jobId": job.id, "archiveSha256": job.manifest.archive_sha256,
    }))
    .expect("cleanup intent has only strings")
}

fn regular_metadata(path: &Path) -> Result<Option<fs::Metadata>, JobError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !is_link(&m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(JobError::Integrity),
    }
}

pub(super) fn has_cleanup_intent(job: &PreparedJob) -> Result<bool, JobError> {
    has_intent(Artifacts::from_job(job), job)
}

fn has_intent(files: Artifacts<'_>, job: &PreparedJob) -> Result<bool, JobError> {
    let expected = intent(job);
    let Some(bytes) = files.read(INTENT, expected.len() as u64)? else {
        return Ok(false);
    };
    if bytes != expected {
        return Err(JobError::Integrity);
    }
    Ok(true)
}

fn recorded_complete(state: &JobState) -> bool {
    matches!(
        state.evidence,
        EvidenceProgress::Received {
            current: CurrentEvidence::Synced,
            ..
        } | EvidenceProgress::Observed {
            current: CurrentEvidence::Synced,
            ..
        }
    ) && matches!(&state.archive, ArchiveProgress::Verified { receipt }
        if receipt.precondition.as_deref() == Some("current/1"))
}

fn recorded_archive(
    files: Artifacts<'_>,
    job: &PreparedJob,
    state: &JobState,
) -> Result<LocalArchive, JobError> {
    if !has_intent(files, job)? {
        return Ok(LocalArchive::Retained);
    }
    if !recorded_complete(state) {
        return Err(JobError::Integrity);
    }
    Ok(if files.metadata(ZIP)?.is_some() {
        LocalArchive::CleanupPending
    } else {
        LocalArchive::Pruned
    })
}

pub(super) fn status(store: &JobStore, id: &str) -> Result<(PreparedJob, JobState), StateError> {
    let mut job = store.read_job(id, None)?;
    let state = read_state(&job, directory(&job))?;
    job.local_archive = recorded_archive(Artifacts::from_job(&job), &job, &state)?;
    if job.local_archive != LocalArchive::Retained {
        return Ok((job, state));
    }
    // Retain regular status integrity checks; recheck only if cleanup raced
    // this read and removed the archive after the initial intent check.
    match job.verify_archive(false) {
        Ok(job) => Ok((job, state)),
        Err(error) => {
            let mut job = store.read_job(id, None)?;
            let state = read_state(&job, directory(&job))?;
            job.local_archive = recorded_archive(Artifacts::from_job(&job), &job, &state)?;
            if job.local_archive == LocalArchive::Retained {
                return Err(error.into());
            }
            Ok((job, state))
        }
    }
}

impl JobStore {
    /// A single explicitly chosen job; never walks the store or opens website credentials.
    pub fn cleanup_archive(&self, id: &str, apply: bool) -> Result<CleanupReport, StateError> {
        self.cleanup_at(id, apply, SystemTime::now())
    }

    fn cleanup_at(
        &self,
        id: &str,
        apply: bool,
        now: SystemTime,
    ) -> Result<CleanupReport, StateError> {
        let job = self.read_job(id, None)?;
        let report = self.plan_cleanup(&job, now, Artifacts::from_job(&job), None)?;
        if !apply
            || !matches!(
                report.disposition,
                Disposition::Eligible | Disposition::CleanupPending
            )
        {
            return Ok(report);
        }

        let guard = OwnedDirectory::open(&self.root, id)?;
        let _lock = guard.state_lock()?;
        let files = Artifacts {
            path: directory(&job),
            owned: Some(&guard),
        };
        guard.check_location(&self.root, id)?;
        let job = JobStore::read_job_with(id, None, files.path, |name, limit| {
            files.read(name, limit)?.ok_or(JobError::Integrity)
        })?;
        let claim = self.lock_claim(
            &job.manifest.binding.site_origin,
            &job.manifest.match_map_id,
        )?;
        let mut report = self.plan_cleanup(&job, now, files, Some(&claim))?;
        if !matches!(
            report.disposition,
            Disposition::Eligible | Disposition::CleanupPending
        ) {
            return Ok(report);
        }
        let mut archive = guard.open_archive()?;
        let (digest, bytes) = hash_reader(&mut archive, job.manifest.archive_bytes)?;
        if digest != job.manifest.archive_sha256 || bytes != job.manifest.archive_bytes {
            return Err(StateError::Integrity);
        }
        guard.check_location(&self.root, id)?;
        if report.disposition == Disposition::Eligible {
            guard.persist_intent(&intent(&job))?;
        }
        // Also cover a restart after publication but before the directory sync.
        guard.sync()?;
        guard.check_location(&self.root, id)?;
        guard.remove_archive(archive)?;
        guard.sync()?;
        report.disposition = Disposition::Pruned;
        report.reclaimed_bytes = bytes;
        Ok(report)
    }

    fn plan_cleanup(
        &self,
        job: &PreparedJob,
        now: SystemTime,
        files: Artifacts<'_>,
        locked_claim: Option<&TargetClaim>,
    ) -> Result<CleanupReport, StateError> {
        let bytes = files.read("state.json", MAX_STATE_BYTES)?;
        let state = parse_state(job, bytes.as_deref())?;
        let local = recorded_archive(files, job, &state)?;
        let mut report = CleanupReport {
            disposition: Disposition::RecoveryRequired,
            eligible_at_unix: None,
            archive_bytes: job.manifest.archive_bytes,
            reclaimed_bytes: 0,
        };
        if !recorded_complete(&state) {
            return Ok(report);
        }
        if local == LocalArchive::Pruned {
            report.disposition = Disposition::Pruned;
            return Ok(report);
        }
        // Do not resolve, age out, or remove even an apparently stale claim.
        let claim = match locked_claim {
            Some(claim) => claim.check(None),
            None => self.inspect_claim(
                &job.manifest.binding.site_origin,
                &job.manifest.match_map_id,
            ),
        };
        match claim {
            Ok(()) => {}
            Err(StateError::EarlierEvidence(_)) => return Ok(report),
            Err(error) => return Err(error),
        }
        let archive = files.metadata(ZIP)?.ok_or(StateError::Integrity)?;
        if !(1..=crate::auth::MAX_ARCHIVE_BYTES as u64).contains(&job.manifest.archive_bytes)
            || archive.len() != job.manifest.archive_bytes
        {
            return Err(StateError::Integrity);
        }
        if local == LocalArchive::CleanupPending {
            report.disposition = Disposition::CleanupPending;
            return Ok(report);
        }
        let modified = files
            .metadata("state.json")?
            .ok_or(StateError::Integrity)?
            .modified()
            .map_err(|_| StateError::Storage)?;
        let deadline = modified
            .checked_add(std::time::Duration::from_secs(RETENTION_SECONDS))
            .ok_or(StateError::Storage)?;
        report.eligible_at_unix = Some(
            deadline
                .duration_since(UNIX_EPOCH)
                .map_err(|_| StateError::Storage)?
                .as_secs(),
        );
        report.disposition = if now >= deadline {
            Disposition::Eligible
        } else {
            Disposition::WithinRetention
        };
        Ok(report)
    }
}

#[cfg(windows)]
fn persist_windows_intent(temp: tempfile::NamedTempFile, target: &Path) -> Result<(), StateError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, MOVEFILE_WRITE_THROUGH, MoveFileExW, SetFileAttributesW,
    };
    let temp = temp.into_temp_path();
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let old = wide(temp.as_ref());
    let new = wide(target);
    // SAFETY: both paths come from validated app-owned paths, are encoded as
    // NUL-terminated UTF-16, and remain alive throughout the calls. Do not
    // replace an existing marker; wait for the same-volume move to complete.
    let committed = unsafe {
        SetFileAttributesW(old.as_ptr(), FILE_ATTRIBUTE_NORMAL) != 0
            && MoveFileExW(old.as_ptr(), new.as_ptr(), MOVEFILE_WRITE_THROUGH) != 0
    };
    if !committed {
        return Err(StateError::Storage);
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Artifacts<'a> {
    path: &'a Path,
    owned: Option<&'a OwnedDirectory>,
}

impl<'a> Artifacts<'a> {
    fn from_job(job: &'a PreparedJob) -> Self {
        Self {
            path: directory(job),
            owned: None,
        }
    }

    fn metadata(&self, name: &str) -> Result<Option<fs::Metadata>, JobError> {
        match self.owned {
            Some(guard) => guard
                .file(name)?
                .map(|file| file.metadata().map_err(|_| JobError::Integrity))
                .transpose(),
            None => regular_metadata(&self.path.join(name)),
        }
    }

    fn read(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>, JobError> {
        match self.owned {
            Some(guard) => guard
                .file(name)?
                .map(|file| read_job_bytes(file, limit))
                .transpose(),
            None => {
                let path = self.path.join(name);
                if regular_metadata(&path)?.is_none() {
                    return Ok(None);
                }
                read_private(&path, limit).map(Some)
            }
        }
    }
}

// Final unlink is relative to the opened job directory on Unix, and by an
// exclusive file handle on Windows. The private store is not a trust boundary
// against someone who already has arbitrary write access as the same user.
struct OwnedDirectory {
    #[cfg(unix)]
    root: File,
    #[cfg(unix)]
    job: File,
    #[cfg(windows)]
    _root: File,
    #[cfg(windows)]
    _job: File,
    #[cfg(windows)]
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl OwnedDirectory {
    fn open(root: &Path, id: &str) -> Result<Self, StateError> {
        use rustix::fs::{Mode, OFlags, open, openat};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        // Anchor each component: NOFOLLOW on only the last component
        // would still traverse a concurrently replaced ancestor.
        let mut dir = open("/", flags, Mode::empty()).map_err(|_| StateError::Integrity)?;
        for part in root.components() {
            match part {
                std::path::Component::RootDir => {}
                std::path::Component::Normal(name) => {
                    dir = openat(&dir, name, flags, Mode::empty())
                        .map_err(|_| StateError::Integrity)?;
                }
                _ => return Err(StateError::Integrity),
            }
        }
        let job = openat(&dir, id, flags, Mode::empty()).map_err(|_| StateError::Integrity)?;
        Ok(Self {
            root: File::from(dir),
            job: File::from(job),
        })
    }

    fn check_location(&self, root: &Path, id: &str) -> Result<(), StateError> {
        use rustix::fs::fstat;
        let current = Self::open(root, id)?;
        for (held, named) in [(&self.root, &current.root), (&self.job, &current.job)] {
            let held = fstat(held).map_err(|_| StateError::Integrity)?;
            let named = fstat(named).map_err(|_| StateError::Integrity)?;
            if (held.st_dev, held.st_ino) != (named.st_dev, named.st_ino) {
                return Err(StateError::Integrity);
            }
        }
        Ok(())
    }

    fn file(&self, name: &str) -> Result<Option<File>, JobError> {
        use rustix::{
            fs::{Mode, OFlags, openat},
            io::Errno,
        };
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = match openat(&self.job, name, flags, Mode::empty()) {
            Ok(file) => File::from(file),
            Err(Errno::NOENT) => return Ok(None),
            Err(_) => return Err(JobError::Integrity),
        };
        if !file.metadata().map_err(|_| JobError::Integrity)?.is_file() {
            return Err(JobError::Integrity);
        }
        Ok(Some(file))
    }

    fn state_lock(&self) -> Result<File, StateError> {
        use rustix::fs::{Mode, OFlags, openat};
        let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let lock = File::from(
            openat(&self.job, "state.lock", flags, Mode::empty())
                .map_err(|_| StateError::Integrity)?,
        );
        if !lock
            .metadata()
            .map_err(|_| StateError::Integrity)?
            .is_file()
        {
            return Err(StateError::Integrity);
        }
        lock.try_lock().map_err(|_| StateError::Busy)?;
        Ok(lock)
    }

    fn persist_intent(&self, bytes: &[u8]) -> Result<(), StateError> {
        use rustix::{
            fs::{AtFlags, Mode, OFlags, linkat, openat, unlinkat},
            io::Errno,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        for _ in 0..16 {
            let name = format!(
                ".cleanup-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let mut file = match openat(&self.job, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(file) => File::from(file),
                Err(Errno::EXIST) => continue,
                Err(_) => return Err(StateError::Storage),
            };
            let result = file
                .write_all(bytes)
                .and_then(|_| file.sync_all())
                .and_then(|_| {
                    linkat(
                        &self.job,
                        name.as_str(),
                        &self.job,
                        INTENT,
                        AtFlags::empty(),
                    )
                    .map_err(io::Error::from)
                });
            // Both the publication and staging cleanup use the same held
            // directory. No name is overwritten.
            let _ = unlinkat(&self.job, name.as_str(), AtFlags::empty());
            return result.map_err(|_| StateError::Storage);
        }
        Err(StateError::Storage)
    }

    fn sync(&self) -> Result<(), StateError> {
        self.job.sync_all().map_err(|_| StateError::Storage)
    }

    fn open_archive(&self) -> Result<File, StateError> {
        use std::os::unix::fs::MetadataExt;
        let file = self.file(ZIP)?.ok_or(StateError::Integrity)?;
        if file.metadata().map_err(|_| StateError::Integrity)?.nlink() != 1 {
            return Err(StateError::Integrity);
        }
        Ok(file)
    }

    fn remove_archive(&self, file: File) -> Result<(), StateError> {
        use rustix::fs::{AtFlags, fstat, statat, unlinkat};
        let meta = fstat(&file).map_err(|_| StateError::Integrity)?;
        let entry =
            statat(&self.job, ZIP, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| StateError::Integrity)?;
        if (entry.st_dev, entry.st_ino) != (meta.st_dev, meta.st_ino) || entry.st_nlink != 1 {
            return Err(StateError::Integrity);
        }
        unlinkat(&self.job, ZIP, AtFlags::empty()).map_err(|_| StateError::Storage)
    }
}

#[cfg(windows)]
fn handle_at(file: &File, expected: &Path) -> bool {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };
    let name: Vec<_> = expected.as_os_str().encode_wide().collect();
    let mut actual = vec![0_u16; name.len() + 1];
    // SAFETY: live handle; buffer length is expressed in UTF-16 code units.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            actual.as_mut_ptr(),
            actual.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    };
    length as usize == name.len() && actual[..name.len()] == name
}

#[cfg(windows)]
impl OwnedDirectory {
    fn open(root: &Path, id: &str) -> Result<Self, StateError> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        let open = |path: &Path| {
            let file = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .map_err(|_| StateError::Integrity)?;
            let m = file.metadata().map_err(|_| StateError::Integrity)?;
            if !m.is_dir() || is_link(&m) || !handle_at(&file, path) {
                return Err(StateError::Integrity);
            }
            Ok(file)
        };
        let root_handle = open(root)?;
        let path = root.join(id);
        let job = open(&path)?;
        Ok(Self {
            _root: root_handle,
            _job: job,
            path,
        })
    }

    fn check_location(&self, root: &Path, id: &str) -> Result<(), StateError> {
        if !handle_at(&self._root, root) || !handle_at(&self._job, &root.join(id)) {
            return Err(StateError::Integrity);
        }
        Ok(())
    }

    fn file(&self, name: &str) -> Result<Option<File>, JobError> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let path = self.path.join(name);
        let file = match File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(JobError::Integrity),
        };
        let metadata = file.metadata().map_err(|_| JobError::Integrity)?;
        if !metadata.is_file() || is_link(&metadata) || !handle_at(&file, &path) {
            return Err(JobError::Integrity);
        }
        Ok(Some(file))
    }

    fn state_lock(&self) -> Result<File, StateError> {
        super::state::lock_file(&self.path.join("state.lock"), false)
    }

    fn persist_intent(&self, bytes: &[u8]) -> Result<(), StateError> {
        let mut temp = tempfile::Builder::new()
            .prefix(".cleanup-")
            .tempfile_in(&self.path)
            .map_err(|_| StateError::Storage)?;
        temp.write_all(bytes)
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|_| StateError::Storage)?;
        persist_windows_intent(temp, &self.path.join(INTENT))
    }

    fn sync(&self) -> Result<(), StateError> {
        // Same-volume marker publication waits for write-through on Windows.
        // Windows does not support fsync on directory handles.
        Ok(())
    }

    fn open_archive(&self) -> Result<File, StateError> {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::{
            Foundation::GENERIC_READ,
            Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, DELETE, FILE_FLAG_OPEN_REPARSE_POINT,
                GetFileInformationByHandle,
            },
        };
        let path = self.path.join(ZIP);
        let file = File::options()
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(|_| StateError::Storage)?;
        let m = file.metadata().map_err(|_| StateError::Integrity)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: valid file handle and a writable information buffer.
        let queried = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if !m.is_file()
            || is_link(&m)
            || !handle_at(&file, &path)
            || queried == 0
            || info.nNumberOfLinks != 1
        {
            return Err(StateError::Integrity);
        }
        Ok(file)
    }

    fn remove_archive(&self, file: File) -> Result<(), StateError> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
        };
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle stays open, was opened with DELETE access, and
        // the fixed-size immutable structure matches this information class.
        let deleted = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if deleted == 0 {
            return Err(StateError::Storage);
        }
        drop(file);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_same_owned_directory_for_apply() {
        let temp = super::super::tests::test_root();
        let root = temp.path().canonicalize().unwrap();
        let id = "ab".repeat(32);
        let chosen = root.join(&id);
        let moved = root.join("moved");
        fs::create_dir(&chosen).unwrap();
        fs::write(chosen.join(ZIP), b"owned ZIP").unwrap();
        let guard = OwnedDirectory::open(&root, &id).unwrap();
        guard.check_location(&root, &id).unwrap();

        fs::rename(&chosen, &moved).unwrap();
        fs::create_dir(&chosen).unwrap();
        fs::write(chosen.join(ZIP), b"replacement ZIP").unwrap();
        assert!(matches!(
            guard.check_location(&root, &id),
            Err(StateError::Integrity)
        ));
        let mut held = guard.open_archive().unwrap();
        assert_eq!(read_job_bytes(&mut held, 64).unwrap(), b"owned ZIP");
        assert_eq!(fs::read(chosen.join(ZIP)).unwrap(), b"replacement ZIP");
        assert_eq!(fs::read(moved.join(ZIP)).unwrap(), b"owned ZIP");
    }
}
