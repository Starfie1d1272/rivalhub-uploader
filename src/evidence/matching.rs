use super::*;
use cs2_demo_analysis::{
    AnalysisResult,
    input::{PlayerObservation, Team},
};
use std::collections::{BTreeMap, BTreeSet};

const PLAN_SCHEMA: &str = "rivalhub-uploader-plan/1";

#[derive(Debug)]
pub struct ObservedMap {
    pub map_name: String,
    pub score: [u32; 2],
    /// Declaration from the export manifest. The file host must independently
    /// verify the source before this is permitted to become an upload record.
    pub declared_demo_sha256: Option<String>,
    pub players: Vec<PlayerObservation>,
    /// A caller-verified UTC date of the Demo; not export time or file mtime.
    pub played_utc_day: Option<i64>,
}

impl ObservedMap {
    pub fn from_analysis(result: &AnalysisResult) -> Option<Self> {
        let (report, combat) = match result {
            AnalysisResult::Ok { report, facts } => (report, &facts.combat),
            AnalysisResult::Partial { report, combat } => (report, combat.as_ref()),
            AnalysisResult::Blocked { .. } => return None,
        };
        Some(Self {
            map_name: combat.match_row.map_name.clone(),
            score: [combat.match_row.team_a_score, combat.match_row.team_b_score],
            declared_demo_sha256: report.provenance.as_ref()?.declared_demo_sha256.clone(),
            players: combat.players.clone(),
            played_utc_day: None,
        })
    }

    fn valid_lineup(&self) -> bool {
        self.players.len() == 10
            && self.players.iter().filter(|p| p.team == Team::A).count() == 5
            && self.players.iter().all(|p| valid_steam(&p.steam_id64))
            && self
                .players
                .iter()
                .map(|p| &p.steam_id64)
                .collect::<BTreeSet<_>>()
                .len()
                == 10
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Direct,
    Reversed,
}

impl Direction {
    /// Map the observed A/B team into the official A/B slots, or the reverse.
    /// T/CT is never inverted. Row keys and indices stay tied to source rows.
    pub fn team(self, team: Team) -> Team {
        match (self, team) {
            (Self::Direct, team) => team,
            (Self::Reversed, Team::A) => Team::B,
            (Self::Reversed, Team::B) => Team::A,
        }
    }

    pub fn slots<T>(self, [a, b]: [T; 2]) -> [T; 2] {
        match self {
            Self::Direct => [a, b],
            Self::Reversed => [b, a],
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Resolution {
    Matched {
        user_id: String,
        event_roster_member_id: String,
        entry_id: String,
    },
    Unresolved,
    Conflict,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Participant {
    pub steam_id64: String,
    pub name_snapshot: String,
    pub observed_team_key: Option<Team>,
    pub resolution: Resolution,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Selected,
    NeedsSelection,
    NeedsReview,
    NotFound,
    DirectoryVersionUnsupported,
    StaleRevision,
    ConflictingTarget,
    Existing,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub target: Target,
    pub direction: Option<Direction>,
    pub participants: Vec<Participant>,
    pub same_demo_hash: bool,
    pub different_demo_hash: bool,
    pub exact_starters: bool,
    pub event_roster_overlap: usize,
    pub starter_overlap: usize,
    pub score_matches: bool,
    pub dates_within_one_day: Option<bool>,
    pub conflict: bool,
    pub finished: bool,
    pub demo_status: String,
    pub import_id: Option<String>,
    pub has_archive: Option<bool>,
}

impl Candidate {
    pub(crate) fn selectable(&self) -> bool {
        matches!(
            selection(self).0,
            Disposition::Existing | Disposition::Selected
        )
    }
    fn eligible(&self) -> bool {
        !self.conflict
            && !self.different_demo_hash
            && self.direction.is_some()
            && self.exact_starters
            && self.score_matches
            && self.finished
            && self
                .participants
                .iter()
                .all(|p| matches!(p.resolution, Resolution::Matched { .. }))
    }

    fn has_signal(&self) -> bool {
        self.same_demo_hash
            || self.event_roster_overlap >= 5
            || self.starter_overlap >= 5
            || self.score_matches
            || self.dates_within_one_day == Some(true)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub result_schema: &'static str,
    pub disposition: Disposition,
    pub selected_match_map_id: Option<String>,
    pub candidates: Vec<Candidate>,
}

pub struct Selection<'a> {
    pub match_map_id: &'a str,
    pub revision: &'a str,
}

type MemberIndex<'a> = BTreeMap<&'a str, Vec<&'a RosterMember>>;

type MemberIdentity<'a> = (&'a str, &'a str, &'a str);

fn identity(member: &RosterMember) -> MemberIdentity<'_> {
    (
        &member.entry_id,
        &member.user_id,
        &member.event_roster_member_id,
    )
}

#[derive(Default)]
struct EventIndex<'a> {
    primary: MemberIndex<'a>,
    by_identity: BTreeMap<MemberIdentity<'a>, Vec<&'a RosterMember>>,
}

fn event_index(event: &Event) -> EventIndex<'_> {
    let mut index = EventIndex::default();
    for team in &event.teams {
        for member in &team.players {
            if team.key == member.entry_id {
                index
                    .primary
                    .entry(&member.steam_id64)
                    .or_default()
                    .push(member);
                index
                    .by_identity
                    .entry(identity(member))
                    .or_default()
                    .push(member);
            }
        }
    }
    index
}

fn candidate_member<'a>(
    index: &EventIndex<'a>,
    steam: &str,
    starters: Option<&[&RosterMember]>,
) -> Result<Option<&'a RosterMember>, ()> {
    let primary = match index.primary.get(steam).map(Vec::as_slice) {
        Some([member]) => Some(*member),
        Some(_) => return Err(()),
        None => None,
    };
    let Some(starters) = starters else {
        return Ok(primary);
    };
    let [starter] = starters else {
        return Err(());
    };
    // The projected match starter is keyed by the actual gameplay Steam64.
    // EventRoster reports the primary account. Join on the stable three
    // website IDs and detect any collision with another primary account.
    let actual = match index.by_identity.get(&identity(starter)).map(Vec::as_slice) {
        Some([member]) => Some(*member),
        Some(_) => return Err(()),
        None => None,
    };
    if primary.is_some_and(|member| actual.is_none_or(|found| identity(found) != identity(member)))
    {
        return Err(());
    }
    Ok(actual)
}

