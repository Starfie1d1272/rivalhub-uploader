use super::*;
use crate::{
    auth::{
        StoredIdentity,
        tests::{Request, TestVault, site_server},
        vault::Item,
    },
    evidence::{Target, prepare_request},
};
use serde_json::{Value, json};

const ACTIVE: &str = "10000000-0000-4000-8000-000000000008";
const MAP: &str = "10000000-0000-4000-8000-000000000004";
const IMPORT: &str = "10000000-0000-4000-8000-000000000099";
const REVISION: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const BEARER: &str = "local-mutation-synthetic-bearer";
// Seed a persisted timestamp older than the recovery window, without
// setting the host clock or depending on filesystem timestamps.
fn expire_job(root: &std::path::Path, id: &str) {
    let path = root.join(id).join("state.json");
    let mut state: crate::job::state::JobState =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(state.unresolved_since_unix.is_some());
    state.unresolved_since_unix = Some(1);
    std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
}

const FIXTURE_ZIP: &[u8] =
    b"PK\x03\x04only mock bytes; validated ZIP supplied by the durable integration";

fn source_hash() -> String {
    "a4".repeat(32)
}

fn frozen_request() -> PreparedRequest {
    let target: Target = serde_json::from_value(json!({
        "seasonId":"10000000-0000-4000-8000-000000000001", "stageKey":"fixture-stage",
        "matchId":"10000000-0000-4000-8000-000000000003", "matchMapId":MAP,
        "mapOrder":1, "entryAId":"10000000-0000-4000-8000-000000000005",
        "entryBId":"10000000-0000-4000-8000-000000000006", "expectedMapName":"de_ancient",
        "evidenceRevision":"fixture-revision-1",
    }))
    .unwrap();
    prepare_request(&target, &json!({
        "contract": {"contractVersion": EVIDENCE_SCHEMA, "semanticProfile": V1_SEMANTIC_PROFILE},
        "target": target, "source": {"demoSha256": source_hash()},
        "extensions": {"test/value": [1, "原始 UTF-8", 2]},
    })).unwrap()
}

fn bound(site: Site) -> AuthorizedTransport {
    let vault = TestVault::default();
    vault.write(&site, Item::Active, BEARER).unwrap();
    let identity = StoredIdentity {
        pairing_id: ACTIVE.into(),
        token_fingerprint: fingerprint(BEARER),
    };
    let record = serde_json::to_string(&identity).unwrap();
    vault.write(&site, Item::Identity, &record).unwrap();
    AuthorizedTransport::isolated_with(site, &vault).unwrap()
}

