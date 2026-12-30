//! Offline website identity boundary. No credentials or network writes.
mod matching;
mod request;
pub(crate) use request::{MAX_EVIDENCE_BYTES, SEMANTIC_PROFILE as V1_SEMANTIC_PROFILE};
mod v1;
mod v1_rounds;
pub use matching::{
    Candidate, Direction, Disposition, ObservedMap, Participant, Plan, Resolution, Selection, plan,
};
pub use request::{PreparedRequest, RequestError, prepare_request};
use serde::{Deserialize, Serialize};
pub use v1::{MaterializeError, materialize_file, materialize_session};

pub const DIRECTORY_SCHEMA: &str = "rivalhub-dak-events/1";
pub const EVIDENCE_SCHEMA: &str = "rivalhub-demo-evidence/1";
pub const RIVALHUB_REVISION: &str = "03ee79f738c54727d853a5adeefb7c6cec98b606";
pub const EVIDENCE_SCHEMA_SHA256: &str =
    "d10e8c59c2ea459a434d5b86631c93ce9487da3c03100d1cefe4f4d9ff112624";

/// Projection of the fields used for selection. Unknown optional site fields
/// do not make a directory snapshot unreadable.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    contract_version: String,
    events: Vec<Event>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(default)]
    name: String,
    season_id: String,
    teams: Vec<EventTeam>,
    series: Vec<Series>,
}

