//! One-shot, origin-bound mutation transport. Neither a retry loop nor a job store.
use super::{AuthError, PairingBinding, Site, Vault, Wire, bound_credential, vault::fingerprint};
use crate::evidence::{
    EVIDENCE_SCHEMA, MAX_EVIDENCE_BYTES, PreparedRequest, V1_SEMANTIC_PROFILE, valid_digest,
    valid_guid,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::{Body, http::Response};

pub(crate) const MAX_ARCHIVE_BYTES: usize = 10 * 1024 * 1024;
const MAX_RECEIPT_BYTES: u64 = 64 * 1024;
pub(super) const UPLOADER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    Synced,
    NeedsAttention,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceReceipt {
    pub status: EvidenceStatus,
    pub import_id: String,
    pub match_map_id: String,
    pub demo_sha256: String,
    pub issue_codes: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveStatus {
    Stored,
    AlreadyStored,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveReceipt {
    pub status: ArchiveStatus,
    pub import_id: String,
    pub archive_sha256: String,
    pub byte_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precondition: Option<String>,
}

/// The durable job must verify the original export, refetch the directory,
/// and confirm the current receipt/revision before passing this descriptor.
pub struct ArchiveUpload<'a> {
    pub import_id: &'a str,
    pub match_map_id: &'a str,
    pub evidence_revision: &'a str,
    pub demo_sha256: &'a str,
    pub archive_sha256: &'a str,
    pub schema_version: &'a str,
    pub exporter_version: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RejectionCode {
    ClientUpdateRequired,
    ContentConflict,
    ValidationFailed,
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnconfirmedReason {
    Timeout,
    Connection,
    Redirect,
    Server,
    InvalidReceipt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "outcome",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MutationError {
    /// Rejected locally, before opening a connection.
    InvalidRequest,
    Rejected {
        http_status: u16,
        code: RejectionCode,
        retry_after_seconds: Option<u32>,
    },
    /// This client cannot know whether the server committed. Do not invent a
    /// receipt, change the idempotency key, or automatically resubmit.
    Unconfirmed {
        reason: UnconfirmedReason,
        http_status: Option<u16>,
    },
}

/// Authenticated transport using one frozen website identity and its corresponding
/// native-store token. The public constructor only enables the current isolated
/// candidate gate. The HTTP/origin code is shared with normal authorized reads.
pub struct AuthorizedTransport {
    wire: Wire,
    binding: PairingBinding,
    bearer: String,
}

impl AuthorizedTransport {
    pub fn isolated(site: Site) -> Result<Self, AuthError> {
        if !site.is_loopback() {
            return Err(AuthError::MutationRequiresLoopback);
        }
        let store = super::NativeVault::available()?;
        let _guard = super::mutation_lock()?;
        Self::isolated_with(site, &store)
    }

    fn isolated_with(site: Site, store: &impl Vault) -> Result<Self, AuthError> {
        if !site.is_loopback() {
            return Err(AuthError::MutationRequiresLoopback);
        }
        let (binding, bearer) = bound_credential(&site, store)?;
        Ok(Self {
            wire: Wire::for_mutation(site),
            binding,
            bearer,
        })
    }

    /// Compare this binding with the durable job before executing a write.
    pub fn binding(&self) -> &PairingBinding {
        &self.binding
    }

    pub fn targets(&self) -> Result<serde_json::Value, AuthError> {
        super::validate_directory(self.wire.events(&self.bearer, true)?)
    }

    pub fn post_evidence(
        &self,
        frozen: &PreparedRequest,
    ) -> Result<EvidenceReceipt, MutationError> {
        let expected = validate_frozen(frozen)?;
        let response = self
            .wire
            .post_frozen(&self.bearer, frozen)
            .map_err(unknown_transport)?;
        let envelope: EvidenceWire = read_mutation(response)?;
        let import_id = envelope
            .import_id
            .filter(|s| valid_guid(s))
            .ok_or_else(invalid_receipt)?;
        if envelope.match_map_id != expected.target.match_map_id
            || envelope.demo_sha256 != expected.source.demo_sha256
        {
            return Err(invalid_receipt());
        }
        Ok(EvidenceReceipt {
            status: envelope.status,
            import_id,
            match_map_id: envelope.match_map_id,
            demo_sha256: envelope.demo_sha256,
            issue_codes: envelope
                .issues
                .into_iter()
                .map(|i| {
                    if !i.code.is_empty()
                        && i.code.len() <= 96
                        && i.code
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                    {
                        i.code
                    } else {
                        "SITE_VALIDATION_ISSUE".into()
                    }
                })
                .collect(),
        })
    }

    pub fn put_archive(
        &self,
        request: &ArchiveUpload<'_>,
    ) -> Result<ArchiveReceipt, MutationError> {
        validate_archive(request)?;
        let response = self
            .wire
            .put_frozen_archive(&self.bearer, request)
            .map_err(unknown_transport)?;
        let receipt: ArchiveReceipt = read_mutation(response)?;
        if receipt.import_id != request.import_id
            || receipt.archive_sha256 != request.archive_sha256
            || receipt.byte_size != request.bytes.len() as u64
            || receipt.precondition.as_deref() != Some("current/1")
        {
            return Err(invalid_receipt());
        }
        Ok(receipt)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceWire {
    status: EvidenceStatus,
    import_id: Option<String>,
    match_map_id: String,
    demo_sha256: String,
    issues: Vec<IssueCode>,
}
#[derive(Deserialize)]
struct IssueCode {
    code: String,
}

#[derive(Deserialize)]
struct Expected {
    contract: ContractHeader,
    target: TargetHeader,
    source: SourceHeader,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContractHeader {
    contract_version: String,
    semantic_profile: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetHeader {
    match_map_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceHeader {
    demo_sha256: String,
}

fn validate_frozen(frozen: &PreparedRequest) -> Result<Expected, MutationError> {
    let invalid = MutationError::InvalidRequest;
    if frozen.body.len() > MAX_EVIDENCE_BYTES
        || frozen.body.is_empty()
        || !valid_digest(&frozen.digest)
        || fingerprint(&frozen.body) != frozen.digest
    {
        return Err(invalid);
    }
    let parsed: Expected = serde_json::from_slice(&frozen.body).map_err(|_| invalid)?;
    if parsed.contract.contract_version != EVIDENCE_SCHEMA
        || parsed.contract.semantic_profile != V1_SEMANTIC_PROFILE
        || !valid_guid(&parsed.target.match_map_id)
        || !valid_digest(&parsed.source.demo_sha256)
        || frozen.idempotency_key != format!("dak:{}:{}", parsed.target.match_map_id, frozen.digest)
    {
        return Err(invalid);
    }
    Ok(parsed)
}

fn validate_archive(request: &ArchiveUpload<'_>) -> Result<(), MutationError> {
    let valid_exporter = request.exporter_version.len() <= 64
        && request
            .exporter_version
            .split_once('/')
            .is_some_and(|(name, version)| {
                !name.is_empty()
                    && !version.is_empty()
                    && name
                        .bytes()
                        .chain(version.bytes())
                        .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
            });
    if request.bytes.len() > MAX_ARCHIVE_BYTES
        || !request.bytes.starts_with(b"PK\x03\x04")
        || !valid_guid(request.import_id)
        || !valid_guid(request.match_map_id)
        || !valid_digest(request.evidence_revision)
        || !valid_digest(request.demo_sha256)
        || !valid_digest(request.archive_sha256)
        || !valid_exporter
        || !matches!(
            request.schema_version,
            "cs2-demo-format/3.0" | "cs2-demo-format/3.1" | "cs2-demo-format/3.2"
        )
        || fingerprint(request.bytes) != request.archive_sha256
    {
        return Err(MutationError::InvalidRequest);
    }
    Ok(())
}

fn invalid_receipt() -> MutationError {
    MutationError::Unconfirmed {
        reason: UnconfirmedReason::InvalidReceipt,
        http_status: Some(200),
    }
}

fn unknown_transport(error: ureq::Error) -> MutationError {
    let reason = match error {
        ureq::Error::Timeout(_) => UnconfirmedReason::Timeout,
        _ => UnconfirmedReason::Connection,
    };
    MutationError::Unconfirmed {
        reason,
        http_status: None,
    }
}

fn read_mutation<T: DeserializeOwned>(mut response: Response<Body>) -> Result<T, MutationError> {
    let status = response.status().as_u16();
    match status {
        200 => {
            let body = response
                .body_mut()
                .with_config()
                .limit(MAX_RECEIPT_BYTES)
                .read_to_vec()
                .map_err(|_| invalid_receipt())?;
            serde_json::from_slice(&body).map_err(|_| invalid_receipt())
        }
        300..=399 | 408 | 500..=599 => {
            let reason = match status {
                408 => UnconfirmedReason::Timeout,
                300..=399 => UnconfirmedReason::Redirect,
                _ => UnconfirmedReason::Server,
            };
            Err(MutationError::Unconfirmed {
                reason,
                http_status: Some(status),
            })
        }
        400..=499 => {
            let retry_after_seconds = response
                .headers()
                .get("retry-after")
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.parse().ok());
            let body = response
                .body_mut()
                .with_config()
                .limit(MAX_RECEIPT_BYTES)
                .read_to_vec()
                .ok();
            let parsed: Option<serde_json::Value> =
                body.as_deref().and_then(|b| serde_json::from_slice(b).ok());
            let code = match parsed
                .as_ref()
                .and_then(|v| v.pointer("/error/code"))
                .and_then(serde_json::Value::as_str)
            {
                Some("CLIENT_UPDATE_REQUIRED") if status == 409 => {
                    RejectionCode::ClientUpdateRequired
                }
                Some("CONTENT_CONFLICT") if status == 409 => RejectionCode::ContentConflict,
                Some("VALIDATION_FAILED") => RejectionCode::ValidationFailed,
                _ if status == 401 => RejectionCode::Unauthorized,
                _ if status == 403 => RejectionCode::Forbidden,
                _ if status == 404 => RejectionCode::NotFound,
                _ if status == 429 => RejectionCode::RateLimited,
                _ => RejectionCode::Other,
            };
            Err(MutationError::Rejected {
                http_status: status,
                code,
                retry_after_seconds,
            })
        }
        _ => Err(MutationError::Unconfirmed {
            reason: UnconfirmedReason::InvalidReceipt,
            http_status: Some(status),
        }),
    }
}

#[cfg(test)]
mod tests;
