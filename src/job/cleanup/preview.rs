//! Explicit reclaim of one expired, app-owned, never-submitted preview ZIP.
use super::OwnedDirectory;
use crate::job::{JobStore, is_link, preview::PREVIEW_LIFETIME, read_job_bytes, state::StateError};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const SCHEMA: &str = "rivalhub-uploader-preview-cleanup/1";
pub const RETENTION_SECONDS: u64 = PREVIEW_LIFETIME.as_secs();
fn lease_name(id: &str) -> String {
    format!("{id}.preview-owner.json")
}
const ZIP: &str = "map.zip";
const MAX_MARKER: u64 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Preserved,
    Active,
    WithinRetention,
    Eligible,
    Reclaimed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    pub disposition: Disposition,
    pub archive_bytes: u64,
    pub reclaimed_bytes: u64,
}

impl CleanupReport {
    fn new(disposition: Disposition, archive_bytes: u64) -> Self {
        Self {
            disposition,
            archive_bytes,
            reclaimed_bytes: 0,
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Owner {
    schema: String,
    staging_id: String,
    directory: Identity,
    archive: Identity,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Identity {
    volume: u64,
    file: u64,
    created_ns: u64,
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix(".pending-").is_some_and(|suffix| {
        (6..=32).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

#[cfg(unix)]
fn file_number(file: &File) -> io::Result<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino(), m.nlink()))
}

#[cfg(windows)]
fn file_number(file: &File) -> io::Result<(u64, u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: live file handle and an initialized writable result struct.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        u64::from(info.nNumberOfLinks),
    ))
}

fn identity(file: &File, directory: bool) -> io::Result<Identity> {
    let m = file.metadata()?;
    let (volume, number, links) = file_number(file)?;
    if is_link(&m)
        || !(if directory {
            m.is_dir()
        } else {
            m.is_file() && links == 1
        })
    {
        return Err(io::Error::other("not a unique staging object"));
    }
    let created_ns = m
        .created()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| time.as_nanos().try_into().ok())
        .ok_or_else(|| io::Error::other("no stable creation time"))?;
    Ok(Identity {
        volume,
        file: number,
        created_ns,
    })
}

fn owner(dir: &OwnedDirectory, id: &str, archive: &File) -> io::Result<Owner> {
    Ok(Owner {
        schema: SCHEMA.into(),
        staging_id: id.into(),
        #[cfg(unix)]
        directory: identity(&dir.job, true)?,
        #[cfg(windows)]
        directory: identity(&dir._job, true)?,
        archive: identity(archive, false)?,
    })
}

/// Invoked only after the preview ZIP has been prepared and any exporter has
/// exited. If reliable ownership is unavailable, preview still works and the
/// staging copy stays ineligible for crash recovery.
pub(in crate::job) fn mark(path: &Path) -> Option<File> {
    let root = path.parent()?;
    let id = path.file_name()?.to_str().filter(|id| valid_id(id))?;
    let dir = OwnedDirectory::open(root, id).ok()?;
    let zip = dir.file(ZIP).ok()??;
    let owner = owner(&dir, id, &zip).ok()?;
    let mut lease = create_lease(&dir, id).ok()?;
    // No cleanup reader can treat a newly created but not-yet-locked file as
    // ownership evidence: the marker is only written while this lock is held.
    lease.try_lock().ok()?;
    let marker = serde_json::to_vec(&owner).ok()?;
    lease.write_all(&marker).ok()?;
    lease.sync_all().ok()?;
    dir.sync().ok()?;
    Some(lease)
}

#[cfg(unix)]
fn create_lease(dir: &OwnedDirectory, id: &str) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    openat(
        &dir.root,
        lease_name(id).as_str(),
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map(File::from)
    .map_err(Into::into)
}

#[cfg(windows)]
fn create_lease(dir: &OwnedDirectory, id: &str) -> io::Result<File> {
    let path = dir
        .path
        .parent()
        .ok_or_else(|| io::Error::other("no parent"))?
        .join(lease_name(id));
    let lease = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    if !super::handle_at(&lease, &path) {
        return Err(io::Error::other("staging path changed"));
    }
    Ok(lease)
}

#[cfg(unix)]
fn open_entry(dir: &OwnedDirectory, name: &str, write: bool) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    let access = if write { OFlags::RDWR } else { OFlags::RDONLY };
    openat(
        &dir.job,
        name,
        access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(Into::into)
}

#[cfg(windows)]
fn open_entry(dir: &OwnedDirectory, name: &str, write: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let path = dir.path.join(name);
    let file = File::options()
        .read(true)
        .write(write)
        // The producer's lease handle must be allowed to coexist so that the
        // real OS lock, rather than a path or inferred PID, acts as the guard.
        .share_mode(if !write {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            0
        })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    if !super::handle_at(&file, &path) {
        return Err(io::Error::other("staging path changed"));
    }
    Ok(file)
}

fn open_lease(root: &Path, id: &str) -> io::Result<File> {
    let path = root.join(lease_name(id));
    let mut options = File::options();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    let file = options.open(&path)?;
    #[cfg(windows)]
    if !super::handle_at(&file, &path) {
        return Err(io::Error::other("staging lease changed"));
    }
    Ok(file)
}

#[cfg(unix)]
fn reopen_lease(dir: &OwnedDirectory, id: &str) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    openat(
        &dir.root,
        lease_name(id).as_str(),
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(Into::into)
}

#[cfg(windows)]
fn reopen_lease(dir: &OwnedDirectory, id: &str) -> io::Result<File> {
    open_lease(
        dir.path
            .parent()
            .ok_or_else(|| io::Error::other("no parent"))?,
        id,
    )
}

fn preview_inventory(path: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        if name != ZIP {
            return Ok(false);
        }
    }
    Ok(true)
}

