//! Read-only verification of the legacy Windows installer's signed metadata.
//! The caller must supply both exact response bodies from the indicated source;
//! this module does not follow redirects, stage files, or launch updates.

#[cfg(any(test, feature = "legacy-fixture"))]
pub mod fetch;

use std::io::{self, Read};

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_SIGNATURE_BYTES: usize = 4096;
const MAX_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;
const SCHEMA: &str = "cs2-demo-analysis-kit/uploader-distribution-1";
const R2: &str = "https://dakupdate.starfie1d.top/releases/";
const GITHUB: &str = "https://github.com/Starfie1d1272/cs2-demo-analysis-kit/releases/download/";
// Stock Uploader 1.0.1, python/src/cs2dak/uploader_update.py.
const PUBLIC_KEY: &str = "5mVTYMd5EKq1z5lys29WI7HcSHagzrTPtZhjdMSpLwA=";

#[derive(Debug, PartialEq, Eq)]
pub enum ManifestError {
    Source,
    Authenticity,
    Platform,
    Version,
    Downgrade,
    Metadata,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedInstaller {
    version: Version,
    name: String,
    size: u64,
    sha256: String,
    urls: Vec<String>,
}

impl VerifiedInstaller {
    pub fn version(&self) -> &Version {
        &self.version
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn urls(&self) -> &[String] {
        &self.urls
    }

    /// Check the exact installer bytes, reading at most the signed size plus one.
    pub fn verify_bytes(&self, reader: impl Read) -> io::Result<()> {
        let mut reader = reader.take(self.size + 1);
        let mut hasher = Sha256::new();
        let mut block = [0; 64 * 1024];
        loop {
            let count = match reader.read(&mut block) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if count == 0 {
                break;
            }
            hasher.update(&block[..count]);
        }
        let actual_size = self.size + 1 - reader.limit();
        let actual_sha256: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if actual_size != self.size || actual_sha256 != self.sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "installer size or SHA-256 mismatch",
            ));
        }
        Ok(())
    }
}

/// Authenticate the unchanged metadata pair before reading any JSON.
/// Returns `None` for an already current, authenticated release. macOS remains
/// manual; the legacy update schema selects the platform via `windowsInstaller`.
pub fn verify_windows_manifest(
    manifest_url: &str,
    signature_url: &str,
    manifest: &[u8],
    signature: &[u8],
    current_version: &str,
    expected_platform: &str,
) -> Result<Option<VerifiedInstaller>, ManifestError> {
    let key = STANDARD
        .decode(PUBLIC_KEY)
        .map_err(|_| ManifestError::Authenticity)?;
    let key = key.try_into().map_err(|_| ManifestError::Authenticity)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| ManifestError::Authenticity)?;
    verify_manifest(
        manifest_url,
        signature_url,
        manifest,
        signature,
        current_version,
        expected_platform,
        &key,
    )
}