#[test]
#[ignore = "uses the pinned public map ZIP and a loopback HTTP site"]
fn live_prepare_existing_import_skips_evidence_and_preserves_archive_lineage() {
    use crate::job::{
        JobStore, LivePreparation, PreparationReview,
        state::{Action, ArchiveProgress, CurrentEvidence, EvidenceProgress},
        tests::test_root,
    };
    use std::path::PathBuf;

    const RAW: &[u8] = b"raw input used only to prove the hash-only fast path";
    const TARGET: &str = "/events/0/series/0/maps/0";
    fn source() -> PathBuf {
        std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap().into()
    }
    fn directory(r: &Request, raw: bool, archive: Option<bool>) -> Value {
        assert_eq!(
            r.line,
            "GET /api/integrations/dak/events?seriesDisposition=1&archiveStatus=1&archivePrecondition=1 HTTP/1.1"
        );
        assert_eq!(r.headers["authorization"], format!("Bearer {BEARER}"));
        assert!(r.body.is_empty());
        let mut value: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/directory-v1.json"))
                .unwrap();
        value["archivePrecondition"] = json!("current/1");
        let map = value.pointer_mut(TARGET).unwrap();
        map["target"]["evidenceRevision"] = json!(REVISION);
        map["evidenceRevision"] = json!(REVISION);
        let inspected = crate::inspect(&source()).unwrap();
        map["importId"] = json!(IMPORT);
        map["demoSha256"] = if raw {
            json!(fingerprint(RAW))
        } else {
            json!(inspected.provenance.unwrap().declared_demo_sha256.unwrap())
        };
        map["demoStatus"] = json!("synced");
        if let Some(archive) = archive {
            map["hasArchive"] = json!(archive);
        } else {
            map.as_object_mut().unwrap().remove("hasArchive");
        }
        value
    }
    let (site, worker) = site_server(vec![
        |_, r| (200, "", directory(&r, true, Some(true))),
        |_, r| (200, "", directory(&r, false, Some(true))),
        |_, r| (200, "", directory(&r, false, None)),
        |_, r| {
            let mut d = directory(&r, false, Some(false));
            let mut same_hash = d.pointer(TARGET).unwrap().clone();
            let other = "10000000-0000-4000-8000-000000000011";
            same_hash["id"] = json!(other);
            same_hash["target"]["matchMapId"] = json!(other);
            d["events"][0]["series"][0]["maps"]
                .as_array_mut()
                .unwrap()
                .push(same_hash);
            (200, "", d)
        },
        |_, r| {
            let mut d = directory(&r, false, Some(false));
            d.as_object_mut().unwrap().remove("archivePrecondition");
            (200, "", d)
        },
        |_, r| (200, "", directory(&r, false, Some(false))),
        |_, r| (200, "", directory(&r, false, Some(false))),
        |_, r| {
            let mut d = directory(&r, false, Some(false));
            d.as_object_mut().unwrap().remove("archivePrecondition");
            (200, "", d)
        },
        |_, r| (200, "", directory(&r, false, Some(false))),
        |_, r| {
            assert_eq!(
                r.line,
                format!("PUT /api/integrations/dak/imports/{IMPORT}/archive HTTP/1.1")
            );
            assert_eq!(r.headers["authorization"], format!("Bearer {BEARER}"));
            assert_eq!(r.headers["content-type"], "application/zip");
            assert_eq!(r.headers["x-archive-current-map"], MAP);
            assert_eq!(r.headers["x-archive-current-revision"], REVISION);
            assert!(!r.headers.contains_key("idempotency-key"));
            assert_eq!(r.body, std::fs::read(source()).unwrap());
            let digest = fingerprint(&r.body);
            assert_eq!(r.headers["x-archive-sha256"], digest);
            let provenance = crate::inspect(&source()).unwrap().provenance.unwrap();
            assert_eq!(
                r.headers["x-demo-sha256"],
                provenance.declared_demo_sha256.unwrap()
            );
            assert_eq!(r.headers["x-schema-version"], provenance.schema_version);
            assert_eq!(
                r.headers["x-exporter-version"],
                format!(
                    "{}/{}",
                    provenance.exporter_name.unwrap(),
                    provenance.exporter_version
                )
            );
            (
                200,
                "",
                json!({"status":"stored","importId":IMPORT,"archiveSha256":digest,"byteSize":r.body.len(),"precondition":"current/1"}),
            )
        },
        |_, r| (200, "", directory(&r, false, Some(false))),
        |_, r| {
            let mut d = directory(&r, false, Some(false));
            d.pointer_mut(TARGET).unwrap()["importId"] = json!(ACTIVE);
            (200, "", d)
        },
    ]);
    let client = bound(site);
    let root = test_root();
    let store = JobStore::open(root.path()).unwrap();
    let source_dir = tempfile::tempdir().unwrap();
    let raw = source_dir.path().join("sample.dem");
    std::fs::write(&raw, RAW).unwrap();
    let selection = || crate::evidence::Selection {
        match_map_id: MAP,
        revision: REVISION,
    };

    // A nonexistent exporter proves the fast path does not verify or launch it.
    assert!(
        matches!(store.prepare_authorized(&raw, Some(&raw.with_extension("missing-exe")),
        &client, selection(), &std::sync::atomic::AtomicBool::new(false)).unwrap(),
        LivePreparation::Existing { synced: true, import_id, .. } if import_id == IMPORT)
    );
    assert!(matches!(
        store
            .prepare_authorized(
                &source(),
                None,
                &client,
                selection(),
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
        LivePreparation::Existing { synced: true, .. }
    ));
    assert!(matches!(
        store
            .prepare_authorized(
                &source(),
                None,
                &client,
                selection(),
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
        LivePreparation::Review(PreparationReview::ArchiveStatusUnknown)
    ));
    assert!(matches!(
        store
            .prepare_authorized(
                &source(),
                None,
                &client,
                selection(),
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
        LivePreparation::Review(PreparationReview::CurrentTargetChanged)
    ));
    assert!(matches!(
        store
            .prepare_authorized(
                &source(),
                None,
                &client,
                selection(),
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
        LivePreparation::Review(PreparationReview::ArchivePreconditionUnsupported)
    ));
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);

    let LivePreparation::Prepared(job) = store
        .prepare_authorized(
            &source(),
            None,
            &client,
            selection(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap()
    else {
        panic!("existing import must produce an archive-only job")
    };
    assert!(job.manifest().request_digest.is_none());
    assert!(job.manifest().idempotency_key.is_none());
    assert!(job.request().is_none());
    assert!(!job.archive_path().with_file_name("request.json").exists());
    let id = job.id().to_owned();
    drop(job);
    let (_, initial) = store.status(&id).unwrap();
    assert!(matches!(
        initial.evidence,
        EvidenceProgress::Observed { .. }
    ));
    assert!(!initial.needs_reconcile());
    expire_job(root.path(), &id);
    let store = JobStore::open(root.path()).unwrap();
    let (_, expired) = store.status(&id).unwrap();
    assert!(expired.needs_reconcile());
    assert_eq!(expired.next_action(), "review");
    let signal = std::sync::atomic::AtomicBool::new(false);
    // Same route as a rerun of the source-driven batch row. Reusing this
    // job does not refresh its age or authorize another PUT.
    let LivePreparation::Prepared(reused) = store
        .prepare_authorized(&source(), None, &client, selection(), &signal)
        .unwrap()
    else {
        panic!("same source and target must resolve to the original frozen archive")
    };
    assert_eq!(reused.id(), id);
    assert_eq!(
        store
            .execute_authorized(
                &id,
                &client,
                Action::SubmitPreparedArchive,
                &signal,
                |_| panic!("no write")
            )
            .unwrap()
            .1,
        expired
    );

    let blocked = store
        .execute_authorized(
            &id,
            &client,
            Action::ArchiveRetry,
            &std::sync::atomic::AtomicBool::new(false),
            |_| panic!("old server must not authorize any write"),
        )
        .unwrap()
        .1;
    assert!(
        matches!(blocked.archive, ArchiveProgress::Blocked { failure, attempts: 0 }
        if failure.code == crate::job::state::FailureCode::ArchivePreconditionUnsupported)
    );
    let upload = store
        .execute_authorized(
            &id,
            &client,
            Action::ArchiveRetry,
            &std::sync::atomic::AtomicBool::new(false),
            |binding| {
                assert_eq!(binding.pairing_id, ACTIVE);
                Ok(())
            },
        )
        .unwrap()
        .1;
    assert_eq!(upload.execution_exit(), 0);
    assert!(matches!(
        upload.evidence,
        EvidenceProgress::Observed {
            current: CurrentEvidence::Synced,
            ..
        }
    ));
    assert!(matches!(upload.archive, ArchiveProgress::Verified { .. }));

    // Reopening the same job does not lose known archive bytes/receipt, and a
    // later replacement import is not allowed to borrow that receipt.
    let _ = store
        .execute_authorized(
            &id,
            &client,
            Action::Resume,
            &std::sync::atomic::AtomicBool::new(false),
            |_| panic!("never writes"),
        )
        .unwrap();
    let (_, changed) = store
        .execute_authorized(
            &id,
            &client,
            Action::Resume,
            &std::sync::atomic::AtomicBool::new(false),
            |_| panic!("never writes"),
        )
        .unwrap();
    assert!(matches!(
        changed.evidence,
        EvidenceProgress::Observed {
            current: CurrentEvidence::Changed,
            ..
        }
    ));
    assert_eq!(changed.execution_exit(), 3);
    worker.join().unwrap();
}

fn assert_evidence(r: &Request) {
    assert_eq!(r.line, "POST /api/integrations/dak/evidence HTTP/1.1");
    assert_eq!(r.headers["authorization"], format!("Bearer {BEARER}"));
    assert_eq!(r.headers["content-type"], "application/json");
    assert_eq!(r.headers["x-uploader-version"], UPLOADER_VERSION);
    let frozen = frozen_request();
    assert_eq!(r.headers["idempotency-key"], frozen.idempotency_key);
    assert_eq!(r.body, frozen.body);
}

#[test]
fn exact_request_and_archive_upload_use_authorized_scope_on_real_loopback() {
    let (site, worker) = site_server(vec![
        |_, r| {
            assert_evidence(&r);
            (
                200,
                "",
                json!({"status":"needs_attention","importId":IMPORT,
                "matchMapId":MAP,"demoSha256":source_hash(),
                "issues":[{"code":"MATCH_ROSTER_MISSING","message":"never expose the raw remote issue"}]}),
            )
        },
        |_, r| {
            assert_eq!(
                r.line,
                format!("PUT /api/integrations/dak/imports/{IMPORT}/archive HTTP/1.1")
            );
            assert_eq!(r.headers["authorization"], format!("Bearer {BEARER}"));
            assert_eq!(r.headers["content-type"], "application/zip");
            assert_eq!(r.headers["x-archive-current-map"], MAP);
            assert_eq!(r.headers["x-archive-current-revision"], REVISION);
            assert_eq!(r.headers["x-demo-sha256"], source_hash());
            assert_eq!(r.headers["x-archive-sha256"], fingerprint(FIXTURE_ZIP));
            assert_eq!(r.headers["x-schema-version"], "cs2-demo-format/3.2");
            assert_eq!(r.headers["x-exporter-version"], "cs2df/6.2.0");
            assert_eq!(r.body, FIXTURE_ZIP);
            (
                200,
                "",
                json!({"status":"already_stored","importId":IMPORT,
                "archiveSha256":fingerprint(FIXTURE_ZIP),"byteSize":FIXTURE_ZIP.len(),"precondition":"current/1"}),
            )
        },
        |_, r| {
            assert_eq!(r.headers["x-archive-current-map"], MAP);
            assert_eq!(r.headers["x-archive-current-revision"], REVISION);
            (
                200,
                "",
                json!({"status":"stored","importId":IMPORT,
                "archiveSha256":fingerprint(FIXTURE_ZIP),"byteSize":FIXTURE_ZIP.len()}),
            )
        },
        |_, r| {
            assert_eq!(r.headers["x-archive-current-map"], MAP);
            assert_eq!(r.headers["x-archive-current-revision"], REVISION);
            (409, "", json!({"error":{"code":"CONTENT_CONFLICT"}}))
        },
    ]);
    let client = bound(site.clone());
    assert_eq!(client.binding().origin, site.origin());
    assert_eq!(client.binding().pairing_id, ACTIVE);

    let mut frozen = frozen_request();
    frozen.body.push(b' ');
    assert_eq!(
        client.post_evidence(&frozen),
        Err(MutationError::InvalidRequest)
    );
    let receipt = client.post_evidence(&frozen_request()).unwrap();
    assert_eq!(receipt.status, EvidenceStatus::NeedsAttention);
    assert_eq!(receipt.import_id, IMPORT);
    assert_eq!(receipt.issue_codes, ["MATCH_ROSTER_MISSING"]);
    let demo = source_hash();
    let zip = fingerprint(FIXTURE_ZIP);
    let mut archive = ArchiveUpload {
        import_id: &receipt.import_id,
        match_map_id: MAP,
        evidence_revision: REVISION,
        demo_sha256: &demo,
        archive_sha256: &zip,
        schema_version: "cs2-demo-format/3.2",
        exporter_version: "6.2.0",
        bytes: FIXTURE_ZIP,
    };
    assert_eq!(
        client.put_archive(&archive),
        Err(MutationError::InvalidRequest)
    );
    archive.exporter_version = "cs2df/6.2.0";
    assert_eq!(
        client.put_archive(&archive).unwrap().status,
        ArchiveStatus::AlreadyStored
    );
    assert!(matches!(
        client.put_archive(&archive),
        Err(MutationError::Unconfirmed {
            reason: UnconfirmedReason::InvalidReceipt,
            ..
        })
    ));
    assert!(matches!(
        client.put_archive(&archive),
        Err(MutationError::Rejected {
            code: RejectionCode::ContentConflict,
            http_status: 409,
            ..
        })
    ));
    worker.join().unwrap();
}

#[test]
fn rejected_and_unconfirmed_responses_never_create_or_guess_receipts() {
    let (site, worker) = site_server(vec![
        |_, r| {
            assert_evidence(&r);
            (
                409,
                "",
                json!({"error":{"code":"CLIENT_UPDATE_REQUIRED","message":"Do not echo me"}}),
            )
        },
        |_, r| {
            assert_evidence(&r);
            (503, "", json!({"error":{"code":"UPSTREAM"}}))
        },
        |_, r| {
            assert_evidence(&r);
            (
                200,
                "",
                json!({"status":"synced","importId":IMPORT,"matchMapId":ACTIVE,
                "demoSha256":source_hash(),"issues":[]}),
            )
        },
        |_, r| {
            assert_evidence(&r);
            (
                200,
                "",
                json!({"status":"needs_attention","importId":Value::Null,
                "matchMapId":MAP,"demoSha256":source_hash(),"issues":[]}),
            )
        },
    ]);
    let client = bound(site);
    let frozen = frozen_request();
    assert_eq!(
        client.post_evidence(&frozen),
        Err(MutationError::Rejected {
            http_status: 409,
            code: RejectionCode::ClientUpdateRequired,
            retry_after_seconds: None,
        })
    );
    assert_eq!(
        client.post_evidence(&frozen),
        Err(MutationError::Unconfirmed {
            reason: UnconfirmedReason::Server,
            http_status: Some(503),
        })
    );
    for _ in 0..2 {
        assert_eq!(
            client.post_evidence(&frozen),
            Err(MutationError::Unconfirmed {
                reason: UnconfirmedReason::InvalidReceipt,
                http_status: Some(200),
            })
        );
    }
    worker.join().unwrap();
}

#[test]
fn candidate_mutations_open_no_connection_for_remote_or_unbound_identity() {
    let vault = TestVault::default();
    #[cfg(not(feature = "private-candidate"))]
    {
        let remote = Site::parse("https://example.org").unwrap();
        assert!(matches!(
            AuthorizedTransport::isolated_with(remote, &vault),
            Err(AuthError::MutationRequiresLoopback)
        ));
    }
    let local = Site::parse("http://127.0.0.1:1").unwrap();
    vault.write(&local, Item::Active, BEARER).unwrap();
    assert!(matches!(
        AuthorizedTransport::isolated_with(local, &vault),
        Err(AuthError::NoPairingIdentity)
    ));
}

#[test]
#[ignore = "uses the pinned public map ZIP and a loopback HTTP site"]
fn cancelled_mutations_reopen_receipts_and_reconcile_before_exact_archive_retry() {
    use crate::{
        evidence::{Directory, Selection},
        job::{
            JobBinding, JobStore,
            state::{Action, ArchiveProgress, EvidenceProgress},
            tests::{fixture_catalog, test_root},
        },
    };
    use std::sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    };

    static STOP: AtomicBool = AtomicBool::new(false);
    static OBSERVATION: OnceLock<(Value, String, String)> = OnceLock::new();
    static ARCHIVE: OnceLock<(String, u64)> = OnceLock::new();
    const ROW: &str = "/events/0/series/0/maps/0";

    fn directory(r: Request, current: bool, archive: bool) -> Value {
        assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
        assert_eq!(r.headers["authorization"], format!("Bearer {BEARER}"));
        let (pending, demo, _) = OBSERVATION.get().unwrap();
        let mut value = pending.clone();
        let map = value.pointer_mut(ROW).unwrap();
        if current {
            map["demoStatus"] = json!("synced");
            map["demoSha256"] = json!(demo);
            map["importId"] = json!(IMPORT);
        }
        map["hasArchive"] = json!(archive);
        value
    }
    fn changed(r: Request) -> Value {
        let mut value = directory(r, true, false);
        let row = value.pointer_mut(ROW).unwrap();
        row["evidenceRevision"] = json!("f".repeat(64));
        row["target"]["evidenceRevision"] = json!("f".repeat(64));
        value
    }
    fn archive(r: &Request) -> (&str, u64) {
        assert_eq!(
            r.line,
            format!("PUT /api/integrations/dak/imports/{IMPORT}/archive HTTP/1.1")
        );
        assert_eq!(r.headers["authorization"], format!("Bearer {BEARER}"));
        assert_eq!(r.headers["x-archive-current-map"], MAP);
        assert_eq!(r.headers["x-archive-current-revision"], REVISION);
        let (hash, bytes) = ARCHIVE.get().unwrap();
        assert_eq!(fingerprint(&r.body), *hash);
        assert_eq!(r.body.len() as u64, *bytes);
        (hash, *bytes)
    }

    let (site, worker) = site_server(vec![
        |_, r| (200, "", directory(r, false, false)),
        |_, r| {
            let (_, demo, key) = OBSERVATION.get().unwrap();
            assert_eq!(r.line, "POST /api/integrations/dak/evidence HTTP/1.1");
            assert_eq!(r.headers["idempotency-key"], *key);
            STOP.store(true, Ordering::Relaxed);
            (
                200,
                "",
                json!({"status":"synced","importId":IMPORT,"matchMapId":MAP,"demoSha256":demo,"issues":[]}),
            )
        },
        |_, r| (200, "", directory(r, true, false)),
        |_, r| {
            archive(&r);
            STOP.store(true, Ordering::Relaxed);
            // The server consumed the bytes, but the client has no valid ACK.
            (503, "", json!({}))
        },
        |_, r| (200, "", changed(r)),
        |_, r| (200, "", directory(r, true, true)),
        |_, r| (200, "", directory(r, true, false)),
        |_, r| (200, "", changed(r)),
        |_, r| {
            let mut value = directory(r, true, false);
            value
                .pointer_mut(ROW)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("hasArchive");
            (200, "", value)
        },
        |_, r| (200, "", directory(r, true, false)),
        |_, r| {
            let (hash, bytes) = archive(&r);
            (
                200,
                "",
                json!({"status":"already_stored","importId":IMPORT,
                "archiveSha256":hash,"byteSize":bytes,"precondition":"current/1"}),
            )
        },
    ]);
    let client = bound(site.clone());
    let root = test_root();
    let store = JobStore::open(root.path()).unwrap();
    let source = std::path::PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
    let map = store.prepare_zip(&source).unwrap();
    let mut catalog = fixture_catalog(&map);
    catalog["archivePrecondition"] = json!("current/1");
    let row = catalog.pointer_mut(ROW).unwrap();
    row["target"]["evidenceRevision"] = json!(REVISION);
    row["evidenceRevision"] = json!(REVISION);
    let job = store
        .freeze(
            map,
            JobBinding {
                site_origin: site.origin().into(),
                pairing_id: ACTIVE.into(),
            },
            &Directory::deserialize(catalog.clone()).unwrap(),
            Selection {
                match_map_id: MAP,
                revision: REVISION,
            },
        )
        .unwrap();
    let m = job.manifest();
    OBSERVATION
        .set((
            catalog,
            m.demo_sha256.clone(),
            m.idempotency_key.clone().unwrap(),
        ))
        .unwrap();
    ARCHIVE
        .set((m.archive_sha256.clone(), m.archive_bytes))
        .unwrap();
    let id = job.id().to_owned();
    drop(job);

    let run = |action| {
        store
            .execute_authorized(&id, &client, action, &STOP, |_| Ok(()))
            .unwrap()
            .1
    };
    STOP.store(true, Ordering::Relaxed);
    let before_write = run(Action::Submit);
    assert!(before_write.interrupted);
    assert_eq!(before_write.evidence, EvidenceProgress::Prepared);
    STOP.store(false, Ordering::Relaxed);

    let post = run(Action::Submit);
    assert!(post.interrupted);
    assert!(
        matches!(post.evidence, EvidenceProgress::Received { .. }),
        "{post:?}"
    );
    assert_eq!(post.archive, ArchiveProgress::NotStarted);
    assert_eq!(store.status(&id).unwrap().1, post);
    STOP.store(false, Ordering::Relaxed);

    let put = run(Action::Resume);
    assert!(put.interrupted);
    assert!(matches!(
        put.archive,
        ArchiveProgress::AwaitingReceipt { attempts: 1, .. }
    ));
    assert_eq!(store.status(&id).unwrap().1, put);
    STOP.store(false, Ordering::Relaxed);

    use crate::job::state::{CurrentEvidence, FailureCode};

    expire_job(root.path(), &id);
    let changed_state = run(Action::Resume);
    assert!(matches!(
        changed_state.evidence,
        EvidenceProgress::Received {
            current: CurrentEvidence::Changed,
            ..
        }
    ));
    let present = run(Action::Resume);
    assert!(present.needs_reconcile());
    assert!(matches!(present.archive, ArchiveProgress::AwaitingReceipt {
        attempts: 1, last_failure: Some(ref failure),
    } if failure.code == FailureCode::ArchiveReceiptUnknown));
    // A subsequent absence cannot undo the fact that the old receipt is unknown.
    assert_eq!(run(Action::Resume), present);

    // Independently exercise the received-but-not-yet-archived persisted state.
    let mut unsent = post;
    unsent.unresolved_since_unix = Some(1);
    std::fs::write(
        root.path().join(&id).join("state.json"),
        serde_json::to_vec(&unsent).unwrap(),
    )
    .unwrap();
    let changed_state = run(Action::Resume);
    assert!(matches!(
        changed_state.evidence,
        EvidenceProgress::Received {
            current: CurrentEvidence::Changed,
            ..
        }
    ));
    let unknown = run(Action::ArchiveRetry);
    assert!(unknown.needs_reconcile());
    assert!(matches!(unknown.archive, ArchiveProgress::Blocked {
        attempts: 0, ref failure,
    } if failure.code == FailureCode::ArchiveStatusUnknown));

    let reconciled = run(Action::ArchiveRetry);
    assert!(!reconciled.interrupted);
    assert!(matches!(
        reconciled.archive,
        ArchiveProgress::Verified { .. }
    ));
    assert_eq!(reconciled.execution_exit(), 0);
    worker.join().unwrap();
}

#[test]
#[ignore = "uses the pinned public map ZIP and a loopback HTTP site"]
fn cancelled_mutations_reopen_receipts_on_original_job_and_fence_alternate_packages() {
    use crate::{
        evidence::{Directory, Selection},
        job::{
            JobBinding, JobStore, LivePreparation,
            state::{Action, EvidenceProgress, StateError},
            tests::{fixture_catalog, test_root},
        },
    };
    use std::{
        fs::File,
        io::{self, Write},
        path::Path,
        sync::{Barrier, OnceLock, atomic::AtomicBool},
    };

    const OTHER: &str = "10000000-0000-4000-8000-000000000011";
    const OTHER_RAW: &str = "synthetic independently archived Demo";
    static READ_GATE: OnceLock<(Barrier, Barrier)> = OnceLock::new();
    static CLAIM_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
    static OBSERVATION: OnceLock<(Value, String, String)> = OnceLock::new();

    fn repack(source: &Path, target: &Path) {
        let mut input = zip::ZipArchive::new(File::open(source).unwrap()).unwrap();
        let mut output = zip::ZipWriter::new(File::create(target).unwrap());
        for n in 0..input.len() {
            let mut file = input.by_index(n).unwrap();
            let name = file.name().unwrap().into_owned();
            output
                .start_file(&name, zip::write::SimpleFileOptions::default())
                .unwrap();
            if name == "manifest.json" {
                let mut manifest: Value = serde_json::from_reader(file).unwrap();
                manifest["exportedAt"] = json!("2026-06-01T00:00:00Z");
                output
                    .write_all(&serde_json::to_vec(&manifest).unwrap())
                    .unwrap();
            } else {
                io::copy(&mut file, &mut output).unwrap();
            }
        }
        output.finish().unwrap();
    }

    fn pending(r: Request, other: bool) -> Value {
        assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
        let (catalog, _, _) = OBSERVATION.get().unwrap();
        let mut value = catalog.clone();
        if other {
            let maps = value["events"][0]["series"][0]["maps"]
                .as_array_mut()
                .unwrap();
            let mut unrelated = maps[0].clone();
            unrelated["id"] = json!(OTHER);
            unrelated["target"]["matchMapId"] = json!(OTHER);
            unrelated["demoSha256"] = json!(fingerprint(OTHER_RAW));
            unrelated["importId"] = json!(IMPORT);
            unrelated["demoStatus"] = json!("synced");
            unrelated["hasArchive"] = json!(true);
            maps.push(unrelated);
        }
        value
    }
    fn current(r: Request, has_archive: bool) -> Value {
        let mut value = pending(r, false);
        let (_, demo, _) = OBSERVATION.get().unwrap();
        let map = &mut value["events"][0]["series"][0]["maps"][0];
        map["demoSha256"] = json!(demo);
        map["importId"] = json!(IMPORT);
        map["demoStatus"] = json!("synced");
        if has_archive {
            map["hasArchive"] = json!(true);
        }
        value
    }
    fn assert_original(r: &Request) {
        let (_, _, key) = OBSERVATION.get().unwrap();
        assert_eq!(r.line, "POST /api/integrations/dak/evidence HTTP/1.1");
        assert_eq!(r.headers["idempotency-key"], *key);
    }

    READ_GATE.set((Barrier::new(2), Barrier::new(2))).unwrap();
    let (site, worker) = site_server(vec![
        |_, r| {
            let value = pending(r, false);
            let (entered, release) = READ_GATE.get().unwrap();
            entered.wait();
            release.wait();
            (200, "", value)
        },
        |_, r| {
            assert_original(&r);
            // The body was transmitted; the origin cannot yet establish that it committed.
            (503, "", json!({}))
        },
        |_, r| (200, "", pending(r, false)),
        |_, r| (200, "", current(r, true)),
        |_, r| (200, "", pending(r, true)),
        |_, r| (200, "", pending(r, false)),
        |_, r| (200, "", pending(r, false)),
        |_, r| (200, "", pending(r, false)),
        |_, r| {
            assert_original(&r);
            assert!(
                CLAIM_PATH.get().unwrap().is_file(),
                "legacy attempt reclaimed the fence before sending"
            );
            let (_, demo, _) = OBSERVATION.get().unwrap();
            (
                200,
                "",
                json!({"status":"synced","importId":IMPORT,"matchMapId":MAP,
                "demoSha256":demo,"issues":[]}),
            )
        },
        |_, r| (200, "", current(r, false)),
        |_, r| (200, "", pending(r, false)),
        |_, r| {
            assert_eq!(r.line, "POST /api/integrations/dak/evidence HTTP/1.1");
            (503, "", json!({}))
        },
        |_, r| {
            let mut changed = pending(r, false);
            changed["events"][0]["series"][0]["maps"][0]["evidenceRevision"] =
                json!("f".repeat(64));
            changed["events"][0]["series"][0]["maps"][0]["target"]["evidenceRevision"] =
                json!("f".repeat(64));
            (200, "", changed)
        },
        |_, r| (200, "", pending(r, false)),
    ]);
    let client = bound(site.clone());
    let root = test_root();
    let scratch = tempfile::tempdir().unwrap();
    let actual = std::path::PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
    let repacked = scratch.path().join("alternate.zip");
    repack(&actual, &repacked);
    let unconnected = scratch.path().join("other.dem");
    std::fs::write(&unconnected, OTHER_RAW).unwrap();

    let store = JobStore::open(root.path()).unwrap();
    let map = store.prepare_zip(&actual).unwrap();
    let mut catalog = fixture_catalog(&map);
    let row = &mut catalog["events"][0]["series"][0]["maps"][0];
    row["target"]["evidenceRevision"] = json!(REVISION);
    row["evidenceRevision"] = json!(REVISION);
    let selection = || Selection {
        match_map_id: MAP,
        revision: REVISION,
    };
    let binding = JobBinding {
        site_origin: site.origin().into(),
        pairing_id: ACTIVE.into(),
    };
    let freeze = |map| {
        store
            .freeze(
                map,
                binding.clone(),
                &Directory::deserialize(catalog.clone()).unwrap(),
                selection(),
            )
            .unwrap()
    };
    let original = freeze(map);
    let alternate = freeze(store.prepare_zip(&repacked).unwrap());
    assert_eq!(
        original.manifest().demo_sha256,
        alternate.manifest().demo_sha256
    );
    assert_ne!(original.id(), alternate.id());
    assert_ne!(
        original.manifest().idempotency_key,
        alternate.manifest().idempotency_key
    );
    let m = original.manifest();
    OBSERVATION
        .set((
            catalog,
            m.demo_sha256.clone(),
            m.idempotency_key.clone().unwrap(),
        ))
        .unwrap();

    let signal = AtomicBool::new(false);
    let run = |store: &JobStore, job: &str, action| {
        store.execute_authorized(job, &client, action, &signal, |_| Ok(()))
    };

    let reopened = JobStore::open(root.path()).unwrap();
    let blocked = |error| matches!(error, StateError::EarlierEvidence(owner) if owner.as_slice() == original.id().as_bytes());
    let pending_state = std::thread::scope(|scope| {
        let first = scope.spawn(|| run(&store, original.id(), Action::Submit));
        let (entered, release) = READ_GATE.get().unwrap();
        entered.wait();
        // The owner's GET has not been answered and no POST has started.
        // The competing job must not establish a stale empty-directory view.
        let overlap = run(&reopened, alternate.id(), Action::Submit);
        release.wait();
        assert!(blocked(overlap.err().unwrap()));
        first.join().unwrap().unwrap().1
    });
    assert!(matches!(
        pending_state.evidence,
        EvidenceProgress::AwaitingReceipt { attempts: 1, .. }
    ));

    // New store instance mimics restart. Both explicit frozen-job and new
    // source paths expose the original owner; neither transmits new content.
    assert!(blocked(
        run(&reopened, alternate.id(), Action::Submit)
            .err()
            .unwrap()
    ));
    assert!(blocked(
        reopened
            .prepare_authorized(&repacked, None, &client, selection(), &signal)
            .err()
            .unwrap()
    ));

    assert!(blocked(
        reopened
            .prepare_authorized(&repacked, None, &client, selection(), &signal)
            .err()
            .unwrap()
    ));
    assert!(matches!(
        reopened
            .prepare_authorized(
                &unconnected,
                Some(Path::new("not-needed")),
                &client,
                Selection {
                    match_map_id: OTHER,
                    revision: REVISION
                },
                &signal
            )
            .unwrap(),
        LivePreparation::Existing { synced: true, .. }
    ));
    // Older private candidates already wrote the per-job state but did not
    // have a reservation. Reopening the original must preserve the attempt
    // and install ownership before doing any exact retry.
    let claim = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "claim"))
        .unwrap();
    assert_eq!(reopened.status(original.id()).unwrap().1, pending_state);
    expire_job(root.path(), original.id());
    let mut stale = reopened.status(original.id()).unwrap().1;
    assert!(stale.needs_reconcile());
    assert_eq!(stale.next_action(), "review");
    stale.interrupted = true;
    std::fs::write(
        root.path().join(original.id()).join("state.json"),
        serde_json::to_vec(&stale).unwrap(),
    )
    .unwrap();

    // A stale source-driven row directs the exact source back to the
    // frozen job, but does not mislabel the different archive's attempt.
    assert!(matches!(
        reopened.prepare_authorized(&actual, None, &client, selection(), &signal),
        Err(StateError::StaleEvidence(owner)) if owner.as_slice() == original.id().as_bytes()
    ));
    assert!(blocked(
        reopened
            .prepare_authorized(&repacked, None, &client, selection(), &signal)
            .err()
            .unwrap()
    ));
    assert_eq!(std::fs::read(&claim).unwrap(), original.id().as_bytes());
    stale.interrupted = false;
    let current = run(&reopened, original.id(), Action::Submit).unwrap().1;
    assert_eq!(current, stale);
    assert_eq!(current.execution_exit(), 3);
    std::fs::remove_file(&claim).unwrap();
    CLAIM_PATH.set(claim).unwrap();

    let reconciled = run(&reopened, original.id(), Action::Resume).unwrap().1;
    assert!(matches!(
        reconciled.evidence,
        EvidenceProgress::Received { .. }
    ));
    assert!(!std::fs::read_dir(root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".claim")
    }));
    // Activate a separate uncertain attempt, then change its revision.
    let after = run(&reopened, alternate.id(), Action::Submit).unwrap().1;
    assert!(matches!(
        after.evidence,
        EvidenceProgress::AwaitingReceipt { attempts: 1, .. }
    ));
    expire_job(root.path(), alternate.id());
    let reopened = JobStore::open(root.path()).unwrap();
    let changed = run(&reopened, alternate.id(), Action::Resume).unwrap().1;
    assert!(changed.needs_reconcile());
    assert!(
        matches!(changed.evidence, EvidenceProgress::AwaitingReceipt { attempts: 1, last_failure: Some(ref failure) }
        if failure.code == crate::job::state::FailureCode::CurrentTargetChanged)
    );
    // Even when the old revision comes back, no POST follows this GET.
    let restored = run(&reopened, alternate.id(), Action::Resume).unwrap().1;
    assert_eq!(restored, changed);
    assert_eq!(
        std::fs::read(CLAIM_PATH.get().unwrap()).unwrap(),
        alternate.id().as_bytes()
    );
    worker.join().unwrap();
}

