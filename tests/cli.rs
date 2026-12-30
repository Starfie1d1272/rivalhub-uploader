use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEMP_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let tag = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let id = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rhu-{}-{tag}-{id}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli(args: &[&OsStr], exit: i32) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_rivalhub-uploader"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    assert!(output.stderr.is_empty());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["resultSchema"], "rivalhub-uploader-result/1");
    result
}

#[test]
fn offline_input_failures_are_structured() {
    let dir = Temp::new();
    let bad = dir.0.join("损坏 的比赛.zip");
    let bad_path = bad.as_os_str();
    let inspect = OsStr::new("inspect");
    let analyze = OsStr::new("analyze");
    let json_flag = OsStr::new("--json");

    let schema = cli(&[OsStr::new("schema")], 0);
    assert_eq!(schema["input"]["dem"]["archiveMode"], "research");
    assert_eq!(schema["input"]["dem"]["compressionLevel"], 3);
    let limit = schema["input"]["maxBytes"].as_u64().unwrap();
    assert!(limit > 10 * 1024 * 1024);
    assert_eq!(
        cli(&[OsStr::new("version"), json_flag], 0)["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(cli(&[inspect], 2)["code"], "INVALID_ARGUMENT");
    assert_eq!(
        cli(&[inspect, dir.0.as_os_str()], 2)["code"],
        "INPUT_NOT_A_FILE"
    );
    let missing = cli(&[inspect, bad_path, json_flag], 2);
    assert_eq!(missing["code"], "INPUT_UNAVAILABLE");
    assert!(!missing.to_string().contains("损坏"));

    fs::write(&bad, b"not a CS2DF ZIP").unwrap();
    let rejected = cli(&[analyze, bad_path, json_flag], 2);
    assert_eq!(rejected["report"]["status"], "blocked");
    assert_eq!(rejected["report"]["issues"][0]["code"], "INPUT_UNAVAILABLE");

    fs::File::options()
        .write(true)
        .open(&bad)
        .unwrap()
        .set_len(limit + 1)
        .unwrap();
    assert_eq!(cli(&[inspect, bad_path], 2)["code"], "INPUT_TOO_LARGE");
}

#[test]
#[ignore = "supply the pinned public file in UPLOADER_PUBLIC_FIXTURE"]
fn public_map_at_unicode_path() {
    let dir = Temp::new();
    let zip = dir.0.join("第一张 古堡.zip");
    fs::copy(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap(), &zip).unwrap();
    let p = zip.as_os_str();
    let result = cli(&[OsStr::new("inspect"), p, OsStr::new("--json")], 0);
    assert_eq!(result["report"]["mapName"], "de_ancient");
    let result = cli(&[OsStr::new("analyze"), p], 0);
    assert_eq!(result["status"], "ok");
    let report = &result["report"];
    assert_eq!(report["resultSchema"], "cs2dak-analysis/1");
    assert_eq!(
        report["streams"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|stream| stream["state"] == "loaded")
            .count(),
        11
    );
    assert_eq!(
        report["provenance"]["archiveSha256"],
        "f08227f253fab13466e6f91c83cda5f7578d7313c7936519d6111b6767ae49be"
    );
    let combat = cli(
        &[
            OsStr::new("analyze"),
            p,
            OsStr::new("--request"),
            OsStr::new("combat"),
        ],
        0,
    );
    assert_eq!(combat["status"], "partial");
    assert!(combat["report"].get("facts").is_none());
}

#[test]
#[ignore = "supply the pinned public file in UPLOADER_PUBLIC_FIXTURE"]
fn plan_a_real_public_map_against_an_offline_directory() {
    let dir = Temp::new();
    let zip = dir.0.join("鍙ゅ牎 瀵瑰眬.zip");
    fs::copy(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap(), &zip).unwrap();
    let p = zip.as_os_str();
    let combat = cli(
        &[
            OsStr::new("analyze"),
            p,
            OsStr::new("--request"),
            OsStr::new("combat"),
        ],
        0,
    );
    let facts = &combat["report"]["combat"];
    let score_a = facts["match"]["teamAScore"].as_u64().unwrap();
    let score_b = facts["match"]["teamBScore"].as_u64().unwrap();
    assert_eq!(score_a.abs_diff(score_b), 3);
    assert_eq!(score_a + score_b, 23);

    let mut catalog: Value =
        serde_json::from_str(include_str!("fixtures/directory-v1.json")).unwrap();
    let event = &mut catalog["events"][0];
    let mut lineup = Vec::new();
    for (team_index, website_team) in ["teamB", "teamA"].into_iter().enumerate() {
        let team = &mut event["teams"][team_index];
        let obs = facts["players"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["team"] == website_team);
        for (member, observed) in team["players"].as_array_mut().unwrap().iter_mut().zip(obs) {
            member["steamId64"] = observed["steamId64"].clone();
            lineup.push(member.clone());
        }
    }
    let official = &mut event["series"][0]["maps"][0];
    let map_id = official["id"].as_str().unwrap().to_owned();
    official["scoreA"] = serde_json::json!(score_b);
    official["scoreB"] = serde_json::json!(score_a);
    official["lineup"] = serde_json::json!(lineup);
    let path = dir.0.join("鏈湴 鐩綍.json");
    fs::write(&path, serde_json::to_vec(&catalog).unwrap()).unwrap();

    let args = [
        OsStr::new("plan"),
        p,
        OsStr::new("--directory"),
        path.as_os_str(),
    ];
    let result = cli(&args, 0);
    assert_eq!(result["report"]["disposition"], "selected");
    assert_eq!(result["report"]["selectedMatchMapId"], map_id);
    assert_eq!(result["report"]["candidates"][0]["direction"], "reversed");
    assert_eq!(result["report"]["candidates"][0]["starterOverlap"], 10);

    let stale = [
        args.as_slice(),
        &[
            OsStr::new("--map-id"),
            OsStr::new(&map_id),
            OsStr::new("--revision"),
            OsStr::new("stale"),
        ],
    ]
    .concat();
    assert_eq!(cli(&stale, 3)["report"]["disposition"], "stale_revision");

    let mut prepared = stale;
    prepared[0] = OsStr::new("evidence");
    assert_eq!(cli(&prepared, 3)["code"], "TARGET_NEEDS_REVIEW");
    *prepared.last_mut().unwrap() = OsStr::new("fixture-revision-1");
    let evidence = cli(&prepared, 0);
    let again = cli(&prepared, 0);
    assert_eq!(evidence["requestDigest"], again["requestDigest"]);
    assert_eq!(
        evidence["idempotencyKey"],
        format!(
            "dak:{map_id}:{}",
            evidence["requestDigest"].as_str().unwrap()
        )
    );
    let payload = &evidence["payload"];
    assert_eq!(
        payload["contract"]["contractVersion"],
        "rivalhub-demo-evidence/1"
    );
    assert_eq!(payload["source"]["generatedAt"], "2026-06-20T13:56:34.191Z");
    assert_eq!(payload["source"]["exporterVersion"], "cs2df/3.0.4");
    assert_eq!(payload["source"]["parserVersion"], "demoparser2/0.41.3");
    assert_eq!(
        payload["sourceFacts"]["rounds"].as_array().unwrap().len(),
        23
    );
    assert_eq!(
        payload["semanticFacts"]["playerRounds"]
            .as_array()
            .unwrap()
            .len(),
        230
    );
    assert_eq!(payload["summaries"]["teamMaps"][0]["roundWins"], score_b);
    assert_eq!(payload["summaries"]["teamMaps"][1]["roundWins"], score_a);
    assert_eq!(
        payload["participants"][0]["observedTeamKey"],
        if facts["players"][0]["team"] == "teamA" {
            "teamB"
        } else {
            "teamA"
        }
    );

    // The external validator consumes the same CLI result during integration
    // qualification, with fixtures stored only in a task-local directory.
    if let Some(path) = std::env::var_os("UPLOADER_V1_RESULT") {
        fs::write(path, serde_json::to_vec(&evidence).unwrap()).unwrap();
    }

    // The actual native job entry point consumes the same full V1 facts and
    // survives a fresh CLI invocation after the original input is removed.
    #[cfg(windows)]
    let jobs = tempfile::tempdir_in(std::env::var_os("LOCALAPPDATA").unwrap()).unwrap();
    #[cfg(not(windows))]
    let jobs = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .unwrap();
    let job_input = dir.0.join("job input.zip");
    fs::copy(&zip, &job_input).unwrap();
    let result = cli(
        &[
            OsStr::new("prepare"),
            job_input.as_os_str(),
            OsStr::new("--directory"),
            path.as_os_str(),
            OsStr::new("--map-id"),
            OsStr::new(&map_id),
            OsStr::new("--revision"),
            OsStr::new("fixture-revision-1"),
            OsStr::new("--job-root"),
            jobs.path().as_os_str(),
            OsStr::new("--origin"),
            OsStr::new("https://example.invalid"),
            OsStr::new("--active-pairing-id"),
            OsStr::new("11111111-1111-4111-8111-111111111111"),
        ],
        0,
    );
    assert_eq!(result["jobState"], "prepared");
    assert_eq!(result["requestDigest"], evidence["requestDigest"]);
    assert_eq!(result["idempotencyKey"], evidence["idempotencyKey"]);
    fs::remove_file(job_input).unwrap();
    let id = result["jobId"].as_str().unwrap();
    for command in ["status", "resume"] {
        let reopened = cli(
            &[
                OsStr::new(command),
                OsStr::new(id),
                OsStr::new("--job-root"),
                jobs.path().as_os_str(),
            ],
            0,
        );
        assert_eq!(reopened["jobId"], id);
        assert_eq!(reopened["requestDigest"], result["requestDigest"]);
        assert_eq!(reopened["archiveSha256"], result["archiveSha256"]);
    }
    let blocked = cli(
        &[
            OsStr::new("submit"),
            OsStr::new(id),
            OsStr::new("--job-root"),
            jobs.path().as_os_str(),
            OsStr::new("--site"),
            OsStr::new("https://example.invalid"),
            OsStr::new("--isolated"),
        ],
        2,
    );
    assert_eq!(blocked["code"], "MUTATION_REQUIRES_ISOLATED_SITE");
    let offline = cli(
        &[
            OsStr::new("status"),
            OsStr::new(id),
            OsStr::new("--job-root"),
            jobs.path().as_os_str(),
        ],
        0,
    );
    assert_eq!(offline["nextAction"], "submit");
    assert_eq!(offline["evidence"]["phase"], "prepared");
    let job_path = jobs.path().join(id);
    let request: Value =
        serde_json::from_slice(&fs::read(job_path.join("request.json")).unwrap()).unwrap();
    assert_eq!(&request, payload);
    assert_eq!(fs::read_dir(job_path).unwrap().count(), 3);

    // Alter exact source spellings only; retain the same observed enemy kills
    // and source rows. Each raw key must remain distinct despite DAK folding
    // them into one canonical weapon for the conservation cross-check.
    let aliased = dir.0.join("鍙ゅ牎 姝﹀櫒鍒悕.zip");
    rewrite_weapon_alias_fixture(&zip, &aliased, &facts["players"]);
    prepared[1] = aliased.as_os_str();
    let result = cli(&prepared, 0);
    for weapon in ["weapon_ak47", "AK47", "  weapon_AK47  "] {
        assert_eq!(
            result["payload"]["sourceFacts"]["kills"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|k| k["weapon"] == weapon)
                .count(),
            1
        );
        let summaries = result["payload"]["summaries"]["playerWeapons"]
            .as_array()
            .unwrap();
        assert_eq!(
            summaries
                .iter()
                .filter(|w| w["weapon"] == weapon && w["kills"] == 1)
                .count(),
            1
        );
    }
    if let Some(path) = std::env::var_os("UPLOADER_V1_ALIAS_RESULT") {
        fs::write(path, serde_json::to_vec(&result).unwrap()).unwrap();
    }
}

fn rewrite_weapon_alias_fixture(source: &std::path::Path, dest: &std::path::Path, players: &Value) {
    use std::io::{Read, Write};
    let mut input = zip::ZipArchive::new(fs::File::open(source).unwrap()).unwrap();
    let mut out = zip::ZipWriter::new(fs::File::create(dest).unwrap());
    for index in 0..input.len() {
        let mut entry = input.by_index(index).unwrap();
        if entry.name().unwrap() != "kills.json" {
            out.raw_copy_file(entry).unwrap();
            continue;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        let mut rows: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        let targets = rows
            .iter_mut()
            .filter(|row| {
                row["weapon"] == "ak47"
                    && row["killerIndex"]
                        .as_u64()
                        .zip(row["victimIndex"].as_u64())
                        .is_some_and(|(k, v)| {
                            players[k as usize]["team"] != players[v as usize]["team"]
                        })
            })
            .take(3)
            .collect::<Vec<_>>();
        assert_eq!(targets.len(), 3);
        for (row, spelling) in targets
            .into_iter()
            .zip(["weapon_ak47", "AK47", "  weapon_AK47  "])
        {
            row["weapon"] = serde_json::json!(spelling);
        }
        out.start_file("kills.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        out.write_all(&serde_json::to_vec(&rows).unwrap()).unwrap();
    }
    out.finish().unwrap();
}

fn batch_root() -> tempfile::TempDir {
    #[cfg(windows)]
    {
        tempfile::tempdir_in(std::env::var_os("LOCALAPPDATA").unwrap()).unwrap()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        tmp
    }
}

#[test]
fn batch_ndjson_keeps_row_failures_in_order_after_an_oversized_line() {
    use std::io::Write;
    let tmp = Temp::new();
    let list = tmp.0.join("batch 测试.ndjson");
    let root = batch_root();
    let mut file = fs::File::create(&list).unwrap();
    writeln!(file, "{}", "x".repeat(32 * 1024 + 1)).unwrap();
    writeln!(
        file,
        "{{\"action\":\"prepare_submit\",\"source\":\"not-used.zip\"}}"
    )
    .unwrap();
    write!(file, "{{\"action\":\"submit\",\"jobId\":\"invalid\"}}").unwrap();
    drop(file);
    let output = Command::new(env!("CARGO_BIN_EXE_rivalhub-uploader"))
        .arg("batch")
        .arg(&list)
        .arg("--job-root")
        .arg(root.path())
        .args(["--site", "http://127.0.0.1:1", "--isolated", "--ndjson"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (i, expected) in [
        "BATCH_ROW_TOO_LARGE",
        "BATCH_INVALID_ROW",
        "BATCH_INVALID_ROW",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(rows[i]["resultSchema"], "rivalhub-uploader-result/1");
        assert_eq!(rows[i]["line"], i + 1);
        assert_eq!(rows[i]["code"], expected);
    }
    assert!(!String::from_utf8_lossy(&output.stdout).contains("not-used"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("processing line 3"));
}

#[cfg(unix)]
#[test]
fn sigint_stops_the_native_batch_with_exit_130_and_json_results() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::Stdio,
    };
    let tmp = Temp::new();
    let list = tmp.0.join("jobs.ndjson");
    let mut file = fs::File::create(&list).unwrap();
    // With stdout piped and not yet read, the child can't finish this batch
    // before the test signals it. No network or credentials are used.
    file.write_all(&b"{}\n".repeat(50_000)).unwrap();
    drop(file);
    let root = batch_root();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rivalhub-uploader"))
        .arg("batch")
        .arg(&list)
        .arg("--job-root")
        .arg(root.path())
        .args(["--site", "http://127.0.0.1:1", "--isolated", "--ndjson"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut progress = String::new();
    stderr.read_line(&mut progress).unwrap();
    assert!(progress.contains("processing line 1"));
    assert!(
        Command::new("kill")
            .args(["-s", "INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let drain =
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()).unwrap());
    let output = child.wait_with_output().unwrap();
    drain.join().unwrap();
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(rows.len() < 50_000);
    assert_eq!(rows.last().unwrap()["code"], "CANCELLED");
}
