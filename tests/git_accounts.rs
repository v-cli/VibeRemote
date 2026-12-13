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
fn reviewed_author_binds_current_value_and_repository_config_without_changing_git() {
    let f = Fixture::new();
    let review = |name, email| {
        f.run(
            &[
                "git",
                "author-preview",
                "demo",
                "--name",
                name,
                "--email",
                email,
            ],
            true,
        )
    };
    let first = review("Reviewed Author", "first@example.invalid");
    assert_eq!(first["repositoryLocal"]["name"], "Repository Local");
    assert_eq!(first["binding"], Value::Null);
    assert!(!f.state.join("git-accounts.json").exists());
    let token = first["reviewToken"].as_str().unwrap();
    let bind = |name, email, token, success| {
        f.run(
            &[
                "git",
                "author-bind",
                "demo",
                "--name",
                name,
                "--email",
                email,
                "--expected-review",
                token,
                "--yes",
            ],
            success,
        )
    };
    assert_eq!(
        bind("Another Author", "first@example.invalid", token, false)["code"],
        "PLAN_STALE"
    );
    f.git(&f.git, &["config", "user.name", "Changed Local"]);
    let config = fs::read(f.git.join(".git/config")).unwrap();
    let before = fs::read(f.state.join("state.json")).unwrap();
    assert_eq!(
        bind("Reviewed Author", "first@example.invalid", token, false)["code"],
        "PLAN_STALE"
    );
    let next = review("Reviewed Author", "first@example.invalid");
    bind(
        "Reviewed Author",
        "first@example.invalid",
        next["reviewToken"].as_str().unwrap(),
        true,
    );
    assert_eq!(
        review("Reviewed Author", "first@example.invalid")["reviewToken"],
        Value::Null
    );
    let remove = f.run(&["git", "author-preview", "demo"], true);
    let remove_token = remove["reviewToken"].as_str().unwrap();
    f.run(
        &[
            "git",
            "author-bind",
            "demo",
            "--name",
            "Other author",
            "--email",
            "first@example.invalid",
            "--yes",
        ],
        true,
    );
    assert_eq!(
        f.run(
            &[
                "git",
                "author-unbind",
                "demo",
                "--expected-review",
                remove_token,
                "--yes"
            ],
            false
        )["code"],
        "PLAN_STALE"
    );
    let remove = f.run(&["git", "author-preview", "demo"], true);
    f.run(
        &[
            "git",
            "author-unbind",
            "demo",
            "--expected-review",
            remove["reviewToken"].as_str().unwrap(),
            "--yes",
        ],
        true,
    );
    assert_eq!(
        f.run(&["git", "author-preview", "demo"], true)["binding"],
        Value::Null
    );
    assert_eq!(fs::read(f.git.join(".git/config")).unwrap(), config);
    assert_eq!(fs::read(f.state.join("state.json")).unwrap(), before);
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
  Writer) if [[ -e '{p}/wrong-writer' ]]; then echo fixture_token_other; else echo fixture_token_writer; fi ;;
  WriterNew) echo fixture_token_writer_new ;;
  Fresh) echo fixture_token_fresh ;;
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
[[ $1 == -q && " $* " == *" --request GET "* && " $* " == *" @- "* ]]
[[ "$*" != *fixture_token* && " $* " != *" --location "* ]]
IFS= read -r auth
if [[ " $* " != *" https://api.github.com/user "* ]]; then
  [[ " $* " == *" https://api.github.com/repos/user-with-different-name/outbox "* ]]
  [[ "$auth" == 'Authorization: Bearer fixture_token_writer' ]]
  printf 'check\n' >> '{p}/repo-api-calls'
  if [[ -e '{p}/repo-not-found' ]]; then
    printf '{{"message":"not found"}}\n404'
  elif [[ -e '{p}/repo-redirect' ]]; then
    printf '{{"url":"https://api.github.com/repos/another/project"}}\n301'
  elif [[ -e '{p}/repo-wrong-name' ]]; then
    printf '{{"full_name":"another/project","permissions":{{"push":true}}}}\n200'
  elif [[ -e '{p}/repo-no-perms' ]]; then
    printf '{{"full_name":"user-with-different-name/outbox","visibility":"private"}}\n200'
  elif [[ -e '{p}/repo-api-push' ]]; then
    printf '{{"full_name":"user-with-different-name/outbox","visibility":"private","permissions":{{"pull":true,"push":true}}}}\n200'
  else
    printf '{{"full_name":"User-with-different-name/outbox","visibility":"private","permissions":{{"pull":true,"push":false}},"fixturePrivateMetadata":"do not report"}}\n200'
  fi
  exit 0
