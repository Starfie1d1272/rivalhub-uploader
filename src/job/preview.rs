//! A read-only, expiring desktop preview; the CLI and this flow use the same
//! matcher, prepare, and execution services. Only the Rust host sees paths.
use super::existing::PlannedMap;
use super::{JobError, JobStore, LivePreparation, state::StateError};
use crate::{
    auth::{self, AuthorizedTransport, PairingBinding, Site},
    evidence::{Directory, Disposition, ObservedMap, Selection, plan},
    exporter, inspect,
};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

pub const PREVIEW_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub struct Choice {
    pub map_id: String,
    pub revision: String,
    pub event: String,
    pub team_a: String,
    pub team_b: String,
    pub map: String,
    pub order: u8,
    pub score: Option<[u32; 2]>,
    pub completed_at: Option<String>,
    pub available: bool,
}

#[derive(Clone)]
pub struct PreviewSummary {
    pub map: String,
    pub score: [u32; 2],
    pub choices: Vec<Choice>,
    pub selected: Option<String>,
}

pub struct Preview {
    source: PathBuf,
    exporter: Option<PathBuf>,
    summary: PreviewSummary,
    binding: PairingBinding,
    planned: Option<PlannedMap>,
    demo: String,
    created: Instant,
}

#[derive(Clone, Copy, Debug)]
pub enum PreviewError {
    Expired,
    InvalidChoice,
    Changed,
    RequiredExporter,
    UnsupportedFile,
    State(StateError),
}

impl From<StateError> for PreviewError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

fn choose(
    observed: &ObservedMap,
    directory: &Directory,
    first: crate::evidence::Plan,
) -> PreviewSummary {
    PreviewSummary {
        map: observed.map_name.clone(),
        score: observed.score,
        selected: first.selected_match_map_id,
        choices: first
            .candidates
            .into_iter()
            .map(|candidate| {
                let available = candidate.selectable();
                let t = candidate.target;
                let (event, team_a, team_b, score, completed_at) = match directory.match_label(&t) {
                    Some((event, a, b, score, date)) => (event, a, b, Some(score), date),
                    None => (String::new(), String::new(), String::new(), None, None),
                };
                Choice {
                    available,
                    map_id: t.match_map_id,
                    revision: t.evidence_revision,
                    event,
                    team_a,
                    team_b,
                    score,
                    completed_at,
                    map: t.expected_map_name,
                    order: t.map_order,
                }
            })
            .collect(),
    }
}

impl Preview {
    pub fn summary(&self) -> &PreviewSummary {
        &self.summary
    }

    pub fn expired(&self) -> bool {
        self.created.elapsed() >= PREVIEW_LIFETIME
    }

    /// Consume the preview and revalidate the exact selected ID/revision on
    /// the same account before freezing anything durable. No Evidence POST.
    pub fn prepare(
        self,
        store: &JobStore,
        site: Site,
        map_id: &str,
        cancelled: &AtomicBool,
    ) -> Result<LivePreparation, PreviewError> {
        let client = AuthorizedTransport::isolated(site).map_err(StateError::Auth)?;
        self.prepare_bound(store, &client, map_id, cancelled)
    }

    pub(crate) fn prepare_bound(
        self,
        store: &JobStore,
        client: &AuthorizedTransport,
        map_id: &str,
        cancelled: &AtomicBool,
    ) -> Result<LivePreparation, PreviewError> {
        if self.expired() {
            return Err(PreviewError::Expired);
        }
        let picked = self
            .summary
            .choices
            .iter()
            .find(|row| row.map_id == map_id && row.available)
            .ok_or(PreviewError::InvalidChoice)?;
        let selection = Selection {
            match_map_id: &picked.map_id,
            revision: &picked.revision,
        };
        if client.binding() != &self.binding {
            return Err(PreviewError::Changed);
        }
        if let Some(map) = self.planned {
            return store
                .prepare_planned(
                    &self.source,
                    self.exporter.as_deref(),
                    client,
                    selection,
                    cancelled,
                    map,
                )
                .map_err(Into::into);
        }
        store
            .prepare_existing_preview(
                &self.source,
                self.exporter.as_deref(),
                client,
                selection,
                cancelled,
                &self.demo,
            )
            .map_err(Into::into)
    }
}

