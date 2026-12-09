#![cfg(target_os = "linux")]
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn run(state: &Path, args: &[&str], success: bool) -> Value {
    let output = cargo_bin_cmd!("vr")
        .arg("--json")
        .arg("--state-dir")
        .arg(state)
        .args(args)
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.success(), success, "{value}");
    assert_eq!(value["ok"], success);
    value
}

#[test]
fn preview_is_read_only_and_explicit_init_only_creates_an_empty_git_tree_and_pair() {
    let temp = tempfile::tempdir().unwrap();
    let private = temp.path().join("private");
    let git = temp.path().join("git");
    let state = temp.path().join("state");
    fs::create_dir(&private).unwrap();
    fs::write(private.join("source.txt"), "private content").unwrap();
    let args = [
        "project",
        "init",
        "demo",
        "--private",
        private.to_str().unwrap(),
        "--git",
        git.to_str().unwrap(),
    ];
    let preview = run(&state, &args, true);
    assert_eq!(preview["data"]["created"], false);
    let quick_preview = run(&state, &args[1..], true);
    assert_eq!(quick_preview["data"], preview["data"]);
    assert!(!git.exists());
    assert!(!state.exists());
    let doctor = run(&state, &["doctor"], true);
    assert_eq!(doctor["data"]["onboarding"]["localSetupReady"], true);
    assert_eq!(
        doctor["data"]["onboarding"]["githubPrivatePublishReady"],
        false
    );
    let created = run(&state, &[&args[1..], &["--yes"]].concat(), true);
    assert_eq!(created["data"]["created"], true);
    assert_eq!(created["data"]["pair"]["name"], "demo");
    assert_eq!(created["data"]["branch"], "main");
    assert!(git.join(".git").is_dir());
    assert!(!git.join("source.txt").exists());
    assert!(!private.join(".git").exists());
    assert_eq!(run(&state, &args, false)["error"]["code"], "ALREADY_EXISTS");
    let attach = [
        "git",
        "attach-github",
        "demo",
        "--owner",
        "Okumai",
        "--repository",
        "ProxySwitcher",
    ];
    let reviewed = run(&state, &attach, true);
    assert_eq!(reviewed["data"]["attached"], false);
    assert_eq!(reviewed["data"]["privacyVerified"], false);
    assert!(Command::new("git")
        .args(["-C", git.to_str().unwrap(), "remote"])
        .output()
        .unwrap()
        .stdout
        .is_empty());
    assert_eq!(
        run(&state, &[&attach[..], &["--yes"]].concat(), true)["data"]["attached"],
        true
    );
    let url = Command::new("git")
        .args(["-C", git.to_str().unwrap(), "remote", "get-url", "origin"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(url.stdout).unwrap().trim(),
        "https://github.com/Okumai/ProxySwitcher.git"
    );
    assert_eq!(
        run(&state, &[&attach[..], &["--yes"]].concat(), false)["error"]["code"],
        "ALREADY_EXISTS"
    );
    assert_eq!(
        run(
            &state,
            &[
                "git",
                "attach-github",
                "demo",
                "--owner",
                "a/b",
                "--repository",
                "x",
                "--yes"
            ],
            false
        )["error"]["code"],
        "INVALID_ARGUMENT"
    );
}

#[test]
fn missing_git_fails_before_creating_destination_or_state() {
    let temp = tempfile::tempdir().unwrap();
    let private = temp.path().join("private");
    let git = temp.path().join("git");
    let state = temp.path().join("state");
    fs::create_dir(&private).unwrap();
    let output = cargo_bin_cmd!("vr")
        .env("PATH", temp.path())
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .args([
            "project",
            "init",
            "demo",
            "--private",
            private.to_str().unwrap(),
            "--git",
            git.to_str().unwrap(),
            "--yes",
        ])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!output.status.success());
    assert_eq!(value["error"]["code"], "DEPENDENCY_MISSING");
    let doctor = cargo_bin_cmd!("vr")
        .env("PATH", temp.path())
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .arg("doctor")
        .output()
        .unwrap();
    let doctor: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(doctor["data"]["onboarding"]["localSetupReady"], false);
    assert!(doctor["data"]["onboarding"]["missingGitAction"]
        .as_str()
        .is_some());
    assert!(!git.exists());
    assert!(!state.exists());
}

#[test]
fn refuses_existing_destination_and_private_git_ancestry_without_writes() {
    let temp = tempfile::tempdir().unwrap();
    let private = temp.path().join("private");
    let git = temp.path().join("git");
    let state = temp.path().join("state");
    fs::create_dir(&private).unwrap();
    fs::create_dir(&git).unwrap();
    let args = [
        "project",
        "init",
        "demo",
        "--private",
        private.to_str().unwrap(),
        "--git",
        git.to_str().unwrap(),
        "--yes",
    ];
    assert_eq!(run(&state, &args, false)["error"]["code"], "ALREADY_EXISTS");
    assert!(!git.join(".git").exists());
    fs::remove_dir(&git).unwrap();
    assert!(Command::new("git")
        .args(["init", "-b", "main"])
        .arg(&private)
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        run(&state, &args, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    assert!(!git.exists());
}
