//! Read-only Git review. Deliberately not a write authorization or authentication proof.
use crate::{
    error::{Error, ErrorCode, Result},
    model::{Pair, Profile},
    paths,
    policy::validate_relative,
    process::{git_probe, git_probe_exact},
    sync::{io, scan},
    Service,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Identity {
    pub pair_id: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub index_hash: Option<String>,
    pub local_config_hash: String,
    pub local_author_name: Option<String>,
    pub local_author_email: Option<String>,
    pub local_signing_key_configured: bool,
    pub local_commit_signing: Option<String>,
    pub remotes: Vec<Remote>,
    pub authentication_verified: bool,
    pub authorization_granted: bool,
    pub configuration_scope: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Remote {
    pub name: String,
    pub fetch_url_hash: String,
    pub push_url_hash: String,
    pub fetch_transport: String,
    pub push_transport: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusEntry {
    pub path: String,
    pub index_status: String,
    pub worktree_status: String,
    pub policy_disposition: crate::policy::Disposition,
    pub policy_source: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub identity: Identity,
    pub entries: Vec<StatusEntry>,
    pub clean: bool,
    pub remote_checked: bool,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diff {
    pub identity: Identity,
    pub cached: bool,
    pub paths: Vec<String>,
    pub patch: String,
    pub untracked_contents_included: bool,
    /// Identifies the observed managed files, including untracked files without exposing their contents.
    pub worktree_review_hash: String,
}

fn blocked() -> Error {
    Error::blocked("Unsupported or ambiguous local Git identity/routing configuration; inspect with system Git. No configuration values were returned")
}
fn hash(value: &str) -> String {
    hash_bytes(value.as_bytes())
}
fn hash_bytes(value: &[u8]) -> String {
    blake3::hash(value).to_hex().to_string()
}

// No URL is printed or stored by this API. Only conventional, credential-free
// endpoints are accepted for review; even these are NOT an authentication claim.
pub(crate) fn transport(url: &str) -> Result<String> {
    if url.is_empty()
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains(['?', '#', '\\'])
    {
        return Err(blocked());
    }
    if Path::new(url).is_absolute() {
        return Ok("local".into());
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(blocked());
        }
        return Ok("https".into());
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next().unwrap_or("");
        if authority.is_empty()
            || authority.matches('@').count() > 1
            || authority.split_once('@').is_some_and(|(user, host)| {
                user.is_empty() || user.contains(':') || host.is_empty()
            })
        {
            return Err(blocked());
        }
        return Ok("ssh".into());
    }
    if url.contains("://") {
        return Err(blocked());
    }
    if let Some((host, path)) = url.split_once(':') {
        if !host.starts_with('-')
            && !host.contains('/')
            && !host.is_empty()
            && !path.is_empty()
            && host.matches('@').count() <= 1
            && !path.starts_with(':')
        {
            return Ok("ssh".into());
        }
    }
    Err(blocked())
}
pub(crate) fn local_config(root: &Path) -> Result<(String, BTreeMap<String, Vec<String>>)> {
    let path = root.join(".git/config");
    paths::check_no_links(&path)?;
    let before = io::fingerprint(&path)?.ok_or_else(blocked)?;
    let text = git_probe(
        Some(root),
        &["config", "--local", "--no-includes", "--null", "--list"],
    )?;
    if io::fingerprint(&path)?.as_ref() != Some(&before) {
        return Err(io::stale());
    }
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in text.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        let lower = key.to_ascii_lowercase();
        if lower.starts_with("include.")
            || lower.starts_with("includeif.")
            || lower.starts_with("url.")
            || lower.starts_with("filter.")
            || lower == "extensions.worktreeconfig"
        {
            return Err(blocked());
        }
        values
            .entry(key.to_owned())
            .or_default()
            .push(value.to_owned());
    }
    Ok((before.hash, values))
}
pub(crate) fn single(values: &BTreeMap<String, Vec<String>>, key: &str) -> Result<Option<String>> {
    match values.get(key) {
        None => Ok(None),
        Some(v) if v.len() == 1 && !v[0].chars().any(char::is_control) => Ok(Some(v[0].clone())),
        _ => Err(blocked()),
    }
}
pub(crate) fn identity(pair: &Pair) -> Result<Identity> {
    let (local_config_hash, values) = local_config(&pair.git_root)?;
    let git = scan::git_identity(&pair.git_root)?;
    let mut remotes = Vec::new();
    for key in values
        .keys()
        .filter(|k| k.starts_with("remote.") && k.ends_with(".pushurl"))
    {
        let name = &key[7..key.len() - 8];
        if !values.contains_key(&format!("remote.{name}.url")) {
            return Err(blocked());
        }
    }
    for key in values
        .keys()
        .filter(|k| k.starts_with("remote.") && k.ends_with(".url"))
    {
        let name = &key[7..key.len() - 4];
        crate::model::validate_name(name).map_err(|_| blocked())?;
        let url = single(&values, key)?.ok_or_else(blocked)?;
        let push =
            single(&values, &format!("remote.{name}.pushurl"))?.unwrap_or_else(|| url.clone());
        let fetch_transport = transport(&url)?;
        let push_transport = transport(&push)?;
        remotes.push(Remote {
            name: name.into(),
            fetch_url_hash: hash(&url),
            push_url_hash: hash(&push),
            fetch_transport,
            push_transport,
        });
    }
    Ok(Identity {
        pair_id: pair.id.clone(), head: git.head, branch: git.branch, index_hash: git.index,
        local_config_hash, local_author_name: single(&values, "user.name")?, local_author_email: single(&values, "user.email")?,
        local_signing_key_configured: single(&values, "user.signingkey")?.is_some(),
        local_commit_signing: single(&values, "commit.gpgsign")?, remotes,
        authentication_verified: false, authorization_granted: false,
        configuration_scope: "local-only; global/system configuration and inherited GIT_* are excluded; authentication not verified".into(),
    })
}
pub(crate) fn require_supported() -> Result<()> {
    if !cfg!(target_os = "linux") {
        return Err(Error::new(
            ErrorCode::FeatureUnavailable,
            "Git collaboration is enabled only on Linux",
        ));
    }
    Ok(())
}

impl Service {
    pub(crate) fn git_context(&self, selector: &str) -> Result<(Pair, Profile)> {
        require_supported()?;
        let state = self.store.load()?;
        let pair = state.pair(selector)?.clone();
        let profile = state.profile(&pair.profile_id)?.clone();
        if self.sync_pending()?.is_some() {
            return Err(io::recovery());
        }
        // Read the local config safely before asking Git to inspect the repository.
        local_config(&pair.git_root)?;
        paths::validate_pair_roots(&pair.private_root, &pair.git_root, self.store.root())?;
        Ok((pair, profile))
    }
    pub fn git_identity(&self, selector: &str) -> Result<Identity> {
        let (pair, _) = self.git_context(selector)?;
        identity(&pair)
    }
    pub fn git_status(&self, selector: &str) -> Result<Status> {
        let (pair, profile) = self.git_context(selector)?;
        let before = identity(&pair)?;
        let text = git_probe(
            Some(&pair.git_root),
            &[
                "-c",
                "status.renames=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=all",
            ],
        )?;
        let (scope, _, _) = scan::pair_scope(&pair, &profile)?;
        let mut entries = Vec::new();
        for item in text.split_terminator('\0') {
            let bytes = item.as_bytes();
            if bytes.len() < 4 || bytes[2] != b' ' || !bytes[..2].is_ascii() {
                return Err(Error::new(
                    ErrorCode::GitFailed,
                    "Unexpected porcelain status",
                ));
            }
            let path = &item[3..];
            validate_relative(path)?;
            let (policy_disposition, source) = scope.decision(path, false)?;
            entries.push(StatusEntry {
                path: path.into(),
                index_status: item[..1].into(),
                worktree_status: item[1..2].into(),
                policy_disposition,
                policy_source: source.into(),
            });
        }
        verify(&pair, &before)?;
        Ok(Status {
            identity: before,
            clean: entries.is_empty(),
            entries,
            remote_checked: false,
        })
    }
    pub fn git_diff(&self, selector: &str, requested: &[String], cached: bool) -> Result<Diff> {
        if requested.is_empty() || requested.len() > 256 {
            return Err(Error::invalid("Diff requires 1 to 256 explicit file paths"));
        }
        let (pair, profile) = self.git_context(selector)?;
        let before = identity(&pair)?;
        let (_, git, scope) = scan::scan_pair(&pair, &profile)?;
        for path in requested {
            validate_relative(path)?;
            if !scope.allowed(path, false)? || git.directories.contains(path) {
                return Err(Error::blocked("Diff is restricted to explicit managed files, not directories or protected paths"));
            }
            if before.head.is_some() {
                let tree = git_probe(
                    Some(&pair.git_root),
                    &["--literal-pathspecs", "ls-tree", "-z", "HEAD", "--", path],
                )?;
                if tree
                    .split_terminator('\0')
                    .any(|e| !e.starts_with("100644 ") && !e.starts_with("100755 "))
                {
                    return Err(Error::blocked(
                        "Diff requires ordinary files in HEAD, not directory or link pathspecs",
                    ));
                }
            }
            // Also reject a removed worktree path whose index entry is a link or submodule.
            let entry = git_probe(
                Some(&pair.git_root),
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--stage",
                    "-z",
                    "--",
                    path,
                ],
            )?;
            if entry
                .split_terminator('\0')
                .any(|e| !e.starts_with("100644 ") && !e.starts_with("100755 "))
            {
                return Err(Error::blocked("Diff requires ordinary tracked files"));
            }
            if entry
                .split_terminator('\0')
                .any(|e| e.split_once('\t').is_some_and(|(_, name)| name != path))
            {
                return Err(Error::blocked("Directory pathspecs are not accepted"));
            }
        }
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "--no-color",
        ];
        if cached {
            args.push("--cached");
        }
        args.push("--");
        args.extend(requested.iter().map(String::as_str));
        let patch = git_probe_exact(Some(&pair.git_root), &args)?;
        verify(&pair, &before)?;
        let (_, after, _) = scan::scan_pair(&pair, &profile)?;
        if git != after {
            return Err(io::stale());
        }
        let reviewed_files: Vec<_> = requested
            .iter()
            .map(|path| (path, git.files.get(path)))
            .collect();
        let review = serde_json::to_vec(&(git.root_identity, reviewed_files)).map_err(|_| {
            Error::new(
                ErrorCode::InvalidState,
                "Could not encode Git review fingerprints",
            )
        })?;
        Ok(Diff {
            identity: before,
            cached,
            paths: requested.to_vec(),
            patch,
            untracked_contents_included: false,
            worktree_review_hash: hash_bytes(&review),
        })
    }
}
fn verify(pair: &Pair, before: &Identity) -> Result<()> {
    let after = identity(pair)?;
    if before.local_config_hash != after.local_config_hash
        || before.head != after.head
        || before.branch != after.branch
        || before.index_hash != after.index_hash
    {
        return Err(io::stale());
    }
    Ok(())
}
