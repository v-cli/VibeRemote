//! GitHub.com account authentication. Only callers that own the reviewed route get a token.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::process::Command;

const HOST: &str = "github.com";

pub(super) fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && !login.starts_with('-')
        && !login.ends_with('-')
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(super) fn is_github(url: &str) -> bool {
    url.starts_with("https://")
        && url::Url::parse(url).is_ok_and(|url| {
            url.host_str()
                .is_some_and(|host| host.trim_end_matches('.') == HOST)
        })
}

/// Deliberately narrower than `is_github`: don't accept alternative ports, userinfo,
/// encoded or normalized paths, IPs, or any other authority spelling.
pub(super) fn repository(url: &str) -> Option<(&str, &str)> {
    let slug = url.strip_prefix("https://github.com/")?;
    repository_slug(slug.strip_suffix(".git").unwrap_or(slug))
}

pub(super) fn repository_slug(slug: &str) -> Option<(&str, &str)> {
    let (owner, repository) = slug.split_once('/')?;
    (valid_login(owner)
        && !repository.is_empty()
        && repository.len() <= 100
        && !matches!(repository, "." | "..")
        && repository
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then_some((owner, repository))
}

pub(super) fn gh_path(path: &Path) -> Result<PathBuf> {
    let path = fs::canonicalize(paths::absolute(path)?).map_err(|_| {
        Error::new(
            ErrorCode::DependencyMissing,
            "Set an existing native gh path with --gh-path (e.g. `mise which gh`)",
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
            return Err(Error::invalid(
                "The native gh path must name an executable file",
            ));
        }
    }
    #[cfg(all(
        target_os = "linux",
        not(all(feature = "test-hooks", debug_assertions))
    ))]
    {
        use std::io::Read;
        let mut magic = [0; 4];
        if fs::File::open(&path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_err()
            || &magic != b"\x7fELF"
        {
            return Err(Error::invalid("Select the native gh executable, not a shell/directory-routing wrapper (e.g. `mise which gh`)"));
        }
    }
    paths::absolute(&path)
}

#[derive(Deserialize)]
pub(super) struct User {
    pub id: u64,
    pub login: String,
}

#[derive(Deserialize, Serialize)]
struct ApiPermissions {
    pull: Option<bool>,
    push: Option<bool>,
}

#[derive(Deserialize)]
struct RepositoryMetadata {
    full_name: String,
    visibility: Option<String>,
    permissions: Option<ApiPermissions>,
}

