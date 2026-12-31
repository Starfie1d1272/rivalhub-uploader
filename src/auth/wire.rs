//! Checked origin and read/start/poll transport. No redirects, cookies,
//! arbitrary client paths, server text passthrough, or production default.
use super::{
    AuthError,
    mutation::{ArchiveUpload, UPLOADER_VERSION},
};
use crate::evidence::PreparedRequest;
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, Body, http::Response};
use url::{Host, Url};

const PREFIX: &str = "/api/integrations/dak";
const PAIR_BODY_LIMIT: u64 = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    origin: String,
    loopback: bool,
}
#[cfg(feature = "legacy-fixture")]
fn literal_fixture_origin(raw: &str) -> Option<()> {
    // The URL parser canonicalizes exotic IPv4 spellings. Only accept the two
    // literal host spellings before handing the origin to the shared parser.
    let (_, authority) = raw.split_once("://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let suffix = authority
        .strip_prefix("127.0.0.1")
        .or_else(|| authority.strip_prefix("[::1]"))?;
    if !suffix.is_empty()
        && !suffix.strip_prefix(':').is_some_and(|port| {
            !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port > 0)
        })
    {
        return None;
    }
    Some(())
}

impl Site {
    pub fn parse(raw: &str) -> Result<Self, AuthError> {
        #[cfg(feature = "legacy-fixture")]
        literal_fixture_origin(raw).ok_or(AuthError::InvalidSite)?;
        let u = Url::parse(raw.trim()).map_err(|_| AuthError::InvalidSite)?;
        let loopback = match u.host().ok_or(AuthError::InvalidSite)? {
            // The private package never resolves a hostname: an overridden
            // localhost mapping must not reach a network or a legacy vault item.
            Host::Domain(host) => !cfg!(feature = "private-candidate") && host == "localhost",
            Host::Ipv4(address) => address == std::net::Ipv4Addr::LOCALHOST,
            Host::Ipv6(address) => address == std::net::Ipv6Addr::LOCALHOST,
        };
        if cfg!(feature = "private-candidate") && !loopback {
            return Err(AuthError::InvalidSite);
        }
        if !u.username().is_empty()
            || u.password().is_some()
            || u.path() != "/"
            || u.query().is_some()
            || u.fragment().is_some()
            || (u.scheme() != "https" && !(u.scheme() == "http" && loopback))
        {
            return Err(AuthError::InvalidSite);
        }
        Ok(Self {
            origin: u.origin().ascii_serialization(),
            loopback,
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn is_loopback(&self) -> bool {
        self.loopback
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{PREFIX}{path}", self.origin())
    }

    pub(super) fn authorize_url(&self, raw: &str, id: &str) -> Result<String, AuthError> {
        let u = Url::parse(raw).map_err(|_| AuthError::InvalidResponse)?;
        if u.origin().ascii_serialization() != self.origin
            || !u.username().is_empty()
            || u.password().is_some()
            || u.fragment().is_some()
            || u.path() != "/integrations/dak/connect"
            || !u.query_pairs().eq([("pairingId".into(), id.into())])
        {
            return Err(AuthError::InvalidResponse);
        }
        Ok(u.into())
    }
}

pub(super) struct Wire {
    site: Site,
    agent: Agent,
}

impl Wire {
    pub(super) fn new(site: Site) -> Self {
        Self::with_timeout(site, Duration::from_secs(20), 4)
    }

    pub(super) fn for_mutation(site: Site) -> Self {
        Self::with_timeout(site, Duration::from_secs(45), 0)
    }

    fn with_timeout(site: Site, timeout: Duration, max_idle_connections: usize) -> Self {
        let config = Agent::config_builder()
            .proxy(None)
            .max_idle_connections(max_idle_connections)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(timeout));
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let config = config.tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        );
        let config = config.build();
        Self {
            site,
            agent: config.into(),
        }
    }

    pub(super) fn site(&self) -> &Site {
        &self.site
    }

    pub(super) fn start<T: DeserializeOwned>(&self) -> Result<T, AuthError> {
        let response = self
            .agent
            .post(self.site.endpoint("/pairing/start"))
            .header("accept", "application/json")
            .send_empty()
            .map_err(map_transport)?;
        read(response, 201, PAIR_BODY_LIMIT)
    }

    pub(super) fn poll<T: DeserializeOwned>(
        &self,
        payload: &impl Serialize,
    ) -> Result<T, AuthError> {
        let body = serde_json::to_vec(payload).map_err(|_| AuthError::InvalidResponse)?;
        let response = self
            .agent
            .post(self.site.endpoint("/pairing/poll?activePairingId=1"))
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .send(body.as_slice())
            .map_err(map_transport)?;
        read(response, 200, PAIR_BODY_LIMIT)
    }

    pub(super) fn revoke(&self, token: &str, pairing_id: &str) -> Result<bool, AuthError> {
        if !crate::evidence::valid_guid(pairing_id) {
            return Err(AuthError::NoPairingIdentity);
        }
        let response = self
            .agent
            .delete(self.site.endpoint(&format!("/pairings/{pairing_id}")))
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .call()
            .map_err(map_transport)?;
        #[derive(serde::Deserialize)]
        struct Revocation {
            revoked: bool,
        }
        let result: Revocation = read(response, 200, PAIR_BODY_LIMIT)?;
        Ok(result.revoked)
    }

    pub(super) fn post_frozen(
        &self,
        bearer: &str,
        frozen: &PreparedRequest,
    ) -> Result<Response<Body>, ureq::Error> {
        self.agent
            .post(self.site.endpoint("/evidence"))
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/json")
            .header("x-uploader-version", UPLOADER_VERSION)
            .header("idempotency-key", &frozen.idempotency_key)
            .send(frozen.body.as_slice())
    }

    pub(super) fn put_frozen_archive(
        &self,
        bearer: &str,
        request: &ArchiveUpload<'_>,
    ) -> Result<Response<Body>, ureq::Error> {
        self.agent
            .put(
                self.site
                    .endpoint(&format!("/imports/{}/archive", request.import_id)),
            )
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/zip")
            .header("x-demo-sha256", request.demo_sha256)
            .header("x-archive-sha256", request.archive_sha256)
            .header("x-archive-current-map", request.match_map_id)
            .header("x-archive-current-revision", request.evidence_revision)
            .header("x-schema-version", request.schema_version)
            .header("x-exporter-version", request.exporter_version)
            .send(request.bytes)
    }

    pub(super) fn events(
        &self,
        token: &str,
        archive_precondition: bool,
    ) -> Result<serde_json::Value, AuthError> {
        let response = self
            .agent
            .get(self.site.endpoint(if archive_precondition {
                "/events?seriesDisposition=1&archiveStatus=1&archivePrecondition=1"
            } else {
                "/events?seriesDisposition=1&archiveStatus=1"
            }))
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .call()
            .map_err(map_transport)?;
        read(response, 200, crate::evidence::MAX_DIRECTORY_BYTES)
    }
}

fn map_transport(error: ureq::Error) -> AuthError {
    match error {
        ureq::Error::Timeout(_) => AuthError::Timeout,
        _ => AuthError::Transport,
    }
}

fn read<T: DeserializeOwned>(
    mut response: Response<Body>,
    expected_status: u16,
    limit: u64,
) -> Result<T, AuthError> {
    let status = response.status().as_u16();
    if status != expected_status {
        if (300..399).contains(&status) {
            return Err(AuthError::Redirect);
        }
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.parse::<u32>().ok());
        return Err(AuthError::Http {
            status,
            retry_after,
        });
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|err| match err {
            ureq::Error::Timeout(_) => AuthError::Timeout,
            _ => AuthError::InvalidResponse,
        })?;
    serde_json::from_slice(&body).map_err(|_| AuthError::InvalidResponse)
}
