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
    home: PathBuf,
    state: PathBuf,
    git: PathBuf,
    private: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let f = Self {
            home: root.join("home"),
            state: root.join("state"),
            git: root.join("git"),
            private: root.join("private"),
            temp,
        };
        for path in [&f.home, &f.git, &f.private] {
            fs::create_dir(path).unwrap();
        }
        f.git(&f.git, &["init", "-b", "main"]);
        f.git(&f.git, &["config", "user.name", "Repository Local"]);
        f.git(&f.git, &["config", "user.email", "local@example.invalid"]);
        f.git(
            &f.git,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example-org/inbox.git",
            ],
        );
        f.add_pair("demo", &f.private, &f.git);
        f
    }
    fn add_pair(&self, name: &str, private: &Path, git: &Path) {
        self.run(
            &[
                "pair",
                "add",
                name,
                "--private",
                s(private),
                "--git",
                s(git),
            ],
            true,
        );
    }
    fn command(&self) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("vr");
        command
            .args(["--json", "--state-dir", s(&self.state)])
            .env("HOME", &self.home)
            .env_remove("GH_CONFIG_DIR")
            .env("GH_TOKEN", "inherited_fixture_token")
            .env("GITHUB_TOKEN", "inherited_fixture_token")
            .env("GIT_TRACE_CURL", "1")
            .env("VR_TEST_GITHUB_CURL", self.temp.path().join("curl"))
            .env("VR_TEST_GITHUB_GIT", self.temp.path().join("transport"));
        command
    }
    fn run(&self, args: &[&str], success: bool) -> Value {
        let output = self.command().args(args).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains("fixture_token"));
        assert!(output.stderr.is_empty());
        assert_eq!(success, output.status.success(), "{args:?}: {stdout}");
        let result: Value = serde_json::from_str(&stdout).unwrap();
        if success {
            result["data"].clone()
        } else {
            result["error"].clone()
        }
    }
    fn git(&self, root: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    fn plan(&self, args: &[&str]) -> Value {
        self.run(args, true)["plan"].clone()
    }
    fn apply(&self, plan: &Value, success: bool) -> Value {
        self.run(
            &["git", "apply", plan["id"].as_str().unwrap(), "--yes"],
            success,
        )
    }
}
fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn status_and_stage_share_scope_and_legacy_revocation_is_explicit() {
    let f = Fixture::new();
    fs::write(f.private.join(".v-cli-ignore"), "audit.log\n").unwrap();
    fs::write(f.git.join("audit.log"), "local").unwrap();
    let status = f.run(&["git", "status", "demo"], true);
    let entry = &status["entries"][0];
    assert_eq!(entry["policyDisposition"], "excluded");
    assert_eq!(entry["policySource"], "private:.v-cli-ignore");
    assert_eq!(
        f.run(
            &["git", "stage", "demo", "--path", "audit.log", "--preview"],
            false
        )["code"],
        "SECURITY_BLOCKED"
    );
    let local = f.temp.path().join("bare");
    f.git(f.temp.path(), &["init", "--bare", s(&local)]);
    f.git(&f.git, &["remote", "add", "local", s(&local)]);
    f.run(
        &[
            "git",
            "identity-bind",
            "demo",
            "--remote",
            "local",
            "--identity-ref",
            "approved",
            "--yes",
        ],
        true,
    );
    f.run(
        &[
            "git",
            "identity-unbind",
            "demo",
            "--remote",
            "local",
            "--yes",
        ],
        false,
    );
    f.run(
        &[
            "git",
            "identity-unbind",
            "demo",
            "--remote",
            "local",
            "--legacy",
            "--direction",
            "push",
            "--yes",
        ],
        false,
    );
    assert_eq!(
        f.run(
            &["git", "identity-check", "demo", "--remote", "local"],
            true
        )["remotes"][0]["fetch"]["status"],
        "legacy-unverified"
    );
    f.run(
        &[
            "git",
            "identity-unbind",
            "demo",
            "--remote",
            "local",
            "--legacy",
            "--yes",
        ],
        true,
    );
    assert_eq!(
        f.run(
            &["git", "identity-check", "demo", "--remote", "local"],
            true
        )["remotes"][0]["fetch"]["status"],
        "unbound"
    );
    let err = f.run(&["git", "identity-list", "--strict", "--online"], false);
    assert_eq!(err["code"], "IDENTITY_VERIFICATION_FAILED");
    assert_eq!(err["details"]["verificationSummary"]["directions"], 4);
    assert_eq!(
        f.run(&["git", "identity-list", "--strict"], false)["code"],
        "INVALID_ARGUMENT"
    );
}