fn orientation(left: &str, right: &str, target: &Target) -> Option<Direction> {
    if left == target.entry_a_id && right == target.entry_b_id {
        Some(Direction::Direct)
    } else if left == target.entry_b_id && right == target.entry_a_id {
        Some(Direction::Reversed)
    } else {
        None
    }
}

fn inspect_candidate(demo: &ObservedMap, index: &EventIndex<'_>, map: &WebsiteMap) -> Candidate {
    let mut starters: MemberIndex<'_> = BTreeMap::new();
    for member in map.lineup.iter().filter(|m| m.is_starter) {
        starters.entry(&member.steam_id64).or_default().push(member);
    }
    let identities = demo
        .players
        .iter()
        .map(|player| {
            candidate_member(
                index,
                &player.steam_id64,
                starters.get(player.steam_id64.as_str()).map(Vec::as_slice),
            )
        })
        .collect::<Vec<_>>();
    let mut entries: [BTreeSet<&str>; 2] = Default::default();
    let mut resolved_count = [0; 2];
    let mut conflict = false;
    for (player, member) in demo.players.iter().zip(&identities) {
        match member {
            Ok(Some(member)) => {
                entries[player.team.index()].insert(&member.entry_id);
                resolved_count[player.team.index()] += 1;
            }
            Err(()) => conflict = true,
            Ok(None) => {}
        }
    }
    let event_roster_overlap = resolved_count.iter().sum();
    // A partial event pair can orient an operator review, never establish
    // official starters. Evidence from another event is never used here.
    let direction = match (entries[0].first(), entries[1].first()) {
        (Some(left), Some(right)) if entries.iter().all(|e| e.len() == 1) => {
            let direction = orientation(left, right, &map.target);
            // Conflicting observed entry pairs never become a score fallback.
            conflict |= direction.is_none();
            direction
                .filter(|_| resolved_count.iter().all(|n| *n >= 3) && event_roster_overlap >= 8)
        }
        _ => {
            conflict |= entries.iter().any(|e| e.len() > 1);
            None
        }
    };

    let starter_overlap = demo
        .players
        .iter()
        .map(|p| &p.steam_id64)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|id| starters.contains_key(id.as_str()))
        .count();
    let mut participants: Vec<_> = demo
        .players
        .iter()
        .zip(identities)
        .map(|(player, member)| {
            let observed_team_key = direction.map(|d| d.team(player.team));
            let entry_id = match observed_team_key {
                Some(Team::A) => Some(&map.target.entry_a_id),
                Some(Team::B) => Some(&map.target.entry_b_id),
                None => None,
            };
            let resolution = match member {
                Err(()) => Resolution::Conflict,
                Ok(Some(known)) if entry_id.is_some_and(|entry| &known.entry_id != entry) => {
                    Resolution::Conflict
                }
                Ok(Some(known))
                    if direction.is_some()
                        && starters.contains_key(player.steam_id64.as_str())
                        && valid_steam(&player.steam_id64)
                        && valid_guid(&known.user_id)
                        && valid_guid(&known.event_roster_member_id) =>
                {
                    Resolution::Matched {
                        entry_id: known.entry_id.clone(),
                        user_id: known.user_id.clone(),
                        event_roster_member_id: known.event_roster_member_id.clone(),
                    }
                }
                _ => Resolution::Unresolved,
            };
            Participant {
                steam_id64: player.steam_id64.clone(),
                name_snapshot: player.name.clone(),
                observed_team_key,
                resolution,
            }
        })
        .collect();

    let duplicate_users = {
        let mut seen = BTreeSet::new();
        let mut duplicates = BTreeSet::new();
        for row in &participants {
            if let Resolution::Matched { user_id, .. } = &row.resolution
                && !seen.insert(user_id)
            {
                duplicates.insert(user_id.clone());
            }
        }
        duplicates
    };
    for row in &mut participants {
        if matches!(&row.resolution, Resolution::Matched { user_id, .. } if duplicate_users.contains(user_id))
        {
            row.resolution = Resolution::Conflict;
        }
    }
    conflict |= participants
        .iter()
        .any(|p| p.resolution == Resolution::Conflict);
    let official_score = [map.score_a, map.score_b];
    let observed = demo.score.map(Some);
    let score_matches = match direction {
        Some(d) => d.slots(observed) == official_score,
        None => observed == official_score || [observed[1], observed[0]] == official_score,
    };
    let exact_starters = demo.valid_lineup()
        && starters.len() == 10
        && starter_overlap == 10
        && participants
            .iter()
            .all(|p| matches!(p.resolution, Resolution::Matched { .. }));
    let local_hash = demo
        .declared_demo_sha256
        .as_deref()
        .filter(|hash| valid_digest(hash));
    let hash_cmp = local_hash
        .zip(map.demo_sha256.as_deref())
        .map(|(a, b)| a == b);
    Candidate {
        target: map.target.clone(),
        direction,
        participants,
        same_demo_hash: hash_cmp == Some(true),
        different_demo_hash: hash_cmp == Some(false),
        exact_starters,
        event_roster_overlap,
        starter_overlap,
        score_matches,
        dates_within_one_day: demo
            .played_utc_day
            .zip(map.completed_at.as_deref().and_then(utc_day))
            .map(|(a, b)| a.abs_diff(b) <= 1),
        conflict,
        finished: map.completed_at.is_some() && map.score_a.is_some() && map.score_b.is_some(),
        demo_status: map.demo_status.clone(),
        import_id: map.import_id.clone(),
        has_archive: map.has_archive,
    }
}

