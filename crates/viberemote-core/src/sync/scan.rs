use super::{io::*, types::*};
use crate::{
    error::{Error, ErrorCode, Result},
    model::{Pair, Profile},
    policy::{Disposition, Policy},
    process::git_probe,
};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;

const ENTRY_LIMIT: usize = 20_000;
type IgnoreMatchers = Vec<(PathBuf, String, Gitignore)>;
type IgnoreInventory = (BTreeMap<String, String>, IgnoreMatchers);
pub struct Scope {
    policy: Policy,
    ignores: IgnoreMatchers,
}
impl Scope {
    pub fn allowed(&self, relative: &str, directory: bool) -> Result<bool> {
        Ok(self.decision(relative, directory)?.0 == Disposition::Managed)
    }
    pub fn decision(&self, relative: &str, directory: bool) -> Result<(Disposition, &str)> {
        let disposition = self.policy.classify(relative)?;
        if matches!(
            relative.rsplit('/').next(),
            Some(".gitignore" | ".v-cli-ignore")
        ) {
            return Ok((Disposition::Preserved, "ignore-control-file"));
        }
        if disposition != Disposition::Managed
            && !(directory && disposition == Disposition::NotIncluded)
        {
            return Ok((disposition, "profile"));
        }
        for (root, source, ignore) in &self.ignores {
            let candidate = root.join(relative);
            if candidate.starts_with(ignore.path())
                && ignore
                    .matched_path_or_any_parents(&candidate, directory)
                    .is_ignore()
            {
                return Ok((Disposition::Excluded, source));
            }
        }
        Ok((Disposition::Managed, "profile"))
    }
}

pub fn git_identity(root: &Path) -> Result<GitIdentity> {
    fn optional(result: Result<String>) -> Result<Option<String>> {
        match result {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.code == ErrorCode::GitFailed => Ok(None),
            Err(e) => Err(e),
        }
    }
    Ok(GitIdentity {
        head: optional(git_probe(Some(root), &["rev-parse", "--verify", "HEAD"]))?,
        branch: optional(git_probe(Some(root), &["symbolic-ref", "-q", "HEAD"]))?,
        index: fingerprint(&root.join(".git/index"))?.map(|v| v.hash),
    })
}

fn portable(path: &str) -> Result<()> {
    crate::policy::validate_relative(path)?;
    for part in path.split('/') {
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        if part.ends_with(['.', ' '])
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.len() == 4
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(Error::blocked("Non-portable managed filename"));
        }
    }
    Ok(())
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    path.strip_prefix(root)
        .ok()
        .and_then(|p| p.to_str())
        .map(|value| {
            if cfg!(windows) {
                value.replace('\\', "/")
            } else {
                value.to_owned()
            }
        })
        .ok_or_else(|| Error::blocked("Non-UTF-8 or out-of-root path"))
}

