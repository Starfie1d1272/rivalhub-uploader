use super::*;
use cs2_demo_analysis::input::{PlayerObservation, Team};
use serde_json::{Value, json};

fn site() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/directory-v1.json")).unwrap()
}

fn observed(snapshot: &Value) -> ObservedMap {
    let home = &snapshot["events"][0]["series"][0]["maps"][0];
    let players = home["lineup"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| PlayerObservation {
            steam_id64: p["steamId64"].as_str().unwrap().into(),
            name: "same nickname".into(),
            team: if p["entryId"] == home["target"]["entryAId"] {
                Team::A
            } else {
                Team::B
            },
        })
        .collect();
    ObservedMap {
        map_name: "de_ancient".into(),
        score: [13, 9],
        declared_demo_sha256: Some("ab".repeat(32)),
        players,
        played_utc_day: None,
    }
}

fn plan_with(snapshot: Value, demo: &ObservedMap, fixed: Option<Selection<'_>>) -> Plan {
    plan(demo, &serde_json::from_value(snapshot).unwrap(), fixed)
}

#[test]
fn site_fixture_exact_participants_and_reversed_demo_keep_website_identity() {
    let snapshot = site();
    let mut demo = observed(&snapshot);
    let direct = plan_with(snapshot.clone(), &demo, None);
    assert_eq!(direct.disposition, Disposition::Selected);
    assert_eq!(direct.candidates.len(), 1); // Website fixture includes a forfeit.
    let home = &direct.candidates[0];
    assert_eq!(home.direction, Some(Direction::Direct));
    assert_eq!(home.starter_overlap, 10);
    assert_eq!(home.target.evidence_revision, "fixture-revision-1");
    assert!(home.has_archive.is_none());
    assert!(
        serde_json::to_value(&home.target)
            .unwrap()
            .get("stageRunId")
            .is_none()
    );

    for player in &mut demo.players {
        player.team = Direction::Reversed.team(player.team);
    }
    demo.score = Direction::Reversed.slots(demo.score);
    let reversed = plan_with(snapshot, &demo, None);
    assert_eq!(reversed.disposition, Disposition::Selected);
    assert_eq!(reversed.candidates[0].direction, Some(Direction::Reversed));
    assert_eq!(reversed.candidates[0].target, home.target);
    assert_eq!(
        serde_json::to_value(&reversed.candidates[0].participants).unwrap(),
        serde_json::to_value(&home.participants).unwrap()
    );
}

#[test]
fn no_cross_event_resolution_or_fallback_for_known_wrong_pair() {
    let mut snapshot = site();
    let demo = observed(&snapshot);
    let mut other = snapshot["events"][0].clone();
    let other_season = "10000000-0000-4000-8000-000000000091";
    let other_match = "10000000-0000-4000-8000-000000000092";
    let other_map = "10000000-0000-4000-8000-000000000093";
    let other_entry = "10000000-0000-4000-8000-000000000094";
    other["seasonId"] = json!(other_season);
    let s = &mut other["series"][0];
    s["id"] = json!(other_match);
    s["entryAId"] = json!(other_entry);
    let map = &mut s["maps"][0];
    map["id"] = json!(other_map);
    map["target"]["seasonId"] = json!(other_season);
    map["target"]["matchId"] = json!(other_match);
    map["target"]["matchMapId"] = json!(other_map);
    map["target"]["entryAId"] = json!(other_entry);
    snapshot["events"].as_array_mut().unwrap().insert(0, other);

    let all = plan_with(snapshot.clone(), &demo, None);
    assert_eq!(all.disposition, Disposition::Selected);
    let wrong = all
        .candidates
        .iter()
        .find(|c| c.target.match_map_id == other_map)
        .unwrap();
    assert!(wrong.score_matches && wrong.conflict);
    assert!(wrong.direction.is_none());
    let fixed = Selection {
        match_map_id: other_map,
        revision: "fixture-revision-1",
    };
    assert_eq!(
        plan_with(snapshot, &demo, Some(fixed)).disposition,
        Disposition::ConflictingTarget
    );
}

#[test]
fn incomplete_or_conflicting_official_starters_need_review() {
    let mut snapshot = site();
    let demo = observed(&snapshot);
    let original = snapshot["events"][0]["series"][0]["maps"][0]["lineup"][0].clone();
    snapshot["events"][0]["series"][0]["maps"][0]["lineup"][0]["isStarter"] = json!(false);
    let result = plan_with(snapshot.clone(), &demo, None);
    assert_eq!(result.disposition, Disposition::NeedsReview);
    assert_eq!(
        result.candidates[0].participants[0].resolution,
        Resolution::Unresolved
    );
    snapshot["events"][0]["series"][0]["maps"][0]["lineup"][0] = original;
    snapshot["events"][0]["series"][0]["maps"][0]["lineup"][0]["userId"] =
        json!("20000000-0000-4000-8000-000000000099");
    let result = plan_with(snapshot, &demo, None);
    assert_eq!(result.disposition, Disposition::ConflictingTarget);
    assert_eq!(
        result.candidates[0].participants[0].resolution,
        Resolution::Conflict
    );
}