/// Interpret only a known UTC website timestamp. Use strict Gregorian date
/// validation; unknown offsets or malformed inputs provide no date clue.
fn utc_day(timestamp: &str) -> Option<i64> {
    let (date, time) = timestamp.split_once('T')?;
    if !time.ends_with('Z') || date.len() != 10 {
        return None;
    }
    let mut p = date.split('-');
    let y: i64 = p.next()?.parse().ok()?;
    let m: usize = p.next()?.parse().ok()?;
    let d: i64 = p.next()?.parse().ok()?;
    if p.next().is_some() || !(1..=12).contains(&m) || !(1..=9999).contains(&y) {
        return None;
    }
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let lengths = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=lengths[m - 1]).contains(&d) {
        return None;
    }
    let prior = y - 1;
    Some(
        365 * prior + prior / 4 - prior / 100
            + prior / 400
            + lengths[..m - 1].iter().sum::<i64>()
            + d
            - 719_163,
    )
}

fn valid_target(demo: &ObservedMap, event: &Event, series: &Series, map: &WebsiteMap) -> bool {
    let map_name = demo.map_name.trim();
    !map_name.is_empty()
        && map_name.eq_ignore_ascii_case(map.map_name.trim())
        && valid_directory_target(event, series, map)
}

pub(super) fn valid_directory_target(event: &Event, series: &Series, map: &WebsiteMap) -> bool {
    let target = &map.target;
    !map.map_name.trim().is_empty()
        && map
            .map_name
            .trim()
            .eq_ignore_ascii_case(target.expected_map_name.trim())
        && target.season_id == event.season_id
        && target.stage_key == series.stage_key
        && target.match_id == series.id
        && target.match_map_id == map.id
        && target.entry_a_id == series.entry_a_id
        && target.entry_b_id == series.entry_b_id
        && target.entry_a_id != target.entry_b_id
        && target.map_order == map.order
        && (1..=5).contains(&map.order)
        && target.evidence_revision == map.evidence_revision
        && !map.evidence_revision.is_empty()
        && !target.stage_key.is_empty()
        && target.stage_run_id.as_deref().is_none_or(valid_guid)
        && [
            &target.match_id,
            &target.match_map_id,
            &target.season_id,
            &target.entry_a_id,
            &target.entry_b_id,
        ]
        .into_iter()
        .all(|s| valid_guid(s))
}

