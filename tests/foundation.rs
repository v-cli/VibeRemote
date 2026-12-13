use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    private: PathBuf,
    git: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let private = root.join("private");
        let git = root.join("git");
        let state = root.join("state");
        fs::create_dir(&private).unwrap();
        fs::create_dir(&git).unwrap();
        git_init(&git);
        Self {
            _temp: temp,
            root,
            private,
            git,
            state,
        }
    }

    fn command(&self) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("vr");
        command
            .env_remove("VIBEREMOTE_HOME")
            .env("VIBE_HOME", self.root.join("legacy"))
            .args([
                "--json",
                "--non-interactive",
                "--no-color",
                "--request-id",
                "test-request",
                "--state-dir",
            ])
            .arg(&self.state);
        command
    }

    fn run(&self, args: &[&str], success: bool) -> Value {
        let output = self.command().args(args).output().unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["protocolVersion"], "2.0");
        assert_eq!(value["tool"], "vr");
        assert_eq!(value["requestId"], "test-request");
        assert_eq!(value["ok"], success);
        value
    }

    fn add(&self, name: &str, private: &Path, git: &Path, success: bool) -> Value {
        self.run(
            &[
                "pair",
                "add",
                name,
                "--private",
                private.to_str().unwrap(),
                "--git",
                git.to_str().unwrap(),
            ],
            success,
        )
    }
}

