#![cfg(target_os = "linux")]
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    private: PathBuf,
    git: PathBuf,
    state: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        Self::with_temp(tempfile::tempdir().unwrap())
    }
    fn with_temp(temp: tempfile::TempDir) -> Self {
        let root = temp.path().to_path_buf();
        let home = root.join("home");
        let private = root.join("private");
        let git = root.join("git");
        let state = root.join("state");
        for p in [&home, &private, &git] {
            fs::create_dir(p).unwrap();
        }
        let f = Self {
            _temp: temp,
            root,
            home,
            private,
            git,
            state,
        };
        f.git(&["init", "-b", "main"]);
        f.git(&["config", "user.name", "Sync Test"]);
        f.git(&["config", "user.email", "test@example.invalid"]);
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
        let mut cmd = cargo_bin_cmd!("vr");
        cmd.env("HOME", &self.home)
            .env_remove("VIBEREMOTE_HOME")
            .env_remove("VIBE_HOME")
            .args(["--json", "--request-id", "sync-test", "--state-dir"])
            .arg(&self.state);
        cmd
    }
    fn run(&self, args: &[&str], success: bool) -> Value {
        let output = self.command().args(args).output().unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{args:?}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["requestId"], "sync-test");
        value
    }
    fn plan(&self, direction: &str) -> Value {
        self.run(&["sync", "plan", "demo", "--direction", direction], true)["data"]["plan"].clone()
    }
    fn apply(&self, plan: &Value) -> Value {
        self.run(
            &["sync", "apply", plan["id"].as_str().unwrap(), "--yes"],
            true,
        )
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.git)
            .args(args)
            .env("HOME", &self.home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn write(&self, side: &str, name: &str, bytes: &[u8]) {
        let root = if side == "private" {
            &self.private
        } else {
            &self.git
        };
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    fn establish(&self) {
        self.write("private", "code.txt", b"base\r\n\0binary");
        self.apply(&self.plan("bidirectional"));
    }
    fn baseline_path(&self) -> PathBuf {
        fs::read_dir(self.state.join("baselines"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }
    fn baseline_bytes(&self) -> Vec<u8> {
        fs::read(self.baseline_path()).unwrap()
    }
    #[cfg(feature = "test-hooks")]
    fn crash(&self, id: &str, point: &str) {
        let out = self
            .command()
            .env("VR_TEST_CRASH", point)
            .args(["sync", "apply", id, "--yes"])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(86),
            "{point}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    #[cfg(feature = "test-hooks")]
    fn recover(&self, id: &str) -> Value {
        self.run(&["sync", "recover", id, "--rollback", "--yes"], true)
    }
}

#[test]
fn reviewed_apply_rejects_a_different_current_plan_under_the_same_id() {
    let f = Fixture::new();
    f.write("private", "code.txt", b"reviewed\n");
    let reviewed = f.plan("private-to-git");
    let id = reviewed["id"].as_str().unwrap();
    let show = |id| f.run(&["sync", "show", id], true);
    let original = show(id);
    let original_token = original["data"]["reviewToken"].as_str().unwrap();
    f.write("private", "code.txt", b"different state\n");
    let mut replacement = f.plan("private-to-git");
    replacement["id"] = reviewed["id"].clone();
    replacement["createdAt"] = reviewed["createdAt"].clone();
    replacement["baselineAfter"]["operationId"] = reviewed["id"].clone();
    fs::write(
        f.state.join(format!("plans/{id}.json")),
        serde_json::to_vec(&replacement).unwrap(),
    )
    .unwrap();
    let changed = show(id);
    let new_token = changed["data"]["reviewToken"].as_str().unwrap();
    assert_ne!(original_token, new_token);
    let rejected = f.run(
        &[
            "sync",
            "apply",
            id,
            "--expected-review",
            original_token,
            "--yes",
        ],
        false,
    );
    assert_eq!(rejected["error"]["code"], "PLAN_STALE");
    assert!(!f.git.join("code.txt").exists());
    f.run(
        &["sync", "apply", id, "--expected-review", new_token, "--yes"],
        true,
    );
    assert_eq!(
        fs::read(f.git.join("code.txt")).unwrap(),
        b"different state\n"
    );
}

#[test]
fn baseline_never_survives_replacing_a_root_or_legacy_missing_identities() {
    for component in ["private", "git", "metadata", "legacy"] {
        let f = Fixture::new();
        f.establish();
        match component {
            "legacy" => {
                let p = fs::read_dir(f.state.join("baselines"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                let mut b: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
                b.as_object_mut().unwrap().remove("rootIdentities");
                fs::write(p, b.to_string()).unwrap();
            }
            "private" => {
                fs::rename(&f.private, f.root.join("old")).unwrap();
                fs::create_dir(&f.private).unwrap();
            }
            "git" => {
                fs::rename(&f.git, f.root.join("old")).unwrap();
                fs::create_dir(&f.git).unwrap();
                f.git(&["init", "-b", "main"]);
            }
            _ => {
                fs::rename(f.git.join(".git"), f.root.join("old")).unwrap();
                f.git(&["init", "-b", "main"]);
            }
        }
        f.write("private", "code.txt", b"local");
        f.write("git", "code.txt", b"other");
        assert_eq!(
            f.run(&["sync", "plan", "demo", "--preview"], false)["error"]["code"],
            "BASELINE_RESET_REQUIRED"
        );
        f.run(&["sync", "baseline-reset", "demo", "--yes"], true);
        assert_eq!(
            f.plan("bidirectional")["conflicts"][0]["reason"],
            "initial_conflict"
        );
    }
}

#[test]
fn btrfs_migration_is_reviewed_preserves_history_and_rejects_other_subvolumes() {
    // Run on an actual unprivileged Btrfs filesystem when supplied by the
    // environment; other CI filesystems still cover identity matching in unit tests.
    let Some(parent) = std::env::var_os("VR_BTRFS_TEST_DIR") else {
        return;
    };
    let f = Fixture::with_temp(tempfile::tempdir_in(parent).unwrap());
    f.write("private", "keep.txt", b"known common file");
    f.establish();
    let path = f.baseline_path();
    let original: Value = serde_json::from_slice(&f.baseline_bytes()).unwrap();
    let mut legacy = original.clone();
    for root in legacy["rootIdentities"].as_array_mut().unwrap() {
        let stable = root.as_str().unwrap();
        assert!(stable.starts_with("btrfs-v1:"), "test requires Btrfs");
        // Simulate the original dev:ino@birth identity from a different boot.
        let object = stable.rsplit_once(':').unwrap().1;
        *root = Value::String(format!("0:{object}"));
    }
    let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
    fs::write(&path, &legacy_bytes).unwrap();
    f.write("private", "code.txt", b"private edit");
    let blocked = f.run(&["sync", "plan", "demo", "--preview"], false);
    assert_eq!(blocked["error"]["code"], "BASELINE_MIGRATION_REQUIRED");
    assert_eq!(
        blocked["error"]["details"]["mismatches"][2]["field"],
        "gitMetadata"
    );

    let preview = f.run(&["sync", "baseline-migrate", "demo"], true);
    let token = preview["data"]["reviewToken"].as_str().unwrap();
    assert_eq!(preview["data"]["legacyDeviceChanged"], true);
    assert_eq!(preview["data"]["matchingBaselineFiles"], 1);
    assert_eq!(preview["data"]["preservedEntries"], 2);
    assert_eq!(f.baseline_bytes(), legacy_bytes);
    assert_eq!(
        f.run(
            &[
                "sync",
                "baseline-migrate",
                "demo",
                "--expected-review",
                token
            ],
            false
        )["error"]["code"],
        "INVALID_ARGUMENT"
    );

    f.git(&[
        "commit",
        "--allow-empty",
        "-m",
        "Change Git identity after review",
    ]);
    assert_eq!(
        f.run(
            &[
                "sync",
                "baseline-migrate",
                "demo",
                "--expected-review",
                token,
                "--yes"
            ],
            false
        )["error"]["code"],
        "PLAN_STALE"
    );
    assert_eq!(f.baseline_bytes(), legacy_bytes);
    f.write("git", "keep.txt", b"no longer an anchor");
    let no_evidence = f.run(&["sync", "baseline-migrate", "demo"], false);
    assert_eq!(
        no_evidence["error"]["details"]["reason"],
        "no_common_baseline_evidence"
    );
    assert_eq!(f.baseline_bytes(), legacy_bytes);
    f.write("git", "keep.txt", b"known common file");
    let preview = f.run(&["sync", "baseline-migrate", "demo"], true);
    let token = preview["data"]["reviewToken"].as_str().unwrap();
    let applied = f.run(
        &[
            "sync",
            "baseline-migrate",
            "demo",
            "--expected-review",
            token,
            "--yes",
        ],
        true,
    );
    assert_eq!(applied["data"]["projectFilesChanged"], false);
    assert_eq!(
        applied["data"]["generation"],
        original["generation"].as_u64().unwrap() + 1
    );
    let migrated: Value = serde_json::from_slice(&f.baseline_bytes()).unwrap();
    assert_eq!(migrated["rootIdentities"], original["rootIdentities"]);
    assert_eq!(migrated["entries"], original["entries"]);
    assert_eq!(
        f.run(&["sync", "baseline-migrate", "demo"], true)["data"]["status"],
        "alreadyCurrent"
    );
    let sync = f.plan("private-to-git");
    assert_eq!(sync["conflicts"], serde_json::json!([]));
    assert_eq!(sync["operations"][0]["path"], "code.txt");
    assert_eq!(
        fs::read(f.git.join("code.txt")).unwrap(),
        b"base\r\n\0binary"
    );

    let mut different_subvolume = migrated;
    let root = &mut different_subvolume["rootIdentities"][2];
    let stable = root.as_str().unwrap();
    let (filesystem, object) = stable.rsplit_once(':').unwrap();
    let (filesystem, subvolume) = filesystem.rsplit_once(':').unwrap();
    *root = Value::String(format!(
        "{filesystem}:{}:{object}",
        subvolume.parse::<u64>().unwrap() + 1
    ));
    fs::write(path, serde_json::to_vec(&different_subvolume).unwrap()).unwrap();
    for args in [
        &["sync", "plan", "demo", "--preview"][..],
        &["sync", "baseline-migrate", "demo"][..],
    ] {
        let error = f.run(args, false);
        assert_eq!(error["error"]["code"], "BASELINE_RESET_REQUIRED");
        assert_eq!(
            error["error"]["details"]["mismatches"][0]["reason"],
            "filesystem_or_subvolume_changed"
        );
    }
}

#[test]
fn plan_history_pages_beyond_512_and_prunes_only_unused_ids() {
    let f = Fixture::new();
    let plan = f.plan("bidirectional");
    let id = plan["id"].as_str().unwrap();
    f.apply(&plan);
    assert_eq!(
        f.run(&["sync", "prune-plan", id, "--yes"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    for n in 0..513 {
        let id = format!("00000000-0000-4000-8000-{n:012x}");
        let mut v = plan.clone();
        v["id"] = Value::String(id.clone());
        fs::write(
            f.state.join("plans").join(format!("{id}.json")),
            v.to_string(),
        )
        .unwrap();
    }
    let page = f.run(
        &[
            "sync", "plans", "--offset", "512", "--limit", "1", "--usage",
        ],
        true,
    );
    assert_eq!(page["data"]["total"], 514);
    assert_eq!(page["data"]["nextOffset"], 513);
    assert!(page["data"]["operationBytes"].as_u64().unwrap() > 0);
    let unused = "00000000-0000-4000-8000-000000000000";
    assert_eq!(
        f.run(&["sync", "prune-plan", unused], true)["data"]["removed"],
        false
    );
    assert_eq!(
        f.run(&["sync", "prune-plan", unused, "--yes"], true)["data"]["removed"],
        true
    );
    assert_eq!(
        f.run(&["sync", "show", unused], false)["error"]["code"],
        "NOT_FOUND"
    );
}

#[test]
fn saved_plan_listing_is_read_only_bounded_and_rejects_corrupt_plans() {
    let f = Fixture::new();
    assert_eq!(
        f.run(&["sync", "plans"], true)["data"]["plans"],
        serde_json::json!([])
    );
    assert!(!f.state.join("plans").exists());
    let preview = f.run(&["sync", "plan", "demo", "--preview"], true);
    assert_eq!(preview["data"]["saved"], false);
    assert_eq!(
        f.run(&["sync", "plans"], true)["data"]["plans"],
        serde_json::json!([])
    );
    let plan = f.plan("bidirectional");
    let rows = f.run(&["sync", "plans"], true)["data"]["plans"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], plan["id"]);
    assert_eq!(rows[0]["pairName"], "demo");
    assert!(rows[0].get("privateSnapshot").is_none());
    let file = f
        .state
        .join("plans")
        .join(format!("{}.json", plan["id"].as_str().unwrap()));
    fs::write(file, b"invalid").unwrap();
    assert_eq!(
        f.run(&["sync", "plans"], false)["error"]["code"],
        "INVALID_STATE"
    );
}

#[test]
fn pending_reads_do_not_initialize_metadata_and_coordinator_cannot_overlap_a_project() {
    let f = Fixture::new();
    assert_eq!(
        f.run(&["sync", "pending"], true)["data"]["pending"],
        Value::Null
    );
    assert!(!f.home.join(".local").exists());
    let second_git = f.root.join("second-git");
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(&second_git)
        .status()
        .unwrap()
        .success());
    let rejected = f.run(
        &[
            "pair",
            "add",
            "home",
            "--private",
            f.home.to_str().unwrap(),
            "--git",
            second_git.to_str().unwrap(),
        ],
        false,
    );
    assert_eq!(rejected["error"]["code"], "SECURITY_BLOCKED");
    assert_eq!(
        f.run(&["pair", "list"], true)["data"]["pairs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let dest = f.root.join("new-repo");
    for yes in [false, true] {
        let mut args = vec![
            "project",
            "init",
            "invalid",
            "--private",
            f.home.to_str().unwrap(),
            "--git",
            dest.to_str().unwrap(),
        ];
        if yes {
            args.push("--yes");
        }
        assert_eq!(f.run(&args, false)["error"]["code"], "SECURITY_BLOCKED");
        assert!(!dest.exists());
    }
    assert!(!f.home.join(".local").exists());
    f.plan("bidirectional");
    // A legacy state can still be loaded and diagnosed without mutating it.
    let path = f.state.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["pairs"][0]["privateRoot"] = serde_json::json!(f.home);
    fs::write(&path, state.to_string()).unwrap();
    let doctor = f.run(&["doctor"], true);
    assert_eq!(doctor["data"]["healthy"], false);
    assert_eq!(doctor["data"]["pairs"][0]["pair"]["name"], "demo");
    assert!(doctor["data"]["pairs"][0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("coordinator"));
}

#[cfg(feature = "test-hooks")]
#[test]
fn first_apply_rollback_restores_absent_baseline_and_preparation_crashes_are_nonwriting() {
    for point in [
        "staged",
        "prepared",
        "temporary-partial",
        "written:0",
        "baseline",
    ] {
        let f = Fixture::new();
        f.write("private", "new/deep/file", b"new content");
        let plan = f.plan("bidirectional");
        let id = plan["id"].as_str().unwrap();
        f.crash(id, point);
        if point == "staged" {
            assert_eq!(
                f.run(&["sync", "pending"], true)["data"]["pending"],
                Value::Null
            );
        } else {
            f.recover(id);
        }
        assert!(!f.git.join("new").exists(), "{point}");
        let count = fs::read_dir(f.state.join("baselines"))
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(count, 0, "{point}");
        f.apply(&f.plan("bidirectional"));
        assert_eq!(
            fs::read(f.git.join("new/deep/file")).unwrap(),
            b"new content"
        );
    }
}

#[cfg(feature = "test-hooks")]
#[test]
fn recovery_rejects_changed_git_identity_and_unknown_journal_fields() {
    let f = Fixture::new();
    f.establish();
    f.write("private", "code.txt", b"new");
    let plan = f.plan("bidirectional");
    let id = plan["id"].as_str().unwrap();
    f.crash(id, "written:0");
    f.git(&["symbolic-ref", "HEAD", "refs/heads/other"]);
    assert_eq!(
        f.run(&["sync", "recover", id, "--rollback", "--yes"], false)["error"]["code"],
        "RECOVERY_CONFLICT"
    );
    assert_eq!(fs::read(f.git.join("code.txt")).unwrap(), b"new");
    f.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    let path = f.state.join("operations").join(id).join("journal.json");
    let bytes = fs::read(&path).unwrap();
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value["unknown"] = serde_json::json!(true);
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(
        f.run(&["sync", "recover", id, "--rollback", "--yes"], false)["error"]["code"],
        "INVALID_STATE"
    );
    fs::write(path, bytes).unwrap();
    f.recover(id);
}

#[test]
fn preview_is_project_read_only_apply_is_byte_exact_and_idempotent() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.write("private", "src/run.sh", b"#!/bin/sh\r\n\0\xff\n");
    fs::set_permissions(
        f.private.join("src/run.sh"),
        fs::Permissions::from_mode(0o751),
    )
    .unwrap();
    f.write("private", ".env", b"private-secret");
    f.write("private", "nested/node_modules/lib/a", b"dependency");
    f.write("git", ".env", b"git-secret");
    let config = fs::read(f.git.join(".git/config")).unwrap();
    let preview = f.run(&["sync", "plan", "demo", "--preview"], true);
    assert_eq!(preview["data"]["saved"], false);
    assert!(!f.state.join("plans").exists());
    assert!(!f.git.join("src").exists());
    let plan = f.plan("private-to-git");
    assert_eq!(plan["operations"].as_array().unwrap().len(), 1);
    assert!(plan["conflicts"].as_array().unwrap().is_empty());
    let shown = f.run(&["sync", "show", plan["id"].as_str().unwrap()], true);
    assert_eq!(shown["data"]["plan"], plan);
    f.apply(&plan);
    assert_eq!(
        fs::read(f.private.join("src/run.sh")).unwrap(),
        fs::read(f.git.join("src/run.sh")).unwrap()
    );
    assert_eq!(
        fs::metadata(f.git.join("src/run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o751
    );
    assert_eq!(fs::read(f.git.join(".git/config")).unwrap(), config);
    assert!(!f.git.join(".git/index").exists());
    assert_eq!(fs::read(f.git.join(".env")).unwrap(), b"git-secret");
    assert!(!f.git.join("nested/node_modules").exists());
    assert!(!f.private.join(".git").exists());
    assert_eq!(f.apply(&plan)["data"]["alreadyCompleted"], true);
    assert!(f.plan("bidirectional")["operations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        f.run(&["sync", "pending"], true)["data"]["pending"],
        Value::Null
    );
}

#[test]
fn three_way_changes_conflicts_deletions_and_direction_are_conservative() {
    let f = Fixture::new();
    f.establish();
    f.write("git", "code.txt", b"git edit");
    let deferred = f.plan("private-to-git");
    assert!(deferred["operations"].as_array().unwrap().is_empty());
    assert_eq!(deferred["deferred"].as_array().unwrap().len(), 1);
    f.apply(&deferred);
    assert_eq!(
        fs::read(f.private.join("code.txt")).unwrap(),
        b"base\r\n\0binary"
    );
    let inbound = f.plan("git-to-private");
    f.apply(&inbound);
    assert_eq!(fs::read(f.private.join("code.txt")).unwrap(), b"git edit");
    f.write("private", "code.txt", b"private edit");
    f.write("git", "code.txt", b"other edit");
    let conflict = f.plan("bidirectional");
    assert_eq!(conflict["conflicts"][0]["reason"], "both_modified");
    let before = f.baseline_bytes();
    assert_eq!(
        f.run(
            &["sync", "apply", conflict["id"].as_str().unwrap(), "--yes"],
            false
        )["error"]["code"],
        "SYNC_CONFLICT"
    );
    assert_eq!(f.baseline_bytes(), before);
    f.write("private", "code.txt", b"converged");
    f.write("git", "code.txt", b"converged");
    let equal = f.plan("bidirectional");
    assert!(equal["operations"].as_array().unwrap().is_empty());
    f.apply(&equal);
    fs::remove_file(f.private.join("code.txt")).unwrap();
    assert_eq!(
        f.plan("bidirectional")["conflicts"][0]["reason"],
        "deletion_disabled"
    );
    f.write("git", "code.txt", b"modified after deletion");
    assert_eq!(
        f.plan("bidirectional")["conflicts"][0]["reason"],
        "delete_modify_conflict"
    );
    fs::remove_file(f.git.join("code.txt")).unwrap();
    let gone = f.plan("bidirectional");
    f.apply(&gone);
    assert_eq!(gone["baselineAfter"]["entries"], serde_json::json!({}));
}

#[test]
fn first_conflict_blocks_entire_batch_and_unknown_files_are_never_overwritten() {
    let f = Fixture::new();
    f.write("private", "a", b"private");
    f.write("git", "a", b"git");
    f.write("private", "b", b"new");
    let plan = f.plan("bidirectional");
    assert_eq!(plan["conflicts"][0]["reason"], "initial_conflict");
    f.run(
        &["sync", "apply", plan["id"].as_str().unwrap(), "--yes"],
        false,
    );
    assert!(!f.git.join("b").exists());
    assert_eq!(fs::read(f.git.join("a")).unwrap(), b"git");
    assert!(!f.state.join("baselines").exists());
}

#[test]
fn plans_bind_content_modes_ignore_rules_profile_pair_head_and_index() {
    for change in [
        "source", "target", "mode", "ignore", "profile", "pair", "head", "index", "baseline",
        "root",
    ] {
        let f = Fixture::new();
        f.establish();
        f.write("private", "code.txt", b"new");
        let plan = f.plan("bidirectional");
        match change {
            "source" => f.write("private", "code.txt", b"newer"),
            "target" => f.write("git", "code.txt", b"external"),
            "mode" => {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    f.private.join("code.txt"),
                    fs::Permissions::from_mode(0o700),
                )
                .unwrap();
            }
            "ignore" => f.write("git", ".gitignore", b"code.txt\n"),
            "profile" => {
                f.run(&["profile", "add", "other"], true);
                f.run(&["pair", "set-profile", "demo", "other"], true);
            }
            "pair" => {
                f.run(&["pair", "rename", "demo", "new-name"], true);
            }
            "head" => f.git(&["commit", "--allow-empty", "-m", "new commit"]),
            "index" => f.git(&["add", "code.txt"]),
            "baseline" => {
                f.run(&["sync", "baseline-reset", "demo", "--yes"], true);
            }
            "root" => {
                fs::rename(&f.private, f.root.join("old-private")).unwrap();
                fs::create_dir(&f.private).unwrap();
                f.write("private", "code.txt", b"new");
            }
            _ => unreachable!(),
        }
        let out = f.run(
            &["sync", "apply", plan["id"].as_str().unwrap(), "--yes"],
            false,
        );
        assert!(
            ["PLAN_STALE", "BASELINE_RESET_REQUIRED"]
                .contains(&out["error"]["code"].as_str().unwrap()),
            "{change}: {out}"
        );
        assert!(!f
            .state
            .join("operations")
            .join(plan["id"].as_str().unwrap())
            .exists());
    }
}

#[test]
fn both_sides_ignore_rules_protect_shared_scope_and_control_files_stay_local() {
    let f = Fixture::new();
    f.write("private", ".v-cli-ignore", b"local/\n*.tmp\n!keep.tmp\n");
    f.write("git", ".gitignore", b"remote-only/\n");
    f.write("private", "src/.gitignore", b"generated\n");
    for name in [
        "local/a",
        "remote-only/a",
        "deep/a.tmp",
        "src/generated/a",
        "src/main.rs",
        "keep.tmp",
    ] {
        f.write("private", name, b"content");
    }
    let plan = f.plan("bidirectional");
    let paths = plan["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(paths, vec!["keep.tmp", "src/main.rs"]);
    f.apply(&plan);
    assert!(!f.git.join(".v-cli-ignore").exists());
    assert!(!f.git.join("src/.gitignore").exists());
    // Ignore changes do not erase an old common baseline for hidden content.
    f.write("private", ".v-cli-ignore", b"src/main.rs\n");
    fs::remove_file(f.private.join("src/main.rs")).unwrap();
    let next = f.plan("bidirectional");
    assert!(next["baselineAfter"]["entries"]["src/main.rs"].is_object());
    assert!(!next["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["path"] == "src/main.rs"));
}

#[test]
fn branch_and_profile_baselines_require_explicit_reset() {
    let f = Fixture::new();
    f.establish();
    f.git(&["checkout", "--orphan", "other"]);
    assert_eq!(
        f.run(&["sync", "plan", "demo"], false)["error"]["code"],
        "BASELINE_RESET_REQUIRED"
    );
    f.run(&["sync", "baseline-reset", "demo"], false);
    f.run(&["sync", "baseline-reset", "demo", "--yes"], true);
    f.write("private", "code.txt", b"new branch private");
    assert_eq!(
        f.plan("bidirectional")["conflicts"][0]["reason"],
        "initial_conflict"
    );
}

#[test]
fn scanner_rejects_links_hardlinks_types_case_collisions_and_large_files() {
    use std::os::unix::fs::symlink;
    for problem in [
        "symlink",
        "hardlink",
        "type",
        "case",
        "unicode",
        "large",
        "nonportable",
    ] {
        let f = Fixture::new();
        match problem {
            "symlink" => {
                f.write("private", "real", b"data");
                symlink(f.private.join("real"), f.private.join("alias")).unwrap();
            }
            "hardlink" => {
                f.write("private", "real", b"data");
                fs::hard_link(f.private.join("real"), f.private.join("alias")).unwrap();
            }
            "type" => {
                f.write("private", "item/a", b"data");
                f.write("git", "item", b"file");
            }
            "case" => {
                f.write("private", "FILE", b"data");
                f.write("git", "file", b"data");
            }
            "unicode" => {
                f.write("private", "é", b"data");
                f.write("git", "e\u{301}", b"data");
            }
            "large" => {
                fs::File::create(f.private.join("large"))
                    .unwrap()
                    .set_len(128 * 1024 * 1024 + 1)
                    .unwrap();
            }
            "nonportable" => f.write("private", "CON", b"data"),
            _ => unreachable!(),
        }
        assert_eq!(
            f.run(&["sync", "plan", "demo"], false)["error"]["code"],
            "SECURITY_BLOCKED",
            "{problem}"
        );
        assert!(!f.state.join("plans").exists());
    }
}

#[test]
fn tampered_plans_and_path_ids_fail_closed() {
    let f = Fixture::new();
    f.write("private", "code", b"source");
    let mut plan = f.plan("bidirectional");
    let id = plan["id"].as_str().unwrap().to_owned();
    plan["operations"][0]["path"] = serde_json::json!("../victim");
    fs::write(
        f.state.join("plans").join(format!("{id}.json")),
        serde_json::to_vec(&plan).unwrap(),
    )
    .unwrap();
    assert_eq!(
        f.run(&["sync", "apply", &id, "--yes"], false)["error"]["code"],
        "PLAN_STALE"
    );
    assert_eq!(
        f.run(&["sync", "show", "../state"], false)["error"]["code"],
        "INVALID_ARGUMENT"
    );
    assert!(!f.git.join("code").exists());
    assert_eq!(
        f.run(&["sync", "apply", &id], false)["error"]["code"],
        "INVALID_ARGUMENT"
    );
}

#[test]
fn multi_target_baselines_remain_independent() {
    let f = Fixture::new();
    f.establish();
    let git2 = f.root.join("git2");
    fs::create_dir(&git2).unwrap();
    assert!(Command::new("git")
        .arg("-C")
        .arg(&git2)
        .args(["init", "-b", "main"])
        .output()
        .unwrap()
        .status
        .success());
    f.run(
        &[
            "pair",
            "add",
            "second",
            "--private",
            f.private.to_str().unwrap(),
            "--git",
            git2.to_str().unwrap(),
        ],
        true,
    );
    let plan = f.run(&["sync", "plan", "second"], true)["data"]["plan"].clone();
    f.apply(&plan);
    f.write("private", "code.txt", b"new shared");
    f.apply(&f.plan("private-to-git"));
    assert_eq!(
        fs::read(git2.join("code.txt")).unwrap(),
        b"base\r\n\0binary"
    );
    let other = f.run(&["sync", "plan", "second"], true)["data"]["plan"].clone();
    assert_eq!(other["operations"].as_array().unwrap().len(), 1);
    f.apply(&other);
    assert_eq!(fs::read(git2.join("code.txt")).unwrap(), b"new shared");
}

#[test]
fn nonincluded_parent_file_and_reserved_temp_collisions_fail_before_project_writes() {
    let f = Fixture::new();
    f.run(&["profile", "add", "narrow", "--include", "src/a"], true);
    f.run(&["pair", "set-profile", "demo", "narrow"], true);
    f.write("private", "src/a", b"new");
    f.write("git", "src", b"unmanaged parent");
    f.run(&["sync", "plan", "demo"], false);
    assert_eq!(fs::read(f.git.join("src")).unwrap(), b"unmanaged parent");
    fs::remove_file(f.git.join("src")).unwrap();
    fs::create_dir(f.git.join("src")).unwrap();
    let plan = f.plan("bidirectional");
    let id = plan["id"].as_str().unwrap();
    let temp = f.git.join("src").join(format!(".viberemote-{id}-0.tmp"));
    fs::write(&temp, b"do not overwrite").unwrap();
    assert_eq!(
        f.run(&["sync", "apply", id, "--yes"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    assert_eq!(fs::read(&temp).unwrap(), b"do not overwrite");
    assert!(!f.git.join("src/a").exists());
}

#[cfg(feature = "test-hooks")]
#[test]
fn durable_crash_matrix_restores_files_and_baseline_or_finalizes_committed() {
    for point in [
        "prepared",
        "directories",
        "intent:0",
        "temporary-partial",
        "temporary",
        "written:0",
        "written:1",
        "verified",
        "baseline",
        "committed",
    ] {
        let f = Fixture::new();
        f.establish();
        let before = f.baseline_bytes();
        f.write("private", "code.txt", b"changed");
        f.write("private", "new/deep/file", b"new file");
        let plan = f.plan("bidirectional");
        let id = plan["id"].as_str().unwrap();
        f.crash(id, point);
        assert_eq!(
            f.run(&["sync", "pending"], true)["data"]["pending"]["operationId"],
            id
        );
        assert_eq!(
            f.run(&["sync", "plan", "demo"], false)["error"]["code"],
            "RECOVERY_REQUIRED"
        );
        let result = f.recover(id);
        if point == "committed" {
            assert_eq!(result["data"]["phase"], "committed");
            assert_eq!(fs::read(f.git.join("code.txt")).unwrap(), b"changed");
            assert!(f.git.join("new/deep/file").exists());
        } else {
            assert_eq!(result["data"]["phase"], "rolled_back", "{point}");
            assert_eq!(
                fs::read(f.git.join("code.txt")).unwrap(),
                b"base\r\n\0binary",
                "{point}"
            );
            assert!(!f.git.join("new").exists(), "{point}");
            assert_eq!(f.baseline_bytes(), before, "{point}");
        }
        assert_eq!(f.recover(id)["data"]["alreadyCompleted"], true);
        assert_eq!(
            f.run(&["sync", "pending"], true)["data"]["pending"],
            Value::Null
        );
        assert_eq!(fs::read(f.private.join("code.txt")).unwrap(), b"changed");
    }
}

#[cfg(feature = "test-hooks")]
#[test]
fn recovery_is_restartable_and_preserves_external_edits_and_corrupt_backups() {
    for scenario in ["external", "backup", "restart", "restart-baseline"] {
        let f = Fixture::new();
        f.establish();
        let before = f.baseline_bytes();
        f.write("private", "code.txt", b"changed");
        let plan = f.plan("bidirectional");
        let id = plan["id"].as_str().unwrap();
        f.crash(id, "baseline");
        if scenario == "external" {
            f.write("git", "code.txt", b"editor changes");
            assert_eq!(
                f.run(&["sync", "recover", id, "--rollback", "--yes"], false)["error"]["code"],
                "RECOVERY_CONFLICT"
            );
            assert_eq!(fs::read(f.git.join("code.txt")).unwrap(), b"editor changes");
            f.write("git", "code.txt", b"changed");
            f.recover(id);
        } else if scenario == "backup" {
            let backup = f.state.join("operations").join(id).join("0.before");
            let bytes = fs::read(&backup).unwrap();
            fs::write(&backup, b"corrupt").unwrap();
            assert_eq!(
                f.run(&["sync", "recover", id, "--rollback", "--yes"], false)["error"]["code"],
                "RECOVERY_CONFLICT"
            );
            assert_eq!(fs::read(f.git.join("code.txt")).unwrap(), b"changed");
            fs::write(backup, bytes).unwrap();
            f.recover(id);
        } else {
            let point = if scenario == "restart" {
                "rollback:0"
            } else {
                "rollback-baseline"
            };
            let out = f
                .command()
                .env("VR_TEST_CRASH", point)
                .args(["sync", "recover", id, "--rollback", "--yes"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(86));
            f.recover(id);
        }
        assert_eq!(f.baseline_bytes(), before);
        assert_eq!(
            fs::read(f.git.join("code.txt")).unwrap(),
            b"base\r\n\0binary"
        );
    }
}

#[cfg(feature = "test-hooks")]
fn wait_marker(marker: &std::path::Path, child: &mut std::process::Child) {
    for _ in 0..1000 {
        if marker.exists() {
            return;
        }
        assert!(child.try_wait().unwrap().is_none());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    let _ = child.wait();
    panic!("test pause did not arrive");
}

#[cfg(feature = "test-hooks")]
#[test]
fn actual_sigkill_releases_lock_but_cross_state_pending_record_still_blocks_writes() {
    let f = Fixture::new();
    f.establish();
    f.write("private", "code.txt", b"new");
    let plan = f.plan("bidirectional");
    let id = plan["id"].as_str().unwrap();
    let marker = f.root.join("pause");
    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("vr"))
        .env("HOME", &f.home)
        .env("VR_TEST_PAUSE", "written:0")
        .env("VR_TEST_MARKER", &marker)
        .args(["--json", "--state-dir"])
        .arg(&f.state)
        .args(["sync", "apply", id, "--yes"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_marker(&marker, &mut child);
    // Other state directory, same HOME, same root scope cannot bypass a live process lock.
    let command = || {
        let mut c = cargo_bin_cmd!("vr");
        c.env("HOME", &f.home)
            .args(["--json", "--state-dir"])
            .arg(f.root.join("other-state"));
        c
    };
    let out = command()
        .args(["sync", "plan", "whatever"])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "STATE_BUSY");
    child.kill().unwrap();
    child.wait().unwrap();
    let out = command()
        .args(["sync", "plan", "whatever"])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "RECOVERY_REQUIRED");
    f.recover(id);
    assert_eq!(
        fs::read(f.git.join("code.txt")).unwrap(),
        b"base\r\n\0binary"
    );
}

#[cfg(feature = "test-hooks")]
#[test]
fn post_staging_source_edit_is_revalidated_and_no_false_success_is_reported() {
    let f = Fixture::new();
    f.establish();
    f.write("private", "code.txt", b"new");
    let plan = f.plan("bidirectional");
    let id = plan["id"].as_str().unwrap();
    let marker = f.root.join("pause");
    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("vr"))
        .env("HOME", &f.home)
        .env("VR_TEST_PAUSE", "written:0")
        .env("VR_TEST_MARKER", &marker)
        .args(["--json", "--state-dir"])
        .arg(&f.state)
        .args(["sync", "apply", id, "--yes"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_marker(&marker, &mut child);
    f.write("private", "code.txt", b"editor during apply");
    fs::remove_file(marker).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "RECOVERY_REQUIRED");
    f.recover(id);
    assert_eq!(
        fs::read(f.private.join("code.txt")).unwrap(),
        b"editor during apply"
    );
    assert_eq!(
        fs::read(f.git.join("code.txt")).unwrap(),
        b"base\r\n\0binary"
    );
}