fn verify_manifest(
    manifest_url: &str,
    signature_url: &str,
    manifest: &[u8],
    signature: &[u8],
    current_version: &str,
    expected_platform: &str,
    key: &VerifyingKey,
) -> Result<Option<VerifiedInstaller>, ManifestError> {
    if expected_platform != "windows-x64" {
        return Err(ManifestError::Platform);
    }
    let current = stable_version(current_version).ok_or(ManifestError::Version)?;
    let source = manifest_source(manifest_url, signature_url)?;
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::Metadata);
    }
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(ManifestError::Authenticity);
    }
    let signature: Vec<_> = signature
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let signature = STANDARD
        .decode(signature)
        .map_err(|_| ManifestError::Authenticity)?;
    let signature = Signature::from_slice(&signature).map_err(|_| ManifestError::Authenticity)?;
    key.verify_strict(manifest, &signature)
        .map_err(|_| ManifestError::Authenticity)?;

    let data: Distribution =
        serde_json::from_slice(manifest).map_err(|_| ManifestError::Metadata)?;
    if data.schema_version != SCHEMA {
        return Err(ManifestError::Metadata);
    }
    let version = stable_version(&data.version).ok_or(ManifestError::Version)?;
    if source.is_some_and(|source| source != version) {
        return Err(ManifestError::Source);
    }
    match version.cmp(&current) {
        std::cmp::Ordering::Equal => return Ok(None),
        std::cmp::Ordering::Less => return Err(ManifestError::Downgrade),
        std::cmp::Ordering::Greater => {}
    }

    let asset = data
        .assets
        .and_then(|assets| assets.windows_installer)
        .ok_or(ManifestError::Metadata)?;
    if !safe_installer_name(&asset.name)
        || !(1..=MAX_INSTALLER_BYTES).contains(&asset.size)
        || asset.sha256.len() != 64
        || !asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || asset.urls.is_empty()
        || !asset
            .urls
            .iter()
            .all(|url| installer_url(url, &version, &asset.name))
    {
        return Err(ManifestError::Metadata);
    }
    Ok(Some(VerifiedInstaller {
        version,
        name: asset.name,
        size: asset.size,
        sha256: asset.sha256.to_ascii_lowercase(),
        urls: asset.urls,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Distribution {
    schema_version: String,
    version: String,
    assets: Option<Assets>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assets {
    windows_installer: Option<Installer>,
}

#[derive(Deserialize)]
struct Installer {
    name: String,
    size: u64,
    sha256: String,
    urls: Vec<String>,
}

fn stable_version(version: &str) -> Option<Version> {
    let version = Version::parse(version.trim()).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(version)
}

fn manifest_source(manifest: &str, signature: &str) -> Result<Option<Version>, ManifestError> {
    if signature.strip_suffix(".sig") != Some(manifest) {
        return Err(ManifestError::Source);
    }
    if manifest.strip_prefix(R2) == Some("uploader/latest.json") {
        return Ok(None);
    }
    let version = manifest
        .strip_prefix(R2)
        .or_else(|| manifest.strip_prefix(GITHUB))
        .and_then(|tail| tail.strip_prefix("uploader-v"))
        .and_then(|tail| tail.strip_suffix("/uploader-manifest.json"))
        .and_then(|raw| stable_version(raw).filter(|version| version.to_string() == raw))
        .ok_or(ManifestError::Source)?;
    Ok(Some(version))
}

fn safe_installer_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".exe") else {
        return false;
    };
    if stem.is_empty()
        || name.len() > 255
        || name.contains("..")
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    // DOS device names are reserved even when followed by an extension.
    let base = stem.split('.').next().unwrap_or("").to_ascii_uppercase();
    !matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !((base.starts_with("COM") || base.starts_with("LPT"))
            && base.len() == 4
            && matches!(base.as_bytes()[3], b'1'..=b'9'))
}

fn installer_url(raw: &str, version: &Version, name: &str) -> bool {
    // The raw path must be in a stock release form, not a parser-normalized
    // traversal, percent-encoded path, arbitrary proxy destination, or credential URL.
    // The old parser allowed other version-marked paths on allowed hosts. These
    // are the publisher forms, not a policy for validating download redirects.
    let tag_path = format!("uploader-v{version}/{name}");
    let old_tag_path = format!("v{version}/{name}");
    if raw
        .strip_prefix(R2)
        .is_some_and(|tail| tail == tag_path || tail == old_tag_path)
    {
        return true;
    }
    let github_asset = |url: &str| {
        url.strip_prefix(GITHUB)
            .is_some_and(|tail| tail == tag_path || tail == old_tag_path)
    };
    if github_asset(raw) {
        return true;
    }
    [
        "https://ghfast.top/",
        "https://gh-proxy.com/",
        "https://ghproxy.net/",
    ]
    .iter()
    .any(|prefix| raw.strip_prefix(*prefix).is_some_and(github_asset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    const STOCK_MANIFEST: &[u8] = include_bytes!("../tests/fixtures/uploader-1.0.1-manifest.json");
    const STOCK_SIGNATURE: &[u8] =
        include_bytes!("../tests/fixtures/uploader-1.0.1-manifest.json.sig");
    const LATEST: &str = "https://dakupdate.starfie1d.top/releases/uploader/latest.json";
    const LATEST_SIG: &str = "https://dakupdate.starfie1d.top/releases/uploader/latest.json.sig";

    #[test]
    fn stock_exact_bytes_authenticate_from_both_sources() {
        for source in [
            LATEST.to_owned(),
            format!("{GITHUB}uploader-v1.0.1/uploader-manifest.json"),
        ] {
            let verify = |manifest: &[u8], signature: &[u8], version: &str, platform: &str| {
                verify_windows_manifest(
                    &source,
                    &format!("{source}.sig"),
                    manifest,
                    signature,
                    version,
                    platform,
                )
            };
            let installer = verify(STOCK_MANIFEST, STOCK_SIGNATURE, "1.0.0", "windows-x64")
                .unwrap()
                .unwrap();
            assert_eq!(installer.version().to_string(), "1.0.1");
            assert_eq!(installer.name(), "RivalHub-Demo-Uploader-Setup-1.0.1.exe");
            assert_eq!(installer.size(), 19_606_935);
            assert_eq!(
                installer.sha256(),
                "a9f0a129e6a64c194f63150f214aa9b7f83cf51b96f7f40d1eaf447c06b2c243"
            );
            assert_eq!(installer.urls().len(), 5);
            assert_eq!(
                verify(STOCK_MANIFEST, STOCK_SIGNATURE, "1.0.1", "windows-x64"),
                Ok(None)
            );
            assert_eq!(
                verify(STOCK_MANIFEST, STOCK_SIGNATURE, "1.0.2", "windows-x64"),
                Err(ManifestError::Downgrade)
            );
            assert_eq!(
                verify(STOCK_MANIFEST, STOCK_SIGNATURE, "1.0.0", "macos-arm64"),
                Err(ManifestError::Platform)
            );
            let mut altered = STOCK_MANIFEST.to_vec();
            altered.push(b' ');
            assert_eq!(
                verify(&altered, STOCK_SIGNATURE, "1.0.0", "windows-x64"),
                Err(ManifestError::Authenticity)
            );
            assert_eq!(
                verify(STOCK_MANIFEST, b"not a signature", "1.0.0", "windows-x64"),
                Err(ManifestError::Authenticity)
            );
        }
        assert_eq!(
            verify_windows_manifest(
                LATEST,
                &format!("{GITHUB}uploader-v1.0.1/uploader-manifest.json.sig"),
                STOCK_MANIFEST,
                STOCK_SIGNATURE,
                "1.0.0",
                "windows-x64"
            ),
            Err(ManifestError::Source)
        );
        let wrong_version = format!("{GITHUB}uploader-v1.0.2/uploader-manifest.json");
        assert_eq!(
            verify_windows_manifest(
                &wrong_version,
                &format!("{wrong_version}.sig"),
                STOCK_MANIFEST,
                STOCK_SIGNATURE,
                "1.0.0",
                "windows-x64"
            ),
            Err(ManifestError::Source)
        );
    }

    #[test]
    fn authenticated_malformed_metadata_and_bad_installer_bytes_are_rejected() {
        let test_key = SigningKey::from_bytes(&[33; 32]);
        assert_eq!(
            verify_manifest(
                LATEST,
                LATEST_SIG,
                STOCK_MANIFEST,
                STOCK_SIGNATURE,
                "1.0.0",
                "windows-x64",
                &test_key.verifying_key(),
            ),
            Err(ManifestError::Authenticity)
        );
        let verify = |value: serde_json::Value| {
            let bytes = serde_json::to_vec(&value).unwrap();
            let signature = STANDARD.encode(test_key.sign(&bytes).to_bytes());
            verify_manifest(
                LATEST,
                LATEST_SIG,
                &bytes,
                signature.as_bytes(),
                "1.0.1",
                "windows-x64",
                &test_key.verifying_key(),
            )
        };
        let name = "RivalHub-Demo-Uploader-Setup-1.0.2.exe";
        let url = format!("{R2}uploader-v1.0.2/{name}");
        let manifest = json!({
            "schemaVersion": SCHEMA, "version": "1.0.2",
            "assets": {"windowsInstaller": {
                "name": name, "size": 4, "sha256": "770e607624d689265ca6c44884d0807d9b054d23c473c106c72be9de08b7376c",
                "urls": [url],
            }},
        });
        let installer = verify(manifest.clone()).unwrap().unwrap();
        assert!(installer.verify_bytes(&b"good"[..]).is_ok());
        for bytes in [&b"bad!"[..], &b"goo"[..], &b"good!"[..]] {
            assert_eq!(
                installer.verify_bytes(bytes).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }

        for (pointer, value, expected) in [
            (
                "/schemaVersion",
                json!("another-product"),
                ManifestError::Metadata,
            ),
            ("/version", json!("1.0.2-beta.1"), ManifestError::Version),
            (
                "/assets",
                json!({"windows": {"name": "portable.zip"}}),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/name",
                json!("../setup.exe"),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/name",
                json!("CON.exe"),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/size",
                json!(MAX_INSTALLER_BYTES + 1),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/sha256",
                json!("not-a-digest"),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/urls",
                json!([format!("{R2}uploader-v1.0.1/{name}")]),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/urls",
                json!([format!("{R2}uploader-v1.0.2/%2e%2e/{name}")]),
                ManifestError::Metadata,
            ),
            (
                "/assets/windowsInstaller/urls",
                json!([format!(
                    "https://ghfast.top/https://example.com/releases/uploader-v1.0.2/{name}"
                )]),
                ManifestError::Metadata,
            ),
        ] {
            let mut invalid = manifest.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            assert_eq!(verify(invalid), Err(expected), "{pointer}");
        }
    }
}
