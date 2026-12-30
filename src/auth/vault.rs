//! Credential Manager and Keychain only; use the legacy active item name and
//! wire value so an installed uploader can share the same authorized origin.
use super::{AuthError, Site};

#[derive(Clone, Copy)]
pub(super) enum Item {
    Active,
    Pending,
    Identity,
}

pub(super) trait Vault {
    fn read(&self, site: &Site, item: Item) -> Result<Option<String>, AuthError>;
    fn write(&self, site: &Site, item: Item, value: &str) -> Result<(), AuthError>;
    fn remove(&self, site: &Site, item: Item) -> Result<(), AuthError>;
}

pub(super) struct NativeVault;
impl NativeVault {
    pub(super) fn available() -> Result<Self, AuthError> {
        if cfg!(any(target_os = "windows", target_os = "macos")) {
            Ok(Self)
        } else {
            Err(AuthError::CredentialUnsupported)
        }
    }
}

pub(super) fn fingerprint(value: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(value.as_bytes()) {
        write!(digest, "{byte:02x}").expect("writing to a string cannot fail");
    }
    digest
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn entry(site: &Site, item: Item) -> Result<keyring::Entry, AuthError> {
    const ACTIVE: &str = "com.starfie1d.rivalhub-demo-uploader";
    const PENDING: &str = "com.starfie1d.rivalhub-demo-uploader.pending";
    const IDENTITY: &str = "com.starfie1d.rivalhub-demo-uploader.active";
    let service = match item {
        Item::Active => ACTIVE,
        Item::Pending => PENDING,
        Item::Identity => IDENTITY,
    };
    let account = fingerprint(site.origin());
    #[cfg(target_os = "windows")]
    let entry = keyring::Entry::new_with_target(&format!("{service}:{account}"), service, &account);
    #[cfg(target_os = "macos")]
    let entry = keyring::Entry::new(service, &account);
    entry.map_err(|_| AuthError::CredentialUnavailable)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Vault for NativeVault {
    fn read(&self, site: &Site, item: Item) -> Result<Option<String>, AuthError> {
        match entry(site, item)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(AuthError::CredentialUnavailable),
        }
    }
    fn write(&self, site: &Site, item: Item, value: &str) -> Result<(), AuthError> {
        entry(site, item)?
            .set_password(value)
            .map_err(|_| AuthError::CredentialUnavailable)
    }
    fn remove(&self, site: &Site, item: Item) -> Result<(), AuthError> {
        match entry(site, item)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(AuthError::CredentialUnavailable),
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl Vault for NativeVault {
    fn read(&self, _: &Site, _: Item) -> Result<Option<String>, AuthError> {
        Err(AuthError::CredentialUnsupported)
    }
    fn write(&self, _: &Site, _: Item, _: &str) -> Result<(), AuthError> {
        Err(AuthError::CredentialUnsupported)
    }
    fn remove(&self, _: &Site, _: Item) -> Result<(), AuthError> {
        Err(AuthError::CredentialUnsupported)
    }
}

/// Pairing mutates two separate OS credential entries, one of which already
/// exists in the legacy product. Serialize our mutations across processes.
/// The lock file contains no content, token, website name or account.
pub(super) fn mutation_lock() -> Result<std::fs::File, AuthError> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(std::env::temp_dir().join("rivalhub-uploader-native-pairing.lock"))
        .map_err(|_| AuthError::CredentialUnavailable)?;
    file.try_lock().map_err(|_| AuthError::CredentialBusy)?;
    Ok(file)
}
