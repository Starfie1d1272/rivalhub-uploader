//! Native RivalHub pairing and authorized directory reads. Tokens never
//! cross the CLI result boundary and there is no filesystem credential fallback.
mod mutation;
pub(crate) use mutation::MAX_ARCHIVE_BYTES;
mod vault;
pub use mutation::{
    ArchiveReceipt, ArchiveStatus, ArchiveUpload, AuthorizedTransport, EvidenceReceipt,
    EvidenceStatus, MutationError, RejectionCode, UnconfirmedReason,
};
mod wire;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use vault::{Item, NativeVault, Vault, fingerprint, mutation_lock};
pub use wire::Site;
use wire::Wire;

pub const PAIRING_CONTRACT_REVISION: &str = "b6416edc2c0059f305d71e76d26ac23f9a3d658d";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    InvalidSite,
    InvalidResponse,
    CredentialUnavailable,
    CredentialUnsupported,
    CredentialBusy,
    NoPairingIntent,
    PairingCancelled,
    NoCredential,
    NoPairingIdentity,
    MutationRequiresLoopback,
    Timeout,
    Transport,
    Redirect,
    Http {
        status: u16,
        retry_after: Option<u32>,
    },
}
impl AuthError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidSite => "INVALID_SITE_ORIGIN",
            Self::InvalidResponse => "SITE_RESPONSE_INVALID",
            Self::CredentialUnavailable => "CREDENTIAL_STORE_UNAVAILABLE",
            Self::CredentialUnsupported => "CREDENTIAL_STORE_UNSUPPORTED",
            Self::CredentialBusy => "PAIRING_BUSY",
            Self::NoPairingIntent => "PAIRING_NOT_STARTED",
            Self::PairingCancelled => "PAIRING_CANCELLED",
            Self::NoCredential => "PAIRING_REQUIRED",
            Self::NoPairingIdentity => "ACTIVE_PAIRING_ID_UNAVAILABLE",
            Self::MutationRequiresLoopback => "MUTATION_REQUIRES_ISOLATED_SITE",
            Self::Timeout => "SITE_TIMEOUT",
            Self::Transport => "SITE_CONNECTION_FAILED",
            Self::Redirect => "SITE_REDIRECT_BLOCKED",
            Self::Http { status: 401, .. } => "SITE_UNAUTHORIZED",
            Self::Http { status: 403, .. } => "SITE_SCOPE_DENIED",
            Self::Http { status: 429, .. } => "SITE_RATE_LIMITED",
            Self::Http { .. } => "SITE_REQUEST_FAILED",
        }
    }
    pub fn retryable(self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Transport
                | Self::CredentialBusy
                | Self::Http {
                    status: 429 | 500..=599,
                    ..
                }
        )
    }
    pub fn http_status(self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(status),
            _ => None,
        }
    }
    pub fn retry_after(self) -> Option<u32> {
        match self {
            Self::Http { retry_after, .. } => retry_after,
            _ => None,
        }
    }
}

/// Public fields copied from a validated, same-origin browser approval link.
/// The independently supplied poll token is never serialized here.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedPairing {
    pairing_id: String,
    authorize_url: String,
    expires_at: String,
}

impl StartedPairing {
    pub fn pairing_id(&self) -> &str {
        &self.pairing_id
    }
    pub fn expires_at(&self) -> &str {
        &self.expires_at
    }
    pub fn authorize_url(&self) -> &str {
        &self.authorize_url
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PairingState {
    Pending { expires_at: String },
    Authorized { active_pairing_id: Option<String> },
    Expired,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartWire {
    pairing_id: String,
    poll_token: String,
    authorize_url: String,
    expires_at: String,
}

// Expiry in this response belongs to the poll intent, not the long-lived
// authorized device token. Never expire active credentials on this value.
#[derive(Deserialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum PollWire {
    Pending {
        expires_at: String,
    },
    Authorized {
        access_token: String,
        active_pairing_id: Option<String>,
    },
    Expired,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Intent {
    pairing_id: String,
    poll_token: String,
}

/// No credential read or network request occurs unless this action is
/// explicitly called. Linux never silently switches to a test or file store.
pub fn start(site: Site) -> Result<StartedPairing, AuthError> {
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    start_with(&Wire::new(site), &store)
}

pub fn poll(site: Site) -> Result<PairingState, AuthError> {
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    poll_with(&Wire::new(site), &store)
}

/// A process-local authorization fence for one desktop pairing intent.
/// Cancellation is linearized with native credential persistence, not with
/// HTTP completion. Never expose or serialize this guard into the renderer.
#[derive(Clone)]
pub struct PairingPermit(Arc<Mutex<bool>>);

impl Default for PairingPermit {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(true)))
    }
}