fn git_init(path: &Path) {
    let output = Command::new("git")
        .args(["init", "-b", "main"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn pair_lifecycle_has_stable_ids_and_never_changes_project_files() {
    let f = Fixture::new();
    fs::write(f.private.join(".env"), "SECRET=yes").unwrap();
    fs::write(f.private.join("code.rs"), "private").unwrap();
    fs::write(f.git.join("code.rs"), "git").unwrap();
    let config = fs::read(f.git.join(".git/config")).unwrap();
    let added = f.add("project-one", &f.private, &f.git, true);
    let id = added["data"]["pair"]["id"].as_str().unwrap();
    let renamed = f.run(&["pair", "rename", id, "renamed"], true);
    assert_eq!(renamed["data"]["pair"]["id"], id);
    assert_eq!(renamed["data"]["pair"]["version"], 2);
    assert_eq!(
        f.run(&["pair", "show", "renamed"], true)["data"]["pair"]["id"],
        id
    );
    assert_eq!(
        f.run(&["pair", "list"], true)["data"]["pairs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        f.run(&["status", id], true)["data"]["pairs"][0]["healthy"],
        true
    );
    assert_eq!(f.run(&["doctor"], true)["data"]["healthy"], true);
    assert_eq!(
        f.run(&["pair", "remove", id], true)["data"]["projectFilesChanged"],
        false
    );
    assert_eq!(
        f.run(&["pair", "show", id], false)["error"]["code"],
        "NOT_FOUND"
    );
    assert_eq!(fs::read(f.git.join(".git/config")).unwrap(), config);
    assert_eq!(fs::read_to_string(f.git.join("code.rs")).unwrap(), "git");
    assert_eq!(
        fs::read_to_string(f.private.join("code.rs")).unwrap(),
        "private"
    );
    assert_eq!(
        fs::read_to_string(f.private.join(".env")).unwrap(),
        "SECRET=yes"
    );
    assert!(!f.private.join(".git").exists());
}

fn scoped_exclude(f: &Fixture, command: &str, extra: &[&str], success: bool) -> Value {
    let mut args = vec![
        "profile",
        command,
        "--pair=demo",
        "--exclude=.docs-private/",
    ];
    args.extend_from_slice(extra);
    f.run(&args, success)
}

#[test]
fn current_pair_exclude_is_atomic_and_scoped_to_the_review() {
    let f = Fixture::new();
    f.add("demo", &f.private, &f.git, true);
    let state_path = f.state.join("state.json");
    let before = fs::read(&state_path).unwrap();
    let scope = ["--scope=current-pair", "--profile-name=demo-private"];
    let preview = scoped_exclude(&f, "preview-exclude", &scope, true);
    let token = preview["data"]["reviewToken"].as_str().unwrap();
    assert_eq!(preview["data"]["target"]["profileName"], "demo-private");
    let expected = format!("--expected-review={token}");
    assert_eq!(fs::read(&state_path).unwrap(), before);
    let unconfirmed = scoped_exclude(&f, "apply-exclude", &[scope[0], scope[1], &expected], false);
    assert_eq!(unconfirmed["error"]["code"], "INVALID_ARGUMENT");
    let altered = scoped_exclude(
        &f,
        "apply-exclude",
        &[scope[0], "--profile-name=different", &expected, "--yes"],
        false,
    );
    assert_eq!(altered["error"]["code"], "PLAN_STALE");
    let changed_rule = f.run(
        &[
            "profile",
            "apply-exclude",
            "--pair=demo",
            "--exclude=other",
            scope[0],
            scope[1],
            &expected,
            "--yes",
        ],
        false,
    );
    assert_eq!(changed_rule["error"]["code"], "PLAN_STALE");
    assert_eq!(fs::read(&state_path).unwrap(), before);
    let applied = scoped_exclude(
        &f,
        "apply-exclude",
        &[scope[0], scope[1], &expected, "--yes"],
        true,
    );
    assert_eq!(
        applied["data"]["profile"]["rules"]["exclude"],
        json!([".docs-private/"])
    );
    assert_eq!(applied["data"]["projectFilesChanged"], false);
    let after = fs::read(&state_path).unwrap();
    let old: Value = serde_json::from_slice(&before).unwrap();
    let new: Value = serde_json::from_slice(&after).unwrap();
    assert_eq!(new["revision"], old["revision"].as_u64().unwrap() + 1);
    assert_eq!(new["profiles"][0], old["profiles"][0]);
    assert_eq!(
        new["pairs"][0]["profileId"],
        applied["data"]["profile"]["id"]
    );
    assert_eq!(
        scoped_exclude(
            &f,
            "apply-exclude",
            &[scope[0], scope[1], &expected, "--yes"],
            false
        )["error"]["code"],
        "PLAN_STALE"
    );
    assert_eq!(fs::read(&state_path).unwrap(), after);
}

#[test]
fn shared_profile_exclude_rejects_reference_and_rule_drift() {
    let f = Fixture::new();
    f.add("demo", &f.private, &f.git, true);
    let other_private = f.root.join("other-private");
    let other_git = f.root.join("other-git");
    fs::create_dir(&other_private).unwrap();
    fs::create_dir(&other_git).unwrap();
    git_init(&other_git);
    f.add("other", &other_private, &other_git, true);
    let shared = ["--scope=shared-profile"];
    assert_eq!(
        scoped_exclude(&f, "preview-exclude", &shared, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    f.run(
        &[
            "profile",
            "add",
            "shared",
            "--include",
            "source",
            "--exclude",
            "tmp",
            "--preserve",
            "local",
        ],
        true,
    );
    f.run(&["pair", "set-profile", "demo", "shared"], true);
    let state_path = f.state.join("state.json");
    let review = || {
        let data = scoped_exclude(&f, "preview-exclude", &shared, true);
        format!(
            "--expected-review={}",
            data["data"]["reviewToken"].as_str().unwrap()
        )
    };
    let first = review();
    f.run(&["pair", "set-profile", "other", "shared"], true);
    let bytes = fs::read(&state_path).unwrap();
    assert_eq!(
        scoped_exclude(&f, "apply-exclude", &[shared[0], &first, "--yes"], false)["error"]["code"],
        "PLAN_STALE"
    );
    assert_eq!(fs::read(&state_path).unwrap(), bytes);
    let second = review();
    f.run(
        &[
            "profile",
            "set",
            "shared",
            "--replace",
            "--include",
            "source",
            "--exclude",
            "temp",
            "--preserve",
            "local",
        ],
        true,
    );
    let bytes = fs::read(&state_path).unwrap();
    assert_eq!(
        scoped_exclude(&f, "apply-exclude", &[shared[0], &second, "--yes"], false)["error"]["code"],
        "PLAN_STALE"
    );
    assert_eq!(fs::read(&state_path).unwrap(), bytes);
    let third = review();
    let applied = scoped_exclude(&f, "apply-exclude", &[shared[0], &third, "--yes"], true);
    assert_eq!(
        applied["data"]["affectedPairIds"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        applied["data"]["profile"]["rules"],
        json!({"include":["source"], "exclude":["temp", ".docs-private/"], "preserve":["local"]})
    );
    assert!(scoped_exclude(&f, "preview-exclude", &shared, true)["data"]["reviewToken"].is_null());
}

#[test]
fn concurrent_exclude_apply_can_publish_only_once() {
    let f = Fixture::new();
    f.add("demo", &f.private, &f.git, true);
    let new_profile = ["--scope=current-pair", "--profile-name=derived"];
    let preview = scoped_exclude(&f, "preview-exclude", &new_profile, true);
    let token = format!(
        "--expected-review={}",
        preview["data"]["reviewToken"].as_str().unwrap()
    );
    let barrier = std::sync::Barrier::new(2);
    let run = || {
        barrier.wait();
        let output = f
            .command()
            .args([
                "profile",
                "apply-exclude",
                "--pair=demo",
                "--exclude=.docs-private/",
                new_profile[0],
                new_profile[1],
                &token,
                "--yes",
            ])
            .output()
            .unwrap();
        (
            output.status.success(),
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        )
    };
    let results = std::thread::scope(|s| {
        let left = s.spawn(run);
        let right = s.spawn(run);
        [left.join().unwrap(), right.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|(ok, _)| *ok).count(), 1);
    let (_, rejected) = results.iter().find(|(ok, _)| !ok).unwrap();
    assert!(matches!(
        rejected["error"]["code"].as_str(),
        Some("STATE_BUSY" | "PLAN_STALE")
    ));
    let state: Value =
        serde_json::from_slice(&fs::read(f.state.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["revision"], 2);
    assert_eq!(state["profiles"].as_array().unwrap().len(), 2);
    assert_eq!(state["pairs"][0]["profileId"], state["profiles"][1]["id"]);
}

#[test]
fn failed_rebind_does_not_leave_a_derived_profile() {
    let f = Fixture::new();
    f.add("demo", &f.private, &f.git, true);
    let state_path = f.state.join("state.json");
    let mut fixture: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    fixture["pairs"][0]["version"] = json!(u64::MAX);
    let baseline = serde_json::to_vec(&fixture).unwrap();
    fs::write(&state_path, &baseline).unwrap();
    let scope = ["--scope=current-pair", "--profile-name=derived"];
    let preview = scoped_exclude(&f, "preview-exclude", &scope, true);
    let token = format!(
        "--expected-review={}",
        preview["data"]["reviewToken"].as_str().unwrap()
    );
    let error = scoped_exclude(
        &f,
        "apply-exclude",
        &[scope[0], scope[1], &token, "--yes"],
        false,
    );
    assert_eq!(error["error"]["code"], "INVALID_STATE");
    assert_eq!(fs::read(state_path).unwrap(), baseline);
}

#[test]
fn read_commands_and_capabilities_do_not_initialize_state() {
    let f = Fixture::new();
    for args in [
        vec!["pair", "list"],
        vec!["profile", "list"],
        vec!["status"],
        vec!["doctor"],
        vec!["capabilities"],
        vec!["profile", "check", "default", "src/a.rs"],
    ] {
        f.run(&args, true);
        assert!(!f.state.exists());
    }
    let sync_supported = cfg!(any(target_os = "linux", windows));
    for (args, supported) in [
        (["sync", "plans"], sync_supported),
        (["git", "plans"], cfg!(target_os = "linux")),
    ] {
        let result = f.run(&args, supported);
        if !supported {
            assert_eq!(result["error"]["code"], "FEATURE_UNAVAILABLE");
        }
        assert!(!f.state.exists());
    }
    let capabilities = f.run(&["capabilities"], true);
    let commands = capabilities["data"]["commands"].as_array().unwrap();
    assert!(commands.iter().any(|c| c["name"] == "pair.add"));
    let update = commands.iter().find(|c| c["name"] == "update").unwrap();
    assert_eq!(update["readOnly"], true);
    assert_eq!(update["requiresNetwork"], true);
    assert_eq!(update["requiresProject"], false);
    assert_eq!(update["requiresIdentity"], false);
    assert_eq!(update["argumentsSchema"]["required"], json!(["check"]));
    assert_eq!(
        update["argumentsSchema"]["properties"]["check"]["const"],
        true
    );
    for name in [
        "plan",
        "show",
        "plans",
        "apply",
        "pending",
        "inspect",
        "recover",
        "baseline-reset",
    ] {
        let name = format!("sync.{name}");
        assert_eq!(
            commands.iter().any(|c| c["name"] == name),
            sync_supported,
            "{name}"
        );
    }
    if sync_supported {
        let plans = commands.iter().find(|c| c["name"] == "sync.plans").unwrap();
        assert_eq!(plans["readOnly"], true);
        assert_eq!(plans["requiresProject"], false);
        assert_eq!(
            commands.iter().find(|c| c["name"] == "sync.plan").unwrap()["requiresProject"],
            true
        );
    }
    if cfg!(target_os = "linux") {
        let init = commands.iter().find(|c| c["name"] == "init").unwrap();
        let project_init = commands
            .iter()
            .find(|c| c["name"] == "project.init")
            .unwrap();
        assert_eq!(init["argumentsSchema"], project_init["argumentsSchema"]);
        assert_eq!(init["supportsDryRun"], true);
        assert_eq!(init["requiresNetwork"], false);
        let plans = commands.iter().find(|c| c["name"] == "git.plans").unwrap();
        assert_eq!(plans["readOnly"], true);
        assert_eq!(plans["requiresProject"], false);
        assert_eq!(
            commands.iter().find(|c| c["name"] == "git.stage").unwrap()["requiresProject"],
            true
        );
    } else {
        assert!(commands.iter().all(|c| {
            let name = c["name"].as_str().unwrap();
            !name.starts_with("git.") && !matches!(name, "init" | "project.init")
        }));
    }
    assert!(!commands.iter().any(|c| c["name"] == "push"));
    assert_eq!(
        commands.iter().any(|c| c["name"] == "git.push"),
        cfg!(target_os = "linux")
    );
    assert_eq!(
        commands.iter().any(|c| c["name"] == "git.commit"),
        cfg!(target_os = "linux")
    );
    assert_eq!(
        capabilities["data"]["safetyDefaults"]["fileSyncEnabled"],
        sync_supported
    );
    assert_eq!(
        f.run(&["git", "push", "missing"], false)["error"]["code"],
        "INVALID_ARGUMENT"
    );
    assert!(!f.state.exists());
}

#[test]
fn profile_lifecycle_versions_rules_and_protects_default_and_references() {
    let f = Fixture::new();
    let profile = f.run(
        &[
            "profile",
            "add",
            "source",
            "--include",
            "src/**",
            "--exclude",
            "*.tmp",
            "--preserve",
            "src/local",
        ],
        true,
    );
    let id = profile["data"]["profile"]["id"].as_str().unwrap();
    let classified = f.run(
        &[
            "profile",
            "check",
            id,
            "src/a.rs",
            "src/a.tmp",
            "src/local/x",
            "docs/a",
            "src/.env",
            "src/node_modules/a",
        ],
        true,
    );
    let kinds = classified["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["disposition"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "managed",
            "excluded",
            "preserved",
            "not_included",
            "sensitive",
            "preserved"
        ]
    );
    f.add("demo", &f.private, &f.git, true);
    f.run(&["pair", "set-profile", "demo", id], true);
    assert_eq!(
        f.run(&["profile", "remove", id], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    assert_eq!(
        f.run(
            &["profile", "set", id, "--replace", "--include", "lib/**"],
            true
        )["data"]["profile"]["version"],
        2
    );
    assert_eq!(
        f.run(&["profile", "set", id, "--include", "lib/**"], false)["error"]["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        f.run(&["profile", "set", "default", "--replace"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    f.run(&["pair", "set-profile", "demo", "default"], true);
    f.run(&["profile", "remove", id], true);
    assert_eq!(
        f.run(&["profile", "remove", "default"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
}

#[test]
fn pair_overlap_rules_allow_multiple_separate_targets_for_same_private_only() {
    let f = Fixture::new();
    f.add("one", &f.private, &f.git, true);
    let git2 = f.root.join("git2");
    git_init(&git2);
    f.add("two", &f.private, &git2, true);
    assert_eq!(
        f.add("duplicate-target", &f.private, &f.git, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    assert_eq!(
        f.add("one", &f.private, &git2, false)["error"]["code"],
        "ALREADY_EXISTS"
    );
    let private_child = f.private.join("child");
    fs::create_dir(&private_child).unwrap();
    let git3 = f.root.join("git3");
    git_init(&git3);
    assert_eq!(
        f.add("nested-private", &private_child, &git3, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
}

#[test]
fn reject_missing_overlapping_git_managed_and_traversal_roots_without_creating_them() {
    let f = Fixture::new();
    assert_eq!(
        f.add("same", &f.git, &f.git, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    let missing = f.root.join("missing");
    assert_eq!(
        f.add("missing", &missing, &f.git, false)["error"]["code"],
        "NOT_FOUND"
    );
    assert!(!missing.exists());
    let private_in_git = f.git.join("subdir");
    fs::create_dir(&private_in_git).unwrap();
    let other = f.root.join("other-git");
    git_init(&other);
    assert_eq!(
        f.add("managed", &private_in_git, &other, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    let traversal = f.private.join("../private");
    assert_eq!(
        f.add("traversal", &traversal, &f.git, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    assert_eq!(
        f.add("../bad-name", &f.private, &f.git, false)["error"]["code"],
        "INVALID_ARGUMENT"
    );
    assert!(!f.state.exists());
}

#[test]
fn reject_bare_linked_and_nested_repositories() {
    let f = Fixture::new();
    let bare = f.root.join("bare");
    assert!(Command::new("git")
        .args(["init", "--bare"])
        .arg(&bare)
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        f.add("bare", &f.private, &bare, false)["error"]["code"],
        "UNSUPPORTED_REPOSITORY"
    );
    assert_eq!(
        f.add("bare-private", &bare, &f.git, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    fs::rename(f.git.join(".git"), f.root.join("metadata")).unwrap();
    fs::write(
        f.git.join(".git"),
        format!("gitdir: {}\n", f.root.join("metadata").display()),
    )
    .unwrap();
    assert_eq!(
        f.add("linked", &f.private, &f.git, false)["error"]["code"],
        "UNSUPPORTED_REPOSITORY"
    );
    fs::remove_file(f.git.join(".git")).unwrap();
    fs::rename(f.root.join("metadata"), f.git.join(".git")).unwrap();
    git_init(&f.private.join("nested"));
    assert_eq!(
        f.add("nested", &f.private, &f.git, false)["error"]["code"],
        "UNSUPPORTED_REPOSITORY"
    );
    fs::remove_dir_all(f.private.join("nested")).unwrap();
    fs::create_dir_all(f.private.join("packages/a/node_modules")).unwrap();
    git_init(&f.private.join("packages/a/node_modules/dependency"));
    f.add("excluded-dependency", &f.private, &f.git, true);
}

#[test]
fn explicit_state_directory_must_not_overlap_projects() {
    let f = Fixture::new();
    let output = cargo_bin_cmd!("vr")
        .args(["--json", "--state-dir"])
        .arg(f.private.join(".state"))
        .args(["pair", "add", "bad", "--private"])
        .arg(&f.private)
        .arg("--git")
        .arg(&f.git)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["error"]["code"], "SECURITY_BLOCKED");
    assert!(!f.private.join(".state").exists());
}

#[test]
fn status_reports_roots_that_disappear_without_recreating_them() {
    let f = Fixture::new();
    f.add("demo", &f.private, &f.git, true);
    fs::remove_dir(&f.private).unwrap();
    let status = f.run(&["status", "demo"], true);
    assert_eq!(status["data"]["pairs"][0]["healthy"], false);
    assert_eq!(status["data"]["pairs"][0]["error"]["code"], "NOT_FOUND");
    assert_eq!(f.run(&["doctor"], true)["data"]["healthy"], false);
    assert!(!f.private.exists());
    f.run(&["pair", "remove", "demo"], true);
}

#[test]
fn malformed_state_never_gets_replaced_and_doctor_returns_a_diagnostic() {
    let f = Fixture::new();
    fs::create_dir(&f.state).unwrap();
    for state in [
        "{\"schemaVersion\":999,\"secret\":\"DONT_PRINT_ME\"}",
        "not json DONT_PRINT_ME",
    ] {
        fs::write(f.state.join("state.json"), state).unwrap();
        let result = f.run(&["profile", "add", "test"], false);
        assert!(!result.to_string().contains("DONT_PRINT_ME"));
        assert_eq!(
            fs::read_to_string(f.state.join("state.json")).unwrap(),
            state
        );
        assert_eq!(f.run(&["doctor"], true)["data"]["healthy"], false);
    }
}

#[test]
fn git_environment_cannot_redirect_pair_validation() {
    let f = Fixture::new();
    let output = f
        .command()
        .env("GIT_DIR", f.root.join("missing"))
        .env("GIT_WORK_TREE", &f.private)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.bare")
        .env("GIT_CONFIG_VALUE_0", "true")
        .args(["pair", "add", "test", "--private"])
        .arg(&f.private)
        .arg("--git")
        .arg(&f.git)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!f.private.join(".git").exists());
}

#[test]
fn parse_errors_help_and_both_binary_names_follow_json_contract() {
    let f = Fixture::new();
    for args in [
        vec!["pair", "add"],
        vec!["pair", "unknown"],
        vec!["--unknown"],
        vec!["profile", "add", "x", "--include", "../secret"],
    ] {
        assert_eq!(f.run(&args, false)["error"]["code"], "INVALID_ARGUMENT");
    }
    for flag in ["-h", "--help"] {
        let help = f.run(&[flag], true);
        let help = help["data"]["help"].as_str().unwrap();
        for command in [
            "vr pair list",
            "vr git identity-list",
            "vr git identity-check",
            "vr git author-find",
            "vr git account show",
            "vr git author-bind",
            "vr git identity-bind",
        ] {
            assert!(help.contains(command), "{flag} omitted {command}");
        }
        assert!(help.contains("offline by default"));
        assert!(help.contains("--online"));
    }
    let output = cargo_bin_cmd!("viberemote")
        .args(["capabilities", "--json", "--request-id=alias"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["requestId"], "alias");
    assert_eq!(value["tool"], "vr");
}

#[test]
fn plain_read_commands_use_english_summaries_without_changing_json() {
    let f = Fixture::new();
    let output = cargo_bin_cmd!("vr")
        .args(["--state-dir"])
        .arg(&f.state)
        .args(["pair", "list"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "No pairs.\n");
    assert!(!f.state.exists());
    let output = cargo_bin_cmd!("vr")
        .args(["--state-dir"])
        .arg(&f.state)
        .arg("doctor")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout)
        .unwrap()
        .starts_with("Doctor: healthy\n"));
}

#[test]
fn bare_invocation_shows_help_for_both_names_without_initializing_state() {
    let f = Fixture::new();
    for mut bin in [cargo_bin_cmd!("vr"), cargo_bin_cmd!("viberemote")] {
        let plain = bin
            .env_remove("VIBEREMOTE_HOME")
            .env("VIBE_HOME", &f.state)
            .output()
            .unwrap();
        assert!(plain.status.success());
        assert!(plain.stderr.is_empty());
        let text = String::from_utf8_lossy(&plain.stdout);
        assert!(
            text.starts_with("\nVibeRemote — CLI-first Private/Git project pairing (Protocol 2.0)")
        );
        assert!(text.contains("Usage:") && text.contains("pair"));
        let explicit = bin.arg("--help").output().unwrap();
        assert!(explicit.status.success());
        assert_eq!(plain.stdout, explicit.stdout);
        assert!(!f.state.exists());
    }
    let json = cargo_bin_cmd!("vr")
        .env("VIBE_HOME", &f.state)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!json.status.success());
    assert!(json.stderr.is_empty());
    let value: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["error"]["code"], "INVALID_ARGUMENT");
    assert!(!f.state.exists());
}

#[test]
fn bare_init_shows_setup_help_without_resolving_state() {
    let f = Fixture::new();
    let plain = cargo_bin_cmd!("vr")
        .arg("init")
        .arg("--state-dir")
        .arg(&f.state)
        .output()
        .unwrap();
    assert!(plain.status.success());
    assert!(plain.stderr.is_empty());
    let plain = String::from_utf8(plain.stdout).unwrap();
    for options in [vec!["--json", "init"], vec!["init", "--json"]] {
        let out = cargo_bin_cmd!("vr")
            .args(options)
            .arg("--state-dir")
            .arg(&f.state)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["data"]["help"].as_str().unwrap(), plain);
    }
    assert!(plain.lines().any(|line| {
        line.starts_with("Usage: vr init ") || line.starts_with("Usage: vr.exe init ")
    }));
    for text in [
        "--private",
        "--git",
        "--yes",
        "vr pair add --help",
        "vr sync plan",
    ] {
        assert!(plain.contains(text), "help omitted {text}");
    }
    for args in [
        vec!["init", "--yes"],
        vec!["init", "example"],
        vec!["init", "--profile", "default"],
        vec!["project", "init"],
    ] {
        assert_eq!(f.run(&args, false)["error"]["code"], "INVALID_ARGUMENT");
    }
    assert!(!f.state.exists());
}

#[test]
fn missing_git_is_a_structured_dependency_error_without_state_writes() {
    let f = Fixture::new();
    let empty_path = f.root.join("empty-path");
    fs::create_dir(&empty_path).unwrap();
    let output = f
        .command()
        .env("PATH", &empty_path)
        .args(["pair", "add", "missing-git", "--private"])
        .arg(&f.private)
        .arg("--git")
        .arg(&f.git)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["error"]["code"], "DEPENDENCY_MISSING");
    assert!(!f.state.exists());
}

#[test]
fn state_dir_precedence_does_not_mutate_legacy_shared_config() {
    let f = Fixture::new();
    let legacy = f.root.join("legacy");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("config.toml"), "[unknown]\npreserve = true\n").unwrap();
    let override_root = f.root.join("env-state");
    let output = cargo_bin_cmd!("vr")
        .env("VIBE_HOME", &legacy)
        .env("VIBEREMOTE_HOME", &override_root)
        .args(["--json", "profile", "add", "env-profile"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(override_root.join("state.json").exists());
    assert!(!legacy.join("vr").exists());
    let output = cargo_bin_cmd!("vr")
        .env("VIBE_HOME", &legacy)
        .env("VIBEREMOTE_HOME", &override_root)
        .args(["--json", "--state-dir"])
        .arg(&f.state)
        .args(["profile", "add", "explicit"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(f.state.join("state.json").exists());
    assert_eq!(
        fs::read_to_string(legacy.join("config.toml")).unwrap(),
        "[unknown]\npreserve = true\n"
    );
    let output = cargo_bin_cmd!("vr")
        .env("VIBE_HOME", &legacy)
        .env_remove("VIBEREMOTE_HOME")
        .args(["--json", "profile", "add", "default-location"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(legacy.join("vr/state.json").exists());
}

#[test]
fn concurrent_process_updates_are_serialized_or_explicitly_retryable() {
    let f = Fixture::new();
    let jobs = (0..12)
        .map(|i| {
            let state = f.state.clone();
            std::thread::spawn(move || {
                let name = format!("profile-{i}");
                for _ in 0..200 {
                    let output = cargo_bin_cmd!("vr")
                        .args(["--json", "--state-dir"])
                        .arg(&state)
                        .args(["profile", "add", &name])
                        .output()
                        .unwrap();
                    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
                    if output.status.success() {
                        return;
                    }
                    assert_eq!(value["error"]["code"], "STATE_BUSY", "{value}");
                    assert_eq!(value["error"]["retryable"], true);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                panic!("state lock never became available");
            })
        })
        .collect::<Vec<_>>();
    for job in jobs {
        job.join().unwrap();
    }
    let state: Value =
        serde_json::from_slice(&fs::read(f.state.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["profiles"].as_array().unwrap().len(), 13);
    assert_eq!(state["revision"], 12);
}

#[test]
fn corrupt_profile_references_and_unknown_fields_fail_closed() {
    let f = Fixture::new();
    f.add("demo", &f.private, &f.git, true);
    let path = f.state.join("state.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut changed = original.clone();
    changed["pairs"][0]["profileId"] = json!("missing-profile");
    fs::write(&path, changed.to_string()).unwrap();
    assert_eq!(
        f.run(&["pair", "list"], false)["error"]["code"],
        "INVALID_STATE"
    );
    let mut changed = original;
    changed["pairs"][0]["futureField"] = json!(true);
    fs::write(&path, changed.to_string()).unwrap();
    assert_eq!(
        f.run(&["pair", "rename", "demo", "new"], false)["error"]["code"],
        "INVALID_STATE"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), changed.to_string());
}

#[cfg(unix)]
#[test]
fn symlinked_roots_metadata_and_state_locks_are_rejected() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let alias = f.root.join("alias");
    symlink(&f.private, &alias).unwrap();
    assert_eq!(
        f.add("alias", &alias, &f.git, false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    fs::rename(f.git.join(".git"), f.root.join("metadata")).unwrap();
    symlink(f.root.join("metadata"), f.git.join(".git")).unwrap();
    assert_eq!(
        f.add("meta", &f.private, &f.git, false)["error"]["code"],
        "UNSUPPORTED_REPOSITORY"
    );
    fs::create_dir(&f.state).unwrap();
    let victim = f.root.join("victim");
    fs::write(&victim, "untouched").unwrap();
    symlink(&victim, f.state.join("state.lock")).unwrap();
    assert_eq!(
        f.run(&["profile", "add", "test"], false)["error"]["code"],
        "SECURITY_BLOCKED"
    );
    assert_eq!(fs::read_to_string(victim).unwrap(), "untouched");
}