#[derive(Debug, Deserialize)]
struct EventTeam {
    key: String,
    players: Vec<RosterMember>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RosterMember {
    entry_id: String,
    user_id: String,
    event_roster_member_id: String,
    steam_id64: String,
    is_starter: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Series {
    #[serde(default)]
    team_a_name: String,
    #[serde(default)]
    team_b_name: String,
    id: String,
    stage_key: String,
    status: String,
    entry_a_id: String,
    entry_b_id: String,
    maps: Vec<WebsiteMap>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebsiteMap {
    id: String,
    order: u8,
    map_name: String,
    score_a: Option<u32>,
    score_b: Option<u32>,
    completed_at: Option<String>,
    evidence_revision: String,
    target: Target,
    #[serde(default)]
    lineup: Vec<RosterMember>,
    demo_status: String,
    #[serde(default)]
    demo_issues: Vec<DirectoryIssue>,
    import_id: Option<String>,
    demo_sha256: Option<String>,
    has_archive: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct DirectoryIssue {
    code: String,
}

pub(crate) enum CurrentMap<'a> {
    Found {
        target: &'a Target,
        import_id: Option<&'a str>,
        demo_sha256: Option<&'a str>,
        demo_status: &'a str,
        has_archive: Option<bool>,
    },
    Missing,
    Changed,
}

impl Directory {
    /// Identity-only lookup. Any duplicate hash (even an ineligible map)
    /// falls back to the regular planner and its explicit review path.
    pub(crate) fn unique_existing(&self, demo: &str, name: Option<&str>) -> Option<ObservedMap> {
        let mut matches = self.with_demo_hash(demo);
        let map = matches.next()?;
        if matches.next().is_some() || name.is_some_and(|name| name != map.map_name) {
            return None;
        }
        Some(ObservedMap {
            map_name: map.map_name.clone(),
            score: [map.score_a?, map.score_b?],
            declared_demo_sha256: Some(demo.into()),
            players: Vec::new(),
            played_utc_day: None,
        })
    }

    fn with_demo_hash<'a>(&'a self, demo: &'a str) -> impl Iterator<Item = &'a WebsiteMap> {
        self.events
            .iter()
            .flat_map(|e| &e.series)
            .flat_map(|s| &s.maps)
            .filter(move |m| m.demo_sha256.as_deref() == Some(demo))
    }

    pub(crate) fn demo_hash_count(&self, demo: &str) -> usize {
        self.with_demo_hash(demo).take(2).count()
    }

    pub(crate) fn match_label(
        &self,
        target: &Target,
    ) -> Option<(String, String, String, [u32; 2], Option<String>)> {
        let event = self
            .events
            .iter()
            .find(|e| e.season_id == target.season_id)?;
        let series = event.series.iter().find(|s| s.id == target.match_id)?;
        let map = series.maps.iter().find(|m| m.id == target.match_map_id)?;
        Some((
            event.name.clone(),
            series.team_a_name.clone(),
            series.team_b_name.clone(),
            [map.score_a?, map.score_b?],
            map.completed_at.clone(),
        ))
    }

    pub(crate) fn current_map(&self, selected: Selection<'_>, demo: &str) -> CurrentMap<'_> {
        if self.contract_version != DIRECTORY_SCHEMA {
            return CurrentMap::Changed;
        }
        let mut chosen = None;
        let mut hash_matches = 0;
        for event in &self.events {
            for series in &event.series {
                for map in &series.maps {
                    if map.demo_sha256.as_deref() == Some(demo) {
                        hash_matches += 1;
                    }
                    if map.id != selected.match_map_id {
                        continue;
                    }
                    if chosen.is_some()
                        || !matches!(series.status.as_str(), "in_progress" | "finished")
                        || !matching::valid_directory_target(event, series, map)
                        || map.evidence_revision != selected.revision
                        || map.completed_at.as_deref().is_none_or(str::is_empty)
                        || map.score_a.is_none()
                        || map.score_b.is_none()
                        || map.import_id.as_deref().is_some_and(|s| !valid_guid(s))
                        || map.demo_sha256.as_deref().is_some_and(|s| !valid_digest(s))
                        || map.import_id.is_some() != map.demo_sha256.is_some()
                        || map
                            .demo_issues
                            .iter()
                            .any(|issue| issue.code == "STALE_EVIDENCE")
                    {
                        return CurrentMap::Changed;
                    }
                    chosen = Some(map);
                }
            }
        }
        let Some(map) = chosen else {
            return CurrentMap::Missing;
        };
        if hash_matches > usize::from(map.demo_sha256.as_deref() == Some(demo)) {
            return CurrentMap::Changed;
        }
        CurrentMap::Found {
            target: &map.target,
            import_id: map.import_id.as_deref(),
            demo_sha256: map.demo_sha256.as_deref(),
            demo_status: &map.demo_status,
            has_archive: map.has_archive,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub season_id: String,
    pub stage_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_run_id: Option<String>,
    pub match_id: String,
    pub match_map_id: String,
    pub map_order: u8,
    pub entry_a_id: String,
    pub entry_b_id: String,
    pub expected_map_name: String,
    pub evidence_revision: String,
}

pub(crate) fn valid_guid(s: &str) -> bool {
    s.len() == 36
        && s.as_bytes().iter().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn valid_steam(s: &str) -> bool {
    s.len() == 17 && s.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub const MAX_DIRECTORY_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum PlanInputError {
    Archive(crate::InputError),
    Directory(crate::InputError),
    InvalidDirectory,
    BlockedAnalysis,
}

/// CLI and desktop callers can share the same read-only planning operation.
pub fn plan_file(
    archive: &std::path::Path,
    snapshot: &std::path::Path,
    fixed: Option<Selection<'_>>,
) -> Result<Plan, PlanInputError> {
    let catalog = crate::analysis::read_file_bounded(snapshot, MAX_DIRECTORY_BYTES)
        .map_err(PlanInputError::Directory)?;
    let catalog = serde_json::from_slice(&catalog).map_err(|_| PlanInputError::InvalidDirectory)?;
    let session = crate::analysis::analyze(archive, crate::Request::Combat)
        .map_err(PlanInputError::Archive)?;
    let observed =
        ObservedMap::from_analysis(session.result()).ok_or(PlanInputError::BlockedAnalysis)?;
    Ok(plan(&observed, &catalog, fixed))
}

#[cfg(test)]
mod tests;
