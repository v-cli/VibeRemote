use super::{
    io::*,
    scan::{git_identity, scan_pair},
    types::*,
};
use crate::{
    error::{Error, ErrorCode, Result},
    model::{Pair, Profile},
    paths,
    store::Store,
};
use std::collections::{BTreeMap, BTreeSet};

pub fn baseline_path(store: &Store, pair: &str) -> Result<std::path::PathBuf> {
    validate_id(pair)?;
    Ok(store.root().join("baselines").join(format!("{pair}.json")))
}

pub fn load_baseline(store: &Store, pair: &str) -> Result<Option<Baseline>> {
    let base: Option<Baseline> = read_json(&baseline_path(store, pair)?)?;
    if let Some(base) = &base {
        if base.schema_version != 1 || base.pair_id != pair || base.generation == 0 {
            return Err(Error::new(
                ErrorCode::InvalidState,
                "Invalid baseline identity/schema",
            ));
        }
        for name in base.entries.keys() {
            crate::policy::validate_relative(name)?;
        }
    }
    Ok(base)
}

fn identities(pair: &Pair) -> Result<[String; 3]> {
    fn directory_id(path: &std::path::Path) -> Result<String> {
        let id = root_identity(path)?;
        // Inodes can be reused after deletion. Add creation time where the filesystem
        // exposes it; mtime/ctime would invalidate on ordinary directory edits.
        let meta = std::fs::metadata(path).map_err(|e| Error::io("Inspect baseline root", &e))?;
        Ok(
            match meta
                .created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            {
                Some(t) => format!("{id}@{}", t.as_nanos()),
                None => id,
            },
        )
    }
    Ok([
        directory_id(&pair.private_root)?,
        directory_id(&pair.git_root)?,
        directory_id(&pair.git_root.join(".git"))?,
    ])
}

