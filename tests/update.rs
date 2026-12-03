use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::fs;

#[test]
fn both_entries_require_explicit_check_and_offer_offline_help() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("not-a-directory"), "unchanged").unwrap();
    for mut bin in [cargo_bin_cmd!("vr"), cargo_bin_cmd!("viberemote")] {
        bin.current_dir(root.path())
            .env("VIBEREMOTE_HOME", root.path().join("env-state"))
            .env("VIBE_HOME", root.path().join("legacy"))
            .args([
                "--state-dir",
                "not-a-directory/child",
                "update",
                "--json",
                "--request-id=update-test",
            ]);
        let out = bin.output().unwrap();
        assert!(!out.status.success());
        assert!(out.stderr.is_empty());
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["protocolVersion"], "2.0");
        assert_eq!(value["tool"], "vr");
        assert_eq!(value["requestId"], "update-test");
        assert_eq!(value["ok"], false);
        assert_eq!(value["error"]["code"], "INVALID_ARGUMENT");

        let out = bin.arg("--help").output().unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(value["data"]["help"].as_str().unwrap().contains("--check"));
    }
    for args in [
        vec!["--check", "--rollback", "--yes", "--rehearsal"],
        vec!["--rollback"],
        vec!["--online"],
        vec!["--online", "--yes", "--rehearsal"],
        vec!["--from", "missing"],
    ] {
        let out = cargo_bin_cmd!("vr")
            .current_dir(root.path())
            .args(["update", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["error"]["code"], "INVALID_ARGUMENT");
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(root.path().join("not-a-directory")).unwrap(),
        "unchanged"
    );
}
