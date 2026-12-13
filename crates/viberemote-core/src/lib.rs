//! GUI-independent VibeRemote domain. No shell interpolation or implicit project writes.
pub mod error;
pub mod git;
pub mod git_write;
pub mod history;
pub mod migration;
pub mod model;
pub mod paths;
pub mod policy;
mod process;
pub mod profile_edit;
pub mod store;
pub mod sync;
#[cfg(windows)]
mod windows;

use error::{Error, ErrorCode, Result};
use model::{
    new_id, pair_overlaps, timestamp, validate_name, Pair, Profile, Rules, DEFAULT_PROFILE,
};
use policy::Policy;
use serde::Serialize;
use std::{
    env, fs,
    path::Path,
    process::{Command, Stdio},
};
use store::Store;

#[derive(Debug, Clone)]
pub struct Service {
    pub store: Store,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairHealth {
    pub pair: Pair,
    pub healthy: bool,
    pub error: Option<Error>,
}

impl Service {
    /// Explicit first-run setup: never copy files, commit or contact a network.
    /// The destination must not exist. A failed init/pair leaves the new directory for inspection.
    pub fn init_project(
        &self,
        name: &str,
        private: &Path,
        git: &Path,
        profile: &str,
        yes: bool,
    ) -> Result<serde_json::Value> {
        if !cfg!(target_os = "linux") {
            return Err(Error::new(
                ErrorCode::FeatureUnavailable,
                "Project setup requires Linux sync/Git writes in this alpha",
            ));
        }
        validate_name(name)?;
        let private = paths::existing_directory(private)?;
        let git = paths::absolute(git)?;
        paths::check_no_links(&git)?;
        match fs::symlink_metadata(&git) {
            Ok(_) => {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "Git destination already exists; use `vr pair add` for an existing worktree",
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("Inspect Git destination", &e)),
        }
        let parent = git
            .parent()
            .ok_or_else(|| Error::invalid("Git destination needs a parent directory"))?;
        let parent = paths::existing_directory(parent)?;
        let git = parent.join(
            git.file_name()
                .ok_or_else(|| Error::invalid("Git destination needs a directory name"))?,
        );
        paths::check_coordinator(&private, &git, self.store.root())?;
        if paths::overlaps(&private, &git)
            || paths::overlaps(&git, self.store.root())
            || paths::overlaps(&private, self.store.root())
        {
            return Err(Error::blocked(
                "Private, Git and state roots must be separate",
            ));
        }
        let state = self.store.load()?;
        state.profile(profile)?;
        if state.pairs.iter().any(|p| p.name == name) {
            return Err(Error::new(
                ErrorCode::AlreadyExists,
                "Pair name already exists",
            ));
        }
        if state.pairs.iter().any(|p| pair_overlaps(p, &private, &git)) {
            return Err(Error::blocked("Project roots overlap an existing pair"));
        }
        // Check all dependencies and source constraints before creating any files.
        process::git_probe(None, &["--version"])?;
        for ancestor in private.ancestors() {
            if fs::symlink_metadata(ancestor.join(".git")).is_ok() {
                return Err(Error::blocked("Private root is inside a Git repository"));
            }
        }
        match process::git_probe(Some(&private), &["rev-parse", "--absolute-git-dir"]) {
            Ok(_) => return Err(Error::blocked("Private root is managed by Git")),
            Err(e) if e.code == ErrorCode::GitFailed => {}
            Err(e) => return Err(e),
        }
        paths::check_nested_repositories(&private)?;
        if !yes {
            return Ok(
                serde_json::json!({"ready":true,"created":false,"name":name,"privateRoot":private,"gitRoot":git,"branch":"main","profile":profile,"next":"Rerun with --yes to initialize and pair; then review vr sync plan"}),
            );
        }
        fs::create_dir(&git).map_err(|e| Error::io("Create Git destination", &e))?;
        let mut command = Command::new("git");
        for (key, _) in env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(key);
            }
        }
        let result = command
            .args([
                "-c",
                "init.templateDir=/dev/null",
                "init",
                "--initial-branch=main",
            ])
            .arg(&git)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match result {
            Ok(status) if status.success() => {},
            _ => return Err(Error::new(ErrorCode::GitFailed, "Git init failed; inspect the newly created destination (no files were copied); it was not deleted")),
        }
        let pair = self.add_pair(name, &private, &git, profile).map_err(|_| Error::new(
            ErrorCode::InvalidState, "Git initialized, but pairing failed; destination was not deleted. Inspect it and use `vr pair add` after resolving the error"
        ))?;
        Ok(
            serde_json::json!({"ready":true,"created":true,"pair":pair,"branch":"main","next":"Review vr sync plan <pair> --direction private-to-git; apply only after inspection"}),
        )
    }

    pub fn new(state_dir: Option<&Path>) -> Result<Self> {
        Ok(Self {
            store: Store::resolve(state_dir)?,
        })
    }

    pub fn add_pair(&self, name: &str, private: &Path, git: &Path, profile: &str) -> Result<Pair> {
        validate_name(name)?;
        let (private, git) = paths::validate_pair_roots(private, git, self.store.root())?;
        self.store.transaction(|state| {
            if state.pairs.iter().any(|p| p.name == name) {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "Pair name already exists",
                ));
            }
            if state.pairs.iter().any(|p| pair_overlaps(p, &private, &git)) {
                return Err(Error::blocked(
                    "Pair overlaps an existing project role or Git target",
                ));
            }
            let profile_id = state.profile(profile)?.id.clone();
            let now = timestamp();
            let pair = Pair {
                id: new_id(),
                name: name.into(),
                private_root: private,
                git_root: git,
                profile_id,
                version: 1,
                created_at: now.clone(),
                updated_at: now,
            };
            state.pairs.push(pair.clone());
            Ok(pair)
        })
    }

    pub fn rename_pair(&self, selector: &str, name: &str) -> Result<Pair> {
        validate_name(name)?;
        self.store.transaction(|state| {
            let id = state.pair(selector)?.id.clone();
            if state.pairs.iter().any(|p| p.name == name && p.id != id) {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "Pair name already exists",
                ));
            }
            let pair = state
                .pairs
                .iter_mut()
                .find(|p| p.id == id)
                .expect("resolved pair");
            pair.name = name.into();
            bump(&mut pair.version)?;
            pair.updated_at = timestamp();
            Ok(pair.clone())
        })
    }

    /// Re-pair to existing directories without carrying the old baseline or approvals
    /// over to a potentially unrelated repository. Historical journals are retained.
    pub fn rebind_pair(
        &self,
        selector: &str,
        private: &Path,
        git: &Path,
        yes: bool,
    ) -> Result<serde_json::Value> {
        use sync::coordination::Coordinator;
        let (private, git) = paths::validate_pair_roots(private, git, self.store.root())?;
        let review = |state: &model::State| -> Result<Pair> {
            let old = state.pair(selector)?;
            if old.private_root == private && old.git_root == git {
                return Err(Error::invalid("No Pair roots changed"));
            }
            if state
                .pairs
                .iter()
                .any(|p| p.id != old.id && pair_overlaps(p, &private, &git))
            {
                return Err(Error::blocked(
                    "New roots overlap another paired project or Git target",
                ));
            }
            Ok(old.clone())
        };
        let preview = |old: &Pair| {
            serde_json::json!({"applied":false,"previousPair":old,
            "privateRoot":private,"gitRoot":git,"freshBaselineRequired":true,"bindingsCarriedOver":false,"projectFilesChanged":false})
        };
        if !yes {
            if Coordinator::peek()?.is_some() {
                return Err(Error::new(
                    ErrorCode::RecoveryRequired,
                    "Recover the pending operation before changing Pair roots",
                ));
            }
            return Ok(preview(&review(&self.store.load()?)?));
        }
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        coordinator.check_roots(&private, &git, self.store.root())?;
        self.store.transaction(|state| {
            let old = review(state)?;
            let pair = state.pairs.iter_mut().find(|p| p.id == old.id).expect("resolved pair");
            let now = timestamp();
            pair.id = new_id();
            pair.version = 1;
            pair.created_at = now.clone();
            pair.updated_at = now;
            pair.private_root = private.clone();
            pair.git_root = git.clone();
            Ok(serde_json::json!({"applied":true,"previousPair":old,"pair":pair,"freshBaselineRequired":true,"bindingsCarriedOver":false,"projectFilesChanged":false}))
        })
    }

    pub fn remove_pair(&self, selector: &str) -> Result<Pair> {
        self.store.transaction(|state| {
            let pair = state.pair(selector)?.clone();
            state.pairs.retain(|p| p.id != pair.id);
            Ok(pair)
        })
    }

    pub fn set_pair_profile(&self, selector: &str, profile: &str) -> Result<Pair> {
        self.store.transaction(|state| {
            let profile_id = state.profile(profile)?.id.clone();
            let id = state.pair(selector)?.id.clone();
            let pair = state
                .pairs
                .iter_mut()
                .find(|p| p.id == id)
                .expect("resolved pair");
            pair.profile_id = profile_id;
            bump(&mut pair.version)?;
            pair.updated_at = timestamp();
            Ok(pair.clone())
        })
    }

    pub fn add_profile(&self, name: &str, rules: Rules) -> Result<Profile> {
        validate_name(name)?;
        Policy::new(&rules)?;
        self.store.transaction(|state| {
            if state.profiles.iter().any(|p| p.name == name) {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "Profile name already exists",
                ));
            }
            let now = timestamp();
            let profile = Profile {
                id: new_id(),
                name: name.into(),
                version: 1,
                rules,
                created_at: now.clone(),
                updated_at: now,
            };
            state.profiles.push(profile.clone());
            Ok(profile)
        })
    }

    /// Replaces rules explicitly; no hidden additive semantics.
    pub fn update_profile(&self, selector: &str, rules: Rules) -> Result<Profile> {
        Policy::new(&rules)?;
        self.store.transaction(|state| {
            let id = state.profile(selector)?.id.clone();
            if id == DEFAULT_PROFILE {
                return Err(Error::blocked(
                    "The built-in default profile is immutable; create a named profile",
                ));
            }
            let profile = state
                .profiles
                .iter_mut()
                .find(|p| p.id == id)
                .expect("resolved profile");
            profile.rules = rules;
            bump(&mut profile.version)?;
            profile.updated_at = timestamp();
            Ok(profile.clone())
        })
    }

    pub fn remove_profile(&self, selector: &str) -> Result<Profile> {
        self.store.transaction(|state| {
            let profile = state.profile(selector)?.clone();
            if profile.id == DEFAULT_PROFILE
                || state.pairs.iter().any(|p| p.profile_id == profile.id)
            {
                return Err(Error::blocked(
                    "Cannot remove the default profile or a profile referenced by a pair",
                ));
            }
            state.profiles.retain(|p| p.id != profile.id);
            Ok(profile)
        })
    }

    pub fn health(&self, selector: Option<&str>) -> Result<Vec<PairHealth>> {
        let state = self.store.load()?;
        let pairs = match selector {
            Some(value) => vec![state.pair(value)?.clone()],
            None => state.pairs,
        };
        Ok(pairs
            .into_iter()
            .map(|pair| {
                let validation = paths::validate_pair_roots(
                    &pair.private_root,
                    &pair.git_root,
                    self.store.root(),
                );
                PairHealth {
                    pair,
                    healthy: validation.is_ok(),
                    error: validation.err(),
                }
            })
            .collect())
    }

    pub fn doctor(&self) -> serde_json::Value {
        let git = process::git_probe(None, &["--version"]);
        let state = self.store.load();
        let pairs = if state.is_ok() {
            self.health(None).ok()
        } else {
            None
        };
        serde_json::json!({
            "stateDirectory": self.store.root(),
            "stateExists": self.store.exists(),
            "healthy": git.is_ok() && state.is_ok() && pairs.as_ref().is_some_and(|items| items.iter().all(|p| p.healthy)),
            "checks": [
                {"id":"git", "ok":git.is_ok(), "version":git.as_ref().ok(), "error":git.as_ref().err()},
                {"id":"state", "ok":state.is_ok(), "error":state.as_ref().err()}
            ],
            "pairs":pairs,
            "onboarding": {
                "localSetupReady": git.is_ok() && cfg!(target_os = "linux"),
                "githubPrivatePublishReady": false,
                "missingGitAction": if git.is_ok() { None } else { Some("Install a trusted Git runtime; current vr does not bundle Git") },
                "githubAction": "Create and verify a private GitHub repository using an independently authenticated client; vr cannot create it yet",
                "guiWriteIntegrationReady": false
            },
            "networkChecked":false,
            "credentialsChecked":false
        })
    }
}

fn bump(version: &mut u64) -> Result<()> {
    *version = version
        .checked_add(1)
        .ok_or_else(|| Error::new(ErrorCode::InvalidState, "Version overflow"))?;
    Ok(())
}
