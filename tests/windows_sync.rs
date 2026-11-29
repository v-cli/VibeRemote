// Mutating tests need the test-only home override: Windows known folders do
// not reliably honor HOME or USERPROFILE, and tests must not touch real state.
#![cfg(all(windows, feature = "test-hooks"))]

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    private: PathBuf,
    git: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let f = Self {
            home: temp.path().join("home"),
            private: temp.path().join("private tree"),
            git: temp.path().join("git tree"),
            state: temp.path().join("state"),
            _temp: temp,
        };
        for path in [&f.home, &f.private, &f.git] {
            fs::create_dir(path).unwrap();
        }
        let init = Command::new("git")
            .args(["init", "-b", "main"])
            .arg(&f.git)
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
        f.run(
            &[
                "pair",
                "add",
                "demo",
                "--private",
                f.private.to_str().unwrap(),
                "--git",
                f.git.to_str().unwrap(),
            ],
            true,
        );
        f
    }

    fn command(&self) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("vr");
        command
            .env("VR_TEST_HOME", &self.home)
            .args(["--json", "--state-dir"])
            .arg(&self.state);
        command
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        let out = self.command().args(args).output().unwrap();
        assert_eq!(
            out.status.success(),
            success,
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn plan(&self, direction: &str) -> Value {
        self.run(&["sync", "plan", "demo", "--direction", direction], true)["data"]["plan"].clone()
    }

    fn apply(&self, plan: &Value, success: bool) -> Value {
        self.run(
            &["sync", "apply", plan["id"].as_str().unwrap(), "--yes"],
            success,
        )
    }
}

#[test]
fn windows_paths_capabilities_and_local_round_trip() {
    let f = Fixture::new();
    let status = f.run(&["status", "demo"], true);
    assert_eq!(status["data"]["pairs"][0]["healthy"], true);
    assert_eq!(status["data"]["fileSyncAvailable"], true);
    assert_eq!(status["data"]["gitWritesAvailable"], false);
    assert_eq!(f.run(&["doctor"], true)["data"]["healthy"], true);
    let caps = f.run(&["capabilities"], true);
    assert_eq!(
        caps["data"]["safetyDefaults"]["powerLossRecoveryValidated"],
        false
    );
    assert_eq!(
        caps["data"]["safetyDefaults"]["permissionPolicy"],
        "inherit-target-directory-acl; reject-readonly"
    );

    // Exercises verbatim paths, Unicode nested creation and byte preservation.
    fs::create_dir_all(f.private.join("rôles/settings")).unwrap();
    let path = "rôles/settings/role.yaml";
    fs::write(f.private.join(path), b"title: test\r\n").unwrap();
    let plan = f.plan("private-to-git");
    assert_eq!(plan["operations"][0]["path"], path);
    f.apply(&plan, true);
    f.apply(&plan, true);
    assert_eq!(fs::read(f.git.join(path)).unwrap(), b"title: test\r\n");
    fs::write(f.private.join(path), b"updated\n").unwrap();
    f.apply(&f.plan("private-to-git"), true);
    assert_eq!(fs::read(f.git.join(path)).unwrap(), b"updated\n");
    fs::write(f.git.join(path), b"from git\r\n").unwrap();
    f.apply(&f.plan("git-to-private"), true);
    assert_eq!(fs::read(f.private.join(path)).unwrap(), b"from git\r\n");
}

#[test]
fn windows_git_writes_remain_disabled_without_touching_the_coordinator() {
    let f = Fixture::new();
    let id = "5a8dd53e-615e-49bc-941c-e73f078237ad";
    for args in [
        vec!["git", "stage", "demo", "--path", "a.txt"],
        vec!["git", "apply", id, "--yes"],
        vec!["git", "recover", id, "--yes"],
    ] {
        assert_eq!(f.run(&args, false)["error"]["code"], "FEATURE_UNAVAILABLE");
    }
    assert!(!f.home.join(".local").exists());
}

#[test]
fn windows_stale_plan_and_conflict_never_overwrite() {
    let f = Fixture::new();
    fs::write(f.private.join("a.txt"), b"first").unwrap();
    let plan = f.plan("private-to-git");
    fs::write(f.private.join("a.txt"), b"changed").unwrap();
    assert_eq!(f.apply(&plan, false)["error"]["code"], "PLAN_STALE");
    assert!(!f.git.join("a.txt").exists());
    fs::write(f.git.join("a.txt"), b"independent").unwrap();
    let plan = f.plan("private-to-git");
    assert_eq!(f.apply(&plan, false)["error"]["code"], "SYNC_CONFLICT");
    assert_eq!(fs::read(f.git.join("a.txt")).unwrap(), b"independent");
}

#[test]
fn windows_replacing_root_with_identical_contents_invalidates_plan() {
    let f = Fixture::new();
    fs::write(f.private.join("a.txt"), b"source").unwrap();
    let plan = f.plan("private-to-git");
    fs::rename(&f.private, f.private.with_file_name("old-private")).unwrap();
    fs::create_dir(&f.private).unwrap();
    fs::write(f.private.join("a.txt"), b"source").unwrap();
    assert_eq!(f.apply(&plan, false)["error"]["code"], "PLAN_STALE");
    assert!(!f.git.join("a.txt").exists());
}

#[test]
fn windows_readonly_is_rejected_without_mutation() {
    let f = Fixture::new();
    let path = f.private.join("readonly.txt");
    fs::write(&path, b"original").unwrap();
    let original = fs::metadata(&path).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    let result = f.run(&["sync", "plan", "demo"], false);
    fs::set_permissions(&path, original).unwrap();
    assert_eq!(result["error"]["code"], "SECURITY_BLOCKED");
    assert!(!f.git.join("readonly.txt").exists());
}

#[test]
fn windows_interrupted_sync_rolls_back() {
    let f = Fixture::new();
    fs::write(f.private.join("a.txt"), b"before").unwrap();
    f.apply(&f.plan("private-to-git"), true);
    fs::write(f.private.join("a.txt"), b"after").unwrap();
    let plan = f.plan("private-to-git");
    let id = plan["id"].as_str().unwrap();
    let out = f
        .command()
        .env("VR_TEST_CRASH", "written:0")
        .args(["sync", "apply", id, "--yes"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read(f.git.join("a.txt")).unwrap(), b"after");
    assert_eq!(
        f.run(&["sync", "pending"], true)["data"]["pending"]["operationId"],
        id
    );
    f.run(&["sync", "recover", id, "--rollback", "--yes"], true);
    assert_eq!(fs::read(f.git.join("a.txt")).unwrap(), b"before");
    assert!(f.run(&["sync", "pending"], true)["data"]["pending"].is_null());
}
