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
