use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn exporter_rejects_untrusted_program_without_executing_it() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("untrusted binary.exe");
    fs::write(&program, b"not an official executable").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rivalhub-uploader"))
        .arg("exporter")
        .arg(&program)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["resultSchema"], "rivalhub-uploader-result/1");
    assert!(matches!(
        result["code"].as_str(),
        Some("EXPORTER_UNTRUSTED" | "EXPORTER_PLATFORM_UNSUPPORTED")
    ));
    assert!(!result.to_string().contains("untrusted binary"));
}
