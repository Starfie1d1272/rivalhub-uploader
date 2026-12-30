//! Read-only live preflight and preparation for an existing site's import.
use super::state::{StateError, read_state};
use super::{
    ExistingImport, JOB_SCHEMA, JobBinding, JobError, JobManifest, JobStore, PreparedJob,
    PreparedMap, read_file_bounded, read_private, valid_digest, write_new,
};
use crate::{
    Severity,
    auth::{self, AuthorizedTransport, Site},
    evidence::{CurrentMap, Directory, Selection},
    exporter::{self, ExportError},
    max_zip_bytes,
};
use cs2_demo_analysis::reader::{Inspection, inspect_zip};
use serde::{Deserialize, Serialize};
use std::{fs::File, path::Path, sync::atomic::AtomicBool};

pub(super) struct PlannedMap {
    pub map: PreparedMap,
    pub demo: String,
    pub name: String,
}

pub enum LivePreparation {
    Prepared(Box<PreparedJob>),
    Existing {
        import_id: String,
        match_map_id: String,
        revision: String,
        demo_sha256: String,
        synced: bool,
    },
    Review(PreparationReview),
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PreparationReview {
    CurrentTargetChanged,
    CurrentImportUnknown,
    ArchiveStatusUnknown,
    ArchivePreconditionUnsupported,
}

impl JobStore {
    pub fn prepare_isolated(
        &self,
        source: &Path,
        exporter: Option<&Path>,
        site: Site,
        selection: Selection<'_>,
    ) -> Result<LivePreparation, StateError> {
        self.prepare_isolated_cancellable(
            source,
            exporter,
            site,
            selection,
            &AtomicBool::new(false),
        )
    }

    pub fn prepare_isolated_cancellable(
        &self,
        source: &Path,
        exporter: Option<&Path>,
        site: Site,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
    ) -> Result<LivePreparation, StateError> {
        let client = AuthorizedTransport::isolated(site)?;
        self.prepare_authorized(source, exporter, &client, selection, cancelled)
    }

    /// Preflight with a pinned isolated session; stop if local pairing changed.
    pub fn prepare_bound(
        &self,
        source: &Path,
        exporter: Option<&Path>,
        client: &AuthorizedTransport,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
    ) -> Result<LivePreparation, StateError> {
        let current = auth::binding(&Site::parse(&client.binding().origin)?)?;
        if &current != client.binding() {
            return Err(StateError::Job(JobError::InvalidBinding));
        }
        self.prepare_authorized(source, exporter, client, selection, cancelled)
    }

    pub(crate) fn prepare_authorized(
        &self,
        source: &Path,
        program: Option<&Path>,
        client: &AuthorizedTransport,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
    ) -> Result<LivePreparation, StateError> {
        self.prepare_source(source, program, client, selection, cancelled, None)
    }

    pub(super) fn prepare_existing_preview(
        &self,
        source: &Path,
        program: Option<&Path>,
        client: &AuthorizedTransport,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
        demo: &str,
    ) -> Result<LivePreparation, StateError> {
        self.prepare_source(source, program, client, selection, cancelled, Some(demo))
    }

    fn prepare_source(
        &self,
        source: &Path,
        program: Option<&Path>,
        client: &AuthorizedTransport,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
        expected_existing: Option<&str>,
    ) -> Result<LivePreparation, StateError> {
        let checkpoint =
            || exporter::check_cancelled(cancelled).map_err(|_| StateError::Interrupted);
        checkpoint()?;
        // DEMs need only a bounded streaming hash until the directory says an
        // export is required. ZIPs need only the manifest, not DAK analysis.
        let zip_bytes = if program.is_none() {
            Some(read_file_bounded(source, max_zip_bytes()).map_err(JobError::Input)?)
        } else {
            None
        };
        let (demo, zip_map) = if let Some(bytes) = &zip_bytes {
            let inspected = inspect_zip(bytes);
            let (p, map) = archive_identity(&inspected)?;
            (
                p.declared_demo_sha256.clone().ok_or(JobError::Integrity)?,
                Some(map.to_owned()),
            )
        } else {
            (
                exporter::demo_hash(source, cancelled).map_err(JobError::Export)?,
                None,
            )
        };
        checkpoint()?;
        if expected_existing.is_some_and(|expected| expected != demo) {
            return Ok(LivePreparation::Review(
                PreparationReview::CurrentImportUnknown,
            ));
        }
        self.prepare_selected(
            source,
            program,
            client,
            selection,
            cancelled,
            (demo, zip_map, zip_bytes),
            None,
            expected_existing.is_some(),
        )
    }