fi
printf 'check\n' >> '{p}/api-calls'
if [[ -e '{p}/repo-config-drift' ]]; then printf '\n# fixture config drift\n' >> '{p}/git/.git/config'; fi
case "$auth" in
  'Authorization: Bearer fixture_token_reader'|'Authorization: Bearer fixture_token_renewed') printf '{{"id":101,"login":"Reader"}}\n200' ;;
  'Authorization: Bearer fixture_token_writer') printf '{{"id":202,"login":"Writer"}}\n200' ;;
  'Authorization: Bearer fixture_token_writer_new') printf '{{"id":202,"login":"WriterNew"}}\n200' ;;
  'Authorization: Bearer fixture_token_fresh') printf '{{"id":404,"login":"Fresh"}}\n200' ;;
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
    fn reviewed_single_direction_rebind_and_offline_unlink_preserve_other_routes() {
        let f = Fixture::new();
        setup(&f);
        bind(&f, "origin", "reader", "both");
        bind(&f, "upstream", "other", "fetch");
        f.run(
            &[
                "git",
                "author-bind",
                "demo",
                "--name",
                "Fixture Author",
                "--email",
                "author@example.invalid",
                "--yes",
            ],
            true,
        );
        let registry = f.state.join("git-accounts.json");
        let saved = || serde_json::from_slice::<Value>(&fs::read(&registry).unwrap()).unwrap();
        let before = saved();
        let calls = f.temp.path().join("api-calls");
        let count = || fs::read_to_string(&calls).unwrap().lines().count();
        let initial = count();
        let preview = || {
            f.run(
                &[
                    "git",
                    "identity-preview",
                    "demo",
                    "--remote",
                    "origin",
                    "--direction",
                    "push",
                    "--account",
                    "writer",
                ],
                true,
            )
        };
        let review = preview();
        assert_eq!(review["proposed"]["subject"], "202");
        assert_eq!(
            review["before"]["remotes"][0]["fetch"]["account"]["alias"],
            "reader"
        );
        assert_eq!(review["requiresOnlineVerification"], true);
        assert_eq!(review["permissionsChecked"], false);
        assert!(!review.to_string().contains("ghPath"));
        assert_eq!(saved(), before);
        assert_eq!(count(), initial);
        let token = review["reviewToken"].as_str().unwrap();
        let gh = f.temp.path().join("native-gh");
        let apply = |direction, token, gh_path: &Path, success| {
            f.run(
                &[
                    "git",
                    "identity-bind",
                    "demo",
                    "--remote",
                    "origin",
                    "--direction",
                    direction,
                    "--account",
                    "writer",
                    "--expected-review",
                    token,
                    "--verify-online",
                    "--expected-gh-path",
                    s(gh_path),
                    "--yes",
                ],
                success,
            )
        };
        let denied = f
            .command()
            .args([
                "git",
                "identity-bind",
                "demo",
                "--remote",
                "origin",
                "--direction",
                "push",
                "--account",
                "writer",
                "--expected-review",
                token,
                "--yes",
            ])
            .output()
            .unwrap();
        assert!(!denied.status.success());
        assert_eq!(apply("fetch", token, &gh, false)["code"], "PLAN_STALE");
        let gh_calls = fs::read(f.temp.path().join("gh-calls")).unwrap();
        let other_path = f.temp.path().join("unapproved-gh");
        assert_eq!(
            apply("push", token, &other_path, false)["code"],
            "SECURITY_BLOCKED"
        );
        assert_eq!(fs::read(f.temp.path().join("gh-calls")).unwrap(), gh_calls);
        assert_eq!(saved(), before);
        assert_eq!(count(), initial);
        f.git(
            &f.git,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://github.com/example/different.git",
            ],
        );
        assert_eq!(apply("push", token, &gh, false)["code"], "PLAN_STALE");
        assert_eq!(count(), initial);
        let new = preview();
        let new_token = new["reviewToken"].as_str().unwrap();
        fs::write(f.temp.path().join("wrong-writer"), b"test").unwrap();
        apply("push", new_token, &gh, false);
        assert_eq!(saved(), before);
        fs::remove_file(f.temp.path().join("wrong-writer")).unwrap();
        let applied = apply("push", new_token, &gh, true);
        assert_eq!(applied["repositoryPermissionsChecked"], false);
        let after = saved();
        for field in ["authors", "accounts"] {
            assert_eq!(after[field], before[field]);
        }
        let unaffected = |snapshot: &Value| {
            snapshot["routes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["remote"] != "origin" || r["direction"] != "push")
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(unaffected(&after), unaffected(&before));
        assert_eq!(check(&f, false)["push"]["account"]["alias"], "writer");
        let del = f.run(
            &[
                "git",
                "identity-preview",
                "demo",
                "--remote",
                "origin",
                "--direction",
                "push",
            ],
            true,
        );
        let del_token = del["reviewToken"].as_str().unwrap();
        let pre_unlink = count();
        f.run(
            &[
                "git",
                "identity-unbind",
                "demo",
                "--remote",
                "origin",
                "--direction",
                "push",
                "--expected-review",
                del_token,
                "--yes",
            ],
            true,
        );
        assert_eq!(count(), pre_unlink);
        assert_eq!(check(&f, false)["push"]["status"], "unbound");
        assert_eq!(unaffected(&saved()), unaffected(&before));
        assert!(!f.temp.path().join("transfers").exists());
    }

    #[test]
    fn reviewed_account_save_verifies_once_and_keeps_routes_on_same_subject_update() {
        let f = Fixture::new();
        setup(&f);
        bind(&f, "origin", "writer", "push");
        let gh = f.temp.path().join("native-gh");
        let api = f.temp.path().join("api-calls");
        let count = || fs::read_to_string(&api).unwrap().lines().count();
        let initial = count();
        let registry = f.state.join("git-accounts.json");
        let snapshot = || serde_json::from_slice::<Value>(&fs::read(&registry).unwrap()).unwrap();
        let before = snapshot();
        let preview = |alias, mode, login| {
            f.run(
                &[
                    "git",
                    "account",
                    "save-preview",
                    alias,
                    "--mode",
                    mode,
                    "--login",
                    login,
                    "--gh-path",
                    s(&gh),
                ],
                true,
            )
        };
        let args = |alias, mode, login, token| {
            [
                "git",
                "account",
                "save-reviewed",
                alias,
                "--mode",
                mode,
                "--login",
                login,
                "--gh-path",
                s(&gh),
                "--expected-review",
                token,
                "--verify-online",
            ]
        };
        let add = preview("fresh", "add", "Fresh");
        assert!(add["before"].is_null());
        assert_eq!(add["references"], serde_json::json!([]));
        let update = preview("writer", "update", "WriterNew");
        assert_eq!(update["before"]["githubId"], 202);
        assert_eq!(update["references"][0]["direction"], "push");
        assert!(!update.to_string().contains("ghPath"));
        assert_eq!(count(), initial);
        assert_eq!(snapshot(), before);
        let token = add["reviewToken"].as_str().unwrap();
        let add_args = args("fresh", "add", "Fresh", token);
        assert!(!f
            .command()
            .args(&add_args[..add_args.len() - 1])
            .output()
            .unwrap()
            .status
            .success());
        assert_eq!(
            f.run(&args("fresh", "add", "Reader", token), false)["code"],
            "PLAN_STALE"
        );
        assert_eq!(count(), initial);
        let added = f.run(&add_args, true);
        assert_eq!(added["account"]["githubId"], 404);
        assert_eq!(added["authenticationVerified"], true);
        assert_eq!(added["repositoryPermissionsChecked"], false);
        assert_eq!(snapshot()["routes"], before["routes"]);
        assert_eq!(count(), initial + 1);
        f.run(&add_args, false);
        assert_eq!(
            f.run(
                &args(
                    "writer",
                    "update",
                    "WriterNew",
                    update["reviewToken"].as_str().unwrap()
                ),
                false
            )["code"],
            "PLAN_STALE"
        );
        assert_eq!(count(), initial + 1);
        let wrong = preview("writer", "update", "Reader");
        let added_state = snapshot();
        assert_eq!(
            f.run(
                &args(
                    "writer",
                    "update",
                    "Reader",
                    wrong["reviewToken"].as_str().unwrap()
                ),
                false
            )["code"],
            "SECURITY_BLOCKED"
        );
        assert_eq!(snapshot(), added_state);
        let duplicate = preview("duplicate", "add", "Fresh");
        assert_eq!(
            f.run(
                &args(
                    "duplicate",
                    "add",
                    "Fresh",
                    duplicate["reviewToken"].as_str().unwrap()
                ),
                false
            )["code"],
            "SECURITY_BLOCKED"
        );
        assert_eq!(snapshot(), added_state);
        let update = preview("writer", "update", "WriterNew");
        let updated = f.run(
            &args(
                "writer",
                "update",
                "WriterNew",
                update["reviewToken"].as_str().unwrap(),
            ),
            true,
        );
        assert_eq!(updated["account"]["githubId"], 202);
        assert_eq!(updated["account"]["login"], "WriterNew");
        assert_eq!(updated["references"], update["references"]);
        assert_eq!(snapshot()["routes"], before["routes"]);
        assert_eq!(snapshot()["authors"], before["authors"]);
        assert!(!f.temp.path().join("transfers").exists());
    }

    #[test]
    fn reviewed_account_removal_blocks_references_and_incomplete_coverage_offline() {
        let f = Fixture::new();
        setup(&f);
        bind(&f, "origin", "reader", "fetch");
        let preview = |alias| f.run(&["git", "account", "remove-preview", alias], true);
        let apply = |alias, token, ok| {
            f.run(
                &[
                    "git",
                    "account",
                    "remove",
                    alias,
                    "--expected-review",
                    token,
                    "--yes",
                ],
                ok,
            )
        };
        let api = f.temp.path().join("api-calls");
        let gh = f.temp.path().join("gh-calls");
        let before = (fs::read(&api).unwrap(), fs::read(&gh).unwrap());
        let listed = preview("reader");
        assert_eq!(listed["referenceCount"], 1);
        assert!(listed["reviewToken"].is_null());
        f.git(&f.git, &["remote", "remove", "origin"]);
        let orphan = preview("reader");
        assert_eq!(orphan["referenceCount"], 1);
        assert!(orphan["reviewToken"].is_null());
        let review = preview("writer");
        assert_eq!(review["onlineChecked"], false);
        assert_eq!(review["coverageComplete"], true);
        assert!(!review.to_string().contains("ghPath"));
        let token = review["reviewToken"].as_str().unwrap();
        assert_eq!(apply("other", token, false)["code"], "PLAN_STALE");
        fs::rename(&f.git, f.temp.path().join("unavailable-git")).unwrap();
        let partial = preview("writer");
        assert_eq!(partial["coverageComplete"], false);
        assert_eq!(partial["unavailableCount"], 1);
        assert!(partial["reviewToken"].is_null());
        assert_eq!(apply("writer", token, false)["code"], "PLAN_STALE");
        fs::rename(f.temp.path().join("unavailable-git"), &f.git).unwrap();
        // New route in the same registry invalidates the previous approval.
        let registry = f.state.join("git-accounts.json");
        let snapshot = fs::read(&registry).unwrap();
        let mut updated: Value = serde_json::from_slice(&snapshot).unwrap();
        let orphaned = updated["routes"][0].clone();
        updated["routes"][0]["account"] = serde_json::json!("writer");
        updated["routes"][0]["githubId"] = serde_json::json!(202);
        fs::write(&registry, serde_json::to_vec(&updated).unwrap()).unwrap();
        assert_eq!(preview("writer")["referenceCount"], 1);
        assert_eq!(apply("writer", token, false)["code"], "PLAN_STALE");
        fs::write(&registry, snapshot).unwrap();
        let review = preview("writer");
        let token = review["reviewToken"].as_str().unwrap();
        assert_eq!(apply("writer", token, true)["removed"]["alias"], "writer");
        apply("writer", token, false);
        let after: Value = serde_json::from_slice(&fs::read(registry).unwrap()).unwrap();
        assert_eq!(after["accounts"].as_object().unwrap().len(), 2);
        assert_eq!(after["routes"], serde_json::json!([orphaned]));
        assert_eq!(fs::read(api).unwrap(), before.0);
        assert_eq!(fs::read(gh).unwrap(), before.1);
    }

    #[test]
    fn repository_check_requires_exact_bound_scope_and_reports_metadata_not_git_access() {
        let f = Fixture::new();
        setup(&f);
        bind(&f, "origin", "reader", "fetch");
        bind(&f, "origin", "writer", "push");
        let report = f.run(
            &["git", "identity-check", "demo", "--remote", "origin"],
            true,
        );
        let pair_id = report["pair"]["id"].as_str().unwrap();
        let slug = "user-with-different-name/outbox";
        let caps = f.run(&["capabilities"], true);
        let capability = caps["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cmd| cmd["name"] == "git.repository-check")
            .unwrap();
        assert_eq!(capability["readOnly"], true);
        assert_eq!(capability["requiresNetwork"], true);
        assert_eq!(capability["requiresProject"], true);
        assert_eq!(
            capability["argumentsSchema"]["properties"]["direction"]["enum"],
            serde_json::json!(["fetch", "push"])
        );
        let args = |direction, account, subject, repo| {
            [
                "git",
                "repository-check",
                pair_id,
                "--remote",
                "origin",
                "--direction",
                direction,
                "--account",
                account,
                "--subject",
                subject,
                "--repository",
                repo,
                "--verify-online",
            ]
        };
        let gh_calls = f.temp.path().join("gh-calls");
        let api_calls = f.temp.path().join("api-calls");
        let repo_calls = f.temp.path().join("repo-api-calls");
        let count = |path: &Path| fs::read_to_string(path).map_or(0, |log| log.lines().count());
        let initial_gh = count(&gh_calls);
        let initial_api = count(&api_calls);
        let good = args("push", "writer", "202", slug);
        assert!(!f
            .command()
            .args(&good[..good.len() - 1])
            .output()
            .unwrap()
            .status
            .success());
        for wrong in [
            args("fetch", "writer", "202", slug),
            args("push", "reader", "202", slug),
            args("push", "writer", "101", slug),
            args(
                "push",
                "writer",
                "202",
                "user-with-different-name/outbox/../foo",
            ),
        ] {
            f.run(&wrong, false);
        }
        assert_eq!(count(&gh_calls), initial_gh);
        assert_eq!(count(&api_calls), initial_api);
        assert_eq!(count(&repo_calls), 0);

        let p = f.temp.path();
        fs::write(p.join("wrong-writer"), b"test").unwrap();
        f.run(&good, false);
        fs::remove_file(p.join("wrong-writer")).unwrap();
        assert_eq!(count(&api_calls), initial_api + 1);
        assert_eq!(count(&repo_calls), 0);

        let registry = f.state.join("git-accounts.json");
        let config = f.git.join(".git/config");
        let before = (fs::read(&registry).unwrap(), fs::read(&config).unwrap());
        fs::write(p.join("repo-config-drift"), b"test").unwrap();
        assert_eq!(f.run(&good, false)["code"], "PLAN_STALE");
        assert_eq!(count(&repo_calls), 0);
        fs::remove_file(p.join("repo-config-drift")).unwrap();
        fs::write(&config, &before.1).unwrap();
        let result = f.run(&good, true);
        assert_eq!(result["authenticationVerified"], true);
        assert_eq!(result["direction"], "push");
        assert_eq!(result["subject"], "202");
        assert_eq!(result["repository"]["status"], "metadata-visible");
        assert_eq!(result["repository"]["visibility"], "private");
        assert_eq!(
            result["repository"]["apiPermissions"],
            serde_json::json!({"pull":true,"push":false})
        );
        assert_eq!(result["gitTransferAttempted"], false);
        assert_eq!(result["branchWriteVerified"], false);
        assert!(!result.to_string().contains("fixturePrivateMetadata"));
        assert_eq!(count(&repo_calls), 1);
        for (fixture, expected_status) in [
            ("repo-not-found", "metadata-not-confirmed"),
            ("repo-no-perms", "metadata-visible"),
            ("repo-redirect", "unavailable"),
            ("repo-wrong-name", "unavailable"),
        ] {
            fs::write(p.join(fixture), b"test").unwrap();
            let report = f.run(&good, true);
            assert_eq!(report["repository"]["status"], expected_status);
            assert!(report["repository"]["apiPermissions"].is_null());
            assert_eq!(report["branchWriteVerified"], false);
            fs::remove_file(p.join(fixture)).unwrap();
        }
        fs::write(p.join("repo-api-push"), b"test").unwrap();
        let looks_writable = f.run(&good, true);
        assert_eq!(looks_writable["repository"]["apiPermissions"]["push"], true);
        assert_eq!(looks_writable["branchWriteVerified"], false);
        assert_eq!(count(&repo_calls), 6);
        assert_eq!(fs::read(registry).unwrap(), before.0);
        assert_eq!(fs::read(config).unwrap(), before.1);
        assert!(!p.join("transfers").exists());

        // Same repository slug, but a changed URL means the old approval is stale.
        f.git(
            &f.git,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://github.com/user-with-different-name/outbox",
            ],
        );
        f.run(&good, false);
        assert_eq!(count(&repo_calls), 6);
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
