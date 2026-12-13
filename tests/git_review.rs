#![cfg(target_os = "linux")]
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
struct Fixture {
    temp: tempfile::TempDir,
    git: PathBuf,
    home: PathBuf,
    state: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let git = temp.path().join("git");
        let home = temp.path().join("home");
        let state = temp.path().join("state");
        let private = temp.path().join("private");
        for p in [&git, &home, &private] {
            fs::create_dir(p).unwrap();
        }
        let f = Self {
            temp,
            git,
            home,
            state,
        };
        f.git(&["init", "-b", "main"]);
        f.git(&["config", "user.name", "Review Test"]);
        f.git(&["config", "user.email", "review@example.invalid"]);
        f.run(
            &[
                "pair",
                "add",
                "demo",
                "--private",
                private.to_str().unwrap(),
                "--git",
                f.git.to_str().unwrap(),
            ],
            true,
        );
        f
    }
    fn command(&self) -> assert_cmd::Command {
        let mut c = cargo_bin_cmd!("vr");
        c.env("HOME", &self.home)
            .env_remove("VIBEREMOTE_HOME")
            .env_remove("VIBE_HOME")
            .args(["--json", "--request-id", "git-test", "--state-dir"])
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
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["requestId"], "git-test");
        value
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.git)
            .args(args)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn commit(&self) {
        self.git(&["add", "--", "."]);
        self.git(&["-c", "commit.gpgsign=false", "commit", "-m", "fixture"]);
    }
    fn write(&self, path: &str, data: &str) {
        let p = self.git.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
}
#[test]
fn untracked_body_is_not_returned_but_a_same_size_edit_changes_the_review_hash() {
    let f = Fixture::new();
    f.write("new.txt", "first\n");
    let read = || f.run(&["git", "diff", "demo", "--path=new.txt"], true)["data"].clone();
    let before = read();
    f.write("new.txt", "other\n");
    let after = read();
    assert_eq!(before["patch"], "");
    assert_eq!(after["patch"], "");
    assert_eq!(before["untrackedContentsIncluded"], false);
    assert_eq!(before["worktreeReviewHash"].as_str().unwrap().len(), 64);
    assert_ne!(before["worktreeReviewHash"], after["worktreeReviewHash"]);
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(path: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                visit(&entry.path(), out);
            } else {
                out.insert(entry.path(), fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, &mut result);
    result
}
#[cfg(feature = "test-hooks")]
#[test]
fn pending_sync_blocks_git_review_until_recovery() {
    let f = Fixture::new();
    f.write("file", "data");
    let plan = f.run(&["sync", "plan", "demo"], true);
    let id = plan["data"]["plan"]["id"].as_str().unwrap();
    let out = f
        .command()
        .env("VR_TEST_CRASH", "prepared")
        .args(["sync", "apply", id, "--yes"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(86));
    assert_eq!(
        f.run(&["git", "status", "demo"], false)["error"]["code"],
        "RECOVERY_REQUIRED"
    );
    f.run(&["sync", "recover", id, "--rollback", "--yes"], true);
    f.run(&["git", "status", "demo"], true);
}

#[test]
fn diff_paths_are_literal_and_missing_pairs_never_initialize_state() {
    let f = Fixture::new();
    f.write("a*", "old\n");
    f.write("another", "other\n");
    f.commit();
    f.write("a*", "new\n");
    f.write("another", "SHOULD_NOT_APPEAR\n");
    let patch = f.run(&["git", "diff", "demo", "--path", "a*"], true);
    let patch = patch["data"]["patch"].as_str().unwrap();
    assert!(patch.contains("+new") && patch.ends_with('\n'));
    assert!(!patch.contains("SHOULD_NOT_APPEAR"));
    let absent = f.temp.path().join("absent");
    let out = cargo_bin_cmd!("vr")
        .env("HOME", &f.home)
        .args([
            "--json",
            "--state-dir",
            absent.to_str().unwrap(),
            "git",
            "status",
            "missing",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "NOT_FOUND"
    );
    assert!(!absent.exists());
    assert!(!f.home.join(".local").exists());
}

#[test]
fn output_limits_and_duplicate_identity_values_fail_without_echoing_contents() {
    let f = Fixture::new();
    f.write("file", "old\n");
    f.commit();
    f.write("file", &"CONFIDENTIAL_TEST_DATA\n".repeat(60_000));
    let result = f.run(&["git", "diff", "demo", "--path", "file"], false);
    assert_eq!(result["error"]["code"], "GIT_FAILED");
    assert!(!result.to_string().contains("CONFIDENTIAL_TEST_DATA"));
    f.git(&["config", "--add", "user.name", "Other"]);
    assert_eq!(
        f.run(&["git", "identity", "demo"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
}

#[test]
fn unborn_status_and_identity_are_read_only_not_authentication() {
    let f = Fixture::new();
    f.write("file", "untracked");
    let before = snapshot(f.temp.path());
    let status = f.run(&["git", "status", "demo"], true);
    assert_eq!(status["data"]["entries"][0]["indexStatus"], "?");
    assert_eq!(status["data"]["identity"]["head"], Value::Null);
    let identity = f.run(&["git", "identity", "demo"], true);
    assert_eq!(
        identity["data"]["identity"]["authenticationVerified"],
        false
    );
    assert_eq!(identity["data"]["identity"]["authorizationGranted"], false);
    assert_eq!(
        identity["data"]["identity"]["localAuthorName"],
        "Review Test"
    );
    assert_eq!(before, snapshot(f.temp.path()));
    assert!(!f.home.join(".local").exists());
}
#[test]
fn explicit_diff_separates_worktree_and_index_without_writes() {
    let f = Fixture::new();
    f.write("file", "base\n");
    f.commit();
    f.write("file", "staged\n");
    f.git(&["add", "file"]);
    f.write("file", "worktree\n");
    let before = snapshot(f.temp.path());
    let status = f.run(&["git", "status", "demo"], true);
    assert_eq!(status["data"]["entries"][0]["indexStatus"], "M");
    assert_eq!(status["data"]["entries"][0]["worktreeStatus"], "M");
    let patch = f.run(&["git", "diff", "demo", "--path", "file"], true);
    assert!(patch["data"]["patch"]
        .as_str()
        .unwrap()
        .contains("+worktree"));
    let cached = f.run(&["git", "diff", "demo", "--path", "file", "--cached"], true);
    assert!(cached["data"]["patch"]
        .as_str()
        .unwrap()
        .contains("+staged"));
    assert!(!cached["data"]["patch"]
        .as_str()
        .unwrap()
        .contains("+worktree"));
    assert_eq!(before, snapshot(f.temp.path()));
}
#[test]
fn diff_rejects_sensitive_ignored_directory_and_magic_paths() {
    let f = Fixture::new();
    f.write("src/file", "base\n");
    f.write("src/.env", "EXAMPLE_SECRET\n");
    f.write("ignored", "old\n");
    f.commit();
    f.write(".gitignore", "ignored\n");
    f.write("ignored", "new\n");
    for path in ["src/.env", "ignored", "src", "../escape", ":(glob)**"] {
        let value = f.run(&["git", "diff", "demo", "--path", path], false);
        assert!(!value.to_string().contains("EXAMPLE_SECRET"));
    }
    f.git(&["rm", "-r", "src"]);
    f.run(&["git", "diff", "demo", "--path", "src", "--cached"], false);
}
#[test]
fn identity_hashes_endpoints_rejects_credential_urls_and_ambiguous_routing() {
    let f = Fixture::new();
    f.git(&[
        "remote",
        "add",
        "origin",
        "https://example.invalid/team/project.git",
    ]);
    let first = f.run(&["git", "identity", "demo"], true);
    assert!(!first.to_string().contains("example.invalid/team"));
    f.git(&[
        "remote",
        "set-url",
        "origin",
        "git@example.invalid:team/project.git",
    ]);
    let second = f.run(&["git", "identity", "demo"], true);
    assert_ne!(
        first["data"]["identity"]["localConfigHash"],
        second["data"]["identity"]["localConfigHash"]
    );
    for url in [
        "https://user:FAKE_TOKEN@example.invalid/repo",
        "https://example.invalid/repo?token=FAKE_TOKEN",
        "ext::touch FAKE_TOKEN",
        "http://example.invalid/repo",
    ] {
        f.git(&["remote", "set-url", "origin", url]);
        let value = f.run(&["git", "identity", "demo"], false);
        assert_eq!(value["error"]["code"], "SECURITY_BLOCKED");
        assert!(!value.to_string().contains("FAKE_TOKEN"));
    }
    f.git(&[
        "remote",
        "set-url",
        "origin",
        "https://example.invalid/repo",
    ]);
    f.git(&[
        "config",
        "url.ssh://example.invalid/.insteadOf",
        "https://example.invalid/",
    ]);
    f.run(&["git", "status", "demo"], false);
}
#[test]
fn review_never_runs_fsmonitor_external_diff_textconv_or_clean_filters() {
    let f = Fixture::new();
    f.write("file", "base\n");
    f.commit();
    f.write("file", "changed\n");
    let marker = f.temp.path().join("EXECUTED");
    let command = format!("touch {}", marker.display());
    f.git(&["config", "core.fsmonitor", &command]);
    f.git(&["config", "diff.external", &command]);
    f.git(&["config", "diff.custom.textconv", &command]);
    f.write(".gitattributes", "file diff=custom\n");
    f.run(&["git", "status", "demo"], true);
    f.run(&["git", "diff", "demo", "--path", "file"], true);
    assert!(!marker.exists());
    f.git(&["config", "filter.custom.clean", &command]);
    f.write(".gitattributes", "file filter=custom\n");
    f.run(&["git", "status", "demo"], false);
    f.run(&["git", "diff", "demo", "--path", "file"], false);
    assert!(!marker.exists());
}
#[test]
fn inherited_git_environment_global_identity_and_includes_are_not_trusted() {
    let f = Fixture::new();
    fs::write(
        f.home.join(".gitconfig"),
        "[user]\nname = Not The Local Author\n",
    )
    .unwrap();
    let out = f
        .command()
        .env("GIT_DIR", "/missing")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "user.name")
        .env("GIT_CONFIG_VALUE_0", "INJECTED")
        .args(["git", "identity", "demo"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["data"]["identity"]["localAuthorName"], "Review Test");
    f.git(&[
        "config",
        "include.path",
        f.home.join(".gitconfig").to_str().unwrap(),
    ]);
    f.run(&["git", "identity", "demo"], false);
}
#[test]
fn symlinked_config_and_write_commands_fail_closed() {
    let f = Fixture::new();
    for command in ["stage", "commit", "fetch", "pull", "push"] {
        assert_eq!(
            f.run(&["git", command, "demo"], false)["error"]["code"],
            "INVALID_ARGUMENT"
        );
    }
    let config = f.git.join(".git/config");
    let real = f.temp.path().join("config");
    fs::rename(&config, &real).unwrap();
    std::os::unix::fs::symlink(&real, &config).unwrap();
    assert_eq!(
        f.run(&["git", "status", "demo"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
}
