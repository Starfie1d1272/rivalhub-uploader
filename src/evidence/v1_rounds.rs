//! Historical V1 slot-specific aggregations over trusted round facts.
use super::Direction;
use cs2_demo_analysis::{
    input::{Economy, RoundObservation, Side, Team},
    stats::{ManAdvantageCounts, TeamManAdvantage},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default, Serialize)]
struct Count {
    opportunities: usize,
    wins: usize,
}
impl Count {
    fn add(&mut self, won: bool) {
        self.opportunities += 1;
        self.wins += usize::from(won);
    }
}

#[derive(Default)]
struct TeamCounts {
    t: Count,
    ct: Count,
    pistol: Count,
    conversion: Count,
    round_break: Count,
    upset: Count,
}

pub(super) struct RoundProjection {
    pub source: Vec<Value>,
    pub matrix: Vec<Value>,
    pub conversions: Vec<Value>,
    pub team_maps: Vec<Value>,
}

fn rank(economy: Economy) -> Option<usize> {
    match economy {
        Economy::Pistol => None,
        Economy::Eco => Some(0),
        Economy::Semi => Some(1),
        Economy::Force => Some(2),
        Economy::Full => Some(3),
    }
}

fn advantages(from: &ManAdvantageCounts) -> Vec<Value> {
    [
        ("5v4", from.five_v_four),
        ("4v5", from.four_v_five),
        ("5v3", from.five_v_three),
        ("3v5", from.three_v_five),
    ]
    .into_iter()
    .map(|(key, count)| {
        json!({
            "advantage": key, "opportunities": count.opportunities, "wins": count.wins,
        })
    })
    .collect()
}

pub(super) fn project(
    observed: &[RoundObservation],
    direction: Direction,
    man: &TeamManAdvantage,
) -> Option<RoundProjection> {
    let mut rounds = Vec::with_capacity(observed.len());
    let mut cells = BTreeMap::<(usize, usize), Count>::new();
    let mut teams = [TeamCounts::default(), TeamCounts::default()];
    let team_order = [Team::A, Team::B];
    let economy_order = [Economy::Eco, Economy::Semi, Economy::Force, Economy::Full];
    let economy_names = ["eco", "semi", "force", "full"];
    for (i, row) in observed.iter().enumerate() {
        let sides = direction.slots([row.team_a_side, row.team_b_side]);
        let scores = direction.slots([row.team_a_score_before, row.team_b_score_before]);
        let economy = direction.slots([row.team_a_economy?, row.team_b_economy?]);
        let winner = direction.team(row.winner);
        let end_reason = row.end_reason.as_deref().filter(|r| !r.trim().is_empty())?;
        rounds.push(json!({
            "roundSeq": i+1, "sourceRoundNumber": row.source_round_number,
            "phase": if row.source_round_number <= 24 { "regulation" } else { "overtime" },
            "startTick": row.start_tick, "freezeEndTick": row.freeze_end_tick, "endTick": row.result_tick,
            "teamASide": sides[0], "teamBSide": sides[1],
            "teamAScoreBefore": scores[0], "teamBScoreBefore": scores[1],
            "teamAEconomy": economy[0], "teamBEconomy": economy[1],
            "winnerTeamKey": winner, "winnerSide": row.winner_side, "endReason": end_reason,
        }));
        for team in team_order {
            let o = team.index();
            let won = team == winner;
            match sides[o] {
                Side::T => teams[o].t.add(won),
                Side::Ct => teams[o].ct.add(won),
            };
            if matches!(economy[o], Economy::Eco | Economy::Semi) && economy[1 - o] == Economy::Full
            {
                teams[o].upset.add(won);
            }
        }
        if economy == [Economy::Pistol, Economy::Pistol] {
            let w = winner.index();
            teams[w].pistol.add(true);
            teams[1 - w].pistol.add(false);
            if let Some(next) = observed
                .get(i + 1)
                .filter(|n| n.source_round_number == row.source_round_number + 1)
            {
                let converted = direction.team(next.winner) == winner;
                teams[w].conversion.add(converted);
                teams[1 - w].round_break.add(!converted);
            }
        }
        if let (Some(a), Some(b)) = (rank(economy[0]), rank(economy[1])) {
            let (low, high, low_team) = if a <= b {
                (a, b, Team::A)
            } else {
                (b, a, Team::B)
            };
            cells
                .entry((low, high))
                .or_default()
                .add(winner == low_team);
        }
    }
    // The V1 receiver requires at least one cell, so a source without any
    // non-pistol economy rows cannot be represented by inventing a zero cell.
    if cells.is_empty() {
        return None;
    }
    let mut cells = cells.into_iter().collect::<Vec<_>>();
    cells.sort_by_key(|((a, b), count)| {
        (
            std::cmp::Reverse(count.opportunities),
            economy_names[*a],
            economy_names[*b],
        )
    });
    let matrix = cells
        .into_iter()
        .map(|((a, b), counts)| {
            json!({
                "lowEconomy": economy_order[a], "highEconomy": economy_order[b],
                "rounds": counts.opportunities, "lowEconomyWins": counts.wins,
            })
        })
        .collect();
    let man = direction.slots([&man.team_a, &man.team_b]);
    let conversions = team_order
        .into_iter()
        .map(|team| {
            let counter = &teams[team.index()];
            json!({
                "teamKey": team, "pistol": counter.pistol, "ecoSemiUpset": counter.upset,
                "round2": {"conversion": counter.conversion, "break": counter.round_break},
                "manAdvantage": advantages(man[team.index()]),
            })
        })
        .collect();
    let team_maps = team_order.into_iter().map(|team| {
        let counter = &teams[team.index()];
        json!({
            "teamKey": team, "rounds": observed.len(), "roundWins": counter.t.wins + counter.ct.wins,
            "tRounds": counter.t.opportunities, "tWins": counter.t.wins,
            "ctRounds": counter.ct.opportunities, "ctWins": counter.ct.wins,
        })
    }).collect();
    Some(RoundProjection {
        source: rounds,
        matrix,
        conversions,
        team_maps,
    })
}
