use super::*;
use serde_json::json;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

const INTENT_ID: &str = "10000000-0000-4000-8000-000000000001";
const ACTIVE_ID: &str = "10000000-0000-4000-8000-000000000008";
const INTENT_PROOF: &str = "test-local-proof-only";
const ACCESS: &str = "rh_dak_local_synthetic_token";
const EXPIRES: &str = "2026-12-30T15:00:00.000Z";

#[derive(Default)]
pub(super) struct TestVault(RefCell<BTreeMap<(String, u8), String>>);
impl Vault for TestVault {
    fn read(&self, site: &Site, item: Item) -> Result<Option<String>, AuthError> {
        Ok(self
            .0
            .borrow()
            .get(&(site.origin().to_owned(), item as u8))
            .cloned())
    }
    fn write(&self, site: &Site, item: Item, value: &str) -> Result<(), AuthError> {
        self.0
            .borrow_mut()
            .insert((site.origin().to_owned(), item as u8), value.to_owned());
        Ok(())
    }
    fn remove(&self, site: &Site, item: Item) -> Result<(), AuthError> {
        self.0
            .borrow_mut()
            .remove(&(site.origin().to_owned(), item as u8));
        Ok(())
    }
}

pub(super) struct Request {
    pub(super) line: String,
    pub(super) headers: BTreeMap<String, String>,
    pub(super) body: Vec<u8>,
}
pub(super) type Respond = fn(&str, Request) -> (u16, &'static str, Value);

pub(super) fn site_server(steps: Vec<Respond>) -> (Site, std::thread::JoinHandle<()>) {
    site_server_with(steps)
}

pub(super) fn site_server_with<R>(steps: Vec<R>) -> (Site, std::thread::JoinHandle<()>)
where
    R: FnOnce(&str, Request) -> (u16, &'static str, Value) + Send + 'static,
{
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let site = Site::parse(&origin).unwrap();
    let worker = std::thread::spawn(move || {
        for respond in steps {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = BTreeMap::new();
            loop {
                let mut row = String::new();
                assert!(reader.read_line(&mut row).unwrap() > 0);
                if row == "\r\n" {
                    break;
                }
                let (name, value) = row.split_once(':').unwrap();
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
            let length = headers
                .get("content-length")
                .map_or(0, |n| n.parse().unwrap());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let r = Request {
                line: line.trim_end().to_owned(),
                headers,
                body,
            };
            let (status, extra_header, json) = respond(&origin, r);
            let payload = serde_json::to_vec(&json).unwrap();
            write!(stream, "HTTP/1.1 {status} R\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_header}\r\n", payload.len()).unwrap();
            stream.write_all(&payload).unwrap();
        }
    });
    (site, worker)
}

fn start(origin: &str, r: Request) -> (u16, &'static str, Value) {
    assert_eq!(r.line, "POST /api/integrations/dak/pairing/start HTTP/1.1");
    assert!(r.body.is_empty() && !r.headers.contains_key("authorization"));
    (
        201,
        "",
        json!({"pairingId":INTENT_ID,"pollToken":INTENT_PROOF,
        "authorizeUrl":format!("{origin}/integrations/dak/connect?pairingId={INTENT_ID}"),
        "expiresAt":EXPIRES}),
    )
}
fn check_poll(r: Request) {
    assert_eq!(
        r.line,
        "POST /api/integrations/dak/pairing/poll?activePairingId=1 HTTP/1.1"
    );
    assert!(!r.headers.contains_key("authorization"));
    let value: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(
        value,
        json!({"pairingId":INTENT_ID, "pollToken":INTENT_PROOF})
    );
}
fn pending(_: &str, r: Request) -> (u16, &'static str, Value) {
    check_poll(r);
    (200, "", json!({"status":"pending","expiresAt":EXPIRES}))
}
fn authorized(_: &str, r: Request) -> (u16, &'static str, Value) {
    check_poll(r);
    (
        200,
        "",
        json!({"status":"authorized","expiresAt":EXPIRES,"accessToken":ACCESS,
        "activePairingId":ACTIVE_ID}),
    )
}
fn authorized_legacy(_: &str, r: Request) -> (u16, &'static str, Value) {
    check_poll(r);
    (
        200,
        "",
        json!({"status":"authorized","expiresAt":EXPIRES,"accessToken":ACCESS}),
    )
}
fn verify_bearer(r: &Request) {
    assert_eq!(
        r.headers.get("authorization").unwrap(),
        &format!("Bearer {ACCESS}")
    );
    assert!(r.body.is_empty());
}
fn events(_: &str, r: Request) -> (u16, &'static str, Value) {
    assert_eq!(
        r.line,
        "GET /api/integrations/dak/events?seriesDisposition=1&archiveStatus=1 HTTP/1.1"
    );
    verify_bearer(&r);
    (
        200,
        "",
        serde_json::from_str(include_str!("../../tests/fixtures/directory-v1.json")).unwrap(),
    )
}
fn revoke(_: &str, r: Request) -> (u16, &'static str, Value) {
    assert_eq!(
        r.line,
        format!("DELETE /api/integrations/dak/pairings/{ACTIVE_ID} HTTP/1.1")
    );
    verify_bearer(&r);
    (200, "", json!({"revoked":true}))
}

struct Cleanup<'a, V: Vault> {
    vault: &'a V,
    site: &'a Site,
}
impl<V: Vault> Drop for Cleanup<'_, V> {
    fn drop(&mut self) {
        for item in [Item::Pending, Item::Identity, Item::Active] {
            let _ = self.vault.remove(self.site, item);
        }
    }
}

fn flow(vault: &impl Vault) {
    let (site, worker) = site_server(vec![start, pending, authorized, events, revoke]);
    let _cleanup = Cleanup { vault, site: &site };
    let wire = Wire::new(site.clone());
    let started = serde_json::to_value(start_with(&wire, vault).unwrap()).unwrap();
    assert_eq!(started["pairingId"], INTENT_ID);
    assert!(!started.to_string().contains(INTENT_PROOF));
    assert!(matches!(
        poll_with(&Wire::new(site.clone()), vault).unwrap(),
        PairingState::Pending { .. }
    ));
    assert_eq!(
        poll_with(&Wire::new(site.clone()), vault).unwrap(),
        PairingState::Authorized {
            active_pairing_id: Some(ACTIVE_ID.to_owned()),
        }
    );
    let (active, _) = bound_credential(&site, vault).unwrap();
    assert_eq!(active.pairing_id, ACTIVE_ID);
    let result = targets_with(&Wire::new(site.clone()), vault).unwrap();
    assert_eq!(result["contractVersion"], crate::evidence::DIRECTORY_SCHEMA);
    assert!(!result["events"].as_array().unwrap().is_empty());
    assert_eq!(
        revoke_with(&wire, vault).unwrap(),
        RevocationOutcome {
            revoked: true,
            local_credential_removed: true,
        }
    );
    assert!(vault.read(&site, Item::Active).unwrap().is_none());
    assert!(vault.read(&site, Item::Pending).unwrap().is_none());
    assert!(vault.read(&site, Item::Identity).unwrap().is_none());
    worker.join().unwrap();
}

#[test]
fn actual_loopback_pairing_wire_scopes_tokens_and_revokes_the_active_id() {
    flow(&TestVault::default());
}

#[test]
fn desktop_cancel_fences_inflight_response_and_only_removes_its_intent() {
    // The server receives a real poll and cancels its permit before sending
    // either a successful credential or expiry response. Use an isolated
    // in-memory vault so the user's native credentials remain untouched.
    for expired in [false, true] {
        let permit = PairingPermit::new();
        let remote_permit = permit.clone();
        type Step = Box<dyn FnOnce(&str, Request) -> (u16, &'static str, Value) + Send>;
        let steps: Vec<Step> = vec![
            Box::new(start),
            Box::new(move |origin, request| {
                remote_permit.cancel();
                if expired {
                    check_poll(request);
                    (200, "", json!({"status":"expired"}))
                } else {
                    authorized(origin, request)
                }
            }),
        ];
        let (site, server) = site_server_with(steps);
        let wire = Wire::new(site.clone());
        let vault = TestVault::default();
        let earlier = "earlier-active-token";
        let identity = serde_json::to_string(&StoredIdentity {
            pairing_id: ACTIVE_ID.into(),
            token_fingerprint: fingerprint(earlier),
        })
        .unwrap();
        vault.write(&site, Item::Active, earlier).unwrap();
        vault.write(&site, Item::Identity, &identity).unwrap();

        let started = start_with(&wire, &vault).unwrap();
        assert_eq!(started.pairing_id(), INTENT_ID);
        assert_eq!(started.expires_at(), EXPIRES);
        let pending = vault.read(&site, Item::Pending).unwrap().unwrap();
        assert_eq!(
            poll_for_with(&wire, &vault, Some((ACTIVE_ID, &permit))),
            Err(AuthError::NoPairingIntent)
        );
        cancel_pending_with(&site, &vault, ACTIVE_ID).unwrap();
        assert_eq!(
            vault.read(&site, Item::Pending).unwrap().as_deref(),
            Some(pending.as_str())
        );

        assert_eq!(
            poll_for_with(&wire, &vault, Some((INTENT_ID, &permit))),
            Err(AuthError::PairingCancelled)
        );
        assert!(!permit.is_active());
        assert_eq!(
            poll_for_with(&wire, &vault, Some((INTENT_ID, &permit))),
            Err(AuthError::PairingCancelled)
        );
        assert_eq!(
            vault.read(&site, Item::Pending).unwrap().as_deref(),
            Some(pending.as_str())
        );
        assert_eq!(
            vault.read(&site, Item::Active).unwrap().as_deref(),
            Some(earlier)
        );
        assert_eq!(
            vault.read(&site, Item::Identity).unwrap().as_deref(),
            Some(identity.as_str())
        );

        cancel_pending_with(&site, &vault, INTENT_ID).unwrap();
        cancel_pending_with(&site, &vault, INTENT_ID).unwrap();
        assert!(vault.read(&site, Item::Pending).unwrap().is_none());
        assert_eq!(bound_credential(&site, &vault).unwrap().1, earlier);
        server.join().unwrap();
    }
}

#[test]
fn old_response_still_reads_directory_without_claiming_an_active_pairing_id() {
    let (site, worker) = site_server(vec![start, authorized_legacy, events]);
    let wire = Wire::new(site.clone());
    let vault = TestVault::default();
    start_with(&wire, &vault).unwrap();
    assert_eq!(
        poll_with(&wire, &vault).unwrap(),
        PairingState::Authorized {
            active_pairing_id: None
        }
    );
    assert!(matches!(
        bound_credential(&site, &vault),
        Err(AuthError::NoPairingIdentity)
    ));
    assert!(matches!(
        revoke_with(&wire, &vault),
        Err(AuthError::NoPairingIdentity)
    ));
    targets_with(&wire, &vault).unwrap();
    worker.join().unwrap();
}

#[test]
fn forbidden_redirect_and_invalid_approval_link_never_cross_the_origin() {
    assert!(Site::parse("http://rivalhub.example").is_err());
    assert!(Site::parse("https://username:secret@rivalhub.example").is_err());
    #[cfg(not(feature = "private-candidate"))]
    assert_eq!(
        Site::parse("HTTPS://RivalHub.Example:443")
            .unwrap()
            .origin(),
        "https://rivalhub.example"
    );
    let (site, server) = site_server(vec![
        |_, _r| {
            (
                201,
                "",
                json!({"pairingId":INTENT_ID,"pollToken":INTENT_PROOF,
            "authorizeUrl":"https://other.example/integrations/dak/connect?pairingId=10000000-0000-4000-8000-000000000001",
            "expiresAt":EXPIRES}),
            )
        },
        |_, r| {
            verify_bearer(&r);
            (
                302,
                "Location: http://127.0.0.1:1/another-origin\r\n",
                Value::Null,
            )
        },
    ]);
    let wire = Wire::new(site.clone());
    let vault = TestVault::default();
    assert!(matches!(
        start_with(&wire, &vault),
        Err(AuthError::InvalidResponse)
    ));
    assert!(vault.read(&site, Item::Pending).unwrap().is_none());
    vault.write(&site, Item::Active, ACCESS).unwrap();
    assert_eq!(targets_with(&wire, &vault), Err(AuthError::Redirect));
    server.join().unwrap();
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "needs pinned public ZIP and creates only synthetic native entries for ephemeral loopback"]
fn loopback_flow_with_real_windows_credential_manager() {
    use crate::evidence::{Directory, Selection};
    use crate::job::{JobBinding, JobStore, tests::fixture_catalog};
    static FROZEN: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    const RAW: &[u8] = b"synthetic raw input; verified using only its hash";
    const MAP: &str = "10000000-0000-4000-8000-000000000004";
    const REV: &str = "fixture-revision-1";
    fn batch_directory(r: Request, ambiguous: bool) -> Value {
        assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
        verify_bearer(&r);
        let mut value: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/directory-v1.json")).unwrap();
        let maps = value["events"][0]["series"][0]["maps"]
            .as_array_mut()
            .unwrap();
        let hash = fingerprint(std::str::from_utf8(RAW).unwrap());
        maps[0]["demoSha256"] = json!(hash);
        maps[0]["importId"] = json!(ACTIVE_ID);
        maps[0]["demoStatus"] = json!("synced");
        maps[0]["hasArchive"] = json!(true);
        if ambiguous {
            let mut duplicate = maps[0].clone();
            let other = "10000000-0000-4000-8000-000000000011";
            duplicate["id"] = json!(other);
            duplicate["target"]["matchMapId"] = json!(other);
            maps.push(duplicate);
        }
        value
    }
    let (site, worker) = site_server(vec![
        start,
        pending,
        authorized,
        events,
        |_, r| (200, "", batch_directory(r, true)),
        |_, r| (200, "", batch_directory(r, false)),
        |_, r| {
            assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
            verify_bearer(&r);
            (200, "", FROZEN.get().unwrap().clone())
        },
        |_, r| {
            assert_eq!(r.line, "POST /api/integrations/dak/evidence HTTP/1.1");
            assert_eq!(r.headers["authorization"], format!("Bearer {ACCESS}"));
            let body: Value = serde_json::from_slice(&r.body).unwrap();
            (
                200,
                "",
                json!({"status":"synced","importId":ACTIVE_ID,"matchMapId":MAP,
                "demoSha256":body["source"]["demoSha256"],"issues":[]}),
            )
        },
        |_, r| {
            assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
            (503, "", json!({}))
        },
        |_, r| {
            assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
            (503, "", json!({}))
        },
        revoke,
    ]);
    let native = NativeVault::available().unwrap();
    let _cleanup = Cleanup {
        vault: &native,
        site: &site,
    };
    let binary = std::env::var_os("UPLOADER_NATIVE_CLI")
        .expect("set UPLOADER_NATIVE_CLI to the built rivalhub-uploader.exe");
    let run = |args: &[&str], exit| {
        let r = std::process::Command::new(&binary)
            .args(args)
            .args(["--site", site.origin(), "--json"])
            .output()
            .unwrap();
        assert_eq!(r.status.code(), Some(exit));
        // Compare before decoding even errors; neither token belongs to a
        // consumer-facing report.
        for secret in [INTENT_PROOF, ACCESS] {
            assert!(!String::from_utf8_lossy(&r.stdout).contains(secret));
            assert!(!String::from_utf8_lossy(&r.stderr).contains(secret));
        }
        serde_json::from_slice::<Value>(&r.stdout).unwrap()
    };
    let intent = run(&["pair", "start"], 3);
    assert_eq!(intent["pairing"]["pairingId"], INTENT_ID, "{intent}");
    assert_eq!(vault::windows_persist(&site, Item::Pending), Some(2));
    assert_eq!(run(&["pair", "poll"], 3)["pairing"]["state"], "pending");
    let authorization = run(&["pair", "poll"], 0);
    assert_eq!(authorization["pairing"]["activePairingId"], ACTIVE_ID);
    assert_eq!(vault::windows_persist(&site, Item::Active), Some(2));
    assert_eq!(vault::windows_persist(&site, Item::Identity), Some(2));
    assert_eq!(
        run(&["targets"], 0)["contractVersion"],
        crate::evidence::DIRECTORY_SCHEMA
    );

    let root = tempfile::tempdir_in(std::env::var_os("LOCALAPPDATA").unwrap()).unwrap();
    let source = root.path().join("batch raw 测试.dem");
    let list = root.path().join("local jobs.ndjson");
    std::fs::write(&source, RAW).unwrap();
    let row = json!({"action":"prepare_submit", "source":source, "mapId":MAP, "revision":REV,
        "exporter":root.path().join("unused.exe")});
    let fixture = std::path::PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
    let store = JobStore::open(root.path()).unwrap();
    let input = store.prepare_zip(&fixture).unwrap();
    let catalog = fixture_catalog(&input);
    FROZEN.set(catalog.clone()).unwrap();
    let job = store
        .freeze(
            input,
            JobBinding {
                site_origin: site.origin().into(),
                pairing_id: ACTIVE_ID.into(),
            },
            &Directory::deserialize(catalog).unwrap(),
            Selection {
                match_map_id: MAP,
                revision: REV,
            },
        )
        .unwrap();
    let frozen = json!({"action":"submit","jobId":job.id()});
    std::fs::write(&list, format!("{row}\n{row}\n{frozen}\n")).unwrap();
    let out = std::process::Command::new(&binary)
        .arg("batch")
        .arg(&list)
        .arg("--job-root")
        .arg(root.path())
        .args(["--site", site.origin(), "--isolated", "--ndjson"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let rows: Vec<Value> = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["code"], "CURRENT_TARGET_CHANGED");
    assert_eq!(rows[1]["code"], "ALREADY_SYNCED");
    assert_eq!(rows[0]["exitCode"], 3);
    assert_eq!(rows[1]["exitCode"], 0);
    assert_eq!(rows[2]["exitCode"], 4);
    assert_eq!(rows[2]["jobId"], job.id());
    assert_eq!(rows[2]["evidence"]["phase"], "received");
    assert_eq!(rows[2]["nextAction"], "resume");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(ACCESS));
    assert!(!String::from_utf8_lossy(&out.stderr).contains(ACCESS));

    let resume = std::process::Command::new(&binary)
        .args(["resume", job.id(), "--job-root"])
        .arg(root.path())
        .args(["--site", site.origin(), "--isolated", "--json"])
        .output()
        .unwrap();
    assert_eq!(resume.status.code(), Some(4), "{resume:?}");
    let pending: Value = serde_json::from_slice(&resume.stdout).unwrap();
    assert_eq!(pending["jobId"], job.id());
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["evidence"]["phase"], "received");
    assert_eq!(pending["archive"]["phase"], "not_started");
    assert_eq!(pending["nextAction"], "resume");
    assert_eq!(run(&["pair", "revoke"], 0)["revoked"], true);
    assert!(native.read(&site, Item::Active).unwrap().is_none());
    assert!(native.read(&site, Item::Pending).unwrap().is_none());
    assert!(native.read(&site, Item::Identity).unwrap().is_none());
    worker.join().unwrap();
}

#[test]
fn expired_intent_and_replaced_legacy_token_do_not_destroy_unrelated_authorization() {
    let (site, worker) = site_server(vec![
        start,
        |_, r| {
            check_poll(r);
            (200, "", json!({"status":"expired","expiresAt":EXPIRES}))
        },
        events,
    ]);
    let wire = Wire::new(site.clone());
    let vault = TestVault::default();
    vault.write(&site, Item::Active, ACCESS).unwrap();
    start_with(&wire, &vault).unwrap();
    assert_eq!(poll_with(&wire, &vault).unwrap(), PairingState::Expired);
    assert!(vault.read(&site, Item::Pending).unwrap().is_none());
    targets_with(&wire, &vault).unwrap();
    worker.join().unwrap();

    let fake_old_binding = StoredIdentity {
        pairing_id: ACTIVE_ID.into(),
        token_fingerprint: fingerprint("previous-token"),
    };
    vault
        .write(
            &site,
            Item::Identity,
            &serde_json::to_string(&fake_old_binding).unwrap(),
        )
        .unwrap();
    assert!(matches!(
        bound_credential(&site, &vault),
        Err(AuthError::NoPairingIdentity)
    ));
}

#[test]
fn desktop_legacy_authorization_without_active_id_keeps_previous_valid_binding() {
    let (site, worker) = site_server(vec![start, authorized_legacy]);
    let wire = Wire::new(site.clone());
    let vault = TestVault::default();
    let earlier = "earlier-active-token";
    let identity = serde_json::to_string(&StoredIdentity {
        pairing_id: ACTIVE_ID.into(),
        token_fingerprint: fingerprint(earlier),
    })
    .unwrap();
    vault.write(&site, Item::Active, earlier).unwrap();
    vault.write(&site, Item::Identity, &identity).unwrap();
    start_with(&wire, &vault).unwrap();
    let pending = vault.read(&site, Item::Pending).unwrap().unwrap();

    assert_eq!(
        poll_for_with(&wire, &vault, Some((INTENT_ID, &PairingPermit::new()))),
        Err(AuthError::NoPairingIdentity)
    );
    assert_eq!(
        vault.read(&site, Item::Active).unwrap().as_deref(),
        Some(earlier)
    );
    assert_eq!(
        vault.read(&site, Item::Identity).unwrap().as_deref(),
        Some(identity.as_str())
    );
    assert_eq!(
        vault.read(&site, Item::Pending).unwrap().as_deref(),
        Some(pending.as_str())
    );
    assert_eq!(bound_credential(&site, &vault).unwrap().1, earlier);
    worker.join().unwrap();
}
