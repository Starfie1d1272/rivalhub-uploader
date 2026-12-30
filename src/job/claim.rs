//! Durable, root-local ownership of an Evidence attempt for one site/map.
use super::{
    JobStore, hash, is_link, read_private, state::StateError, sync_directory, valid_digest,
};
use std::{
    fs,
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

    pub(super) fn check_claim(
        &self,
        origin: &str,
        map: &str,
        job_id: Option<&str>,
    ) -> Result<(), StateError> {
        match read_claim(&self.claim_path(origin, map))? {
            Some(owner) if job_id != std::str::from_utf8(&owner).ok() => {
                Err(StateError::EarlierEvidence(owner))
            }
            _ => Ok(()),
        }
    }

    /// Call only while holding this job's state lock. Returns true if an
    /// entirely new claim was acquired by this call.
    pub(super) fn claim_evidence(
        &self,
        origin: &str,
        map: &str,
        job_id: &str,
    ) -> Result<bool, StateError> {
        let path = self.claim_path(origin, map);
        if let Some(owner) = read_claim(&path)? {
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
        match temp.persist_noclobber(&path) {
            Ok(_) => {
                sync_directory(&self.root)?;
                Ok(true)
            }
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                match read_claim(&path)? {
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
        let path = self.claim_path(origin, map);
        if read_claim(&path)?.is_some_and(|owner| owner.as_slice() == job_id.as_bytes()) {
            fs::remove_file(path).map_err(|_| StateError::Storage)?;
            sync_directory(&self.root)?;
        }
        Ok(())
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