fn inspected_identity(source: &Path) -> Result<(String, Option<String>), PreviewError> {
    let data = inspect(source).map_err(|e| StateError::Job(JobError::Input(e)))?;
    let sha = data
        .provenance
        .and_then(|p| p.declared_demo_sha256)
        .filter(|s| super::valid_digest(s))
        .ok_or(StateError::Job(JobError::UntrustedAnalysis))?;
    Ok((sha, data.map_name))
}

impl JobStore {
    /// Read the authorized catalog, then analyze a new input exactly once.
    /// A unique previously imported hash can be offered without analysis/export.
    pub fn preview(
        &self,
        source: &Path,
        program: Option<&Path>,
        site: Site,
        cancelled: &AtomicBool,
    ) -> Result<Preview, PreviewError> {
        let client = AuthorizedTransport::isolated(site.clone()).map_err(StateError::Auth)?;
        let preview = self.preview_bound(source, program, &client, cancelled)?;
        if auth::binding(&site).map_err(StateError::Auth)? != *client.binding() {
            return Err(PreviewError::Changed);
        }
        Ok(preview)
    }

    pub(crate) fn preview_bound(
        &self,
        source: &Path,
        program: Option<&Path>,
        client: &AuthorizedTransport,
        cancelled: &AtomicBool,
    ) -> Result<Preview, PreviewError> {
        let ext = source
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("");
        let dem = ext.eq_ignore_ascii_case("dem");
        if !dem && !ext.eq_ignore_ascii_case("zip") {
            return Err(PreviewError::UnsupportedFile);
        }
        exporter::check_cancelled(cancelled).map_err(|_| StateError::Interrupted)?;
        let (demo, zip_name) = if dem {
            (
                exporter::demo_hash(source, cancelled)
                    .map_err(|e| StateError::Job(JobError::Export(e)))?,
                None,
            )
        } else {
            inspected_identity(source)?
        };
        let directory = Directory::deserialize(client.targets().map_err(StateError::Auth)?)
            .map_err(|_| StateError::Integrity)?;
        exporter::check_cancelled(cancelled).map_err(|_| StateError::Interrupted)?;
        let mut planned = None;
        let summary = match directory
            .unique_existing(&demo, zip_name.as_deref())
            .and_then(|observed| {
                let first = plan(&observed, &directory, None);
                (first.disposition == Disposition::Existing)
                    .then(|| choose(&observed, &directory, first))
            }) {
            Some(summary) => summary,
            None => {
                let map = if dem {
                    self.prepare_dem_cancellable(
                        source,
                        program.ok_or(PreviewError::RequiredExporter)?,
                        cancelled,
                    )
                } else {
                    self.prepare_zip(source)
                }
                .map_err(StateError::Job)?;
                exporter::check_cancelled(cancelled).map_err(|_| StateError::Interrupted)?;
                let observed = ObservedMap::from_analysis(map.session().result())
                    .ok_or(StateError::Job(JobError::UntrustedAnalysis))?;
                if observed.declared_demo_sha256.as_deref() != Some(demo.as_str()) {
                    return Err(PreviewError::Changed);
                }
                let summary = choose(&observed, &directory, plan(&observed, &directory, None));
                planned = Some(PlannedMap {
                    map,
                    demo: demo.clone(),
                    name: observed.map_name,
                });
                summary
            }
        };
        if dem && program.is_none() {
            return Err(PreviewError::RequiredExporter);
        }
        Ok(Preview {
            source: source.into(),
            exporter: program.filter(|_| dem).map(Path::to_path_buf),
            binding: client.binding().clone(),
            summary,
            planned,
            demo,
            created: Instant::now(),
        })
    }
}