impl PairingPermit {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if let Ok(mut active) = self.0.lock() {
            *active = false;
        }
    }

    pub fn is_active(&self) -> bool {
        self.0.lock().is_ok_and(|active| *active)
    }
}

/// Poll only the selected pending intent, and persist only while its permit
/// is still active. The mutation lock also protects against another process
/// starting, consuming, or replacing this intent during the network request.
pub fn poll_for(
    site: Site,
    expected_pairing_id: &str,
    permit: &PairingPermit,
) -> Result<PairingState, AuthError> {
    if !permit.is_active() {
        return Err(AuthError::PairingCancelled);
    }
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    poll_for_with(
        &Wire::new(site),
        &store,
        Some((expected_pairing_id, permit)),
    )
}

/// Forget only the specified pending intent. No network call or change to
/// an earlier active credential; absent/replaced intents are harmless no-ops.
pub fn cancel_pending(site: &Site, expected_pairing_id: &str) -> Result<(), AuthError> {
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    cancel_pending_with(site, &store, expected_pairing_id)
}

fn cancel_pending_with(
    site: &Site,
    store: &impl Vault,
    expected_pairing_id: &str,
) -> Result<(), AuthError> {
    let Some(secret) = store.read(site, Item::Pending)? else {
        return Ok(());
    };
    let intent: Intent =
        serde_json::from_str(&secret).map_err(|_| AuthError::CredentialUnavailable)?;
    if intent.pairing_id == expected_pairing_id {
        store.remove(site, Item::Pending)?;
    }
    Ok(())
}

/// Clear only this origin's local items. This does not revoke anything on
/// RivalHub; revocation needs the active website pairing's separate ID.
pub fn forget_locally(site: &Site) -> Result<(), AuthError> {
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    store.remove(site, Item::Pending)?;
    store.remove(site, Item::Identity)?;
    store.remove(site, Item::Active)
}

