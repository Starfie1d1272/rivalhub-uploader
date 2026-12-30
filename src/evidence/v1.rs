//! One MatchMap -> one Evidence V1 payload. Consume DAK full facts without
//! replaying raw combat, interpreting ZIP streams, or using website DB types.
use super::{
    Candidate, Direction, Directory, Disposition, EVIDENCE_SCHEMA, MAX_DIRECTORY_BYTES,
    ObservedMap, PreparedRequest, Selection, valid_digest,
};
use cs2_demo_analysis::{
    AnalysisResult, AnalysisSession, SEMANTIC_PROFILE,
    facts::{CombatFacts, OpeningDuel},
    full::FullFacts,
    input::{Request, StreamState},
    quality::{CapabilityKey, CapabilityState, Severity},
    stats::{PerformancePlayerRoundFact, StatsIdentity, TeamEntityKeys},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MaterializeError {
    InputUnavailable,
    TargetNeedsReview,
    FullAnalysisRequired,
    MissingSourceProvenance,
    UnsupportedSourceSchema,
    IncompleteRoundFacts,
    IncompletePlayerFacts,
    IncompleteEventFacts,
    WeaponConservationFailed,
    RequestEncodingFailed,
}

/// Offline only: selects an explicit candidate from the supplied snapshot and
/// retains exactly the bytes that would be bound to a later review/receipt.
/// The raw DEM itself is not verified here. There is no write transport.
pub fn materialize_file(
    archive: &Path,
    snapshot: &Path,
    fixed: Selection<'_>,
) -> Result<PreparedRequest, MaterializeError> {
    let catalog = crate::analysis::read_file_bounded(snapshot, MAX_DIRECTORY_BYTES)
        .map_err(|_| MaterializeError::InputUnavailable)?;
    let catalog: Directory =
        serde_json::from_slice(&catalog).map_err(|_| MaterializeError::InputUnavailable)?;
    let session = crate::analysis::analyze(archive, Request::Full)
        .map_err(|_| MaterializeError::InputUnavailable)?;
    materialize_session(&session, &catalog, fixed)
}

/// Construct bytes from an existing trusted analysis session. The caller can
/// reuse one DAK analysis after export and target review, with no ZIP reread.
pub fn materialize_session(
    session: &AnalysisSession,
    catalog: &Directory,
    fixed: Selection<'_>,
) -> Result<PreparedRequest, MaterializeError> {
    let observed = ObservedMap::from_analysis(session.result())
        .ok_or(MaterializeError::FullAnalysisRequired)?;
    let plan = super::plan(&observed, catalog, Some(fixed));
    if plan.disposition != Disposition::Selected {
        return Err(MaterializeError::TargetNeedsReview);
    }
    let candidate = plan
        .candidates
        .iter()
        .find(|c| Some(&c.target.match_map_id) == plan.selected_match_map_id.as_ref())
        .ok_or(MaterializeError::TargetNeedsReview)?;
    let body = build(session, candidate)?;
    super::prepare_request(&candidate.target, &body)
        .map_err(|_| MaterializeError::RequestEncodingFailed)
}

fn build(session: &AnalysisSession, c: &Candidate) -> Result<Value, MaterializeError> {
    let AnalysisResult::Ok { report, facts } = session.result() else {
        return Err(MaterializeError::FullAnalysisRequired);
    };
    if report.semantic_profile != SEMANTIC_PROFILE
        || report.issues.iter().any(|i| i.severity == Severity::Error)
    {
        return Err(MaterializeError::FullAnalysisRequired);
    }
    let dir = c.direction.ok_or(MaterializeError::TargetNeedsReview)?;
    let combat = &facts.combat;
    if combat.match_row.map_name != c.target.expected_map_name {
        return Err(MaterializeError::TargetNeedsReview);
    }

    // Map caller keys to official Entry identity in DAK's observed slots.
    // Player keys here are *observed* Steam64 join keys; website User/Roster
    // identity remains separate in the matched participants.
    let [team_a, team_b] = dir.slots([c.target.entry_a_id.clone(), c.target.entry_b_id.clone()]);
    let stats = session
        .to_stats(&StatsIdentity {
            map_key: c.target.match_map_id.clone(),
            match_key: c.target.match_id.clone(),
            team_entity_keys: TeamEntityKeys { team_a, team_b },
            player_entity_keys: combat
                .players
                .iter()
                .map(|p| (p.steam_id64.clone(), p.steam_id64.clone()))
                .collect(),
        })
        .map_err(|_| MaterializeError::FullAnalysisRequired)?;

    let source = report
        .provenance
        .as_ref()
        .ok_or(MaterializeError::MissingSourceProvenance)?;
    if !matches!(
        source.schema_version.as_str(),
        "cs2-demo-format/3.0" | "cs2-demo-format/3.1" | "cs2-demo-format/3.2"
    ) {
        return Err(MaterializeError::UnsupportedSourceSchema);
    }
    let required = |value: Option<&str>| {
        value
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or(MaterializeError::MissingSourceProvenance)
    };
    let exported_at = required(source.exported_at.as_deref())?;
    let demo_hash = source
        .declared_demo_sha256
        .as_deref()
        .filter(|s| valid_digest(s))
        .ok_or(MaterializeError::MissingSourceProvenance)?;
    let exporter = format!(
        "{}/{}",
        required(source.exporter_name.as_deref())?,
        required(Some(&source.exporter_version))?
    );
    let parser = format!(
        "{}/{}",
        required(source.parser_name.as_deref())?,
        required(Some(&source.parser_version))?
    );
    let time = timestamp(&exported_at).ok_or(MaterializeError::MissingSourceProvenance)?;

    let rounds = super::v1_rounds::project(&combat.rounds, dir, &stats.tournament.man_advantage)
        .ok_or(MaterializeError::IncompleteRoundFacts)?;
    let (player_rounds, player_maps) =
        project_players(facts, &stats.performance.player_rounds, dir)?;
    let events = project_events(facts)?;
    if combat.players.len() != c.participants.len()
        || c.participants.iter().any(|p| {
            !combat.players.iter().any(|observed| {
                observed.steam_id64 == p.steam_id64
                    && Some(dir.team(observed.team)) == p.observed_team_key
            })
        })
    {
        return Err(MaterializeError::IncompletePlayerFacts);
    }

    let availability = |key| {
        report
            .quality
            .capabilities
            .iter()
            .find(|c| c.key == key)
            .map(|c| c.state)
            .unwrap_or(CapabilityState::Missing)
    };
    let warnings = report
        .issues
        .iter()
        .filter(|i| i.severity == Severity::Warning)
        .count();
    Ok(json!({
        "contract": {
            "contractVersion": EVIDENCE_SCHEMA,
            "semanticProfile": SEMANTIC_PROFILE,
            "analysisVersion": report.analysis_version,
        },
        "target": c.target,
        "source": {
            "demoSha256": demo_hash,
            "mapName": combat.match_row.map_name,
            "tickRateHz": combat.match_row.tick_rate_hz,
            "sourceSchemaVersion": source.schema_version,
            "exporterVersion": exporter, "parserVersion": parser,
            "producerVersion": concat!("rivalhub-uploader/", env!("CARGO_PKG_VERSION")),
            "generatedAt": time,
        },
        "quality": {
            "qa": { "ok": true, "issueCount": warnings, "errorCount": 0, "warningCount": warnings },
            "capabilities": {
                "playerStats": if report.streams.iter().any(|s| {
                    s.key.as_str() == "playerStats" && s.state == StreamState::Loaded
                }) { "available" } else { "missing" },
                "rounds": availability(CapabilityKey::Combat),
                "economy": availability(CapabilityKey::Economy),
                "richKills": availability(CapabilityKey::RichKills),
                "damages": availability(CapabilityKey::Damage),
                "bombs": availability(CapabilityKey::Objectives),
                "utility": availability(CapabilityKey::Utility),
                "clutches": availability(CapabilityKey::Clutches),
            },
        },
        "participants": c.participants,
        "sourceFacts": { "rounds": rounds.source, "kills": events.kills, "objectives": events.objectives },
        "semanticFacts": {
            "playerRounds": player_rounds, "economyMatrix": rounds.matrix,
            "teamConversions": rounds.conversions,
        },
        "summaries": { "playerMaps": player_maps, "playerWeapons": events.weapons, "teamMaps": rounds.team_maps },
        "extensions": {},
    }))
}

fn timestamp(raw: &str) -> Option<String> {
    let utc = OffsetDateTime::parse(raw, &Rfc3339)
        .ok()?
        .to_offset(UtcOffset::UTC);
    (0..=9999).contains(&utc.year()).then(|| {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            utc.year(),
            utc.month() as u8,
            utc.day(),
            utc.hour(),
            utc.minute(),
            utc.second(),
            utc.millisecond(),
        )
    })
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlayerTotals {
    rounds: usize,
    kills: u64,
    deaths: u64,
    assists: u64,
    damage: u64,
    kast_rounds: usize,
    headshots: u64,
    first_kills: usize,
    first_deaths: usize,
    trade_kills: u64,
    two_kill_rounds: usize,
    three_kill_rounds: usize,
    four_kill_rounds: usize,
    five_kill_rounds: usize,
    clutch_attempts: usize,
    clutch_wins: usize,
}
impl PlayerTotals {
    fn add(&mut self, r: &PerformancePlayerRoundFact) -> Option<()> {
        self.rounds += 1;
        self.kills += u64::from(r.kills);
        self.deaths += u64::from(r.deaths);
        self.assists += u64::from(r.assists);
        self.damage = self.damage.checked_add(r.damage)?;
        self.kast_rounds += usize::from(r.kast);
        self.headshots += u64::from(r.headshots);
        self.first_kills += usize::from(r.opening_duel == OpeningDuel::Won);
        self.first_deaths += usize::from(r.opening_duel == OpeningDuel::Lost);
        self.trade_kills += u64::from(r.trade_kills);
        self.two_kill_rounds += usize::from(r.kills == 2);
        self.three_kill_rounds += usize::from(r.kills == 3);
        self.four_kill_rounds += usize::from(r.kills == 4);
        self.five_kill_rounds += usize::from(r.kills >= 5);
        self.clutch_attempts += usize::from(r.clutch.is_some());
        self.clutch_wins += usize::from(r.clutch.as_ref().is_some_and(|c| c.won));
        Some(())
    }
}

fn project_players(
    facts: &FullFacts,
    frozen: &[PerformancePlayerRoundFact],
    direction: Direction,
) -> Result<(Vec<Value>, Vec<Value>), MaterializeError> {
    let players = &facts.combat.players;
    let ids: BTreeMap<&str, usize> = players
        .iter()
        .enumerate()
        .map(|(i, p)| (p.steam_id64.as_str(), i))
        .collect();
    let equipment: BTreeMap<_, _> = facts
        .player_rounds
        .iter()
        .map(|r| ((r.round_seq, r.player_index), r.equipment.as_ref()))
        .collect();
    let mut totals = (0..players.len())
        .map(|_| PlayerTotals::default())
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(frozen.len());
    let bad = MaterializeError::IncompletePlayerFacts;
    for r in frozen {
        let index = *ids.get(r.player_entity_key.as_str()).ok_or(bad)?;
        let sample = equipment.get(&(r.round_seq, index)).ok_or(bad)?;
        let economy = sample.map(|e| e.economy_type);
        let equipment_value = sample.map(|e| e.equipment_value);
        if equipment_value.is_some_and(|n| n < 0) {
            return Err(bad);
        }
        totals[index].add(r).ok_or(bad)?;
        let u = &r.utility;
        rows.push(json!({
            "roundSeq": r.round_seq, "steamId64": r.player_entity_key,
            "teamKey": direction.team(players[index].team), "side": r.side,
            "survived": r.survived, "kills": r.kills, "deaths": r.deaths, "assists": r.assists,
            "damage": r.damage, "headshots": r.headshots, "tradeKills": r.trade_kills,
            "tradedDeaths": r.traded_deaths, "openingDuel": r.opening_duel, "kast": r.kast,
            "economyType": economy, "equipmentValue": equipment_value, "clutch": r.clutch,
            "utility": { "flashesThrown": u.flashes_thrown,
                "enemyBlindSeconds": u.enemy_blind_seconds, "teamBlindSeconds": u.team_blind_seconds,
                "enemyBlindVictims": u.enemy_blind_victims, "flashAssists": u.flash_assists,
                "heThrows": u.he_throws, "heDamage": u.he_damage, "fireThrows": u.fire_throws,
                "fireDamage": u.fire_damage, "smokesThrown": u.smokes_thrown, "utilityKills": u.utility_kills },
        }));
    }
    let mut maps = Vec::with_capacity(players.len());
    for (p, sum) in players.iter().zip(totals) {
        if sum.rounds != facts.combat.rounds.len() {
            return Err(bad);
        }
        let mut row = serde_json::to_value(sum).map_err(|_| bad)?;
        row["steamId64"] = json!(p.steam_id64);
        row["teamKey"] = json!(direction.team(p.team));
        maps.push(row);
    }
    Ok((rows, maps))
}

fn steam(facts: &CombatFacts, index: usize) -> Result<&str, MaterializeError> {
    facts
        .players
        .get(index)
        .map(|p| p.steam_id64.as_str())
        .ok_or(MaterializeError::IncompleteEventFacts)
}

struct EventProjection {
    kills: Vec<Value>,
    objectives: Vec<Value>,
    weapons: Vec<Value>,
}

fn project_events(facts: &FullFacts) -> Result<EventProjection, MaterializeError> {
    let combat = &facts.combat;
    let bad = MaterializeError::IncompleteEventFacts;
    let mut kills = Vec::with_capacity(combat.kills.len());
    let mut raw_weapon_counts = BTreeMap::<(usize, &str), (u32, u32)>::new();
    let mut normalized_counts = BTreeMap::<(usize, &str), (u32, u32)>::new();
    let mut rich_by_index: BTreeMap<_, _> = facts
        .rich_kills
        .iter()
        .map(|row| (row.reference.index, row))
        .collect();
    if rich_by_index.len() != facts.rich_kills.len() {
        return Err(MaterializeError::IncompleteEventFacts);
    }
    let mut ordered = combat.kills.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|row| row.reference.index); // Keep source order, not DAK's analytic tick ordering.
    for k in ordered {
        let killer = k.killer_index.map(|i| steam(combat, i)).transpose()?;
        let victim = steam(combat, k.victim_index)?;
        let tick = k.reference.tick.ok_or(bad)?;
        if k.raw_weapon.trim().is_empty() {
            return Err(bad);
        }
        let rich = rich_by_index
            .remove(&k.reference.index)
            .filter(|row| row.reference == k.reference && row.weapon.raw == k.raw_weapon)
            .ok_or(bad)?;
        if k.enemy_kill {
            let player_index = k.killer_index.ok_or(bad)?;
            let raw = raw_weapon_counts
                .entry((player_index, k.raw_weapon.as_str()))
                .or_default();
            let normalized = normalized_counts
                .entry((player_index, rich.weapon.weapon.as_str()))
                .or_default();
            for row in [raw, normalized] {
                row.0 += 1;
                row.1 += u32::from(k.headshot);
            }
        }
        kills.push(json!({
            "roundSeq": k.reference.round_seq, "tick": tick, "killerSteamId64": killer,
            "victimSteamId64": victim, "weapon": k.raw_weapon, "headshot": k.headshot,
        }));
    }
    if !rich_by_index.is_empty() {
        return Err(MaterializeError::IncompleteEventFacts);
    }
    // Compare the analyzer's canonical weapon totals to its own per-kill
    // normalized identity, not to the distinct raw keys accepted by V1.
    for row in &facts.player_weapons {
        if normalized_counts.remove(&(row.player_index, row.weapon.as_str()))
            != Some((row.counts.kills, row.counts.headshot_kills))
        {
            return Err(MaterializeError::WeaponConservationFailed);
        }
    }
    if !normalized_counts.is_empty() {
        return Err(MaterializeError::WeaponConservationFailed);
    }
    // RivalHub itself validates the exact raw weapon breakdown. Keep raw keys
    // separate, even when multiple raw spellings normalize to one analyzer key.
    let weapons: Vec<_> = raw_weapon_counts
        .into_iter()
        .map(|((player_index, weapon), (kills, headshot_kills))| {
            Ok(
                json!({"steamId64": steam(combat,player_index)?, "weapon": weapon,
                "kills": kills, "headshotKills": headshot_kills}),
            )
        })
        .collect::<Result<_, MaterializeError>>()?;

    let mut objectives = Vec::new();
    let mut ordered = facts.objectives.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|row| row.reference.index);
    for objective in ordered {
        let kind = serde_json::to_value(objective.event_type).map_err(|_| bad)?;
        if !matches!(
            kind.as_str(),
            Some(
                "plant_begin"
                    | "planted"
                    | "defuse_begin"
                    | "defused"
                    | "exploded"
                    | "dropped"
                    | "picked_up"
            )
        ) {
            continue;
        }
        let tick = objective.reference.tick.ok_or(bad)?;
        objectives.push(
            json!({ "roundSeq": objective.reference.round_seq, "tick": tick,
                "type": kind, "site": objective.site,
                "actorSteamId64": objective.actor_index.map(|i| steam(combat,i)).transpose()?,
            }),
        );
    }
    Ok(EventProjection {
        kills,
        objectives,
        weapons,
    })
}