pub fn build(
    store: &Store,
    selector: &str,
    direction: Direction,
    id: String,
    created_at: String,
) -> Result<Plan> {
    let state = store.load()?;
    let pair = state.pair(selector)?.clone();
    let profile = state.profile(&pair.profile_id)?.clone();
    paths::validate_pair_roots(&pair.private_root, &pair.git_root, store.root())?;
    let roots = identities(&pair)?;
    let git = git_identity(&pair.git_root)?;
    let baseline_before = load_baseline(store, &pair.id)?;
    if baseline_before.as_ref().is_some_and(|b| {
        b.root_identities.as_ref() != Some(&roots)
            || b.branch != git.branch_key()
            || b.profile != profile
    }) {
        return Err(Error::new(ErrorCode::BaselineResetRequired, "Baseline root identities are missing or changed, or branch/profile changed. Review both roots before explicitly resetting the baseline or rebinding the Pair"));
    }
    let (private_snapshot, git_snapshot, scope) = scan_pair(&pair, &profile)?;
    if git_identity(&pair.git_root)? != git
        || identities(&pair)? != roots
        || private_snapshot.root_identity != root_identity(&pair.private_root)?
        || git_snapshot.root_identity != root_identity(&pair.git_root)?
    {
        return Err(stale());
    }
    let before = baseline_before
        .as_ref()
        .map(|b| b.entries.clone())
        .unwrap_or_default();
    let names: BTreeSet<_> = private_snapshot
        .files
        .keys()
        .chain(git_snapshot.files.keys())
        .chain(before.keys())
        .cloned()
        .collect();
    let mut entries = before.clone();
    let mut operations = Vec::new();
    let mut conflicts = Vec::new();
    let mut deferred = Vec::new();
    for name in names {
        if !scope.allowed(&name, false)? {
            continue;
        }
        let p = private_snapshot.files.get(&name);
        let g = git_snapshot.files.get(&name);
        let b = before.get(&name);
        match classify(p, g, b) {
            Decision::Equal => {
                if let Some(value) = p {
                    entries.insert(name, value.clone());
                } else {
                    entries.remove(&name);
                }
            }
            Decision::Conflict(reason) => conflicts.push(Issue {
                path: name,
                reason: reason.into(),
            }),
            Decision::Copy(source) => {
                let permitted = direction == Direction::Bidirectional
                    || (source == Side::Private && direction == Direction::PrivateToGit)
                    || (source == Side::Git && direction == Direction::GitToPrivate);
                if !permitted {
                    deferred.push(Issue {
                        path: name,
                        reason: "change_outside_requested_direction".into(),
                    });
                    continue;
                }
                let (after, target) = if source == Side::Private {
                    (p, g)
                } else {
                    (g, p)
                };
                let after = after.expect("copy requires source").clone();
                // Catch an excluded/non-included file occupying a required parent before saving a plan.
                let target_root = if source == Side::Private {
                    &pair.git_root
                } else {
                    &pair.private_root
                };
                let _ = safe_path(target_root, &name)?;
                entries.insert(name.clone(), after.clone());
                operations.push(Operation {
                    path: name,
                    source,
                    before: target.cloned(),
                    after,
                });
            }
        }
    }
    let generation = baseline_before
        .as_ref()
        .map_or(0, |b| b.generation)
        .checked_add(1)
        .ok_or_else(|| Error::new(ErrorCode::InvalidState, "Baseline generation exhausted"))?;
    let baseline_after = Baseline {
        schema_version: 1,
        pair_id: pair.id.clone(),
        profile: profile.clone(),
        branch: git.branch_key(),
        root_identities: Some(roots),
        generation,
        entries,
        operation_id: id.clone(),
    };
    Ok(Plan {
        schema_version: 1,
        id,
        created_at,
        pair,
        profile,
        direction,
        git,
        private_snapshot,
        git_snapshot,
        baseline_before,
        baseline_after,
        operations,
        conflicts,
        deferred,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Equal,
    Copy(Side),
    Conflict(&'static str),
}
fn classify(p: Option<&Fingerprint>, g: Option<&Fingerprint>, b: Option<&Fingerprint>) -> Decision {
    if p == g {
        return Decision::Equal;
    }
    match (p, g, b) {
        (Some(_), None, None) => Decision::Copy(Side::Private),
        (None, Some(_), None) => Decision::Copy(Side::Git),
        (Some(_), Some(_), None) => Decision::Conflict("initial_conflict"),
        (Some(p), Some(g), Some(b)) if p == b && g != b => Decision::Copy(Side::Git),
        (Some(p), Some(g), Some(b)) if g == b && p != b => Decision::Copy(Side::Private),
        (None, Some(g), Some(b)) if g == b => Decision::Conflict("deletion_disabled"),
        (Some(p), None, Some(b)) if p == b => Decision::Conflict("deletion_disabled"),
        (None, Some(_), Some(_)) | (Some(_), None, Some(_)) => {
            Decision::Conflict("delete_modify_conflict")
        }
        _ => Decision::Conflict("both_modified"),
    }
}

pub fn expected_snapshots(plan: &Plan) -> (Snapshot, Snapshot) {
    let mut left = plan.private_snapshot.clone();
    let mut right = plan.git_snapshot.clone();
    for op in &plan.operations {
        let snapshot = if op.target() == Side::Private {
            &mut left
        } else {
            &mut right
        };
        snapshot.files.insert(op.path.clone(), op.after.clone());
        let mut path = std::path::Path::new(&op.path).parent();
        while let Some(parent) = path {
            if parent.as_os_str().is_empty() {
                break;
            }
            snapshot
                .directories
                .insert(parent.to_str().expect("validated UTF-8").to_owned());
            path = parent.parent();
        }
    }
    (left, right)
}

pub fn validate_roots(plan: &Plan, store: &Store) -> Result<()> {
    let Pair {
        private_root,
        git_root,
        ..
    } = &plan.pair;
    paths::validate_pair_roots(private_root, git_root, store.root())?;
    if root_identity(private_root)? != plan.private_snapshot.root_identity
        || root_identity(git_root)? != plan.git_snapshot.root_identity
        || plan
            .baseline_after
            .root_identities
            .as_ref()
            .is_some_and(|r| identities(&plan.pair).as_ref().ok() != Some(r))
        || git_identity(git_root)? != plan.git
    {
        return Err(stale());
    }
    Ok(())
}

pub fn reset(store: &Store, selector: &str) -> Result<Baseline> {
    let state = store.load()?;
    let pair = state.pair(selector)?;
    let profile: Profile = state.profile(&pair.profile_id)?.clone();
    paths::validate_pair_roots(&pair.private_root, &pair.git_root, store.root())?;
    let previous = load_baseline(store, &pair.id)?;
    let baseline = Baseline {
        schema_version: 1,
        pair_id: pair.id.clone(),
        profile,
        branch: git_identity(&pair.git_root)?.branch_key(),
        root_identities: Some(identities(pair)?),
        generation: previous
            .map_or(0, |b| b.generation)
            .checked_add(1)
            .ok_or_else(|| Error::invalid("Generation overflow"))?,
        entries: BTreeMap::new(),
        operation_id: crate::model::new_id(),
    };
    save_json(&baseline_path(store, &pair.id)?, &baseline)?;
    Ok(baseline)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn f(hash: &str) -> Fingerprint {
        Fingerprint {
            hash: hash.into(),
            size: 1,
            mode: 0o644,
        }
    }
    #[test]
    fn complete_three_way_presence_and_content_matrix() {
        let b = f("base");
        let p = f("private");
        let g = f("git");
        let cases = [
            (None, None, None, Decision::Equal),
            (None, None, Some(&b), Decision::Equal),
            (Some(&p), Some(&p), None, Decision::Equal),
            (Some(&p), Some(&p), Some(&b), Decision::Equal),
            (Some(&b), Some(&b), Some(&b), Decision::Equal),
            (Some(&p), None, None, Decision::Copy(Side::Private)),
            (None, Some(&g), None, Decision::Copy(Side::Git)),
            (
                Some(&p),
                Some(&g),
                None,
                Decision::Conflict("initial_conflict"),
            ),
            (Some(&p), Some(&b), Some(&b), Decision::Copy(Side::Private)),
            (Some(&b), Some(&g), Some(&b), Decision::Copy(Side::Git)),
            (
                Some(&p),
                Some(&g),
                Some(&b),
                Decision::Conflict("both_modified"),
            ),
            (
                None,
                Some(&b),
                Some(&b),
                Decision::Conflict("deletion_disabled"),
            ),
            (
                Some(&b),
                None,
                Some(&b),
                Decision::Conflict("deletion_disabled"),
            ),
            (
                None,
                Some(&g),
                Some(&b),
                Decision::Conflict("delete_modify_conflict"),
            ),
            (
                Some(&p),
                None,
                Some(&b),
                Decision::Conflict("delete_modify_conflict"),
            ),
        ];
        for (p, g, b, expected) in cases {
            assert_eq!(classify(p, g, b), expected);
        }
    }
}
