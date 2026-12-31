//! Read the legacy file in an explicitly marked, disposable fixture only.
use crate::{auth::Site, job::is_link};
use serde::Deserialize;
use std::{
    fs::{self, DirBuilder},
    io::ErrorKind,
    path::{Path, PathBuf},
};

const MARKER: &str = ".rivalhub-uploader-legacy-fixture";
const STATE: &str = "rust-compat-v1";
const DEFAULT_SITE: &str = "http://127.0.0.1:43123";
const CONFIG_LIMIT: u64 = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Connection {
    base_url: String,
    // This is a browser START intent ID, not a Rust active pairing ID.
    pairing_id: String,
}

fn directory(path: &Path) -> std::io::Result<bool> {
    fs::symlink_metadata(path).map(|meta| meta.is_dir() && !is_link(&meta))
}

fn connection(root: &Path) -> Option<Site> {
    let path = root.join("connection.json");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Site::parse(DEFAULT_SITE).ok(),
        Ok(meta) if meta.is_file() && !is_link(&meta) => {
            let bytes = crate::analysis::read_file_bounded(&path, CONFIG_LIMIT).ok()?;
            let connection: Connection = serde_json::from_slice(&bytes).ok()?;
            if connection.pairing_id.trim().is_empty() {
                return None;
            }
            Site::parse(&connection.base_url).ok()
        }
        _ => None,
    }
}

pub struct Launch {
    pub site: Site,
    pub root: PathBuf,
    pub exporter: PathBuf,
}

impl Launch {
    pub fn resolve(fixture: &Path, executable: &Path) -> Option<Self> {
        if !fixture.is_absolute() || !directory(fixture).ok()? {
            return None;
        }
        let fixture = fixture.canonicalize().ok()?;
        let marker = fs::symlink_metadata(fixture.join(MARKER)).ok()?;
        if !marker.is_file() || is_link(&marker) || marker.len() != 0 {
            return None;
        }
        #[cfg(windows)]
        {
            let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
                .canonicalize()
                .ok()?;
            if fixture == local || !fixture.starts_with(&local) {
                return None;
            }
        }
        let site = connection(&fixture)?;
        let root = fixture.join(STATE);
        let exporter = executable.parent()?;
        let exporter = if cfg!(target_os = "macos") {
            exporter.parent()?.join("Resources/tools/cs2df")
        } else {
            exporter.join("tools/cs2df.exe")
        };
        Some(Self {
            site,
            root,
            exporter,
        })
    }

    pub fn prepare_state(&self) -> Option<()> {
        match directory(&self.root) {
            Ok(true) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let mut create = DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    create.mode(0o700);
                }
                create.recursive(false).create(&self.root).ok()?;
            }
            _ => return None,
        }
        match directory(&self.root.join("webview")) {
            Ok(true) => Some(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Some(()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        #[cfg(windows)]
        let temp = tempfile::tempdir_in(std::env::var_os("LOCALAPPDATA").unwrap()).unwrap();
        #[cfg(not(windows))]
        let temp = tempfile::tempdir().unwrap();
        temp
    }

    #[test]
    fn resolves_only_opted_in_fixtures_without_writing_legacy_state() {
        let fixture = fixture();
        let root = fixture.path();
        let executable = root.join("payload/MacOS/rivalhub-uploader-desktop");
        let config = root.join("connection.json");
        assert!(Launch::resolve(root, &executable).is_none());
        fs::write(root.join(MARKER), []).unwrap();
        let launch = Launch::resolve(root, &executable).unwrap();
        assert_eq!(launch.site.origin(), DEFAULT_SITE);
        assert!(!root.join(STATE).exists());
        assert!(!config.exists());

        let bytes = br#"{"baseUrl":"http://[::1]:43124","pairingId":"browser-intent"}"#;
        fs::write(&config, bytes).unwrap();
        let launch = Launch::resolve(root, &executable).unwrap();
        assert_eq!(launch.site.origin(), "http://[::1]:43124");
        assert_eq!(launch.root, root.canonicalize().unwrap().join(STATE));
        let exporter = if cfg!(target_os = "macos") {
            "payload/Resources/tools/cs2df"
        } else {
            "payload/MacOS/tools/cs2df.exe"
        };
        assert_eq!(launch.exporter, root.join(exporter));
        launch.prepare_state().unwrap();
        crate::job::JobStore::open(&launch.root).unwrap();
        assert_eq!(fs::read(&config).unwrap(), bytes.as_slice());
        fs::write(launch.root.join("webview"), []).unwrap();
        assert!(launch.prepare_state().is_none());
    }

    #[test]
    fn rejects_bad_configs_instead_of_silently_using_the_default() {
        let fixture = fixture();
        let root = fixture.path();
        let config = root.join("connection.json");
        for raw in [
            "https://rivalhub.invalid",
            "http://localhost:43123",
            "http://127.1:43123",
            "http://0x7f000001",
            "http://user:password@127.0.0.1",
            "http://127.0.0.1/extra",
            "http://127.0.0.1?redirect=1",
            "http://127.0.0.1:0",
        ] {
            fs::write(
                &config,
                serde_json::json!({"baseUrl":raw,"pairingId":"test-intent"}).to_string(),
            )
            .unwrap();
            assert!(connection(root).is_none(), "{raw}");
        }
        for raw in [
            "{",
            r#"{"baseUrl":"http://127.0.0.1"}"#,
            r#"{"baseUrl":"http://127.0.0.1","pairingId":""}"#,
            r#"{"baseUrl":"http://127.0.0.1","pairingId":"intent","accessToken":"not-metadata"}"#,
            r#"{"baseUrl":"http://127.0.0.1","baseUrl":"http://[::1]","pairingId":"intent"}"#,
        ] {
            fs::write(&config, raw).unwrap();
            assert!(connection(root).is_none());
        }
        fs::write(&config, vec![b' '; CONFIG_LIMIT as usize + 1]).unwrap();
        assert!(connection(root).is_none());
        assert!(!root.join(STATE).exists());
    }
}