#[test]
fn local_author_query_reverse_lookup_and_edit_control_commit_plans() {
    let f = Fixture::new();
    let check = f.run(&["git", "identity-check", "demo"], true);
    assert_eq!(check["pair"]["privateRoot"], s(&f.private));
    assert_eq!(check["pair"]["gitRoot"], s(&f.git));
    assert_eq!(check["author"]["vrCommitSource"], "explicit-required");
    assert_eq!(
        check["author"]["repositoryLocal"]["name"],
        "Repository Local"
    );
    assert_eq!(
        check["remotes"][0]["fetch"]["endpoint"]["owner"],
        "example-org"
    );
    assert_eq!(check["remotes"][0]["fetch"]["status"], "unbound");
    assert!(!f.state.join("git-accounts.json").exists());
    f.run(
        &[
            "git",
            "identity-bind",
            "demo",
            "--remote",
            "origin",
            "--identity-ref",
            "no",
            "--allow-external-auth",
            "--yes",
        ],
        false,
    );
    f.run(
        &[
            "git",
            "author-bind",
            "demo",
            "--name",
            "First Author",
            "--email",
            "first@example.invalid",
            "--yes",
        ],
        true,
    );
    let data = f.run(
        &["git", "author-find", "--email", "FIRST@example.invalid"],
        true,
    );
    assert_eq!(data["matches"][0]["pair"]["name"], "demo");
    let check = f.run(&["git", "identity-check", "demo"], true);
    assert_eq!(check["author"]["binding"]["name"], "First Author");
    assert_eq!(check["author"]["differsFromRepositoryLocal"], true);
    fs::write(f.git.join("file.txt"), "hello\n").unwrap();
    let stage = f.plan(&["git", "stage", "demo", "--path", "file.txt"]);
    f.apply(&stage, true);
    let args = [
        "git",
        "commit",
        "demo",
        "--path",
        "file.txt",
        "--message",
        "author",
        "--unsigned",
    ];
    let first = f.plan(&args);
    assert_eq!(first["action"]["authorName"], "First Author");
    f.run(
        &[
            "git",
            "author-bind",
            "demo",
            "--name",
            "Second Author",
            "--email",
            "second@example.invalid",
            "--yes",
        ],
        true,
    );
    f.apply(&first, false);
    let mut wrong = args.to_vec();
    wrong.extend([
        "--author-name",
        "Repository Local",
        "--author-email",
        "local@example.invalid",
    ]);
    f.run(&wrong, false);
    f.apply(&f.plan(&args), true);
    assert_eq!(
        f.git(&f.git, &["log", "-1", "--format=%an <%ae>"]),
        "Second Author <second@example.invalid>"
    );
    assert_eq!(
        f.git(&f.git, &["config", "--local", "user.name"]),
        "Repository Local"
    );
    f.run(&["git", "author-unbind", "demo", "--yes"], true);
    assert_eq!(
        f.run(
            &["git", "author-find", "--email", "second@example.invalid"],
            true
        )["matches"],
        serde_json::json!([])
    );
}

#[test]
fn identity_list_is_read_only_and_keeps_healthy_pairs_when_one_is_unavailable() {
    let f = Fixture::new();
    let empty_state = f.temp.path().join("empty-state");
    let empty = cargo_bin_cmd!("vr")
        .env("HOME", &f.home)
        .args([
            "--json",
            "--state-dir",
            s(&empty_state),
            "git",
            "identity-list",
        ])
        .output()
        .unwrap();
    assert!(empty.status.success());
    let empty: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(empty["data"]["identities"], serde_json::json!([]));
    assert!(!empty_state.exists());

    let second_git = f.temp.path().join("missing");
    fs::create_dir(&second_git).unwrap();
    f.git(&second_git, &["init", "-b", "main"]);
    f.add_pair("absent", &f.private, &second_git);
    fs::rename(&second_git, f.temp.path().join("moved-away")).unwrap();
    let list = f.run(&["git", "identity-list"], true);
    assert_eq!(list["onlineRequested"], false);
    assert_eq!(list["unavailableCount"], 1);
    assert_eq!(list["identities"][0]["pair"]["name"], "absent");
    assert!(list["identities"][0]["error"]["code"].is_string());
    assert_eq!(
        list["identities"][1],
        f.run(&["git", "identity-check", "demo"], true)
    );
    assert!(!f.state.join("git-accounts.json").exists());
    let text = cargo_bin_cmd!("vr")
        .env("HOME", &f.home)
        .args(["--state-dir", s(&f.state), "git", "identity-list"])
        .output()
        .unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("Unavailable:"));
    assert!(text.contains("Repository Local <local@example.invalid>"));
    assert!(text.contains("origin fetch: example-org/inbox [unbound]"));
}

