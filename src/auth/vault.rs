//! Credential Manager and Keychain only. The normal build retains the legacy
//! active item name and wire value. The private package uses its own namespace.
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

pub(super) fn fingerprint(value: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(value.as_ref()) {
        write!(digest, "{byte:02x}").expect("writing to a string cannot fail");
    }
    digest
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn credential_names(site: &Site, item: Item) -> (&'static str, String) {
    let service = if cfg!(feature = "private-candidate") {
        match item {
            Item::Active => "com.starfie1d.rivalhub-demo-uploader.candidate",
            Item::Pending => "com.starfie1d.rivalhub-demo-uploader.candidate.pending",
            Item::Identity => "com.starfie1d.rivalhub-demo-uploader.candidate.active",
        }
    } else {
        match item {
            Item::Active => "com.starfie1d.rivalhub-demo-uploader",
            Item::Pending => "com.starfie1d.rivalhub-demo-uploader.pending",
            Item::Identity => "com.starfie1d.rivalhub-demo-uploader.active",
        }
    };
    (service, fingerprint(site.origin()))
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn entry(site: &Site, item: Item) -> Result<keyring::Entry, AuthError> {
    let (service, account) = credential_names(site, item);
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
        #[cfg(target_os = "windows")]
        {
            windows_write(site, item, value)
        }
        #[cfg(target_os = "macos")]
        {
            entry(site, item)?
                .set_password(value)
                .map_err(|_| AuthError::CredentialUnavailable)
        }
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

#[cfg(target_os = "windows")]
fn windows_names(site: &Site, item: Item) -> (Vec<u16>, Vec<u16>) {
    let (service, account) = credential_names(site, item);
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect();
    (wide(&format!("{service}:{account}")), wide(&account))
}

#[cfg(target_os = "windows")]
fn windows_write(site: &Site, item: Item, value: &str) -> Result<(), AuthError> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredWriteW,
    };
    use zeroize::Zeroizing;

    let (mut name, mut account) = windows_names(site, item);
    // Legacy Windows items store length-delimited UTF-16LE without a NUL.
    let mut blob: Zeroizing<Vec<u8>> =
        Zeroizing::new(value.encode_utf16().flat_map(u16::to_le_bytes).collect());
    let size = u32::try_from(blob.len())
        .ok()
        .filter(|n| *n <= CRED_MAX_CREDENTIAL_BLOB_SIZE)
        .ok_or(AuthError::CredentialUnavailable)?;
    let record = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        UserName: account.as_mut_ptr(),
        CredentialBlob: blob.as_mut_ptr(),
        CredentialBlobSize: size,
        // The keyring writer uses enterprise persistence. Preserve the old
        // client's per-user LOCAL_MACHINE semantics; never roam site tokens.
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: all fields point to owned, initialized buffers which remain
    // alive for the synchronous call; the Windows API does not keep them.
    if unsafe { CredWriteW(&record, 0) } == 0 {
        return Err(AuthError::CredentialUnavailable);
    }
    Ok(())
}

#[cfg(all(test, target_os = "windows"))]
pub(super) fn windows_persist(site: &Site, item: Item) -> Option<u32> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };
    let (name, _) = windows_names(site, item);
    let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated, ptr points to writable stack storage;
    // a successful call allocates the returned record until CredFree.
    if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) } == 0 || ptr.is_null() {
        return None;
    }
    // SAFETY: no secret bytes or other credential fields are accessed.
    let persist = unsafe { (*ptr).Persist };
    // SAFETY: release the record allocated by the successful CredReadW once.
    unsafe { CredFree(ptr.cast()) };
    Some(persist)
}

/// Serialize mutations between the CLI and desktop of the same build lane.
/// The lock file contains no content, token, website name or account.
pub(super) fn mutation_lock() -> Result<std::fs::File, AuthError> {
    let filename = if cfg!(feature = "private-candidate") {
        "rivalhub-uploader-private-candidate-pairing.lock"
    } else {
        "rivalhub-uploader-native-pairing.lock"
    };
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(std::env::temp_dir().join(filename))
        .map_err(|_| AuthError::CredentialUnavailable)?;
    file.try_lock().map_err(|_| AuthError::CredentialBusy)?;
    Ok(file)
}
