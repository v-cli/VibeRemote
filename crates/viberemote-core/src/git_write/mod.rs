//! Reviewed Git mutations, isolated from file synchronization and ordinary read probes.
mod accounts;
mod auth;
mod github;
mod runner;
use crate::{
    error::{Error, ErrorCode, Result},
    git,
    model::{new_id, Pair, Profile},
    paths,
    policy::validate_relative,
    process::git_probe,
    store::Store,
    sync::{
        coordination::{Coordinator, Pending},
        io, scan,
        types::{Fingerprint, Snapshot},
    },
    Service,
};
pub use accounts::{Account, AccountSaveMode, Author, ManagedRoute, RouteDirection};
pub use auth::CredentialBinding;

impl Service {
    /// Attach only an explicitly named GitHub repository. Never creates a remote repository,
    /// authenticates, or calls the network. Existing origin is never overwritten.
    pub fn attach_github(
        &self,
        selector: &str,
        owner: &str,
        repository: &str,
        yes: bool,
    ) -> Result<serde_json::Value> {
        git::require_supported()?;
        fn valid(value: &str, allowed: impl Fn(char) -> bool) -> bool {
            !value.is_empty()
                && value.len() <= 100
                && value != "."
                && value != ".."
                && value.chars().all(allowed)
        }
        if !valid(owner, |c| c.is_ascii_alphanumeric() || c == '-')
            || !valid(repository, |c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
            })
        {
            return Err(Error::invalid("GitHub owner/repository must be plain names (no URL, slash, credentials or control characters)"));
        }
        let url = format!("https://github.com/{owner}/{repository}.git");
        let coordination = if yes {
            let coordinator = Coordinator::acquire(&self.store)?;
            coordinator.require_clear()?;
            Some((coordinator, self.store.lock()?))
        } else {
            None
        };
        let (pair, _) = self.git_context(selector)?;
        if let Some((coordinator, _lock)) = &coordination {
            coordinator.check_roots(&pair.private_root, &pair.git_root, self.store.root())?;
            metadata(&pair.git_root)?;
        }
        let identity = self.git_identity(selector)?;
        if identity
            .remotes
            .iter()
            .any(|remote| remote.name == "origin")
        {
            return Err(Error::new(
                ErrorCode::AlreadyExists,
                "origin already exists; inspect it before changing Git routing",
            ));
        }
        if !yes {
            return Ok(
                serde_json::json!({"attached":false,"pairId":pair.id,"remote":"origin","url":url,"networkChecked":false,"privacyVerified":false}),
            );
        }
        runner::run(
            &pair.git_root,
            &["remote", "add", "origin", &url],
            &[],
            None,
        )?;
        Ok(
            serde_json::json!({"attached":true,"pairId":pair.id,"remote":"origin","url":url,"networkChecked":false,"privacyVerified":false,"next":"Review vr git identity-check and bind a GitHub account with --account; plan a push only after verifying repository visibility"}),
        )
    }
}

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    Stage {
        paths: Vec<String>,
    },
    Commit {
        paths: Vec<String>,
        message: String,
        author_name: String,
        author_email: String,
    },
    Fetch {
        remote: String,
        branch: String,
        identity_ref: String,
        allow_external_auth: bool,
    },
    Pull {
        remote: String,
        branch: String,
        identity_ref: String,
        allow_external_auth: bool,
    },
    Push {
        remote: String,
        branch: String,
        identity_ref: String,
        allow_external_auth: bool,
    },
}
impl Action {
    fn endpoint(&self) -> Option<(&str, &str, &str, bool)> {
        match self {
            Self::Fetch {
                remote,
                branch,
                identity_ref,
                allow_external_auth,
            }
            | Self::Pull {
                remote,
                branch,
                identity_ref,
                allow_external_auth,
            }
            | Self::Push {
                remote,
                branch,
                identity_ref,
                allow_external_auth,
            } => Some((remote, branch, identity_ref, *allow_external_auth)),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub pair: Pair,
    pub profile: Profile,
    pub identity: git::Identity,
    pub git_snapshot: Snapshot,
    pub private_root_identity: String,
    pub private_rules: BTreeMap<String, String>,
    pub status: String,
    pub refs: String,
    pub target: Option<String>,
    pub auth_context_hash: String,
    pub endpoint_local_identity: Option<String>,
    pub credential: Option<CredentialBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_route: Option<ManagedRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plan {
    pub schema_version: u32,
    pub id: String,
    pub commit_date: String,
    pub action: Action,
    pub binding: Binding,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Prepared,
    Running,
    Succeeded,
    NotApplied,
    AcknowledgedUncertain,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Journal {
    pub schema_version: u32,
    pub plan: Plan,
    pub phase: Phase,
    pub index_before: Option<Fingerprint>,
    pub index_after: Option<Fingerprint>,
    pub expected_head: Option<String>,
    pub result_ref: Option<String>,
    pub failure_code: Option<String>,
}
fn plans(store: &Store, id: &str) -> PathBuf {
    store.root().join("git-plans").join(format!("{id}.json"))
}
fn op(store: &Store, id: &str) -> PathBuf {
    store.root().join("git-operations").join(id)
}
fn journal_path(store: &Store, id: &str) -> PathBuf {
    op(store, id).join("journal.json")
}
fn receipt_path(store: &Store, pair_id: &str, remote: &str, branch: &str) -> PathBuf {
    let key = blake3::hash(format!("{remote}\0{branch}").as_bytes());
    store
        .root()
        .join("git-verified-fetches")
        .join(pair_id)
        .join(format!("{key}.json"))
}
fn require_verified_fetch(
    store: &Store,
    route: &accounts::Route,
    remote: &str,
    branch: &str,
    target: Option<&str>,
) -> Result<()> {
    let missing = || {
        Error::blocked("No matching verified VR fetch for this ref and account binding; run `git fetch` and apply that plan first")
    };
    let target = target.ok_or_else(missing)?;
    let id = io::read_json::<String>(&receipt_path(store, &route.pair_id, remote, branch))?
        .ok_or_else(missing)?;
    io::validate_id(&id)?;
    let journal = io::read_json::<Journal>(&journal_path(store, &id))?.ok_or_else(missing)?;
    if journal.schema_version != 1
        || journal.plan.schema_version != 1
        || journal.plan.id != id
        || journal.phase != Phase::Succeeded
        || journal.result_ref.as_deref() != Some(target)
        || journal
            .plan
            .binding
            .managed_route
            .as_ref()
            .map(|r| &r.route)
            != Some(route)
        || !matches!(&journal.plan.action, Action::Fetch { remote: r, branch: b, .. } if remote == r && branch == b)
    {
        return Err(missing());
    }
    Ok(())
}
fn save(store: &Store, journal: &Journal) -> Result<()> {
    io::save_json(&journal_path(store, &journal.plan.id), journal)
}
fn missing() -> Error {
    Error::new(ErrorCode::NotFound, "Git plan/operation not found")
}
fn recovery() -> Error {
    Error::new(ErrorCode::RecoveryRequired, "Git outcome requires reconciliation. Run `git pending`, then `git inspect` and `git recover` using the owning state directory. Do not retry or delete the pending record")
}
fn oid(value: String) -> Result<String> {
    if [40, 64].contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value)
    } else {
        Err(Error::new(
            ErrorCode::InvalidState,
            "Invalid Git object identity",
        ))
    }
}
fn reference(root: &Path, name: &str) -> Result<Option<String>> {
    match git_probe(Some(root), &["show-ref", "--verify", "--hash", name]) {
        Ok(v) => Ok(Some(oid(v)?)),
        Err(e) if e.code == ErrorCode::GitFailed => Ok(None),
        Err(e) => Err(e),
    }
}
fn tracking(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}
fn cached(root: &Path) -> Result<BTreeSet<String>> {
    Ok(git_probe(
        Some(root),
        &[
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--name-only",
            "-z",
        ],
    )?
    .split_terminator('\0')
    .map(str::to_owned)
    .collect())
}
fn clean(root: &Path) -> Result<()> {
    if !git_probe(
        Some(root),
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignored=matching",
        ],
    )?
    .is_empty()
    {
        return Err(Error::blocked("Fast-forward integration requires a clean index/worktree and no untracked or ignored files; no automatic stash/reset/clean"));
    }
    Ok(())
}
fn metadata(root: &Path) -> Result<()> {
    let git_dir = root.join(".git");
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "shallow",
        "info/grafts",
        "objects/info/alternates",
        "objects/info/http-alternates",
        "refs/replace",
    ] {
        if git_dir.join(name).exists() {
            return Err(Error::blocked("Finish Git operations first; shallow/grafted repositories are not supported for controlled writes"));
        }
    }
    if git_probe(Some(root), &["ls-files", "-v", "-z"])?
        .split_terminator('\0')
        .any(|entry| !entry.starts_with("H "))
    {
        return Err(Error::blocked(
            "Unmerged, assume-unchanged or skip-worktree index entries are unsupported",
        ));
    }
    let mut count = 0;
    for entry in walkdir::WalkDir::new(&git_dir).follow_links(false) {
        let entry = entry.map_err(|_| Error::blocked("Cannot inspect Git metadata"))?;
        count += 1;
        if count > 200_000
            || entry.file_type().is_symlink()
            || !(entry.file_type().is_file() || entry.file_type().is_dir())
        {
            return Err(Error::blocked(
                "Linked/special or oversized Git metadata is unsupported",
            ));
        }
        if entry.file_name().to_string_lossy().ends_with(".lock") {
            return Err(Error::new(
                ErrorCode::StateBusy,
                "Git lock exists; do not remove it without investigating",
            ));
        }
    }
    Ok(())
}
fn endpoint(pair: &Pair, action: &Action) -> Result<Option<String>> {
    let Some((remote, branch, identity_ref, external)) = action.endpoint() else {
        return Ok(None);
    };
    crate::model::validate_name(remote)?;
    if identity_ref.len() > 128 || identity_ref.chars().any(char::is_control) {
        return Err(Error::invalid("An explicit non-secret identity reference is required (not a token or authentication proof)"));
    }
    git_probe(
        Some(&pair.git_root),
        &["check-ref-format", &format!("refs/heads/{branch}")],
    )?;
    let (_, values) = git::local_config(&pair.git_root)?;
    let key = format!("remote.{remote}.url");
    let fetch = git::single(&values, &key)?
        .ok_or_else(|| Error::invalid("Selected remote has no explicit local URL"))?;
    let url = if matches!(action, Action::Push { .. }) {
        git::single(&values, &format!("remote.{remote}.pushurl"))?.unwrap_or(fetch)
    } else {
        fetch
    };
    let transport = git::transport(&url)?;
    if !github::is_github(&url) {
        if identity_ref.is_empty() {
            return Err(Error::blocked(
                "An explicit non-secret --identity-ref is required for this legacy/local transport",
            ));
        }
        if transport != "local" && !matches!(action, Action::Pull { .. }) && !external {
            return Err(Error::blocked("Legacy HTTPS/SSH requires --allow-external-auth; actual account remains unverified"));
        }
    }
    if transport == "local" {
        let remote_root = paths::existing_directory(Path::new(&url))?;
        if paths::overlaps(&remote_root, &pair.private_root)
            || paths::overlaps(&remote_root, &pair.git_root)
        {
            return Err(Error::blocked(
                "Local remote must be independent of the paired projects",
            ));
        }
        if git_probe(Some(&remote_root), &["rev-parse", "--is-bare-repository"])? != "true" {
            return Err(Error::blocked(
                "Local transports require an existing bare remote",
            ));
        }
    }
    Ok(Some(url))
}
fn capture(pair: &Pair, profile: &Profile, action: &Action, store: &Store) -> Result<Binding> {
    git::local_config(&pair.git_root)?;
    paths::validate_pair_roots(&pair.private_root, &pair.git_root, store.root())?;
    metadata(&pair.git_root)?;
    let (_, values) = git::local_config(&pair.git_root)?;
    for (key, value) in &values {
        if key.starts_with("core.sparse")
            || key == "core.splitindex"
            || key.starts_with("extensions.") && key != "extensions.objectformat"
            || key == "core.sshcommand"
            || key == "http.proxy"
            || key.starts_with("http.") && key.ends_with(".proxy")
            || key == "core.gitproxy"
        {
            return Err(Error::blocked("Unsupported sparse/index, transport override, proxy or repository extension configuration"));
        }
        if key == "commit.gpgsign"
            && matches!(action, Action::Commit { .. })
            && value.iter().any(|v| v != "false")
        {
            return Err(Error::blocked("Signing is configured; this alpha supports explicitly unsigned commits only and will not silently disable signing"));
        }
    }
    let identity = git::identity(pair)?;
    if identity.branch.is_none() {
        return Err(Error::blocked(
            "Controlled Git writes require an attached branch",
        ));
    }
    let (private_snapshot, git_snapshot, _) = scan::scan_pair(pair, profile)?;
    let url = endpoint(pair, action)?;
    let endpoint_local_identity = if let Some(url) =
        url.as_ref().filter(|u| Path::new(u).is_absolute())
    {
        let root = Path::new(url);
        if paths::overlaps(root, store.root()) || paths::overlaps(root, &Coordinator::location()?) {
            return Err(Error::blocked("Local remote overlaps state"));
        }
        Some(format!(
            "{}:{:?}",
            io::root_identity(root)?,
            io::fingerprint(&root.join("config"))?
        ))
    } else {
        None
    };
    let registry = accounts::Registry::load(store)?;
    let author = match action {
        Action::Commit {
            author_name,
            author_email,
            ..
        } => {
            let bound = registry.authors.get(&pair.id);
            if bound.is_some_and(|a| &a.name != author_name || &a.email != author_email) {
                return Err(Error::blocked("Commit author does not match the Pair's bound author; review `git identity-check`"));
            }
            bound.cloned()
        }
        _ => None,
    };
    let managed_route = match (action.endpoint(), url.as_deref()) {
        (Some((remote, _, reference, _)), Some(url)) => registry.resolve(
            pair,
            remote,
            if matches!(action, Action::Push { .. }) {
                RouteDirection::Push
            } else {
                RouteDirection::Fetch
            },
            url,
            reference,
        )?,
        _ => None,
    };
    let (auth_context_hash, credential) = if managed_route.is_some() {
        (String::new(), None)
    } else {
        (
            auth::context_hash(),
            auth::resolve(store, pair, action, &identity)?,
        )
    };
    let target =
        match action.endpoint() {
            Some((remote, branch, _, _)) => {
                let tracking_ref = tracking(remote, branch);
                if managed_route.is_some() && !matches!(action, Action::Push { .. }) {
                    match git_probe(
                        Some(&pair.git_root),
                        &["symbolic-ref", "--quiet", &tracking_ref],
                    ) {
                        Ok(_) => return Err(Error::blocked(
                            "Managed fetch/pull requires a direct tracking ref, not a symbolic ref",
                        )),
                        Err(e) if e.code == ErrorCode::GitFailed => {}
                        Err(e) => return Err(e),
                    }
                }
                reference(&pair.git_root, &tracking_ref)?
            }
            None => None,
        };
    if let (Action::Pull { remote, branch, .. }, Some(route)) = (action, &managed_route) {
        require_verified_fetch(store, &route.route, remote, branch, target.as_deref())?;
    }
    Ok(Binding {
        pair: pair.clone(),
        profile: profile.clone(),
        identity,
        git_snapshot,
        private_root_identity: private_snapshot.root_identity,
        private_rules: private_snapshot.ignore_files,
        status: git_probe(
            Some(&pair.git_root),
            &[
                "-c",
                "status.renames=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
            ],
        )?,
        refs: git_probe(
            Some(&pair.git_root),
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )?,
        target,
        auth_context_hash,
        endpoint_local_identity,
        credential,
        managed_route,
        author,
    })
}
fn paths_allowed(pair: &Pair, profile: &Profile, selected: &[String], stage: bool) -> Result<()> {
    let (_, snapshot, scope) = scan::scan_pair(pair, profile)?;
    if selected.is_empty()
        || selected.len() > 256
        || selected.iter().collect::<BTreeSet<_>>().len() != selected.len()
    {
        return Err(Error::invalid("Select 1..256 distinct exact file paths"));
    }
    for path in selected {
        validate_relative(path)?;
        if !scope.allowed(path, false)? || snapshot.directories.contains(path) {
            return Err(Error::blocked(
                "Git writes require explicit managed file paths",
            ));
        }
        let entries = git_probe(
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
        if entries.is_empty() && !snapshot.files.contains_key(path) {
            return Err(Error::blocked(
                "Selected path is neither an ordinary managed file nor a tracked deletion",
            ));
        }
        for entry in entries.split_terminator('\0') {
            if !(entry.starts_with("100644 ") || entry.starts_with("100755 "))
                || !entry
                    .split_once('\t')
                    .is_some_and(|(info, name)| name == path && info.ends_with(" 0"))
            {
                return Err(Error::blocked(
                    "Links, directories, submodules or unresolved index entries cannot be selected",
                ));
            }
        }
        if stage
            && !git_probe(
                Some(&pair.git_root),
                &[
                    "--literal-pathspecs",
                    "check-attr",
                    "--all",
                    "-z",
                    "--",
                    path,
                ],
            )?
            .is_empty()
        {
            return Err(Error::blocked("Staging paths with attributes is not supported; no implicit clean/encoding/line-ending conversion"));
        }
    }
    Ok(())
}
fn validate_action(plan: &Plan) -> Result<()> {
    let pair = &plan.binding.pair;
    let root = &pair.git_root;
    match &plan.action {
        Action::Stage { paths } => {
            if !cached(root)?.is_empty() {
                return Err(Error::blocked("Index already contains staged changes; review/commit them explicitly before another stage batch"));
            }
            paths_allowed(pair, &plan.binding.profile, paths, true)?;
        }
        Action::Commit {
            paths,
            message,
            author_name,
            author_email,
        } => {
            if message.trim().is_empty()
                || message.len() > 16_384
                || message.contains('\0')
                || !accounts::valid_author(author_name, author_email)
            {
                return Err(Error::invalid("Explicit valid author name/email and a nonempty message of at most 16 KiB are required"));
            }
            if cached(root)? != paths.iter().cloned().collect::<BTreeSet<_>>() || paths.is_empty() {
                return Err(Error::blocked("Commit selection must exactly equal all currently staged paths; unrelated staging will not be included"));
            }
            paths_allowed(pair, &plan.binding.profile, paths, false)?;
        }
        Action::Pull { .. } => {
            clean(root)?;
            let head = plan
                .binding
                .identity
                .head
                .as_deref()
                .ok_or_else(|| Error::blocked("Pull requires an existing local commit"))?;
            let target = plan.binding.target.as_deref().ok_or_else(|| {
                Error::blocked(
                    "Fetch the selected branch first, then plan pull; pull itself does not fetch",
                )
            })?;
            git_probe(Some(root), &["merge-base", "--is-ancestor", head, target]).map_err(|_| Error::blocked("Selected fetched branch is not a fast-forward; no reset/stash will be performed"))?;
            // Checkout attributes can transform bytes without an external filter. Reject
            // both current and incoming attribute inventories rather than lose semantics.
            let tree_files =
                git_probe(Some(root), &["ls-tree", "-r", "--name-only", "-z", target])?;
            if tree_files
                .split_terminator('\0')
                .any(|p| p == ".gitattributes" || p.ends_with("/.gitattributes"))
                || root.join(".git/info/attributes").exists()
            {
                return Err(Error::blocked(
                    "Fast-forward with Git attributes is not supported in this alpha",
                ));
            }
            let (_, _, scope) = scan::scan_pair(pair, &plan.binding.profile)?;
            let changed = git_probe(
                Some(root),
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    head,
                    target,
                    "--",
                ],
            )?;
            for path in changed.split_terminator('\0') {
                if !scope.allowed(path, false)? {
                    return Err(Error::blocked("Fast-forward would change a protected/ignored path; inspect with system Git"));
                }
                let tree = git_probe(
                    Some(root),
                    &["--literal-pathspecs", "ls-tree", "-z", target, "--", path],
                )?;
                if tree
                    .split_terminator('\0')
                    .any(|e| !(e.starts_with("100644 ") || e.starts_with("100755 ")))
                {
                    return Err(Error::blocked(
                        "Fast-forward would introduce a link/submodule or directory collision",
                    ));
                }
            }
        }
        Action::Push { .. } => {
            if plan.binding.identity.head.is_none() {
                return Err(Error::blocked("Push requires a local commit"));
            }
        }
        Action::Fetch { .. } => {}
    }
    Ok(())
}
fn build(
    service: &Service,
    selector: &str,
    action: Action,
    id: String,
    date: String,
) -> Result<Plan> {
    let state = service.store.load()?;
    let pair = state.pair(selector)?;
    let profile = state.profile(&pair.profile_id)?;
    let plan = Plan {
        schema_version: 1,
        id,
        commit_date: date,
        action: action.clone(),
        binding: capture(pair, profile, &action, &service.store)?,
    };
    validate_action(&plan)?;
    Ok(plan)
}
fn fresh(service: &Service, plan: &Plan) -> Result<()> {
    let rebuilt = build(
        service,
        &plan.binding.pair.id,
        plan.action.clone(),
        plan.id.clone(),
        plan.commit_date.clone(),
    )?;
    if rebuilt != *plan {
        return Err(io::stale());
    }
    Ok(())
}
fn copy_index(source: &Path, target: &Path) -> Result<Option<Fingerprint>> {
    let stamp = io::fingerprint(source)?;
    if let Some(stamp) = &stamp {
        io::stage(source, target, stamp)?;
    }
    Ok(stamp)
}
fn publish_index(root: &Path, source: &Path, expected: &Option<Fingerprint>) -> Result<()> {
    let index = root.join(".git/index");
    let lock = root.join(".git/index.lock");
    paths::check_no_links(&lock)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| Error::io("Reserve Git index lock", &e))?;
    let result = (|| {
        if io::fingerprint(&index)? != *expected {
            return Err(io::stale());
        }
        let mut input = fs::File::open(source).map_err(|e| Error::io("Read prepared index", &e))?;
        std::io::copy(&mut input, &mut output)
            .map_err(|e| Error::io("Publish prepared index", &e))?;
        output
            .flush()
            .and_then(|_| output.sync_all())
            .map_err(|e| Error::io("Flush index", &e))?;
        io::set_mode(&lock, expected.as_ref().map(|f| f.mode).unwrap_or(0o600))?;
        output
            .sync_all()
            .map_err(|e| Error::io("Flush index permissions", &e))?;
        if io::fingerprint(&index)? != *expected {
            return Err(io::stale());
        }
        fs::rename(&lock, &index).map_err(|e| Error::io("Replace Git index", &e))?;
        io::sync_dir(&root.join(".git"))
    })();
    // Only our create_new lock; a crash leaves evidence, never delete someone else's lock.
    if lock.exists() {
        let _ = fs::remove_file(&lock);
    }
    result
}
fn execution_endpoint(plan: &Plan) -> Result<String> {
    let url = endpoint(&plan.binding.pair, &plan.action)?.expect("endpoint");
    if plan.binding.managed_route.as_ref().is_some_and(|binding| {
        github::repository(&url).is_none()
            || binding.route.endpoint_hash != accounts::endpoint_hash(&url)
    }) {
        return Err(io::stale());
    }
    Ok(url)
}
fn execute(service: &Service, journal: &mut Journal, token: Option<&github::Token>) -> Result<()> {
    let plan = journal.plan.clone();
    let root = &plan.binding.pair.git_root;
    let directory = op(&service.store, &plan.id);
    let index_env = vec![(
        "GIT_INDEX_FILE".into(),
        directory
            .join("candidate.index")
            .to_string_lossy()
            .into_owned(),
    )];
    journal.phase = Phase::Running;
    save(&service.store, journal)?;
    io::failpoint("git-intent");
    fresh(service, &plan)?;
    let transport_environment = || {
        token.map_or_else(
            || auth::environment(&plan.binding.credential),
            github::Token::git_environment,
        )
    };
    match &plan.action {
        Action::Stage { paths } => {
            copy_index(&root.join(".git/index"), &directory.join("candidate.index"))?;
            let mut args = vec!["add", "--"];
            args.extend(paths.iter().map(String::as_str));
            runner::run(root, &args, &index_env, None)?;
            io::set_mode(
                &directory.join("candidate.index"),
                journal
                    .index_before
                    .as_ref()
                    .map(|f| f.mode)
                    .unwrap_or(0o600),
            )?;
            fs::File::open(directory.join("candidate.index"))
                .and_then(|f| f.sync_all())
                .map_err(|e| Error::io("Flush candidate index", &e))?;
            journal.index_after = io::fingerprint(&directory.join("candidate.index"))?;
            save(&service.store, journal)?;
            io::failpoint("git-candidate");
            fresh(service, &plan)?;
            publish_index(
                root,
                &directory.join("candidate.index"),
                &journal.index_before,
            )?;
        }
        Action::Commit {
            message,
            author_name,
            author_email,
            ..
        } => {
            copy_index(&root.join(".git/index"), &directory.join("candidate.index"))?;
            let tree = oid(runner::run(root, &["write-tree"], &index_env, None)?)?;
            let mut args = vec!["commit-tree", &tree];
            if let Some(head) = plan.binding.identity.head.as_deref() {
                args.extend(["-p", head]);
            }
            let env = vec![
                ("GIT_AUTHOR_NAME".into(), author_name.clone()),
                ("GIT_AUTHOR_EMAIL".into(), author_email.clone()),
                ("GIT_COMMITTER_NAME".into(), author_name.clone()),
                ("GIT_COMMITTER_EMAIL".into(), author_email.clone()),
                ("GIT_AUTHOR_DATE".into(), plan.commit_date.clone()),
                ("GIT_COMMITTER_DATE".into(), plan.commit_date.clone()),
            ];
            let commit = oid(runner::run(root, &args, &env, Some(message))?)?;
            journal.expected_head = Some(commit.clone());
            save(&service.store, journal)?;
            io::failpoint("git-candidate");
            fresh(service, &plan)?;
            let empty = "0".repeat(commit.len());
            runner::run(
                root,
                &[
                    "update-ref",
                    "-m",
                    "vr reviewed commit",
                    plan.binding.identity.branch.as_deref().expect("attached"),
                    &commit,
                    plan.binding.identity.head.as_deref().unwrap_or(&empty),
                ],
                &[],
                None,
            )?;
        }
        Action::Fetch { remote, branch, .. } => {
            let url = execution_endpoint(&plan)?;
            let destination = tracking(remote, branch);
            // Fetch into a plan-private ref first. Never attribute a concurrent
            // system Git update of the tracking ref to this authenticated fetch.
            let candidate = token.map(|_| format!("refs/vr/verified-fetch/{}", plan.id));
            if let Some(candidate) = &candidate {
                if reference(root, candidate)?.is_some() {
                    return Err(io::stale());
                }
            }
            let fetch_destination = candidate.as_deref().unwrap_or(&destination);
            let spec = format!("refs/heads/{branch}:{fetch_destination}");
            runner::run(
                root,
                &[
                    "fetch",
                    "--atomic",
                    "--no-tags",
                    "--no-prune",
                    "--no-prune-tags",
                    "--no-recurse-submodules",
                    "--no-write-fetch-head",
                    "--no-auto-maintenance",
                    "--refmap=",
                    "--upload-pack=git-upload-pack",
                    "--",
                    &url,
                    &spec,
                ],
                &transport_environment(),
                None,
            )?;
            if let Some(candidate) = &candidate {
                let fetched = reference(root, candidate)?.ok_or_else(io::stale)?;
                let old = plan.binding.target.as_deref();
                if let Some(old) = old {
                    git_probe(Some(root), &["merge-base", "--is-ancestor", old, &fetched])
                        .map_err(|_| {
                            Error::blocked(
                                "Fetched branch is not a fast-forward of the tracking ref",
                            )
                        })?;
                }
                let empty = "0".repeat(fetched.len());
                let old = old.unwrap_or(&empty);
                let update = format!("option no-deref\nupdate {destination} {fetched} {old}\noption no-deref\ndelete {candidate} {fetched}\n");
                runner::run(
                    root,
                    &["update-ref", "-m", "vr verified fetch", "--stdin"],
                    &[],
                    Some(&update),
                )?;
                if reference(root, &destination)?.as_deref() != Some(&fetched) {
                    return Err(io::stale());
                }
                journal.result_ref = Some(fetched);
            } else {
                journal.result_ref = reference(root, &destination)?;
            }
        }
        Action::Pull { .. } => {
            let target = plan.binding.target.as_deref().expect("target");
            journal.expected_head = Some(target.into());
            save(&service.store, journal)?;
            runner::run(
                root,
                &[
                    "-c",
                    "merge.autoStash=false",
                    "-c",
                    "merge.verifySignatures=false",
                    "merge",
                    "--ff-only",
                    "--no-edit",
                    "--no-stat",
                    "--no-verify",
                    "--no-gpg-sign",
                    target,
                ],
                &[],
                None,
            )?;
        }
        Action::Push { branch, .. } => {
            let url = execution_endpoint(&plan)?;
            let spec = format!(
                "{}:refs/heads/{branch}",
                plan.binding.identity.head.as_deref().expect("head")
            );
            runner::run(
                root,
                &[
                    "push",
                    "--porcelain",
                    "--atomic",
                    "--no-verify",
                    "--no-follow-tags",
                    "--recurse-submodules=no",
                    "--signed=false",
                    "--",
                    &url,
                    &spec,
                ],
                &transport_environment(),
                None,
            )?;
            journal.result_ref = plan.binding.identity.head.clone();
        }
    }
    io::failpoint("git-written");
    let identity = git::identity(&plan.binding.pair)?;
    if identity.local_config_hash != plan.binding.identity.local_config_hash
        || identity.branch != plan.binding.identity.branch
    {
        return Err(io::stale());
    }
    match plan.action {
        Action::Stage { .. } => {
            if io::fingerprint(&root.join(".git/index"))? != journal.index_after
                || identity.head != plan.binding.identity.head
            {
                return Err(io::stale());
            }
        }
        Action::Commit { .. } => {
            if identity.head != journal.expected_head
                || io::fingerprint(&root.join(".git/index"))? != journal.index_before
            {
                return Err(io::stale());
            }
        }
        Action::Pull { .. } => {
            if identity.head != journal.expected_head {
                return Err(io::stale());
            }
            clean(root)?;
        }
        _ => {
            if identity.head != plan.binding.identity.head
                || io::fingerprint(&root.join(".git/index"))? != journal.index_before
            {
                return Err(io::stale());
            }
        }
    }
    let (private_after, git_after, _) = scan::scan_pair(&plan.binding.pair, &plan.binding.profile)?;
    if private_after.root_identity != plan.binding.private_root_identity
        || private_after.ignore_files != plan.binding.private_rules
        || git_after.root_identity != plan.binding.git_snapshot.root_identity
        || (!matches!(plan.action, Action::Pull { .. }) && git_after != plan.binding.git_snapshot)
    {
        return Err(io::stale());
    }
    if let (Action::Fetch { remote, branch, .. }, Some(_)) =
        (&plan.action, &plan.binding.managed_route)
    {
        io::save_json(
            &receipt_path(&service.store, &plan.binding.pair.id, remote, branch),
            &plan.id,
        )?;
    }
    journal.phase = Phase::Succeeded;
    save(&service.store, journal)?;
    io::failpoint("git-committed");
    Ok(())
}
impl Service {
    pub fn git_plan(&self, selector: &str, mut action: Action, preview: bool) -> Result<Plan> {
        git::require_supported()?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        if let Action::Commit {
            author_name,
            author_email,
            ..
        } = &mut action
        {
            if author_name.is_empty() && author_email.is_empty() {
                let state = self.store.load()?;
                let pair = state.pair(selector)?;
                let registry = accounts::Registry::load(&self.store)?;
                let author = registry.authors.get(&pair.id).ok_or_else(|| Error::blocked(
                    "No Pair author binding; use `git author-bind` or supply both explicit author fields",
                ))?;
                author_name.clone_from(&author.name);
                author_email.clone_from(&author.email);
            }
        }
        let plan = build(
            self,
            selector,
            action,
            new_id(),
            format!("{} +0000", chrono::Utc::now().timestamp()),
        )?;
        coordinator.check_roots(
            &plan.binding.pair.private_root,
            &plan.binding.pair.git_root,
            self.store.root(),
        )?;
        if !preview {
            io::save_json(&plans(&self.store, &plan.id), &plan)?;
        }
        Ok(plan)
    }
    pub(crate) fn git_plan_summary(&self, id: &str) -> Result<serde_json::Value> {
        let plan = self.git_show(id)?;
        let action = match plan.action {
            Action::Stage { .. } => "stage",
            Action::Commit { .. } => "commit",
            Action::Fetch { .. } => "fetch",
            Action::Pull { .. } => "pull",
            Action::Push { .. } => "push",
        };
        Ok(serde_json::json!({
            "id": plan.id, "createdAt": plan.commit_date,
            "pairId": plan.binding.pair.id, "pairName": plan.binding.pair.name,
            "action": action
        }))
    }
    pub fn git_show(&self, id: &str) -> Result<Plan> {
        io::validate_id(id)?;
        let plan: Plan = io::read_json(&plans(&self.store, id))?.ok_or_else(missing)?;
        if plan.schema_version != 1 || plan.id != id {
            return Err(io::conflict());
        }
        Ok(plan)
    }
    pub fn git_inspect(&self, id: &str) -> Result<Journal> {
        io::validate_id(id)?;
        let journal: Journal =
            io::read_json(&journal_path(&self.store, id))?.ok_or_else(missing)?;
        if journal.schema_version != 1 || journal.plan != self.git_show(id)? {
            return Err(io::conflict());
        }
        Ok(journal)
    }
    pub fn git_apply(&self, id: &str) -> Result<Journal> {
        git::require_supported()?;
        io::validate_id(id)?;
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        if journal_path(&self.store, id).exists() {
            let journal = self.git_inspect(id)?;
            return if matches!(
                journal.phase,
                Phase::Succeeded | Phase::NotApplied | Phase::AcknowledgedUncertain
            ) {
                Ok(journal)
            } else {
                Err(recovery())
            };
        }
        let plan = self.git_show(id)?;
        fresh(self, &plan)?;
        // Perform only a read-only identity probe before durable Git intent. If
        // selection/verification fails there is no Git child or uncertain journal.
        let token = if matches!(plan.action, Action::Fetch { .. } | Action::Push { .. }) {
            plan.binding
                .managed_route
                .as_ref()
                .map(|r| r.account.verify())
                .transpose()?
        } else {
            None
        };
        if token.is_some() {
            fresh(self, &plan)?;
        }
        let directory = op(&self.store, id);
        io::directory(&directory)?;
        let before = copy_index(
            &plan.binding.pair.git_root.join(".git/index"),
            &directory.join("before.index"),
        )?;
        let mut journal = Journal {
            schema_version: 1,
            plan,
            phase: Phase::Prepared,
            index_before: before,
            index_after: None,
            expected_head: None,
            result_ref: None,
            failure_code: None,
        };
        save(&self.store, &journal)?;
        coordinator.publish(&Pending {
            schema_version: 1,
            kind: Some("git".into()),
            state_directory: self.store.root().to_path_buf(),
            operation_id: id.into(),
            private_root: journal.plan.binding.pair.private_root.clone(),
            git_root: journal.plan.binding.pair.git_root.clone(),
        })?;
        io::failpoint("git-prepared");
        if let Err(error) = execute(self, &mut journal, token.as_ref()) {
            journal.failure_code = Some(format!("{:?}", error.code));
            let _ = save(&self.store, &journal);
            return Err(recovery());
        }
        coordinator.clear()?;
        Ok(journal)
    }
    /// Reconcile only. Never reset refs, delete Git locks or overwrite edited files.
    pub fn git_recover(&self, id: &str, acknowledge_uncertain: bool) -> Result<Journal> {
        git::require_supported()?;
        io::validate_id(id)?;
        let coordinator = Coordinator::acquire(&self.store)?;
        let _lock = self.store.lock()?;
        let mut journal = self.git_inspect(id)?;
        if let Some(pending) = coordinator.pending()? {
            if pending.kind.as_deref() != Some("git")
                || pending.operation_id != id
                || pending.state_directory != self.store.root()
                || pending.git_root != journal.plan.binding.pair.git_root
                || pending.private_root != journal.plan.binding.pair.private_root
            {
                return Err(io::conflict());
            }
        } else if matches!(
            journal.phase,
            Phase::Succeeded | Phase::NotApplied | Phase::AcknowledgedUncertain
        ) {
            return Ok(journal);
        }
        let plan = &journal.plan;
        paths::validate_pair_roots(
            &plan.binding.pair.private_root,
            &plan.binding.pair.git_root,
            self.store.root(),
        )?;
        metadata(&plan.binding.pair.git_root)?;
        if io::root_identity(&plan.binding.pair.git_root)?
            != plan.binding.git_snapshot.root_identity
            || io::root_identity(&plan.binding.pair.private_root)?
                != plan.binding.private_root_identity
        {
            return Err(io::conflict());
        }
        if !matches!(
            journal.phase,
            Phase::Succeeded | Phase::NotApplied | Phase::AcknowledgedUncertain
        ) {
            let identity = git::identity(&plan.binding.pair)?;
            if identity.local_config_hash != plan.binding.identity.local_config_hash
                || identity.branch != plan.binding.identity.branch
            {
                return Err(io::conflict());
            }
            let index = io::fingerprint(&plan.binding.pair.git_root.join(".git/index"))?;
            if io::fingerprint(&op(&self.store, id).join("before.index"))? != journal.index_before {
                return Err(io::conflict());
            }
            let snapshot = scan::scan_pair(&plan.binding.pair, &plan.binding.profile)?.1;
            let unchanged = index == journal.index_before
                && identity.head == plan.binding.identity.head
                && snapshot == plan.binding.git_snapshot;
            journal.phase = match &plan.action {
                Action::Stage { .. } if journal.index_after.is_some() && index == journal.index_after && identity.head == plan.binding.identity.head && snapshot == plan.binding.git_snapshot => Phase::Succeeded,
                Action::Commit { .. } if journal.expected_head.is_some() && identity.head == journal.expected_head && index == journal.index_before && snapshot == plan.binding.git_snapshot => Phase::Succeeded,
                Action::Pull { .. } if journal.expected_head.is_some() && identity.head == journal.expected_head && clean(&plan.binding.pair.git_root).is_ok() => Phase::Succeeded,
                _ if journal.phase == Phase::Prepared && unchanged => Phase::NotApplied,
                Action::Stage { .. } | Action::Commit { .. } if unchanged => Phase::NotApplied,
                _ if acknowledge_uncertain => Phase::AcknowledgedUncertain,
                _ => return Err(Error::new(ErrorCode::RecoveryConflict, "Outcome cannot be proven. Preserve evidence, stop/verify external operations and remote state; only then use --acknowledge-uncertain --yes. No automatic retry or rollback")),
            };
            save(&self.store, &journal)?;
        }
        io::failpoint("git-reconciled");
        coordinator.clear()?;
        Ok(journal)
    }
}
