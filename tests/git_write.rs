#![cfg(target_os = "linux")]
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
struct Fixture {
    temp: tempfile::TempDir,
    git: PathBuf,
    private: PathBuf,
    home: PathBuf,
    state: PathBuf,
    remote: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let git = root.join("git");
        let private = root.join("private");
        let home = root.join("home");
        let state = root.join("state");
        let remote = root.join("remote.git");
        for p in [&git, &private, &home, &remote] {
            fs::create_dir(p).unwrap();
        }
        let f = Self {
            temp,
            git,
            private,
            home,
            state,
            remote,
        };
        f.git(&["init", "-b", "main"]);
        f.at(&f.remote, &["init", "--bare"]);
        f.git(&["config", "user.name", "Fixture"]);
        f.git(&["config", "user.email", "fixture@example.invalid"]);
        f.git(&["remote", "add", "origin", f.remote.to_str().unwrap()]);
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
        f.run(
            &[
                "git",
                "identity-bind",
                "demo",
                "--remote",
                "origin",
                "--identity-ref",
                "test-local",
                "--yes",
            ],
            true,
        );
        f
    }
    fn command(&self) -> assert_cmd::Command {
        let mut c = cargo_bin_cmd!("vr");
        c.env("HOME", &self.home)
            .env_remove("VIBE_HOME")
            .env_remove("VIBEREMOTE_HOME")
            .args(["--json", "--state-dir"])
            .arg(&self.state);
        c
    }
    fn run(&self, args: &[&str], success: bool) -> Value {
        let out = self.command().args(args).output().unwrap();
        assert_eq!(
            out.status.success(),
            success,
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(out.stderr.is_empty());
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn at(&self, root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }
    fn git(&self, args: &[&str]) -> String {
        self.at(&self.git, args)
    }
    fn write(&self, path: &str, data: &str) {
        let p = self.git.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn plan(&self, args: &[&str]) -> Value {
        self.run(args, true)["data"]["plan"].clone()
    }
    fn apply(&self, p: &Value) -> Value {
        self.run(&["git", "apply", p["id"].as_str().unwrap(), "--yes"], true)["data"]["journal"]
            .clone()
    }
    fn stage(&self, path: &str) -> Value {
        let p = self.plan(&["git", "stage", "demo", "--path", path]);
        self.apply(&p);
        p
    }
    fn commit_plan(&self, path: &str) -> Value {
        self.plan(&[
            "git",
            "commit",
            "demo",
            "--path",
            path,
            "--message",
            "reviewed commit",
            "--author-name",
            "Reviewed Author",
            "--author-email",
            "reviewed@example.invalid",
            "--unsigned",
        ])
    }
    fn commit(&self, path: &str) -> String {
        self.stage(path);
        self.apply(&self.commit_plan(path));
        self.git(&["rev-parse", "HEAD"])
    }
    fn network(&self, operation: &str) -> Value {
        self.plan(&[
            "git",
            operation,
            "demo",
            "--remote",
            "origin",
            "--branch",
            "main",
            "--identity-ref",
            "test-local",
        ])
    }
    fn peer(&self) -> PathBuf {
        let peer = self.temp.path().join("peer");
        fs::create_dir(&peer).unwrap();
        self.at(&peer, &["init", "-b", "main"]);
        self.at(
            &peer,
            &["remote", "add", "origin", self.remote.to_str().unwrap()],
        );
        self.at(&peer, &["fetch", "origin", "main"]);
        self.at(&peer, &["merge", "--ff-only", "FETCH_HEAD"]);
        self.at(&peer, &["config", "user.name", "Peer"]);
        self.at(&peer, &["config", "user.email", "peer@example.invalid"]);
        peer
    }
    fn peer_commit(&self, peer: &Path, path: &str, data: &str) -> String {
        fs::write(peer.join(path), data).unwrap();
        self.at(peer, &["add", "--", path]);
        self.at(
            peer,
            &["-c", "commit.gpgsign=false", "commit", "-m", "peer"],
        );
        self.at(peer, &["push", "origin", "HEAD:main"]);
        self.at(peer, &["rev-parse", "HEAD"])
    }
}
#[test]
fn saved_git_plan_listing_exposes_only_safe_summary_fields() {
    let f = Fixture::new();
    assert_eq!(
        f.run(&["git", "plans"], true)["data"]["plans"],
        serde_json::json!([])
    );
    f.write("example.txt", "public content");
    let preview = f.plan(&["git", "stage", "demo", "--path", "example.txt", "--preview"]);
    assert!(preview["id"].is_string());
    assert_eq!(
        f.run(&["git", "plans"], true)["data"]["plans"],
        serde_json::json!([])
    );
    let plan = f.plan(&["git", "stage", "demo", "--path", "example.txt"]);
    let rows = f.run(&["git", "plans"], true)["data"]["plans"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], plan["id"]);
    assert_eq!(rows[0]["action"], "stage");
    assert_eq!(rows[0]["pairName"], "demo");
    assert!(rows[0].get("binding").is_none());
    assert!(rows[0].get("message").is_none());
}

#[test]
fn stage_commit_are_separate_reviewed_idempotent_and_preserve_unselected_files() {
    let f = Fixture::new();
    f.write("code", "one\n");
    f.write("other", "untouched\n");
    fs::write(f.private.join("private-only"), "original").unwrap();
    let plan = f.plan(&["git", "stage", "demo", "--path", "code"]);
    assert!(!f.git.join(".git/index").exists());
    assert_eq!(
        f.run(&["git", "show", plan["id"].as_str().unwrap()], true)["data"]["plan"],
        plan
    );
    assert_eq!(f.apply(&plan)["phase"], "succeeded");
    f.apply(&plan);
    assert_eq!(f.git(&["diff", "--cached", "--name-only"]), "code");
    let commit = f.commit_plan("code");
    assert_eq!(f.apply(&commit)["phase"], "succeeded");
    let head = f.git(&["rev-parse", "HEAD"]);
    f.apply(&commit);
    assert_eq!(head, f.git(&["rev-parse", "HEAD"]));
    assert_eq!(
        f.git(&["show", "-s", "--format=%an <%ae>|%cn <%ce>"]),
        "Reviewed Author <reviewed@example.invalid>|Reviewed Author <reviewed@example.invalid>"
    );
    assert_eq!(
        fs::read_to_string(f.private.join("private-only")).unwrap(),
        "original"
    );
    assert_eq!(
        f.run(&["git", "pending"], true)["data"]["pending"],
        Value::Null
    );
}
#[test]
fn existing_staging_partial_staging_and_protected_paths_are_not_silently_included() {
    let f = Fixture::new();
    f.write("code", "base\n");
    f.commit("code");
    f.write("code", "staged\n");
    f.git(&["add", "code"]);
    f.write("code", "unstaged\n");
    f.write("other", "other\n");
    f.run(&["git", "stage", "demo", "--path", "other"], false);
    let p = f.commit_plan("code");
    f.apply(&p);
    assert_eq!(f.git(&["show", "HEAD:code"]), "staged");
    assert_eq!(
        fs::read_to_string(f.git.join("code")).unwrap(),
        "unstaged\n"
    );
    f.git(&["add", "other"]);
    f.run(
        &[
            "git",
            "commit",
            "demo",
            "--path",
            "code",
            "--message",
            "bad",
            "--author-name",
            "A",
            "--author-email",
            "a@b",
            "--unsigned",
        ],
        false,
    );
    f.git(&["reset", "--", "other"]);
    f.write(".env", "FAKE_SECRET");
    for path in [".env", "../escape", ":(glob)**"] {
        f.run(&["git", "stage", "demo", "--path", path], false);
    }
}
#[test]
fn plans_bind_authorization_to_content_config_pair_head_and_index() {
    for change in ["content", "index", "config", "pair", "head"] {
        let f = Fixture::new();
        f.write("code", "base\n");
        f.commit("code");
        f.write("code", "new\n");
        let plan = f.plan(&["git", "stage", "demo", "--path", "code"]);
        match change {
            "content" => f.write("code", "later\n"),
            "index" => {
                f.git(&["add", "code"]);
            }
            "config" => {
                f.git(&["config", "user.name", "changed"]);
            }
            "pair" => {
                f.run(&["pair", "rename", "demo", "renamed"], true);
            }
            _ => {
                f.git(&["checkout", "-b", "other"]);
            }
        }
        f.run(
            &["git", "apply", plan["id"].as_str().unwrap(), "--yes"],
            false,
        );
        assert_eq!(
            f.run(&["git", "pending"], true)["data"]["pending"],
            Value::Null
        );
    }
}
#[test]
fn local_remote_push_fetch_and_reviewed_fast_forward_form_a_complete_roundtrip() {
    let f = Fixture::new();
    f.write("code", "base\n");
    let base = f.commit("code");
    let push = f.network("push");
    assert_eq!(f.at(&f.remote, &["for-each-ref"]), "");
    f.apply(&push);
    assert_eq!(f.at(&f.remote, &["rev-parse", "refs/heads/main"]), base);
    let peer = f.peer();
    let target = f.peer_commit(&peer, "code", "remote change\n");
    let fetch = f.network("fetch");
    f.apply(&fetch);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), base);
    assert!(!f.git.join(".git/FETCH_HEAD").exists());
    let pull = f.network("pull");
    assert_eq!(f.git(&["rev-parse", "HEAD"]), base);
    f.apply(&pull);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), target);
    assert_eq!(
        fs::read_to_string(f.git.join("code")).unwrap(),
        "remote change\n"
    );
    assert!(!f.private.join("code").exists());
}
#[test]
fn non_fast_forward_push_is_uncertain_and_never_resets_local_commit() {
    let f = Fixture::new();
    f.write("code", "base\n");
    f.commit("code");
    f.apply(&f.network("push"));
    let peer = f.peer();
    let remote = f.peer_commit(&peer, "code", "remote\n");
    f.write("code", "local\n");
    let local = f.commit("code");
    let push = f.network("push");
    let id = push["id"].as_str().unwrap();
    assert_eq!(
        f.run(&["git", "apply", id, "--yes"], false)["error"]["code"],
        "RECOVERY_REQUIRED"
    );
    assert_eq!(f.git(&["rev-parse", "HEAD"]), local);
    assert_eq!(f.at(&f.remote, &["rev-parse", "main"]), remote);
    f.run(&["git", "recover", id, "--yes"], false);
    let result = f.run(
        &["git", "recover", id, "--acknowledge-uncertain", "--yes"],
        true,
    );
    assert_eq!(result["data"]["journal"]["phase"], "acknowledged-uncertain");
    f.apply(&push);
    assert_eq!(f.at(&f.remote, &["rev-parse", "main"]), remote);
}
#[test]
fn pull_rejects_dirty_diverged_and_protected_incoming_changes() {
    let f = Fixture::new();
    f.write("code", "base\n");
    f.commit("code");
    f.apply(&f.network("push"));
    let peer = f.peer();
    f.peer_commit(&peer, "code", "remote\n");
    f.apply(&f.network("fetch"));
    f.write("untracked", "local");
    f.run(
        &[
            "git",
            "pull",
            "demo",
            "--remote",
            "origin",
            "--branch",
            "main",
            "--identity-ref",
            "test",
        ],
        false,
    );
    fs::remove_file(f.git.join("untracked")).unwrap();
    f.write("code", "local\n");
    f.commit("code");
    f.run(
        &[
            "git",
            "pull",
            "demo",
            "--remote",
            "origin",
            "--branch",
            "main",
            "--identity-ref",
            "test",
        ],
        false,
    );
    let g = Fixture::new();
    g.write("code", "base\n");
    g.commit("code");
    g.apply(&g.network("push"));
    let peer = g.peer();
    g.peer_commit(&peer, ".env", "NOT_A_REAL_SECRET");
    g.apply(&g.network("fetch"));
    g.run(
        &[
            "git",
            "pull",
            "demo",
            "--remote",
            "origin",
            "--branch",
            "main",
            "--identity-ref",
            "test",
        ],
        false,
    );
    assert!(!g.git.join(".env").exists());
}
#[test]
fn endpoint_changes_stale_plans_and_preview_never_accesses_https() {
    let f = Fixture::new();
    f.git(&[
        "remote",
        "set-url",
        "origin",
        "https://example.invalid/repository",
    ]);
    f.run(
        &[
            "git",
            "fetch",
            "demo",
            "--remote",
            "origin",
            "--branch",
            "main",
            "--identity-ref",
            "system",
        ],
        false,
    );
    f.run(
        &[
            "git",
            "identity-bind",
            "demo",
            "--remote",
            "origin",
            "--identity-ref",
            "system",
            "--allow-external-auth",
            "--yes",
        ],
        true,
    );
    let preview = f.plan(&[
        "git",
        "fetch",
        "demo",
        "--remote",
        "origin",
        "--branch",
        "main",
        "--identity-ref",
        "system",
        "--allow-external-auth",
        "--preview",
    ]);
    assert!(!f
        .state
        .join("git-plans")
        .join(format!("{}.json", preview["id"].as_str().unwrap()))
        .exists());
    assert!(!preview.to_string().contains("https://example.invalid"));
    let plan = f.plan(&[
        "git",
        "fetch",
        "demo",
        "--remote",
        "origin",
        "--branch",
        "main",
        "--identity-ref",
        "system",
        "--allow-external-auth",
    ]);
    f.git(&["remote", "set-url", "origin", f.remote.to_str().unwrap()]);
    f.run(
        &["git", "apply", plan["id"].as_str().unwrap(), "--yes"],
        false,
    );
    assert_eq!(
        f.run(&["git", "pending"], true)["data"]["pending"],
        Value::Null
    );
}
#[test]
fn attributes_signing_and_unknown_journal_fields_fail_closed() {
    let f = Fixture::new();
    f.write("code", "base\n");
    f.write(".gitattributes", "code text\n");
    f.run(&["git", "stage", "demo", "--path", "code"], false);
    fs::remove_file(f.git.join(".gitattributes")).unwrap();
    f.stage("code");
    f.git(&["config", "commit.gpgsign", "true"]);
    f.run(
        &[
            "git",
            "commit",
            "demo",
            "--path",
            "code",
            "--message",
            "no",
            "--author-name",
            "A",
            "--author-email",
            "a@b",
            "--unsigned",
        ],
        false,
    );
    f.git(&["config", "commit.gpgsign", "false"]);
    let p = f.commit_plan("code");
    f.apply(&p);
    let path = f
        .state
        .join("git-operations")
        .join(p["id"].as_str().unwrap())
        .join("journal.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["unknown"] = Value::Bool(true);
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    f.run(&["git", "inspect", p["id"].as_str().unwrap()], false);
}
#[test]
fn persistent_identity_rebinding_and_private_ignore_changes_invalidate_saved_approval() {
    let f = Fixture::new();
    let p = f.network("fetch");
    f.run(
        &[
            "git",
            "identity-bind",
            "demo",
            "--remote",
            "origin",
            "--identity-ref",
            "test-local",
            "--yes",
        ],
        true,
    );
    f.run(&["git", "apply", p["id"].as_str().unwrap(), "--yes"], false);
    f.write("code", "one");
    let p = f.plan(&["git", "stage", "demo", "--path", "code"]);
    fs::write(f.private.join(".gitignore"), "code\n").unwrap();
    f.run(&["git", "apply", p["id"].as_str().unwrap(), "--yes"], false);
    assert_eq!(
        f.run(&["git", "pending"], true)["data"]["pending"],
        Value::Null
    );
}
#[test]
fn ssh_binding_requires_pinned_public_references_and_never_accepts_private_key_contents() {
    let f = Fixture::new();
    f.git(&["remote", "set-url", "origin", "git@host.invalid:repo"]);
    f.run(
        &[
            "git",
            "identity-bind",
            "demo",
            "--remote",
            "origin",
            "--identity-ref",
            "agent",
            "--allow-external-auth",
            "--yes",
        ],
        false,
    );
    let key = f.home.join("selected.pub");
    let hosts = f.home.join("known-hosts");
    fs::write(&key, "-----BEGIN OPENSSH PRIVATE KEY-----\n").unwrap();
    fs::write(&hosts, "host.invalid ssh-ed25519 AAAA\n").unwrap();
    let args = [
        "git",
        "identity-bind",
        "demo",
        "--remote",
        "origin",
        "--identity-ref",
        "agent",
        "--allow-external-auth",
        "--ssh-public-key",
        key.to_str().unwrap(),
        "--ssh-known-hosts",
        hosts.to_str().unwrap(),
        "--yes",
    ];
    f.run(&args, false);
    fs::write(&key, "ssh-ed25519 AAAA fixture\n").unwrap();
    let result = f.run(&args, true);
    assert_eq!(result["data"]["binding"]["authenticationVerified"], false);
    assert!(!result.to_string().contains("AAAA"));
    let plan = f.plan(&[
        "git",
        "fetch",
        "demo",
        "--remote",
        "origin",
        "--branch",
        "main",
        "--identity-ref",
        "agent",
        "--allow-external-auth",
    ]);
    fs::write(&key, "ssh-ed25519 BBBB changed\n").unwrap();
    f.run(
        &["git", "apply", plan["id"].as_str().unwrap(), "--yes"],
        false,
    );
    assert_eq!(
        f.run(&["git", "pending"], true)["data"]["pending"],
        Value::Null
    );
}
#[test]
fn selected_index_flags_and_local_hooks_cannot_hide_or_execute_changes() {
    let f = Fixture::new();
    f.write("code", "base");
    f.commit("code");
    f.git(&["update-index", "--assume-unchanged", "code"]);
    f.write("code", "new");
    f.run(&["git", "stage", "demo", "--path", "code"], false);
    f.git(&["update-index", "--no-assume-unchanged", "code"]);
    let hook = f.git.join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    f.commit("code");
    assert_eq!(f.git(&["show", "HEAD:code"]), "new");
}
#[cfg(feature = "test-hooks")]
#[test]
fn stage_and_commit_crash_windows_reconcile_without_duplicate_commits_or_resets() {
    for kind in ["stage", "commit"] {
        for point in [
            "git-prepared",
            "git-intent",
            "git-candidate",
            "git-written",
            "git-committed",
        ] {
            let f = Fixture::new();
            f.write("code", "new\n");
            let plan = if kind == "stage" {
                f.plan(&["git", "stage", "demo", "--path", "code"])
            } else {
                f.stage("code");
                f.commit_plan("code")
            };
            let id = plan["id"].as_str().unwrap();
            let out = f
                .command()
                .env("VR_TEST_CRASH", point)
                .args(["git", "apply", id, "--yes"])
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(86),
                "{kind}/{point}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            assert_eq!(
                f.run(&["sync", "plan", "demo"], false)["error"]["code"],
                "RECOVERY_REQUIRED"
            );
            let result = f.run(&["git", "recover", id, "--yes"], true);
            let phase = result["data"]["journal"]["phase"].as_str().unwrap();
            assert_eq!(
                phase,
                if ["git-written", "git-committed"].contains(&point) {
                    "succeeded"
                } else {
                    "not-applied"
                }
            );
            f.run(&["git", "recover", id, "--yes"], true);
            f.apply(&plan);
        }
    }
}
#[cfg(feature = "test-hooks")]
#[test]
fn push_accepted_before_crash_remains_uncertain_and_cross_state_cannot_bypass_pending() {
    let f = Fixture::new();
    f.write("code", "base\n");
    let head = f.commit("code");
    let plan = f.network("push");
    let id = plan["id"].as_str().unwrap();
    let out = f
        .command()
        .env("VR_TEST_CRASH", "git-written")
        .args(["git", "apply", id, "--yes"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86));
    assert_eq!(f.at(&f.remote, &["rev-parse", "main"]), head);
    let other = f.temp.path().join("other-state");
    let out = cargo_bin_cmd!("vr")
        .env("HOME", &f.home)
        .args([
            "--json",
            "--state-dir",
            other.to_str().unwrap(),
            "git",
            "fetch",
            "missing",
            "--remote",
            "origin",
            "--branch",
            "main",
            "--identity-ref",
            "test",
        ])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "RECOVERY_REQUIRED"
    );
    f.run(&["git", "recover", id, "--yes"], false);
    f.run(
        &["git", "recover", id, "--acknowledge-uncertain", "--yes"],
        true,
    );
}
#[cfg(feature = "test-hooks")]
#[test]
fn fetch_and_fast_forward_crashes_are_reconciled_without_implicit_network_retries() {
    for kind in ["fetch", "pull"] {
        for point in ["git-prepared", "git-intent", "git-written", "git-committed"] {
            let f = Fixture::new();
            f.write("code", "base");
            f.commit("code");
            f.apply(&f.network("push"));
            let peer = f.peer();
            let target = f.peer_commit(&peer, "code", "remote");
            if kind == "pull" {
                f.apply(&f.network("fetch"));
            }
            let plan = f.network(kind);
            let id = plan["id"].as_str().unwrap();
            let out = f
                .command()
                .env("VR_TEST_CRASH", point)
                .args(["git", "apply", id, "--yes"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(86));
            let uncertain = kind == "fetch" && ["git-intent", "git-written"].contains(&point)
                || kind == "pull" && point == "git-intent";
            let args = if uncertain {
                vec!["git", "recover", id, "--acknowledge-uncertain", "--yes"]
            } else {
                vec!["git", "recover", id, "--yes"]
            };
            if uncertain {
                f.run(&["git", "recover", id, "--yes"], false);
            }
            let journal = f.run(&args, true)["data"]["journal"].clone();
            assert_eq!(
                journal["phase"],
                if uncertain {
                    "acknowledged-uncertain"
                } else if point == "git-prepared" {
                    "not-applied"
                } else {
                    "succeeded"
                }
            );
            if kind == "pull" && ["git-written", "git-committed"].contains(&point) {
                assert_eq!(f.git(&["rev-parse", "HEAD"]), target);
            }
        }
    }
}
#[cfg(feature = "test-hooks")]
#[test]
fn actual_sigkill_leaves_git_intent_and_blocks_sync_until_reconciliation() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    f.write("code", "base");
    let plan = f.plan(&["git", "stage", "demo", "--path", "code"]);
    let id = plan["id"].as_str().unwrap();
    let marker = f.temp.path().join("paused");
    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("vr"))
        .env("HOME", &f.home)
        .env("VR_TEST_PAUSE", "git-intent")
        .env("VR_TEST_MARKER", &marker)
        .args([
            "--json",
            "--state-dir",
            f.state.to_str().unwrap(),
            "git",
            "apply",
            id,
            "--yes",
        ])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    f.run(&["sync", "plan", "demo"], false);
    let journal = f.run(&["git", "recover", id, "--yes"], true);
    assert_eq!(journal["data"]["journal"]["phase"], "not-applied");
}
#[cfg(feature = "test-hooks")]
#[test]
fn recovery_preserves_external_index_edits_and_bad_backups() {
    for corrupt in [false, true] {
        let f = Fixture::new();
        f.write("code", "base\n");
        f.commit("code");
        f.write("code", "new\n");
        let plan = f.plan(&["git", "stage", "demo", "--path", "code"]);
        let id = plan["id"].as_str().unwrap();
        let out = f
            .command()
            .env("VR_TEST_CRASH", "git-written")
            .args(["git", "apply", id, "--yes"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86));
        if corrupt {
            fs::write(
                f.state.join("git-operations").join(id).join("before.index"),
                "corrupt",
            )
            .unwrap();
        } else {
            f.write("external", "external");
            f.git(&["add", "external"]);
        }
        let index = fs::read(f.git.join(".git/index")).unwrap();
        f.run(&["git", "recover", id, "--yes"], false);
        assert_eq!(index, fs::read(f.git.join(".git/index")).unwrap());
    }
}
