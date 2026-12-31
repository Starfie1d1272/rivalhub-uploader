//! Read-only candidate check and download policy. The caller supplies a GET
//! transport that honors the remaining request budget, including response reads.
//! No production transport, user state, update directory or installer launch is wired.

use super::{
    GITHUB, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, ManifestError, R2, VerifiedInstaller,
    stable_version, verify_windows_manifest,
};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    time::{Duration, Instant},
};
use ureq::{Body, http::Response};

const CHECK_BUDGET: Duration = Duration::from_secs(5);
const GITHUB_DISCOVERY: &str =
    "https://api.github.com/repos/Starfie1d1272/cs2-demo-analysis-kit/releases?per_page=10";
const DISCOVERY_LIMIT: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum FetchError {
    Timeout,
    Transport,
    Http(u16),
    Size,
    NoRelease,
    Manifest(ManifestError),
    Integrity,
    LocalIo,
}

impl From<ureq::Error> for FetchError {
    fn from(value: ureq::Error) -> Self {
        match value {
            ureq::Error::Timeout(_) => Self::Timeout,
            ureq::Error::BodyExceedsLimit(_) => Self::Size,
            _ => Self::Transport,
        }
    }
}

type Get<'a> = dyn FnMut(&str, Duration) -> Result<Response<Body>, ureq::Error> + 'a;

/// Keep the exact authenticated bytes and their source for subsequent work.
/// An authenticated current version has no installer.
pub struct CheckedManifest {
    pub manifest_url: String,
    pub manifest: Vec<u8>,
    pub signature: Vec<u8>,
    pub installer: Option<VerifiedInstaller>,
}

fn remaining(deadline: Instant) -> Result<Duration, FetchError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(FetchError::Timeout)
}

fn get_response(
    get: &mut Get<'_>,
    url: &str,
    deadline: Instant,
) -> Result<Response<Body>, FetchError> {
    let response = get(url, remaining(deadline)?)?;
    remaining(deadline)?;
    if response.status().as_u16() != 200 {
        return Err(FetchError::Http(response.status().as_u16()));
    }
    Ok(response)
}

fn get_bytes(
    get: &mut Get<'_>,
    url: &str,
    limit: u64,
    deadline: Instant,
) -> Result<Vec<u8>, FetchError> {
    let bytes = get_response(get, url, deadline)?
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()?;
    remaining(deadline)?;
    Ok(bytes)
}

fn discover_github(get: &mut Get<'_>, deadline: Instant) -> Result<String, FetchError> {
    let bytes = get_bytes(get, GITHUB_DISCOVERY, DISCOVERY_LIMIT, deadline)?;
    let releases: Vec<serde_json::Value> =
        serde_json::from_slice(&bytes).map_err(|_| FetchError::NoRelease)?;
    releases
        .iter()
        .filter(|item| {
            item.get("draft").and_then(|value| value.as_bool()) == Some(false)
                && item.get("prerelease").and_then(|value| value.as_bool()) == Some(false)
        })
        .find_map(|item| {
            let tag = item.get("tag_name")?.as_str()?;
            let raw = tag.strip_prefix("uploader-v")?;
            let version = stable_version(raw)?;
            (version.to_string() == raw).then(|| format!("{GITHUB}{tag}/uploader-manifest.json"))
        })
        .ok_or(FetchError::NoRelease)
}

/// Stock trust root, fixed R2/GitHub source identities and one five-second
/// manifest check deadline. Test transports can replay these identities locally.
pub fn check(get: &mut Get<'_>, current_version: &str) -> Result<CheckedManifest, FetchError> {
    check_with(
        get,
        current_version,
        Instant::now() + CHECK_BUDGET,
        |url, sig_url, manifest, signature, current| {
            verify_windows_manifest(url, sig_url, manifest, signature, current, "windows-x64")
        },
    )
}