#[test]
#[ignore = "uses the pinned public map ZIP and an isolated catalog"]
fn desktop_preview_freezes_the_same_job_as_the_cli_after_explicit_choice() {
    use crate::evidence::Selection;
    use crate::job::{
        JobStore, LivePreparation,
        tests::{fixture_catalog, test_root},
    };
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, atomic::AtomicBool},
    };

    let path = PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
    let temporary = test_root();
    let store = JobStore::open(temporary.path()).unwrap();
    let mut catalog = fixture_catalog(&store.prepare_zip(&path).unwrap());
    let mut duplicate = catalog["events"][0]["series"][0]["maps"][0].clone();
    duplicate["id"] = json!("10000000-0000-4000-8000-000000000010");
    duplicate["order"] = json!(2);
    duplicate["target"]["matchMapId"] = duplicate["id"].clone();
    duplicate["target"]["mapOrder"] = json!(2);
    catalog["events"][0]["series"][0]["maps"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    // Clues (imperfect starters) sort before the two real targets by ID.
    // They must not crowd the actionable targets out of a bounded list.
    let maps = catalog["events"][0]["series"][0]["maps"]
        .as_array_mut()
        .unwrap();
    let clue = maps[0].clone();
    for row in 0..64 {
        let mut clue = clue.clone();
        clue["id"] = json!(format!("00000000-0000-4000-8000-{row:012x}"));
        clue["target"]["matchMapId"] = clue["id"].clone();
        clue["lineup"] = json!([]);
        maps.push(clue);
    }
    let first = &catalog["events"][0]["series"][0]["maps"][0];
    let map_id = first["id"].as_str().unwrap().to_owned();
    let revision = first["evidenceRevision"].as_str().unwrap().to_owned();

    let catalog = Arc::new(catalog);
    let respond = move |_: &str, r: Request| {
        assert!(r.line.starts_with("GET /api/integrations/dak/events?"));
        assert!(r.body.is_empty());
        (200, "", (*catalog).clone())
    };
    let (site, server) =
        crate::auth::tests::site_server_with(vec![respond.clone(), respond.clone(), respond]);
    let client = bound(site);
    let selected_file = temporary.path().join("selected.zip");
    fs::copy(&path, &selected_file).unwrap();
    let stop = AtomicBool::new(false);
    let preview = store
        .preview_bound(&selected_file, None, &client, &stop)
        .unwrap();
    assert_eq!(preview.summary().selected, None);
    assert!(preview.summary().choices.len() > 64);
    assert!(
        preview
            .summary()
            .choices
            .iter()
            .take(2)
            .all(|row| row.available)
    );
    assert_eq!(
        preview
            .summary()
            .choices
            .iter()
            .filter(|c| c.available)
            .count(),
        2
    );
    assert!(
        fs::read_dir(temporary.path())
            .unwrap()
            .all(|entry| entry.unwrap().file_name().len() != 64)
    );
    let stage = fs::read_dir(temporary.path())
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .find(|name| name.starts_with(".pending-"))
        .expect("preview has staged its private ZIP copy");
    assert_eq!(
        store.cleanup_preview(&stage, true).unwrap().disposition,
        crate::job::cleanup::preview::Disposition::Active
    );
    // Only the host-owned frozen snapshot survives. Preparing the selected
    // candidate must not reopen or analyze the input a second time.
    fs::remove_file(selected_file).unwrap();
    let LivePreparation::Prepared(gui_job) = preview
        .prepare_bound(&store, &client, &map_id, &stop)
        .unwrap()
    else {
        panic!("expected a frozen job")
    };
    let LivePreparation::Prepared(cli_job) = store
        .prepare_authorized(
            &path,
            None,
            &client,
            Selection {
                match_map_id: &map_id,
                revision: &revision,
            },
            &stop,
        )
        .unwrap()
    else {
        panic!("expected CLI job")
    };
    assert_eq!(gui_job.id(), cli_job.id());
    assert_eq!(gui_job.request_body(), cli_job.request_body());
    assert_eq!(
        gui_job.manifest().archive_sha256,
        cli_job.manifest().archive_sha256
    );
    server.join().unwrap();
}

