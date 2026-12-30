//! Read-only projection of jobs already owned by this store. A full status
//! read uses the regular integrity checks before permitting a recovery action.
use super::state::{JobState, StateError};
use super::{
    JOB_SCHEMA, JobError, JobManifest, JobStore, MAX_MANIFEST_BYTES, hash, is_link, read_private,
    valid_digest,
};
use crate::auth::Site;
use std::fs;

impl JobStore {
    pub fn recent_for_site(&self, site: &Site) -> Result<Vec<(String, String)>, JobError> {
        let mut recent = Vec::new();
        for entry in fs::read_dir(&self.root)
            .map_err(|_| JobError::Storage)?
            .take(10_000)
        {
            let entry = entry.map_err(|_| JobError::Storage)?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if !valid_digest(&id) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.is_dir() || is_link(&metadata) {
                continue;
            }
            let Ok(head) = read_private(&path.join("job.json"), MAX_MANIFEST_BYTES) else {
                continue;
            };
            let Ok(job) = serde_json::from_slice::<JobManifest>(&head) else {
                continue;
            };
            if job.schema != JOB_SCHEMA
                || job.binding.site_origin != site.origin()
                || hash(&head) != id
            {
                continue;
            }
            let label = if job.existing_import.is_some() {
                "数据包补传"
            } else {
                "地图上传"
            };
            let updated = fs::symlink_metadata(path.join("state.json"))
                .and_then(|m| m.modified())
                .ok()
                .or_else(|| metadata.modified().ok());
            recent.push((updated, id, label.to_owned()));
        }
        recent.sort_unstable_by(|a, b| b.cmp(a));
        Ok(recent
            .into_iter()
            .take(25)
            .map(|(_, id, label)| (id, label))
            .collect())
    }

    pub fn status_for_site(&self, id: &str, site: &Site) -> Result<JobState, StateError> {
        let (job, state) = self.status(id)?;
        if job.manifest().binding.site_origin != site.origin() {
            return Err(JobError::InvalidBinding.into());
        }
        Ok(state)
    }
}
