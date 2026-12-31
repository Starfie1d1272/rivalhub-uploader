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
    let service = if cfg!(feature = "legacy-fixture") {
        match item {
            Item::Active => "com.starfie1d.rivalhub-demo-uploader.legacy-fixture",
            Item::Pending => "com.starfie1d.rivalhub-demo-uploader.legacy-fixture.pending",
            Item::Identity => "com.starfie1d.rivalhub-demo-uploader.legacy-fixture.active",
        }
    } else if cfg!(feature = "private-candidate") {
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
fn entry(site: &Site, item: Item) -> Result<keyring_core::Entry, AuthError> {
    let (service, account) = credential_names(site, item);
    entry_for(service, &account)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn entry_for(service: &str, account: &str) -> Result<keyring_core::Entry, AuthError> {
    use std::sync::Arc;
    #[cfg(target_os = "windows")]
    let store: Arc<keyring_core::CredentialStore> =
        windows_native_keyring_store::Store::new().map_err(|_| AuthError::CredentialUnavailable)?;
    #[cfg(target_os = "macos")]
    let store: Arc<keyring_core::CredentialStore> =
        apple_native_keyring_store::keychain::Store::new()
            .map_err(|_| AuthError::CredentialUnavailable)?;
    #[cfg(target_os = "windows")]
    let entry = keyring_core::Entry::new_in_store_with_modifiers(
        &store,
        service,
        account,
        &std::collections::HashMap::from([
            ("target", format!("{service}:{account}").as_str()),
            ("persistence", "Local"),
        ]),
    );
    #[cfg(target_os = "macos")]
    let entry = keyring_core::Entry::new_in_store(&store, service, account);
    entry.map_err(|_| AuthError::CredentialUnavailable)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Vault for NativeVault {
    fn read(&self, site: &Site, item: Item) -> Result<Option<String>, AuthError> {
        match entry(site, item)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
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
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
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

#[cfg(all(test, target_os = "windows"))]
fn windows_names(site: &Site, item: Item) -> (Vec<u16>, Vec<u16>) {
    let (service, account) = credential_names(site, item);
    windows_names_for(service, &account)
}

#[cfg(target_os = "windows")]
fn windows_names_for(service: &str, account: &str) -> (Vec<u16>, Vec<u16>) {
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect();
    (wide(&format!("{service}:{account}")), wide(account))
}

#[cfg(target_os = "windows")]
fn windows_write(site: &Site, item: Item, value: &str) -> Result<(), AuthError> {
    let (service, account) = credential_names(site, item);
    windows_write_for(service, &account, value)
}

#[cfg(target_os = "windows")]
fn windows_write_for(service: &str, account: &str, value: &str) -> Result<(), AuthError> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredWriteW,
    };
    use zeroize::Zeroizing;

    let (mut name, mut account) = windows_names_for(service, account);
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
    let filename = if cfg!(feature = "legacy-fixture") {
        "rivalhub-uploader-legacy-fixture-pairing.lock"
    } else if cfg!(feature = "private-candidate") {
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

#[cfg(all(test, any(target_os = "windows", target_os = "macos")))]
#[test]
#[ignore = "uses unique synthetic entries in the native credential store"]
fn native_credential_compatibility() {
    let unique = tempfile::tempdir().unwrap();
    let name = unique.path().file_name().unwrap().to_str().unwrap();
    let service = format!("com.starfie1d.rivalhub-uploader.synthetic-migration.{name}");
    let account = fingerprint(name);
    #[cfg(target_os = "windows")]
    let old =
        keyring_legacy::Entry::new_with_target(&format!("{service}:{account}"), &service, &account)
            .unwrap();
    #[cfg(target_os = "macos")]
    let old = keyring_legacy::Entry::new(&service, &account).unwrap();
    let new = entry_for(&service, &account).unwrap();
    assert!(matches!(
        old.get_password(),
        Err(keyring_legacy::Error::NoEntry)
    ));
    assert!(matches!(
        new.get_password(),
        Err(keyring_core::Error::NoEntry)
    ));
    struct Cleanup(keyring_legacy::Entry);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.delete_credential();
        }
    }
    let old = Cleanup(old);
    let old_value = "synthetic-old-凭据-🔑";
    let new_value = "synthetic-new-凭据-🔒";
    old.0.set_password(old_value).unwrap();
    assert_eq!(new.get_password().unwrap(), old_value);
    new.delete_credential().unwrap();
    assert!(matches!(
        old.0.get_password(),
        Err(keyring_legacy::Error::NoEntry)
    ));
    #[cfg(target_os = "windows")]
    windows_write_for(&service, &account, new_value).unwrap();
    #[cfg(target_os = "macos")]
    new.set_password(new_value).unwrap();
    assert_eq!(old.0.get_password().unwrap(), new_value);
    #[cfg(target_os = "windows")]
    {
        let attrs = new.get_attributes().unwrap();
        assert_eq!(
            attrs.get("target_name"),
            Some(&format!("{service}:{account}"))
        );
        assert_eq!(
            attrs
                .get("persistence")
                .map(|value| value.to_ascii_lowercase())
                .as_deref(),
            Some("local")
        );
        assert_eq!(
            new.get_secret().unwrap(),
            new_value
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
    }
    old.0.delete_credential().unwrap();
    assert!(matches!(
        new.get_password(),
        Err(keyring_core::Error::NoEntry)
    ));
}