fn ignore_files(root: &Path, policy: &Policy, side: &str) -> Result<IgnoreInventory> {
    let mut hashes = BTreeMap::new();
    let mut ignores = Vec::new();
    let mut walker = WalkDir::new(root).follow_links(false).into_iter();
    let mut count = 0;
    while let Some(entry) = walker.next() {
        let entry = entry.map_err(|_| Error::blocked("Cannot inspect ignore policy tree"))?;
        if entry.depth() == 0 {
            continue;
        }
        count += 1;
        if count > ENTRY_LIMIT {
            return Err(Error::blocked("Tree entry limit exceeded"));
        }
        let rel = relative(root, entry.path())?;
        let disposition = policy.classify(&rel)?;
        if !matches!(disposition, Disposition::Managed | Disposition::NotIncluded) {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        if entry.file_name() != ".gitignore" && entry.file_name() != ".v-cli-ignore" {
            continue;
        }
        let stamp = fingerprint(entry.path())?.ok_or_else(stale)?;
        if stamp.size > 1024 * 1024 {
            return Err(Error::blocked("Ignore file exceeds 1 MiB"));
        }
        let mut file =
            fs::File::open(entry.path()).map_err(|e| Error::io("Read ignore rules", &e))?;
        let bytes = crate::store::read_bounded(&mut file, 1024 * 1024)?;
        if blake3::hash(&bytes).to_hex().as_str() != stamp.hash {
            return Err(stale());
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| Error::blocked("Ignore files must be UTF-8"))?;
        let mut builder = GitignoreBuilder::new(entry.path().parent().expect("parent"));
        for line in text.lines() {
            builder
                .add_line(None, line)
                .map_err(|_| Error::invalid("Invalid ignore syntax"))?;
        }
        let matcher = builder
            .build()
            .map_err(|_| Error::invalid("Invalid ignore rules"))?;
        ignores.push((root.to_path_buf(), format!("{side}:{rel}"), matcher));
        hashes.insert(rel, stamp.hash);
    }
    Ok((hashes, ignores))
}

fn scan(root: &Path, scope: &Scope, ignore_files: BTreeMap<String, String>) -> Result<Snapshot> {
    let mut files = BTreeMap::new();
    let mut directories = BTreeSet::new();
    let mut walker = WalkDir::new(root).follow_links(false).into_iter();
    let mut count = 0;
    let mut size = 0;
    while let Some(entry) = walker.next() {
        let entry =
            entry.map_err(|_| Error::blocked("Managed tree could not be completely scanned"))?;
        if entry.depth() == 0 {
            continue;
        }
        count += 1;
        if count > ENTRY_LIMIT {
            return Err(Error::blocked("Tree entry limit exceeded"));
        }
        let rel = relative(root, entry.path())?;
        let is_dir = entry.file_type().is_dir();
        if !scope.allowed(&rel, is_dir)? {
            if is_dir {
                walker.skip_current_dir();
            }
            continue;
        }
        portable(&rel)?;
        if is_dir {
            directories.insert(rel);
        } else {
            let stamp = fingerprint(entry.path())?.ok_or_else(stale)?;
            size += stamp.size;
            if size > 512 * 1024 * 1024 {
                return Err(Error::blocked("Managed tree exceeds 512 MiB limit"));
            }
            files.insert(rel, stamp);
        }
    }
    Ok(Snapshot {
        root_identity: root_identity(root)?,
        files,
        directories,
        ignore_files,
    })
}

type RuleHashes = BTreeMap<String, String>;
pub fn pair_scope(pair: &Pair, profile: &Profile) -> Result<(Scope, RuleHashes, RuleHashes)> {
    let policy = Policy::new(&profile.rules)?;
    let (left, mut ignores) = ignore_files(&pair.private_root, &policy, "private")?;
    let (right, other) = ignore_files(&pair.git_root, &policy, "git")?;
    ignores.extend(other);
    Ok((Scope { policy, ignores }, left, right))
}

pub fn scan_pair(pair: &Pair, profile: &Profile) -> Result<(Snapshot, Snapshot, Scope)> {
    let (scope, left_rules, right_rules) = pair_scope(pair, profile)?;
    let left = scan(&pair.private_root, &scope, left_rules)?;
    let right = scan(&pair.git_root, &scope, right_rules)?;
    let mut names = BTreeMap::new();
    for name in left
        .files
        .keys()
        .chain(&left.directories)
        .chain(right.files.keys())
        .chain(&right.directories)
    {
        let folded: String = name.nfkc().flat_map(char::to_lowercase).collect();
        if let Some(previous) = names.insert(folded, name) {
            if previous != name {
                return Err(Error::blocked(
                    "Case/Unicode-normalization collision across project trees",
                ));
            }
        }
    }
    for name in left.files.keys() {
        if right.directories.contains(name) {
            return Err(Error::blocked("File/directory type conflict"));
        }
    }
    for name in right.files.keys() {
        if left.directories.contains(name) {
            return Err(Error::blocked("File/directory type conflict"));
        }
    }
    Ok((left, right, scope))
}
