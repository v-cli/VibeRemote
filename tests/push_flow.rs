//! Regression guard replacing the old snapshot-publishing tests.
//! Original v0.1.2 tests passed before refactoring and remain in the source backup.
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::fs;

#[test]
fn legacy_snapshot_commands_are_explicitly_disabled_and_never_touch_state() {
    // The top-level init name now provides help for the new project setup.
    for command in ["push", "pull", "remote", "log", "watch", "auth", "repair"] {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy");
        fs::create_dir(&legacy).unwrap();
        let config = b"[hooks]\nafter-save = ['vr push']\n[future]\nkeep = 'secret-value'\n";
        fs::write(legacy.join("config.toml"), config).unwrap();
        let output = cargo_bin_cmd!("vr")
            .env("VIBE_HOME", &legacy)
            .args([
                command,
                "--json",
                "--non-interactive",
                "--request-id",
                "legacy-test",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{command}");
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["requestId"], "legacy-test");
        assert_eq!(value["protocolVersion"], "2.0");
        assert_eq!(
            value["error"]["code"], "LEGACY_COMMAND_DISABLED",
            "{command}: {value}"
        );
        assert_eq!(fs::read(legacy.join("config.toml")).unwrap(), config);
        assert!(!legacy.join("vr").exists());
        assert!(!legacy.join("git-sync").exists());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("secret-value"));
    }
}

#[test]
fn old_path_sync_cannot_copy_or_delete_files() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("private");
    let target = temp.path().join("git");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("file"), "private bytes").unwrap();
    let output = cargo_bin_cmd!("vr")
        .args(["--json", "sync", "--private"])
        .arg(&source)
        .arg("--git")
        .arg(&target)
        .args(["--apply", "--yes"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["error"]["code"], "LEGACY_COMMAND_DISABLED");
    assert!(!target.join("file").exists());
    assert_eq!(
        fs::read_to_string(source.join("file")).unwrap(),
        "private bytes"
    );
}

#[test]
fn legacy_inventory_is_read_only_and_redacted_even_for_malformed_config() {
    let temp = tempfile::tempdir().unwrap();
    let config = "[hooks]\nafter-save=['vr push', 'echo harmless']\n[vr.projects.demo]\nremote_url='https://user:VERY_SECRET@host/repo'\n[future]\nunknown=true\n";
    fs::write(temp.path().join("config.toml"), config).unwrap();
    let output = cargo_bin_cmd!("vr")
        .args(["--json", "migration", "inspect", "--legacy-home"])
        .arg(temp.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["data"]["snapshotHookCandidates"], 1);
    assert_eq!(value["data"]["projectCount"], 1);
    assert_eq!(value["data"]["automaticMigrationSupported"], false);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("VERY_SECRET"));
    assert_eq!(
        fs::read_to_string(temp.path().join("config.toml")).unwrap(),
        config
    );
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    fs::write(temp.path().join("config.toml"), "[broken\n VERY_SECRET").unwrap();
    let output = cargo_bin_cmd!("vr")
        .args(["--json", "migration", "inspect", "--legacy-home"])
        .arg(temp.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["data"]["configValid"], false);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("VERY_SECRET"));
}