#[test]
fn hash_priority_requires_a_real_target_and_no_implicit_choice() {
    let mut snapshot = site();
    let demo = observed(&snapshot);
    let maps = snapshot["events"][0]["series"][0]["maps"]
        .as_array_mut()
        .unwrap();
    maps[0]["demoSha256"] = json!(demo.declared_demo_sha256);
    maps[0]["importId"] = json!("10000000-0000-4000-8000-000000000099");
    let first_id = maps[0]["id"].as_str().unwrap().to_owned();
    let mut second = maps[0].clone();
    second["id"] = json!("10000000-0000-4000-8000-000000000098");
    second["target"]["matchMapId"] = second["id"].clone();
    second["order"] = json!(2);
    second["target"]["mapOrder"] = json!(2);
    maps.push(second);
    assert_eq!(
        plan_with(snapshot.clone(), &demo, None).disposition,
        Disposition::NeedsSelection
    );
    let stale = Selection {
        match_map_id: &first_id,
        revision: "old-rev",
    };
    assert_eq!(
        plan_with(snapshot.clone(), &demo, Some(stale)).disposition,
        Disposition::StaleRevision
    );
    let fixed = Selection {
        match_map_id: &first_id,
        revision: "fixture-revision-1",
    };
    let result = plan_with(snapshot.clone(), &demo, Some(fixed));
    assert_eq!(result.disposition, Disposition::Existing);
    assert_eq!(
        result.selected_match_map_id.as_deref(),
        Some(first_id.as_str())
    );
    assert_eq!(
        result
            .candidates
            .iter()
            .find(|c| c.target.match_map_id == first_id)
            .unwrap()
            .has_archive,
        None
    );

    snapshot["events"][0]["series"][0]["maps"][0]["target"]["expectedMapName"] = json!("de_nuke");
    let fixed = Selection {
        match_map_id: &first_id,
        revision: "fixture-revision-1",
    };
    assert_eq!(
        plan_with(snapshot, &demo, Some(fixed)).disposition,
        Disposition::NotFound
    );
}

#[test]
fn completed_first_map_in_ongoing_best_of_three_uses_gameplay_alias() {
    let mut snapshot = site();
    let season = &mut snapshot["events"][0];
    let series = &mut season["series"][0];
    series["format"] = json!("bo3");
    series["status"] = json!("in_progress");
    series["completedAt"] = Value::Null;
    series["maps"][0]["lineup"][0]["steamId64"] = json!("76561198000000098");
    let demo = observed(&snapshot);
    let result = plan_with(snapshot.clone(), &demo, None);
    assert_eq!(result.disposition, Disposition::Selected);
    let row = &result.candidates[0].participants[0];
    assert_eq!(row.steam_id64, "76561198000000098");
    assert!(
        matches!(&row.resolution, Resolution::Matched { user_id, event_roster_member_id, .. }
        if user_id == "20000000-0000-4000-8000-000000000001"
        && event_roster_member_id == "30000000-0000-4000-8000-000000000001")
    );
    assert_ne!(
        snapshot["events"][0]["teams"][0]["players"][0]["steamId64"],
        row.steam_id64
    );

    // Distinct observed/gameplay accounts cannot bind to the same site user.
    let season = &mut snapshot["events"][0];
    let first_user = season["teams"][0]["players"][0]["userId"].clone();
    season["teams"][0]["players"][1]["userId"] = first_user.clone();
    season["series"][0]["maps"][0]["lineup"][1]["userId"] = first_user;
    let result = plan_with(snapshot, &demo, None);
    assert_eq!(result.disposition, Disposition::ConflictingTarget);
    assert_eq!(
        result.candidates[0].participants[0].resolution,
        Resolution::Conflict
    );
    assert_eq!(
        result.candidates[0].participants[1].resolution,
        Resolution::Conflict
    );
}

#[test]
fn duplicate_id_remains_conflicting_even_if_one_row_fails_candidate_filters() {
    let mut snapshot = site();
    let demo = observed(&snapshot);
    let mut malformed = snapshot["events"][0]["series"][0]["maps"][0].clone();
    malformed["target"]["expectedMapName"] = json!("de_mirage");
    snapshot["events"][0]["series"][0]["maps"]
        .as_array_mut()
        .unwrap()
        .push(malformed);
    let result = plan_with(snapshot, &demo, None);
    assert_eq!(result.candidates.len(), 1);
    assert_eq!(result.disposition, Disposition::ConflictingTarget);
}

#[test]
fn later_series_forfeit_does_not_disqualify_a_real_completed_map() {
    let mut snapshot = site();
    let demo = observed(&snapshot);
    snapshot["events"][0]["series"][0]["isForfeit"] = json!(true);
    assert_eq!(
        plan_with(snapshot.clone(), &demo, None).disposition,
        Disposition::Selected
    );
    snapshot["events"][0]["series"][0]["maps"][0]["completedAt"] = Value::Null;
    assert_eq!(
        plan_with(snapshot.clone(), &demo, None).disposition,
        Disposition::NeedsReview
    );
    snapshot["events"][0]["series"][0]["status"] = json!("cancelled");
    assert_eq!(
        plan_with(snapshot, &demo, None).disposition,
        Disposition::NotFound
    );
}
