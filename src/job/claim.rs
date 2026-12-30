//! Durable, root-local ownership of an Evidence attempt for one site/map.
use super::{
    JobStore, hash, is_link, read_private,
    state::{StateError, lock_file},
    sync_directory, valid_digest,
};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

impl JobStore {
    fn claim_path(&self, origin: &str, map: &str) -> PathBuf {
        // Origin and GUID are validated upstream and contain no newline.
        self.root.join(format!(
            ".evidence-{}.claim",
            hash(format!("{origin}\n{}", map.to_ascii_lowercase()).as_bytes())
        ))
    }

    // Lock order: state.lock first (if needed), then this short-lived
    // origin/map lock. Never acquire a job lock or make a network call
    // while holding this lock. Do not unlink the lock file.
    pub(super) fn lock_claim(&self, origin: &str, map: &str) -> Result<TargetClaim, StateError> {
        let path = self.claim_path(origin, map);
        let lock = lock_file(&path.with_extension("lock"), true)?;
        Ok(TargetClaim { path, _lock: lock })
    }

    pub(super) fn check_claim(
        &self,
        origin: &str,
        map: &str,
        job_id: Option<&str>,
    ) -> Result<(), StateError> {
        self.lock_claim(origin, map)?.check(job_id)
    }

    // Read-only planning snapshot. Any actual mutation must coordinate
    // again with lock_claim before relying on the absence of a claim.
    pub(super) fn inspect_claim(&self, origin: &str, map: &str) -> Result<(), StateError> {
        check_owner(&self.claim_path(origin, map), None)
    }

    /// Call only while holding this job's state lock. Returns true if an
    /// entirely new claim was acquired by this call.
    pub(super) fn claim_evidence(
        &self,
        origin: &str,
        map: &str,
        job_id: &str,
    ) -> Result<bool, StateError> {
        let guard = self.lock_claim(origin, map)?;
        let path = &guard.path;
        if let Some(owner) = read_claim(path)? {
            return if owner.as_slice() == job_id.as_bytes() {
                Ok(false)
            } else {
                Err(StateError::EarlierEvidence(owner))
            };
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".claim-")
            .tempfile_in(&self.root)
            .map_err(|_| StateError::Storage)?;
        temp.write_all(job_id.as_bytes())
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|_| StateError::Storage)?;
        match temp.persist_noclobber(path) {
            Ok(_) => {
                sync_directory(&self.root)?;
                Ok(true)
            }
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                match read_claim(path)? {
                    Some(owner) => Err(StateError::EarlierEvidence(owner)),
                    // The other job just released it; start a fresh explicit attempt.
                    None => Err(StateError::Busy),
                }
            }
            Err(_) => Err(StateError::Storage),
        }
    }

    pub(super) fn release_claim(
        &self,
        origin: &str,
        map: &str,
        job_id: &str,
    ) -> Result<(), StateError> {
        let guard = self.lock_claim(origin, map)?;
        let path = &guard.path;
        if read_claim(path)?.is_some_and(|owner| owner.as_slice() == job_id.as_bytes()) {
            fs::remove_file(path).map_err(|_| StateError::Storage)?;
            sync_directory(&self.root)?;
        }
        Ok(())
    }
}

pub(super) struct TargetClaim {
    path: PathBuf,
    _lock: File,
}

impl TargetClaim {
    pub(super) fn check(&self, job_id: Option<&str>) -> Result<(), StateError> {
        check_owner(&self.path, job_id)
    }
}

fn check_owner(path: &Path, job_id: Option<&str>) -> Result<(), StateError> {
    match read_claim(path)? {
        Some(owner) if job_id != std::str::from_utf8(&owner).ok() => {
            Err(StateError::EarlierEvidence(owner))
        }
        _ => Ok(()),
    }
}

fn read_claim(path: &Path) -> Result<Option<[u8; 64]>, StateError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(StateError::Storage),
        Ok(m) if !m.is_file() || is_link(&m) => return Err(StateError::Integrity),
        _ => {}
    }
    let owner: [u8; 64] = match read_private(path, 64) {
        Ok(bytes) => bytes.try_into().map_err(|_| StateError::Integrity)?,
        Err(_) if matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(_) => return Err(StateError::Integrity),
    };
    if !std::str::from_utf8(&owner).is_ok_and(valid_digest) {
        return Err(StateError::Integrity);
    }
    Ok(Some(owner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_origin_and_map_share_the_cleanup_and_evidence_lock() {
        let root = super::super::tests::test_root();
        let store = JobStore::open(root.path()).unwrap();
        let origin = "http://127.0.0.1:9";
        let map = "a1111111-1111-4111-8111-111111111111";
        let other_map = "b1111111-1111-4111-8111-111111111111";
        let owner = "f".repeat(64);
        let cleanup = store.lock_claim(origin, map).unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let separate = JobStore::open(root.path()).unwrap();
                    assert!(matches!(
                        separate.claim_evidence(origin, &map.to_ascii_uppercase(), &owner),
                        Err(StateError::Busy)
                    ));
                    assert!(separate.claim_evidence(origin, other_map, &owner).unwrap());
                })
                .join()
                .unwrap();
        });
        assert!(cleanup.check(None).is_ok());
        drop(cleanup);
        assert!(store.claim_evidence(origin, map, &owner).unwrap());
        assert!(matches!(
            store.inspect_claim(origin, map),
            Err(StateError::EarlierEvidence(_))
        ));
        assert!(store.check_claim(origin, map, Some(&owner)).is_ok());
    }
}