#[test]
#[ignore = "uses a public ZIP and an isolated catalogue with duplicate hash ownership"]
fn desktop_preview_blocks_a_hash_owned_by_more_than_one_website_target() {
    use crate::job::{
        JobStore,
        preview::PreviewError,
        tests::{fixture_catalog, test_root},
    };
    use std::{path::PathBuf, sync::atomic::AtomicBool};

    let path = PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
    let temporary = test_root();
    let store = JobStore::open(temporary.path()).unwrap();
    let mut catalog = fixture_catalog(&store.prepare_zip(&path).unwrap());
    let demo = crate::inspect(&path)
        .unwrap()
        .provenance
        .unwrap()
        .declared_demo_sha256
        .unwrap();
    let maps = catalog["events"][0]["series"][0]["maps"]
        .as_array_mut()
        .unwrap();
    let known = &mut maps[0];
    known["demoSha256"] = json!(demo);
    known["demoStatus"] = json!("synced");
    known["importId"] = json!(IMPORT);
    known["hasArchive"] = json!(true);
    let map_id = known["id"].as_str().unwrap().to_owned();
    let mut other = known.clone();
    other["id"] = json!("10000000-0000-4000-8000-000000000010");
    other["target"]["matchMapId"] = other["id"].clone();
    // This row is not a candidate by map name and still owns the same hash.
    other["mapName"] = json!("de_anubis");
    other["target"]["expectedMapName"] = json!("de_anubis");
    maps.push(other);
    let respond = move |_: &str, request: Request| {
        assert!(
            request
                .line
                .starts_with("GET /api/integrations/dak/events?")
        );
        (200, "", catalog)
    };
    let (site, server) = crate::auth::tests::site_server_with(vec![respond]);
    let client = bound(site);
    let stop = AtomicBool::new(false);
    let preview = store.preview_bound(&path, None, &client, &stop).unwrap();
    assert!(preview.summary().choices.iter().any(|c| c.map_id == map_id));
    assert!(preview.summary().conflicting_imports);
    assert_eq!(preview.summary().selected, None);
    assert!(preview.summary().choices.iter().all(|c| !c.available));
    assert!(matches!(
        preview.prepare_bound(&store, &client, &map_id, &stop),
        Err(PreviewError::InvalidChoice)
    ));
    server.join().unwrap();
}