#[test]
fn pair_root_rebind_is_reviewed_and_starts_without_old_identity_or_baseline() {
    let f = Fixture::new();
    f.run(
        &[
            "git",
            "author-bind",
            "demo",
            "--name",
            "First",
            "--email",
            "first@example.invalid",
            "--yes",
        ],
        true,
    );
    let previous = f.run(&["pair", "show", "demo"], true)["pair"]["id"].clone();
    let baseline = f.run(&["sync", "baseline-reset", "demo", "--yes"], true);
    assert_eq!(baseline["baseline"]["pairId"], previous);
    let old = f.plan(&["sync", "plan", "demo", "--direction", "private-to-git"]);
    let new_private = f.temp.path().join("other-private");
    fs::create_dir(&new_private).unwrap();
    let args = [
        "pair",
        "rebind",
        "demo",
        "--private",
        s(&new_private),
        "--git",
        s(&f.git),
    ];
    assert_eq!(f.run(&args, true)["applied"], false);
    assert_eq!(
        f.run(&["pair", "show", "demo"], true)["pair"]["id"],
        previous
    );
    let mut confirmed = args.to_vec();
    confirmed.push("--yes");
    let changed = f.run(&confirmed, true);
    assert_eq!(changed["bindingsCarriedOver"], false);
    assert_ne!(changed["pair"]["id"], previous);
    assert_eq!(changed["pair"]["privateRoot"], s(&new_private));
    assert!(f.private.is_dir());
    assert!(f
        .state
        .join("baselines")
        .join(format!("{}.json", previous.as_str().unwrap()))
        .is_file());
    f.run(
        &["sync", "apply", old["id"].as_str().unwrap(), "--yes"],
        false,
    );
    assert_eq!(
        f.run(&["git", "identity-check", "demo"], true)["author"]["vrCommitSource"],
        "explicit-required"
    );
}

#[cfg(all(feature = "test-hooks", debug_assertions))]
mod managed {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const FETCH: &[&str] = &[
        "git", "fetch", "demo", "--remote", "origin", "--branch", "main",
    ];
    const PULL: &[&str] = &[
        "git", "pull", "demo", "--remote", "origin", "--branch", "main",
    ];
    const PUSH: &[&str] = &[
        "git", "push", "demo", "--remote", "origin", "--branch", "main",
    ];

    fn executable(path: &Path, content: &str) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn setup(f: &Fixture) -> (PathBuf, PathBuf) {
        let p = f.temp.path();
        executable(
            &p.join("native-gh"),
            &format!(
                r#"#!/usr/bin/bash
set -eu
[[ $# == 6 && $1 == auth && $2 == token && $3 == --hostname && $4 == github.com && $5 == --user ]]
[[ -z ${{GH_TOKEN+x}} && -z ${{GITHUB_TOKEN+x}} ]]
printf '%s\n' "$6" >> '{p}/gh-calls'
case "$6" in
  Reader) if [[ -e '{p}/wrong-reader' ]]; then echo fixture_token_writer; elif [[ -e '{p}/expired-reader' ]]; then echo fixture_token_expired; elif [[ -e '{p}/renewed-reader' ]]; then echo fixture_token_renewed; else echo fixture_token_reader; fi ;;
  Writer) echo fixture_token_writer ;;
  Other) echo fixture_token_other ;;
  *) exit 1 ;;
esac
"#,
                p = p.display()
            ),
        );
        executable(
            &p.join("curl"),
            &format!(
                r#"#!/usr/bin/bash
set -eu
[[ $1 == -q && " $* " == *" https://api.github.com/user "* && " $* " == *" @- "* ]]
[[ "$*" != *fixture_token* ]]
IFS= read -r auth
printf 'check\n' >> '{p}/api-calls'
case "$auth" in
  'Authorization: Bearer fixture_token_reader'|'Authorization: Bearer fixture_token_renewed') printf '{{"id":101,"login":"Reader"}}\n200' ;;
  'Authorization: Bearer fixture_token_writer') printf '{{"id":202,"login":"Writer"}}\n200' ;;
  'Authorization: Bearer fixture_token_other') printf '{{"id":303,"login":"Other"}}\n200' ;;
  *) exit 9 ;;