// Intentionally not Debug, Clone or Serialize.
pub(super) struct Token(String);
impl Token {
    pub fn load(executable: &Path, login: &str) -> Result<Self> {
        if !valid_login(login) || gh_path(executable)? != executable {
            return Err(Error::blocked(
                "Invalid or changed native gh path or account login; review the account source",
            ));
        }
        let mut gh = Command::new(executable);
        gh.env_clear()
            .current_dir("/")
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("GH_PROMPT_DISABLED", "1")
            .args(["auth", "token", "--hostname", HOST, "--user", login]);
        // Preserve only settings needed to locate the existing gh login and OS keyring.
        for key in [
            "HOME",
            "XDG_CONFIG_HOME",
            "GH_CONFIG_DIR",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = std::env::var_os(key) {
                gh.env(key, value);
            }
        }
        let token = runner::private_output(gh, None, "Unable to read the selected saved gh login; check the native gh path and log in explicitly")?;
        if !(8..=512).contains(&token.len())
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err(Error::blocked(
                "The selected gh login did not return a supported credential",
            ));
        }
        Ok(Self(token))
    }

    fn metadata_get(&self, url: &str) -> Option<(String, u16)> {
        #[cfg(all(feature = "test-hooks", debug_assertions))]
        let exe = std::env::var_os("VR_TEST_GITHUB_CURL").unwrap_or_else(|| "/usr/bin/curl".into());
        #[cfg(not(all(feature = "test-hooks", debug_assertions)))]
        let exe = "/usr/bin/curl";
        // No curlrc, proxies, redirects, inherited CA/debug settings, or secret argv.
        let mut curl = Command::new(exe);
        curl.env_clear().current_dir("/").args([
            "-q",
            "--silent",
            "--request",
            "GET",
            "--max-time",
            "12",
            "--connect-timeout",
            "6",
            "--proto",
            "=https",
            "--noproxy",
            "*",
            "--max-filesize",
            "65536",
            "--header",
            "@-",
            "--url",
            url,
            "--write-out",
            "\n%{http_code}",
        ]);
        let headers = format!("Authorization: Bearer {}\nAccept: application/vnd.github+json\nUser-Agent: VibeRemote\n", self.0);
        let response =
            runner::private_output(curl, Some(&headers), "GitHub metadata request failed").ok()?;
        let (body, status) = response.rsplit_once('\n')?;
        Some((body.to_owned(), status.parse().ok()?))
    }

    pub fn user(&self) -> Result<User> {
        let Some((body, 200)) = self.metadata_get("https://api.github.com/user") else {
            return Err(Error::blocked("GitHub could not verify the selected credential; check login, token validity or network"));
        };
        let user: User = serde_json::from_str(&body)
            .map_err(|_| Error::blocked("GitHub did not return a verifiable user identity"))?;
        if user.id == 0 || !valid_login(&user.login) {
            return Err(Error::blocked(
                "GitHub did not return a verifiable user identity",
            ));
        }
        Ok(user)
    }

    pub fn verify(&self, id: u64) -> Result<User> {
        let user = self.user()?;
        if user.id != id {
            return Err(Error::blocked("Selected credential belongs to a different GitHub account; no Git transfer was started"));
        }
        Ok(user)
    }

    pub fn repository_metadata(&self, slug: &str) -> Value {
        let unavailable =
            || json!({"status":"unavailable","visibility":null,"apiPermissions":null});
        if repository_slug(slug).is_none() {
            return unavailable();
        }
        let url = format!("https://api.github.com/repos/{slug}");
        match self.metadata_get(&url) {
            Some((body, 200)) => {
                let Ok(repo) = serde_json::from_str::<RepositoryMetadata>(&body) else {
                    return unavailable();
                };
                if !repo.full_name.eq_ignore_ascii_case(slug) {
                    return unavailable();
                }
                let visibility = repo
                    .visibility
                    .filter(|v| matches!(v.as_str(), "public" | "private" | "internal"));
                json!({"status":"metadata-visible","visibility":visibility,"apiPermissions":repo.permissions})
            }
            // GitHub can mask a private repository as 404; neither code proves lack of access.
            Some((_, 403 | 404)) => {
                json!({"status":"metadata-not-confirmed","visibility":null,"apiPermissions":null})
            }
            _ => unavailable(),
        }
    }

    pub fn git_environment(&self) -> Vec<(String, String)> {
        let header = format!(
            "Authorization: Basic {}",
            STANDARD.encode(format!("x-access-token:{}", self.0))
        );
        [
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "http.https://github.com/.extraHeader"),
            ("GIT_CONFIG_VALUE_0", &header),
            ("GIT_CONFIG_KEY_1", "credential.helper"),
            ("GIT_CONFIG_VALUE_1", ""),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
    }
}

/// Do not allow local config to supply competing authentication or transport settings.
pub(super) fn reject_transport_overrides(
    values: &BTreeMap<String, Vec<String>>,
    remote: &str,
) -> Result<()> {
    if values.keys().any(|key| {
        let key = key.to_ascii_lowercase();
        key.starts_with("http.")
            || key.starts_with("credential.")
            || key == "fetch.bundleuri"
            || key == "transfer.bundleuri"
            || key.starts_with("remote.") && key.ends_with(".proxy")
            || key == format!("remote.{}.vcs", remote.to_ascii_lowercase())
    }) {
        return Err(Error::blocked("Managed GitHub authentication requires removing local http.*, credential.* or remote transport overrides"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn git_resolves_the_temporary_header_only_for_github() {
        let env = Token("fake_not_a_credential".into()).git_environment();
        let lookup = |url: &str| {
            Command::new("/usr/bin/git")
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                .current_dir("/")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["config", "--get-urlmatch", "http.extraHeader", url])
                .output()
                .unwrap()
        };
        let good = lookup("https://github.com/owner/repo.git");
        assert!(good.status.success());
        assert_eq!(String::from_utf8(good.stdout).unwrap().trim_end(), env[2].1);
        let unrelated = lookup("https://example.invalid/owner/repo.git");
        assert!(!unrelated.status.success());
        assert!(unrelated.stdout.is_empty());
    }

    #[test]
    fn github_shape_is_exact() {
        assert_eq!(
            repository("https://github.com/Org/example.git"),
            Some(("Org", "example"))
        );
        for url in [
            "https://GITHUB.COM/a/b",
            "https://github.com.:443/a/b",
            "https://github.com:8443/a/b",
            "https://github.com/a/%62",
            "https://github.com/a/../b",
            "https://github.com/a/b?x",
            "https://user@github.com/a/b",
        ] {
            assert!(is_github(url), "{url}");
            assert!(repository(url).is_none(), "{url}");
        }
        assert!(!is_github("https://github.com.example/a/b"));
    }
}
