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
const BEARER: &str = "local-mutation-synthetic-bearer";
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
            assert_eq!(r.headers["x-demo-sha256"], source_hash());
            assert_eq!(r.headers["x-archive-sha256"], fingerprint(FIXTURE_ZIP));
            assert_eq!(r.headers["x-schema-version"], "cs2-demo-format/3.2");
            assert_eq!(r.headers["x-exporter-version"], "cs2df/6.2.0");
            assert_eq!(r.body, FIXTURE_ZIP);
            (
                200,
                "",
                json!({"status":"already_stored","importId":IMPORT,
                "archiveSha256":fingerprint(FIXTURE_ZIP),"byteSize":FIXTURE_ZIP.len()}),
            )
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
    let remote = Site::parse("https://example.org").unwrap();
    let vault = TestVault::default();
    assert!(matches!(
        AuthorizedTransport::isolated_with(remote, &vault),
        Err(AuthError::MutationRequiresLoopback)
    ));
    let local = Site::parse("http://127.0.0.1:1").unwrap();
    vault.write(&local, Item::Active, BEARER).unwrap();
    assert!(matches!(
        AuthorizedTransport::isolated_with(local, &vault),
        Err(AuthError::NoPairingIdentity)
    ));
}