pub fn plan(demo: &ObservedMap, directory: &Directory, fixed: Option<Selection<'_>>) -> Plan {
    let mut result = Plan {
        result_schema: PLAN_SCHEMA,
        disposition: Disposition::NotFound,
        selected_match_map_id: None,
        candidates: Vec::new(),
    };
    if directory.contract_version != DIRECTORY_SCHEMA {
        result.disposition = Disposition::DirectoryVersionUnsupported;
        return result;
    }
    let duplicate_ids = {
        let mut seen = BTreeSet::new();
        let mut duplicates = BTreeSet::new();
        for map in directory
            .events
            .iter()
            .flat_map(|e| &e.series)
            .flat_map(|s| &s.maps)
        {
            if !seen.insert(&map.id) {
                duplicates.insert(&map.id);
            }
        }
        duplicates
    };
    for event in &directory.events {
        let members = event_index(event);
        for series in event
            .series
            .iter()
            .filter(|s| matches!(s.status.as_str(), "scheduled" | "in_progress" | "finished"))
        {
            for map in series
                .maps
                .iter()
                .filter(|m| valid_target(demo, event, series, m))
            {
                let mut candidate = inspect_candidate(demo, &members, map);
                candidate.conflict |= duplicate_ids.contains(&map.id);
                if candidate.has_signal() {
                    result.candidates.push(candidate);
                }
            }
        }
    }

    // A duplicate Map ID in the catalog is malformed even when it came with
    // identical metadata. Selection by ID/revision must not pick either row.
    result.candidates.sort_by(|a, b| {
        (&a.target.match_map_id, &a.target.evidence_revision)
            .cmp(&(&b.target.match_map_id, &b.target.evidence_revision))
    });
    let candidates = &result.candidates;
    let (disposition, chosen) = if let Some(fixed) = fixed {
        let mut matched = candidates
            .iter()
            .filter(|c| c.target.match_map_id == fixed.match_map_id);
        match (matched.next(), matched.next()) {
            (Some(_), Some(_)) => (Disposition::ConflictingTarget, None),
            (Some(c), None) if c.target.evidence_revision != fixed.revision => {
                (Disposition::StaleRevision, None)
            }
            (Some(c), None) => selection(c),
            _ => (Disposition::NotFound, None),
        }
    } else {
        let mut hashes = candidates.iter().filter(|c| c.same_demo_hash);
        match (hashes.next(), hashes.next()) {
            (Some(_), Some(_)) => (Disposition::NeedsSelection, None),
            (Some(c), None) => selection(c),
            _ => {
                let mut eligible = candidates.iter().filter(|c| c.eligible());
                match (eligible.next(), eligible.next()) {
                    (Some(_), Some(_)) => (Disposition::NeedsSelection, None),
                    (Some(c), None) => selection(c),
                    _ if candidates.len() > 1 => (Disposition::NeedsSelection, None),
                    _ if let Some(c) = candidates.first() => selection(c),
                    _ => (Disposition::NotFound, None),
                }
            }
        }
    };
    result.disposition = disposition;
    result.selected_match_map_id = chosen.map(|c| c.target.match_map_id.clone());
    result
}

fn selection(c: &Candidate) -> (Disposition, Option<&Candidate>) {
    if c.conflict || c.different_demo_hash {
        (Disposition::ConflictingTarget, None)
    } else if c.same_demo_hash && c.import_id.as_deref().is_some_and(valid_guid) {
        (Disposition::Existing, Some(c))
    } else if c.eligible() && !c.same_demo_hash {
        (Disposition::Selected, Some(c))
    } else {
        (Disposition::NeedsReview, None)
    }
}