esac
"#,
                p = p.display()
            ),
        );
        let inbox = p.join("inbox.git");
        let outbox = p.join("outbox.git");
        for path in [&inbox, &outbox] {
            fs::create_dir(path).unwrap();
            f.git(path, &["init", "--bare", "-b", "main"]);
        }
        executable(
            &p.join("transport"),
            &format!(
                r#"#!/usr/bin/bash
set -eu
[[ -z ${{GH_TOKEN+x}} && -z ${{GIT_TRACE_CURL+x}} && " $* " != *fixture_token* ]]
[[ $GIT_CONFIG_KEY_0 == http.https://github.com/.extraHeader && $GIT_CONFIG_KEY_1 == credential.helper && -z $GIT_CONFIG_VALUE_1 ]]
mode=''
for arg; do case "$arg" in fetch|push) mode=$arg ;; esac; done
if [[ $mode == fetch ]]; then
    url='https://github.com/example-org/inbox.git'; local_url='{p}/inbox.git'
    if [[ -e '{p}/renewed-reader' ]]; then token=fixture_token_renewed; else token=fixture_token_reader; fi
elif [[ $mode == push ]]; then
    url='https://github.com/user-with-different-name/outbox.git'; local_url='{p}/outbox.git'; token=fixture_token_writer
else exit 8; fi
[[ $GIT_CONFIG_VALUE_0 == "Authorization: Basic $(printf 'x-access-token:%s' "$token" | /usr/bin/base64 -w0)" ]]
args=()
matched=0
for arg; do
  if [[ $arg == "$url" ]]; then args+=("$local_url"); matched=$((matched+1)); else args+=("$arg"); fi
done
[[ $matched == 1 ]]
printf '%s\n' "$mode" >> '{p}/transfers'
unset GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 GIT_CONFIG_KEY_1 GIT_CONFIG_VALUE_0 GIT_CONFIG_VALUE_1
exec /usr/bin/git "${{args[@]}}"
"#,
                p = p.display()
            ),
        );
        f.git(
            &f.git,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://github.com/user-with-different-name/outbox.git",
            ],
        );
        f.git(
            &f.git,
            &[
                "remote",
                "add",
                "upstream",
                "https://github.com/another-org/project.git",
            ],
        );
        for (alias, login) in [
            ("reader", "Reader"),
            ("writer", "Writer"),
            ("other", "Other"),
        ] {
            f.run(
                &[
                    "git",
                    "account",
                    "add",
                    alias,
                    "--login",
                    login,
                    "--gh-path",
                    s(&p.join("native-gh")),
                ],
                true,
            );
        }
        (inbox, outbox)
    }
    fn bind(f: &Fixture, remote: &str, account: &str, direction: &str) {
        f.run(
            &[
                "git",
                "identity-bind",
                "demo",
                "--remote",
                remote,
                "--account",
                account,
                "--direction",
                direction,
                "--yes",
            ],
            true,
        );
    }
    fn check(f: &Fixture, online: bool) -> Value {
        let mut args = vec!["git", "identity-check", "demo", "--remote", "origin"];
        if online {
            args.push("--online");
        }
        f.run(&args, true)["remotes"][0].clone()
    }
    fn commit(f: &Fixture, value: &str) -> String {
        fs::write(f.git.join("file.txt"), value).unwrap();
        f.git(&f.git, &["add", "file.txt"]);
        f.git(&f.git, &["commit", "-m", value]);
        f.git(&f.git, &["rev-parse", "HEAD"])
    }

    #[test]
    fn three_accounts_deterministic_network_apply_and_verified_pull() {
        let f = Fixture::new();
        let (inbox, outbox) = setup(&f);
        let p = f.temp.path();
        let base = commit(&f, "base");
        f.run(FETCH, false);
        bind(&f, "origin", "reader", "fetch");
        bind(&f, "origin", "writer", "push");
        bind(&f, "upstream", "other", "both");
        assert_eq!(
            f.run(&["git", "account", "list"], true)["accounts"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let show = f.run(&["git", "account", "show", "other"], true);
        assert_eq!(show["bindings"].as_array().unwrap().len(), 2);
        assert_eq!(show["bindings"][0]["remote"], "upstream");
        assert_eq!(
            show["bindings"][0]["approvedEndpoint"]["repository"],
            "project"
        );
        let strict = f.run(&["git", "identity-list", "--online", "--strict"], true);
        assert_eq!(strict["verificationSummary"]["verified"], 4);
        let other_git = p.join("other-git");
        fs::create_dir(&other_git).unwrap();
        f.git(&other_git, &["init", "-b", "main"]);
        f.git(
            &other_git,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example-org/another.git",
            ],
        );
        f.add_pair("second", &f.private, &other_git);
        f.run(
            &[
                "git",
                "identity-bind",
                "second",
                "--remote",
                "origin",
                "--account",
                "reader",
                "--direction",
                "fetch",
                "--yes",
            ],
            true,
        );
        let used = f.run(&["git", "account", "show", "reader"], true);
        assert_eq!(used["bindings"].as_array().unwrap().len(), 2);
        assert_eq!(used["bindings"][1]["pair"]["name"], "second");
        let api_count = || {
            fs::read_to_string(p.join("api-calls"))
                .unwrap()
                .lines()
                .count()
        };
        let before_list = api_count();
        f.run(&["git", "identity-list"], true);
        assert_eq!(api_count(), before_list);
        let list = f.run(&["git", "identity-list", "--online"], true);
        assert_eq!(api_count(), before_list + 3); // Shared reader is verified once across Pairs.
        assert_eq!(list["unavailableCount"], 0);
        assert_eq!(list["identities"][0]["pair"]["name"], "demo");
        assert_eq!(
            list["identities"][1]["remotes"][0]["fetch"]["authentication"]["actualLogin"],
            "Reader"
        );
        assert_eq!(
            list["identities"][1]["remotes"][0]["push"]["status"],
            "unbound"
        );
        assert_eq!(
            check(&f, false)["fetch"]["authentication"]["status"],
            "not-checked"
        );
        let online = check(&f, true);
        assert_eq!(online["fetch"]["authentication"]["actualLogin"], "Reader");
        assert_eq!(online["push"]["authentication"]["actualLogin"], "Writer");
        assert_eq!(
            online["push"]["endpoint"]["owner"],
            "user-with-different-name"
        );
        assert_eq!(online["push"]["repositoryPermissionsChecked"], false);

        f.git(&f.git, &["push", s(&inbox), "HEAD:main"]);
        let future = commit(&f, "future");
        f.git(&f.git, &["push", s(&inbox), "HEAD:main"]);
        f.git(&f.git, &["reset", "--hard", &base]);
        f.git(
            &f.git,
            &["fetch", s(&inbox), "main:refs/remotes/origin/main"],
        );
        f.run(PULL, false); // A system fetch cannot establish a VR receipt.

        let gh_calls = fs::read(p.join("gh-calls")).unwrap();
        let api_calls = fs::read(p.join("api-calls")).unwrap();
        let mut preview = FETCH.to_vec();
        preview.push("--preview");
        f.run(&preview, true);
        let plan = f.plan(FETCH);
        let push = f.plan(PUSH);
        assert_eq!(
            plan["binding"]["managedRoute"]["account"]["login"],
            "Reader"
        );
        assert_eq!(
            push["binding"]["managedRoute"]["account"]["login"],
            "Writer"
        );
        assert_eq!(fs::read(p.join("gh-calls")).unwrap(), gh_calls);
        assert_eq!(fs::read(p.join("api-calls")).unwrap(), api_calls);
        assert!(!p.join("transfers").exists());
        fs::write(p.join("wrong-reader"), "").unwrap();
        assert_eq!(
            check(&f, true)["fetch"]["authentication"]["status"],
            "mismatch"
        );
        assert_eq!(f.apply(&plan, false)["code"], "SECURITY_BLOCKED");
        assert_eq!(f.run(&["git", "pending"], true)["pending"], Value::Null);
        assert!(!p.join("transfers").exists());
        fs::remove_file(p.join("wrong-reader")).unwrap();
        fs::write(p.join("expired-reader"), "").unwrap();
        assert_eq!(f.apply(&plan, false)["code"], "SECURITY_BLOCKED");
        assert!(!p.join("transfers").exists());
        fs::remove_file(p.join("expired-reader")).unwrap();
        fs::write(p.join("renewed-reader"), "").unwrap();
        assert_eq!(f.apply(&plan, true)["journal"]["resultRef"], future);
        assert_eq!(
            f.git(&f.git, &["for-each-ref", "refs/vr/verified-fetch"]),
            ""
        );
        f.git(&f.git, &["update-ref", "refs/remotes/origin/main", &base]);
        f.run(PULL, false);
        f.git(&f.git, &["update-ref", "refs/remotes/origin/main", &future]);
        let pull = f.plan(PULL);
        let api_calls = fs::read(p.join("api-calls")).unwrap();
        f.apply(&pull, true);
        assert_eq!(fs::read(p.join("api-calls")).unwrap(), api_calls);
        assert_eq!(f.git(&f.git, &["rev-parse", "HEAD"]), future);
        f.apply(&f.plan(PUSH), true);
        assert_eq!(f.git(&outbox, &["rev-parse", "main"]), future);
        assert_eq!(
            fs::read_to_string(p.join("transfers")).unwrap(),
            "fetch\npush\n"
        );
        bind(&f, "origin", "reader", "fetch");
        f.run(PULL, false); // Even the same account has a new binding ID after reapproval.
        for path in [
            f.state.join("git-accounts.json"),
            f.state
                .join("git-plans")
                .join(format!("{}.json", plan["id"].as_str().unwrap())),
            f.state
                .join("git-operations")
                .join(plan["id"].as_str().unwrap())
                .join("journal.json"),
        ] {
            assert!(!fs::read_to_string(path).unwrap().contains("fixture_token"));
        }
    }

    #[test]
    fn interrupted_verified_fetch_is_not_a_success_receipt() {
        let f = Fixture::new();
        let (inbox, _) = setup(&f);
        commit(&f, "base");
        f.git(&f.git, &["push", s(&inbox), "HEAD:main"]);
        bind(&f, "origin", "reader", "fetch");
        let plan = f.plan(FETCH);
        let id = plan["id"].as_str().unwrap();
        let out = f
            .command()
            .env("VR_TEST_CRASH", "git-written")
            .args(["git", "apply", id, "--yes"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(86));
        assert_eq!(
            f.run(&["git", "pending"], true)["pending"]["operationId"],
            id
        );
        assert_eq!(
            f.run(
                &["git", "recover", id, "--acknowledge-uncertain", "--yes"],
                true
            )["journal"]["phase"],
            "acknowledged-uncertain"
        );
        f.run(PULL, false);
        f.apply(&f.plan(FETCH), true);
        f.plan(PULL);
    }

    #[test]
    fn rebind_endpoint_and_transport_changes_fail_closed() {
        let f = Fixture::new();
        setup(&f);
        commit(&f, "base");
        bind(&f, "origin", "reader", "fetch");
        bind(&f, "origin", "writer", "push");
        let fetch = f.plan(FETCH);
        let push = f.plan(PUSH);
        bind(&f, "origin", "other", "fetch");
        f.apply(&fetch, false);
        assert_eq!(
            f.plan(PUSH)["binding"]["managedRoute"],
            push["binding"]["managedRoute"]
        );
        let mut mismatch = FETCH.to_vec();
        mismatch.extend(["--identity-ref", "reader"]);
        f.run(&mismatch, false);
        f.run(
            &[
                "git", "account", "update", "other", "--login", "Writer", "--yes",
            ],
            false,
        );
        f.run(&["git", "account", "remove", "other", "--yes"], false);
        f.run(
            &[
                "git",
                "remote-set",
                "demo",
                "--remote",
                "origin",
                "--url",
                "https://github.com/other-org/new.git",
                "--yes",
            ],
            true,
        );
        let remotes = check(&f, false);
        assert_eq!(remotes["fetch"]["status"], "stale");
        assert_eq!(remotes["push"]["status"], "bound");
        f.run(FETCH, false);
        f.apply(&push, false); // Existing Git plan snapshots also bind full repository config.
        bind(&f, "origin", "other", "fetch");
        f.git(&f.git, &["config", "http.extraHeader", "test-only"]);
        assert_eq!(check(&f, false)["fetch"]["status"], "configuration-blocked");
        f.run(FETCH, false);
        f.git(&f.git, &["config", "--unset", "http.extraHeader"]);
        f.run(
            &[
                "git",
                "identity-unbind",
                "demo",
                "--remote",
                "origin",
                "--direction",
                "fetch",
                "--yes",
            ],
            true,
        );
        assert_eq!(check(&f, false)["fetch"]["status"], "unbound");
        f.run(&["git", "account", "remove", "other", "--yes"], true);
        assert!(!f.temp.path().join("transfers").exists());
    }
}