impl JobStore {
    pub fn cleanup_preview(&self, id: &str, apply: bool) -> Result<CleanupReport, StateError> {
        self.cleanup_preview_at(id, apply, SystemTime::now())
    }

    fn cleanup_preview_at(
        &self,
        id: &str,
        apply: bool,
        now: SystemTime,
    ) -> Result<CleanupReport, StateError> {
        self.cleanup_preview_with(id, apply, now, || {})
    }

    fn cleanup_preview_with(
        &self,
        id: &str,
        apply: bool,
        now: SystemTime,
        after_lease_open: impl FnOnce(),
    ) -> Result<CleanupReport, StateError> {
        if !valid_id(id) {
            return Err(crate::job::JobError::InvalidId.into());
        }
        let preserved = || CleanupReport::new(Disposition::Preserved, 0);
        // Sidecar is outside the stage. Do not open or pin the stage until
        // the lease is ours: a concurrent confirmation must be able to rename.
        let Ok(lease) = open_lease(&self.root, id) else {
            return Ok(preserved());
        };
        let Ok(lease_id) = identity(&lease, false) else {
            return Ok(preserved());
        };
        after_lease_open();
        match lease.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Ok(CleanupReport::new(Disposition::Active, 0));
            }
            Err(_) => return Ok(preserved()),
        }
        let Ok(record) = read_job_bytes(&lease, MAX_MARKER) else {
            return Ok(preserved());
        };
        let Ok(record) = serde_json::from_slice::<Owner>(&record) else {
            return Ok(preserved());
        };
        let path = self.root.join(id);
        if !preview_inventory(&path).unwrap_or(false) {
            return Ok(preserved());
        }
        let Ok(dir) = OwnedDirectory::open(&self.root, id) else {
            return Ok(preserved());
        };
        let Ok(zip) = open_entry(&dir, ZIP, apply) else {
            return Ok(preserved());
        };
        if !owner(&dir, id, &zip).is_ok_and(|expected| record == expected) {
            return Ok(preserved());
        }
        // The marker and ZIP must still be the named objects underneath the
        // same directory. The only destructive primitive below is handle-
        // based, so even a replacement after these checks cannot truncate the
        // replacement. An arbitrary writer as the same user can forge
        // ownership evidence; the private store is not a sandbox against it.
        dir.check_location(&self.root, id)?;
        if !reopen_lease(&dir, id)
            .and_then(|current| identity(&current, false))
            .is_ok_and(|current| current == lease_id)
            || !preview_inventory(&path).unwrap_or(false)
        {
            return Ok(preserved());
        }
        let modified = lease
            .metadata()
            .and_then(|m| m.modified())
            .and_then(|lease| zip.metadata()?.modified().map(|zip| lease.max(zip)))
            .map_err(|_| StateError::Storage)?;
        let metadata = zip.metadata().map_err(|_| StateError::Storage)?;
        if metadata.len() == 0 {
            return Ok(CleanupReport::new(Disposition::Reclaimed, 0));
        }
        if now.duration_since(modified).unwrap_or_default() < PREVIEW_LIFETIME {
            return Ok(CleanupReport::new(
                Disposition::WithinRetention,
                metadata.len(),
            ));
        }
        let mut report = CleanupReport::new(Disposition::Eligible, metadata.len());
        if apply {
            zip.set_len(0).map_err(|_| StateError::Storage)?;
            zip.sync_all().map_err(|_| StateError::Storage)?;
            report.disposition = Disposition::Reclaimed;
            report.reclaimed_bytes = metadata.len();
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const CHILD_ROOT: &str = "UPLOADER_TEST_PREVIEW_LEASE_ROOT";
    const ID: &str = ".pending-Test123";
    const READY: &str = "writer-ready";
    const BYTES: &[u8] = b"private preview test archive";

    #[test]
    fn preview_writer_child() {
        let Some(root) = std::env::var_os(CHILD_ROOT) else {
            return;
        };
        let root = Path::new(&root);
        let pending = root.join(ID);
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join(ZIP), BYTES).unwrap();
        let _lease = mark(&pending).expect("fixture supports stable file identity");
        fs::write(root.join(READY), b"held").unwrap();
        // The parent forcibly stops a real subprocess while this lease lives.
        thread::sleep(Duration::from_secs(20));
        panic!("parent did not stop the fixture subprocess");
    }

    struct Writer(Child);
    impl Drop for Writer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn open_cleanup_sidecar_cannot_block_confirmation_rename() {
        use std::sync::mpsc::sync_channel;

        let temp = crate::job::tests::test_root();
        let store = JobStore::open(temp.path()).unwrap();
        let pending = store.root.join(ID);
        let published = store.root.join("a".repeat(64));
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join(ZIP), BYTES).unwrap();
        let lease = mark(&pending).unwrap();
        let expired = SystemTime::now() + PREVIEW_LIFETIME + Duration::from_secs(1);
        let (ready_tx, ready_rx) = sync_channel(0);
        let (finish_tx, finish_rx) = sync_channel(0);
        thread::scope(|scope| {
            let store = &store;
            let cleanup = scope.spawn(move || {
                store.cleanup_preview_with(ID, true, expired, || {
                    ready_tx.send(()).unwrap();
                    finish_rx.recv().unwrap();
                })
            });
            ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            // Cleaner already has a real read/write OS handle open but no
            // staging handles. Confirm must publish while that handle lives,
            // keeping the owner lease for the whole same-volume rename.
            let result = fs::write(pending.join("request.json"), b"confirmed request")
                .and_then(|_| fs::write(pending.join("job.json"), b"confirmed job"))
                .and_then(|_| fs::rename(&pending, &published));
            finish_tx.send(()).unwrap();
            assert_eq!(
                cleanup.join().unwrap().unwrap().disposition,
                Disposition::Active
            );
            result.unwrap();
        });
        drop(lease);
        assert_eq!(fs::read(published.join(ZIP)).unwrap(), BYTES);
        assert_eq!(
            fs::read(published.join("request.json")).unwrap(),
            b"confirmed request"
        );
        assert_eq!(
            store
                .cleanup_preview_at(ID, true, expired)
                .unwrap()
                .disposition,
            Disposition::Preserved
        );
    }

    #[test]
    fn cleanup_only_reclaims_expired_owned_zip_after_writer_is_killed() {
        let temp = crate::job::tests::test_root();
        let store = JobStore::open(temp.path()).unwrap();
        let pending = store.root.join(ID);
        let zip = pending.join(ZIP);
        let source = store.root.join("original.dem");
        fs::write(&source, BYTES).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "job::cleanup::preview::tests::preview_writer_child",
            ])
            .env(CHILD_ROOT, &store.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut writer = Writer(command.spawn().unwrap());
        let start = Instant::now();
        while !store.root.join(READY).exists() {
            assert!(
                writer.0.try_wait().unwrap().is_none(),
                "fixture writer exited early"
            );
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "fixture writer not ready"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let expired = SystemTime::now() + PREVIEW_LIFETIME + Duration::from_secs(1);
        assert_eq!(
            store
                .cleanup_preview_at(ID, true, expired)
                .unwrap()
                .disposition,
            Disposition::Active
        );
        assert_eq!(fs::read(&zip).unwrap(), BYTES);
        writer.0.kill().unwrap();
        assert!(!writer.0.wait().unwrap().success());
        let store = JobStore::open(temp.path()).unwrap();
        let inspect = |apply, time| store.cleanup_preview_at(ID, apply, time).unwrap();
        assert_eq!(
            inspect(true, SystemTime::now()).disposition,
            Disposition::WithinRetention
        );
        let preview = inspect(false, expired);
        assert_eq!(preview.disposition, Disposition::Eligible);
        assert_eq!(preview.archive_bytes, BYTES.len() as u64);
        assert_eq!(fs::read(&zip).unwrap(), BYTES);

        // One additional entry is enough to preserve the whole stage.
        for extra in [
            "request.json",
            "job.json",
            "state.json",
            "cs2df.exe",
            "notes.txt",
        ] {
            let extra = pending.join(extra);
            fs::write(&extra, b"preserve").unwrap();
            assert_eq!(inspect(true, expired).disposition, Disposition::Preserved);
            assert_eq!(fs::read(&extra).unwrap(), b"preserve");
            fs::remove_file(extra).unwrap();
        }
        let alias = store.root.join("archive-alias.zip");
        fs::hard_link(&zip, &alias).unwrap();
        assert_eq!(inspect(true, expired).disposition, Disposition::Preserved);
        assert_eq!(fs::read(&alias).unwrap(), BYTES);
        fs::remove_file(alias).unwrap();

        // Do not accept a replacement ZIP even with the same bytes and name.
        let saved = store.root.join("saved.zip");
        fs::rename(&zip, &saved).unwrap();
        fs::write(&zip, BYTES).unwrap();
        assert_eq!(inspect(true, expired).disposition, Disposition::Preserved);
        assert_eq!(fs::read(&zip).unwrap(), BYTES);
        fs::remove_file(&zip).unwrap();
        fs::rename(saved, &zip).unwrap();

        // A copied marker is not authority over a replacement directory.
        let moved = store.root.join("moved-stage");
        fs::rename(&pending, &moved).unwrap();
        fs::create_dir(&pending).unwrap();
        fs::write(&zip, BYTES).unwrap();
        assert_eq!(inspect(true, expired).disposition, Disposition::Preserved);
        assert_eq!(fs::read(&zip).unwrap(), BYTES);
        assert_eq!(fs::read(moved.join(ZIP)).unwrap(), BYTES);
        fs::remove_file(&zip).unwrap();
        fs::remove_dir(&pending).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&moved, &pending).unwrap();
            assert_eq!(inspect(true, expired).disposition, Disposition::Preserved);
            assert_eq!(fs::read(moved.join(ZIP)).unwrap(), BYTES);
            fs::remove_file(&pending).unwrap();
        }
        fs::rename(moved, &pending).unwrap();

        let report = inspect(true, expired);
        assert_eq!(report.disposition, Disposition::Reclaimed);
        assert_eq!(report.reclaimed_bytes, BYTES.len() as u64);
        assert_eq!(fs::metadata(&zip).unwrap().len(), 0);
        assert!(store.root.join(lease_name(ID)).exists());
        assert_eq!(inspect(true, SystemTime::now()).reclaimed_bytes, 0);
        assert_eq!(fs::read(&source).unwrap(), BYTES);
    }
}