fn check_with(
    get: &mut Get<'_>,
    current_version: &str,
    deadline: Instant,
    verify: impl Fn(&str, &str, &[u8], &[u8], &str) -> Result<Option<VerifiedInstaller>, ManifestError>,
) -> Result<CheckedManifest, FetchError> {
    stable_version(current_version).ok_or(FetchError::Manifest(ManifestError::Version))?;
    let pair = |get: &mut Get<'_>, manifest_url: String| {
        let signature_url = format!("{manifest_url}.sig");
        let manifest = get_bytes(get, &manifest_url, MAX_MANIFEST_BYTES as u64, deadline)?;
        let signature = get_bytes(get, &signature_url, MAX_SIGNATURE_BYTES as u64, deadline)?;
        let installer = verify(
            &manifest_url,
            &signature_url,
            &manifest,
            &signature,
            current_version,
        )
        .map_err(FetchError::Manifest)?;
        remaining(deadline)?;
        Ok(CheckedManifest {
            manifest_url,
            manifest,
            signature,
            installer,
        })
    };
    let primary_error = match pair(get, format!("{R2}uploader/latest.json")) {
        Ok(checked) => return Ok(checked),
        // Authenticated version/platform/metadata policy failures are not
        // availability failures. In particular do not fall back after downgrade.
        Err(FetchError::Manifest(error)) if error != ManifestError::Authenticity => {
            return Err(FetchError::Manifest(error));
        }
        Err(error) => error,
    };
    if remaining(deadline).is_err() {
        return Err(FetchError::Timeout);
    }
    if remaining(deadline)? <= Duration::from_millis(200) {
        return Err(primary_error);
    }
    let fallback = discover_github(get, deadline).and_then(|url| pair(get, url));
    // Preserve authenticity failure when fallback also has no authenticated
    // result; a verified fallback remains explicitly identified by its URL.
    match fallback {
        Err(error @ FetchError::Manifest(_)) => Err(error),
        Err(_) if primary_error == FetchError::Manifest(ManifestError::Authenticity) => {
            Err(primary_error)
        }
        result => result,
    }
}

/// Read signed mirrors under one caller-selected download budget. Return an
/// anonymous, verified temporary file at offset zero; unsuccessful files drop.
/// No file is published or named at an installation path.
pub fn download(
    get: &mut Get<'_>,
    installer: &VerifiedInstaller,
    budget: Duration,
) -> Result<File, FetchError> {
    let deadline = Instant::now()
        .checked_add(budget)
        .ok_or(FetchError::Timeout)?;
    let mut last = FetchError::Transport;
    let mut integrity_failed = false;
    for url in installer.urls() {
        match download_one(get, url, installer, deadline) {
            Ok(file) => return Ok(file),
            Err(FetchError::LocalIo) => return Err(FetchError::LocalIo),
            Err(FetchError::Integrity) => integrity_failed = true,
            Err(error) => last = error,
        }
        if remaining(deadline).is_err() {
            last = FetchError::Timeout;
            break;
        }
    }
    if integrity_failed {
        Err(FetchError::Integrity)
    } else {
        Err(last)
    }
}

fn download_one(
    get: &mut Get<'_>,
    url: &str,
    installer: &VerifiedInstaller,
    deadline: Instant,
) -> Result<File, FetchError> {
    let mut response = get_response(get, url, deadline)?;
    let mut reader = response.body_mut().as_reader().take(installer.size() + 1);
    let mut file = tempfile::tempfile().map_err(|_| FetchError::LocalIo)?;
    let mut block = [0; 64 * 1024];
    loop {
        remaining(deadline)?;
        let count = match reader.read(&mut block) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                return Err(FetchError::Timeout);
            }
            Err(_) => return Err(FetchError::Transport),
        };
        file.write_all(&block[..count])
            .map_err(|_| FetchError::LocalIo)?;
    }
    file.rewind().map_err(|_| FetchError::LocalIo)?;
    installer.verify_bytes(&mut file).map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidData {
            FetchError::Integrity
        } else {
            FetchError::LocalIo
        }
    })?;
    remaining(deadline)?;
    file.rewind().map_err(|_| FetchError::LocalIo)?;
    Ok(file)
}

#[cfg(test)]
mod tests;
