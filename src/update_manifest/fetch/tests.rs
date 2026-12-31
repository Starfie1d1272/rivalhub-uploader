use super::*;
use crate::update_manifest::{SCHEMA, verify_manifest};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
    thread,
};

const STOCK_MANIFEST: &[u8] =
    include_bytes!("../../../tests/fixtures/uploader-1.0.1-manifest.json");
const STOCK_SIGNATURE: &[u8] =
    include_bytes!("../../../tests/fixtures/uploader-1.0.1-manifest.json.sig");

type Reply = (String, u16, Vec<u8>);
fn pair(url: &str, manifest: &[u8], signature: &[u8]) -> [Reply; 2] {
    [
        (url.to_owned(), 200, manifest.to_vec()),
        (format!("{url}.sig"), 200, signature.to_vec()),
    ]
}

// Only the test maps fixed logical HTTPS identities to a literal loopback
// endpoint. No redirects, proxy, credentials, production fetch or launch.
fn fixture_server(
    replies: Vec<Reply>,
) -> (
    impl FnMut(&str, Duration) -> Result<Response<Body>, ureq::Error>,
    thread::JoinHandle<()>,
) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap();
    let worker = thread::spawn(move || {
        for (url, status, body) in replies {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(
                line.trim_end(),
                format!("GET /{} HTTP/1.1", url.strip_prefix("https://").unwrap())
            );
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
                if line == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    let mut last = Duration::MAX;
    let get = move |url: &str, left: Duration| {
        assert!(left <= last); // source changes never reset the operation budget
        last = left;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(left))
            .build()
            .into();
        agent
            .get(format!(
                "http://{addr}/{}",
                url.strip_prefix("https://").unwrap()
            ))
            .call()
    };
    (get, worker)
}

#[test]
fn signed_pair_fallback_keeps_original_bytes_and_version_policy() {
    let r2 = format!("{R2}uploader/latest.json");
    let gh = format!("{GITHUB}uploader-v1.0.1/uploader-manifest.json");
    let mut replies = pair(&r2, STOCK_MANIFEST, b"bad signature").to_vec();
    replies.push((
        GITHUB_DISCOVERY.to_owned(),
        200,
        br#"[{"tag_name":"uploader-v9.0.0","draft":true,"prerelease":false},{"tag_name":"studio-v9.0.0","draft":false,"prerelease":false},{"tag_name":"uploader-v1.0.1","draft":false,"prerelease":false}]"#.to_vec(),
    ));
    replies.extend(pair(&gh, STOCK_MANIFEST, STOCK_SIGNATURE));
    let (mut get, worker) = fixture_server(replies);
    let checked = check(&mut get, "1.0.0").unwrap();
    assert_eq!(checked.manifest_url, gh);
    assert_eq!(checked.manifest, STOCK_MANIFEST);
    assert_eq!(checked.signature, STOCK_SIGNATURE);
    assert_eq!(checked.installer.unwrap().version().to_string(), "1.0.1");
    worker.join().unwrap();

    // An authenticated downgrade is a failed policy, not an excuse to discover
    // another release. The fixture has no GitHub responses.
    let (mut get, worker) = fixture_server(pair(&r2, STOCK_MANIFEST, STOCK_SIGNATURE).to_vec());
    assert!(matches!(
        check(&mut get, "1.0.2"),
        Err(FetchError::Manifest(ManifestError::Downgrade))
    ));
    worker.join().unwrap();
}

#[test]
fn synthetic_signed_download_retries_mirror_and_returns_only_verified_bytes() {
    let key = SigningKey::from_bytes(&[31; 32]);
    let name = "Fixture-Setup-1.0.2.exe";
    let r2 = format!("{R2}uploader-v1.0.2/{name}");
    let github = format!("{GITHUB}uploader-v1.0.2/{name}");
    let source = format!("{R2}uploader/latest.json");
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": SCHEMA,
        "version": "1.0.2",
        "assets": {"windowsInstaller": {
            "name": name,
            "size": 4,
            "sha256": "770e607624d689265ca6c44884d0807d9b054d23c473c106c72be9de08b7376c",
            "urls": [&r2, &github]
        }}
    }))
    .unwrap();
    let sig = STANDARD.encode(key.sign(&manifest).to_bytes());
    let (mut get, worker) = fixture_server(pair(&source, &manifest, sig.as_bytes()).to_vec());
    // Explicit synthetic key, never the public check() entry point.
    let checked = check_with(
        &mut get,
        "1.0.1",
        Instant::now() + CHECK_BUDGET,
        |url, sig_url, raw, signature, current| {
            verify_manifest(
                url,
                sig_url,
                raw,
                signature,
                current,
                "windows-x64",
                &key.verifying_key(),
            )
        },
    )
    .unwrap();
    worker.join().unwrap();
    let installer = checked.installer.unwrap();
    let (mut get, worker) = fixture_server(vec![
        (r2.clone(), 200, b"bad!".to_vec()),
        (github.clone(), 200, b"good".to_vec()),
    ]);
    let mut file = download(&mut get, &installer, Duration::from_secs(2)).unwrap();
    let mut received = Vec::new();
    file.read_to_end(&mut received).unwrap();
    assert_eq!(received, b"good");
    worker.join().unwrap();

    // A zero total budget cannot open even a single mirror request.
    let mut no_request = |_: &str, _: Duration| panic!("expired budget made a request");
    assert!(matches!(
        download(&mut no_request, &installer, Duration::ZERO),
        Err(FetchError::Timeout)
    ));
    let (mut get, worker) = fixture_server(vec![
        (r2, 200, b"too long".to_vec()),
        (github, 200, b"bad!".to_vec()),
    ]);
    assert!(matches!(
        download(&mut get, &installer, Duration::from_secs(2)),
        Err(FetchError::Integrity)
    ));
    worker.join().unwrap();
}