/// The returned JSON is a normal RivalHub V1 snapshot. It can be saved as a
/// local file and used by plan/prepare without any subsequent network read.
pub fn targets(site: Site) -> Result<Value, AuthError> {
    targets_with(&Wire::new(site), &NativeVault::available()?)
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairingBinding {
    pub origin: String,
    pub pairing_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredIdentity {
    pairing_id: String,
    token_fingerprint: String,
}

/// Local authenticated provenance; this does not recheck server revocation.
pub fn binding(site: &Site) -> Result<PairingBinding, AuthError> {
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    let (binding, _) = bound_credential(site, &store)?;
    Ok(binding)
}

/// Explicitly revoke the active website pairing, never the browser intent ID.
/// Older servers and legacy credentials without a matched active ID cannot
/// call this operation; an operator can revoke them in RivalHub directly.
pub fn revoke(site: Site) -> Result<RevocationOutcome, AuthError> {
    let store = NativeVault::available()?;
    let _guard = mutation_lock()?;
    revoke_with(&Wire::new(site), &store)
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevocationOutcome {
    pub revoked: bool,
    pub local_credential_removed: bool,
}

fn revoke_with(wire: &Wire, store: &impl Vault) -> Result<RevocationOutcome, AuthError> {
    let (binding, bearer) = bound_credential(wire.site(), store)?;
    let revoked = wire.revoke(&bearer, &binding.pairing_id)?;
    let local_credential_removed = store
        .remove(wire.site(), Item::Active)
        .and_then(|_| store.remove(wire.site(), Item::Identity))
        .is_ok();
    Ok(RevocationOutcome {
        revoked,
        local_credential_removed,
    })
}

fn bound_credential(
    site: &Site,
    store: &impl Vault,
) -> Result<(PairingBinding, String), AuthError> {
    let token = store
        .read(site, Item::Active)?
        .filter(|t| valid_token(t))
        .ok_or(AuthError::NoCredential)?;
    let saved = store
        .read(site, Item::Identity)?
        .ok_or(AuthError::NoPairingIdentity)?;
    let identity: StoredIdentity =
        serde_json::from_str(&saved).map_err(|_| AuthError::NoPairingIdentity)?;
    if !crate::evidence::valid_guid(&identity.pairing_id)
        || identity.token_fingerprint != fingerprint(&token)
    {
        return Err(AuthError::NoPairingIdentity);
    }
    Ok((
        PairingBinding {
            origin: site.origin().to_owned(),
            pairing_id: identity.pairing_id,
        },
        token,
    ))
}

fn start_with(wire: &Wire, store: &impl Vault) -> Result<StartedPairing, AuthError> {
    // Fail on inaccessible OS storage before creating an intent on the site.
    store.read(wire.site(), Item::Pending)?;
    let start: StartWire = wire.start()?;
    if !crate::evidence::valid_guid(&start.pairing_id)
        || !valid_token(&start.poll_token)
        || !valid_timestamp(&start.expires_at)
    {
        return Err(AuthError::InvalidResponse);
    }
    let link = wire
        .site()
        .authorize_url(&start.authorize_url, &start.pairing_id)?;
    let intent = Intent {
        pairing_id: start.pairing_id,
        poll_token: start.poll_token,
    };
    let secret = serde_json::to_string(&intent).map_err(|_| AuthError::InvalidResponse)?;
    store.write(wire.site(), Item::Pending, &secret)?;
    Ok(StartedPairing {
        pairing_id: intent.pairing_id,
        authorize_url: link,
        expires_at: start.expires_at,
    })
}

fn poll_with(wire: &Wire, store: &impl Vault) -> Result<PairingState, AuthError> {
    poll_for_with(wire, store, None)
}

fn poll_for_with(
    wire: &Wire,
    store: &impl Vault,
    owner: Option<(&str, &PairingPermit)>,
) -> Result<PairingState, AuthError> {
    if owner.is_some_and(|(_, permit)| !permit.is_active()) {
        return Err(AuthError::PairingCancelled);
    }
    let secret = store
        .read(wire.site(), Item::Pending)?
        .ok_or(AuthError::NoPairingIntent)?;
    let intent: Intent =
        serde_json::from_str(&secret).map_err(|_| AuthError::CredentialUnavailable)?;
    if !crate::evidence::valid_guid(&intent.pairing_id) || !valid_token(&intent.poll_token) {
        return Err(AuthError::CredentialUnavailable);
    }
    if owner.is_some_and(|(expected, _)| intent.pairing_id != expected) {
        return Err(AuthError::NoPairingIntent);
    }
    if owner.is_some_and(|(_, permit)| !permit.is_active()) {
        return Err(AuthError::PairingCancelled);
    }
    // A canceled in-flight response can never reach a write or consume the
    // intent. Holding the permit guard through all mutations makes cancel()
    // and persistence mutually exclusive, even when a response races cancel.
    let response = wire.poll::<PollWire>(&intent);
    let _permit_guard = match owner {
        Some((_, permit)) => {
            let active = permit.0.lock().map_err(|_| AuthError::PairingCancelled)?;
            if !*active {
                return Err(AuthError::PairingCancelled);
            }
            Some(active)
        }
        None => None,
    };
    match response? {
        PollWire::Pending { expires_at } if valid_timestamp(&expires_at) => {
            Ok(PairingState::Pending { expires_at })
        }
        PollWire::Pending { .. } => Err(AuthError::InvalidResponse),
        PollWire::Authorized {
            access_token,
            active_pairing_id,
        } if valid_token(&access_token) => {
            if active_pairing_id
                .as_deref()
                .is_some_and(|id| !crate::evidence::valid_guid(id))
            {
                return Err(AuthError::InvalidResponse);
            }
            // A desktop upload binding needs the new active ID. Reject an old
            // response before replacing any earlier credential; the CLI's
            // explicitly unbound legacy read remains supported.
            if owner.is_some() && active_pairing_id.is_none() {
                return Err(AuthError::NoPairingIdentity);
            }
            // Preserve retryability if storage errors or a process stop occur;
            // the server repeats identical credentials within the intent TTL.
            store.write(wire.site(), Item::Active, &access_token)?;
            if let Some(id) = &active_pairing_id {
                let identity = StoredIdentity {
                    pairing_id: id.clone(),
                    token_fingerprint: fingerprint(&access_token),
                };
                let binding =
                    serde_json::to_string(&identity).map_err(|_| AuthError::InvalidResponse)?;
                store.write(wire.site(), Item::Identity, &binding)?;
            } else {
                store.remove(wire.site(), Item::Identity)?;
            }
            store.remove(wire.site(), Item::Pending)?;
            Ok(PairingState::Authorized { active_pairing_id })
        }
        PollWire::Authorized { .. } => Err(AuthError::InvalidResponse),
        PollWire::Expired => {
            store.remove(wire.site(), Item::Pending)?;
            Ok(PairingState::Expired)
        }
    }
}

fn targets_with(wire: &Wire, store: &impl Vault) -> Result<Value, AuthError> {
    let token = store
        .read(wire.site(), Item::Active)?
        .ok_or(AuthError::NoCredential)?;
    if !valid_token(&token) {
        return Err(AuthError::CredentialUnavailable);
    }
    validate_directory(wire.events(&token, false)?)
}

fn validate_directory(value: Value) -> Result<Value, AuthError> {
    if value.get("contractVersion").and_then(Value::as_str)
        != Some(crate::evidence::DIRECTORY_SCHEMA)
    {
        return Err(AuthError::InvalidResponse);
    }
    crate::evidence::Directory::deserialize(&value).map_err(|_| AuthError::InvalidResponse)?;
    Ok(value)
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 1024
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
}

fn valid_timestamp(value: &str) -> bool {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).is_ok()
}

#[cfg(test)]
mod tests;