    pub(super) fn prepare_planned(
        &self,
        source: &Path,
        program: Option<&Path>,
        client: &AuthorizedTransport,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
        planned: PlannedMap,
    ) -> Result<LivePreparation, StateError> {
        let PlannedMap { map, demo, name } = planned;
        let bytes = read_private(&map.directory.path().join("map.zip"), max_zip_bytes())?;
        self.prepare_selected(
            source,
            program,
            client,
            selection,
            cancelled,
            (demo, Some(name), Some(bytes)),
            Some(map),
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_selected(
        &self,
        source: &Path,
        program: Option<&Path>,
        client: &AuthorizedTransport,
        selection: Selection<'_>,
        cancelled: &AtomicBool,
        (demo, zip_map, zip_bytes): (String, Option<String>, Option<Vec<u8>>),
        prepared: Option<PreparedMap>,
        existing_only: bool,
    ) -> Result<LivePreparation, StateError> {
        let checkpoint =
            || exporter::check_cancelled(cancelled).map_err(|_| StateError::Interrupted);
        checkpoint()?;
        let value = client.targets()?;
        checkpoint()?;
        let guarded = value
            .get("archivePrecondition")
            .and_then(serde_json::Value::as_str)
            == Some("current/1");
        let catalog = Directory::deserialize(value).map_err(|_| StateError::Integrity)?;
        let CurrentMap::Found {
            target,
            import_id,
            demo_sha256,
            demo_status,
            has_archive,
        } = catalog.current_map(Selection { ..selection }, &demo)
        else {
            return Ok(LivePreparation::Review(
                PreparationReview::CurrentTargetChanged,
            ));
        };
        if zip_map
            .as_deref()
            .is_some_and(|map| map != target.expected_map_name)
        {
            return Ok(LivePreparation::Review(
                PreparationReview::CurrentTargetChanged,
            ));
        }
        let binding = JobBinding {
            site_origin: client.binding().origin.clone(),
            pairing_id: client.binding().pairing_id.clone(),
        };
        if let Err(error) = self.inspect_claim(&binding.site_origin, &target.match_map_id) {
            // Report age only for the exact, current bound inputs. This is a
            // read-only classification; a claim still forbids new preparation.
            if let StateError::EarlierEvidence(owner) = error
                && let Ok(id) = std::str::from_utf8(&owner)
                && let Ok(job) = self.read_job(id, Some(&binding))
                && job.target == *target
                && job.manifest.demo_sha256 == demo
                && zip_bytes
                    .as_ref()
                    .is_none_or(|bytes| super::hash(bytes) == job.manifest.archive_sha256)
                && read_state(&job, &self.root.join(id)).is_ok_and(|state| state.needs_reconcile())
            {
                return Err(StateError::StaleEvidence(owner));
            }
            return Err(error);
        }
        let job = match (import_id, demo_sha256, demo_status) {
            (None, None, "finished_pending_demo") if !existing_only => {
                let map = if let Some(map) = prepared {
                    map
                } else if let Some(program) = program {
                    self.prepare_dem_cancellable(source, program, cancelled)?
                } else {
                    self.prepare_zip_bytes(zip_bytes.ok_or(StateError::Integrity)?)?
                };
                let actual = match map.session().result() {
                    crate::AnalysisResult::Ok { report, .. } => report
                        .provenance
                        .as_ref()
                        .and_then(|p| p.declared_demo_sha256.as_deref()),
                    _ => None,
                };
                if actual != Some(&demo) {
                    return Err(JobError::UntrustedAnalysis.into());
                }
                checkpoint()?;
                self.freeze(map, binding, &catalog, selection)?
            }
            (Some(import_id), Some(hash), status @ ("synced" | "needs_attention"))
                if hash == demo =>
            {
                match has_archive {
                    Some(true) => {
                        return Ok(LivePreparation::Existing {
                            import_id: import_id.into(),
                            match_map_id: target.match_map_id.clone(),
                            revision: target.evidence_revision.clone(),
                            demo_sha256: demo,
                            synced: status == "synced",
                        });
                    }
                    None => {
                        return Ok(LivePreparation::Review(
                            PreparationReview::ArchiveStatusUnknown,
                        ));
                    }
                    Some(false) if !guarded || !valid_digest(&target.evidence_revision) => {
                        return Ok(LivePreparation::Review(
                            PreparationReview::ArchivePreconditionUnsupported,
                        ));
                    }
                    Some(false) => {}
                }
                let existing = ExistingImport {
                    target: target.clone(),
                    import_id: import_id.into(),
                };
                self.freeze_archive(
                    source,
                    program,
                    zip_bytes,
                    binding,
                    (existing, &demo),
                    cancelled,
                )?
            }
            _ => {
                return Ok(LivePreparation::Review(
                    PreparationReview::CurrentImportUnknown,
                ));
            }
        };
        Ok(LivePreparation::Prepared(Box::new(job)))
    }

    fn freeze_archive(
        &self,
        source: &Path,
        program: Option<&Path>,
        zip_bytes: Option<Vec<u8>>,
        binding: JobBinding,
        (existing, demo): (ExistingImport, &str),
        cancelled: &AtomicBool,
    ) -> Result<PreparedJob, JobError> {
        let directory = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&self.root)
            .map_err(|_| JobError::Storage)?;
        let path = directory.path().join("map.zip");
        let bytes = if let Some(bytes) = zip_bytes {
            write_new(&path, &bytes)?;
            bytes
        } else {
            exporter::export_archive_in(
                source,
                program.ok_or(JobError::Integrity)?,
                directory.path(),
                cancelled,
            )
            .map_err(JobError::Export)?;
            if exporter::demo_hash(source, cancelled).map_err(JobError::Export)? != demo {
                return Err(JobError::Export(ExportError::SourceChanged));
            }
            read_private(&path, max_zip_bytes())?
        };
        let inspected = inspect_zip(&bytes);
        let (provenance, map) = archive_identity(&inspected)?;
        if provenance.declared_demo_sha256.as_deref() != Some(demo)
            || map != existing.target.expected_map_name
            || (program.is_some()
                && (provenance.schema_version != exporter::EXPORTER_SCHEMA
                    || provenance.exporter_version != exporter::EXPORTER_VERSION
                    || provenance.exporter_name.as_deref() != Some("cs2df")))
        {
            return Err(JobError::Integrity);
        }
        File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.sync_all())
            .map_err(|_| JobError::Storage)?;
        if !matches!(
            provenance.schema_version.as_str(),
            "cs2-demo-format/3.0" | "cs2-demo-format/3.1" | "cs2-demo-format/3.2"
        ) {
            return Err(JobError::UntrustedAnalysis);
        }
        exporter::check_cancelled(cancelled).map_err(JobError::Export)?;
        let manifest = JobManifest {
            schema: JOB_SCHEMA.into(),
            binding,
            match_map_id: existing.target.match_map_id.clone(),
            evidence_revision: existing.target.evidence_revision.clone(),
            demo_sha256: demo.into(),
            archive_sha256: provenance
                .archive_sha256
                .clone()
                .ok_or(JobError::Integrity)?,
            source_schema_version: provenance.schema_version.clone(),
            source_exporter_version: provenance.exporter_version.clone(),
            archive_exporter_header: format!(
                "{}/{}",
                provenance
                    .exporter_name
                    .as_deref()
                    .ok_or(JobError::UntrustedAnalysis)?,
                provenance.exporter_version
            ),
            archive_bytes: bytes.len() as u64,
            request_digest: None,
            request_bytes: None,
            idempotency_key: None,
            existing_import: Some(existing.clone()),
        };
        self.publish(directory, manifest, existing.target, None, None)
    }
}

fn archive_identity(
    inspected: &Inspection,
) -> Result<(&cs2_demo_analysis::input::SourceProvenance, &str), JobError> {
    let provenance = inspected
        .provenance
        .as_ref()
        .ok_or(JobError::UntrustedAnalysis)?;
    if inspected
        .issues
        .iter()
        .any(|i| i.severity == Severity::Error)
        || !provenance
            .declared_demo_sha256
            .as_deref()
            .is_some_and(valid_digest)
    {
        return Err(JobError::UntrustedAnalysis);
    }
    let map = inspected
        .map_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .ok_or(JobError::UntrustedAnalysis)?;
    Ok((provenance, map))
}
