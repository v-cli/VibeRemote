use super::{
    identity::{persistent, roots, Identity, Match, ROOTS},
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

pub(super) struct BaselineCheck {
    pub mismatches: Vec<(&'static str, &'static str)>,
    pub migration_candidate: bool,
    pub legacy_device_changed: bool,
}

pub(super) fn check_baseline(
    baseline: &Baseline,
    profile: &Profile,
    git: &GitIdentity,
    observed: &[Identity; 3],
) -> BaselineCheck {
    let mut mismatches = Vec::new();
    if baseline.branch != git.branch_key() {
        mismatches.push(("branch", "branch_changed"));
    }
    if &baseline.profile != profile {
        mismatches.push(("profile", "profile_changed"));
    }
    let mut eligible = mismatches.is_empty();
    let mut migration_needed = false;
    let mut legacy_device_changed = false;
    if let Some(recorded) = &baseline.root_identities {
        for ((field, root), old) in ROOTS.into_iter().zip(observed).zip(recorded) {
            match root.compare(old) {
                Match::Current => (),
                Match::Legacy { device_changed } => {
                    migration_needed = true;
                    legacy_device_changed |= device_changed;
                    mismatches.push((
                        field,
                        if device_changed {
                            "legacy_device_changed"
                        } else {
                            "legacy_identity_format"
                        },
                    ));
                }
                Match::Changed(reason) => {
                    eligible = false;
                    mismatches.push((field, reason));
                }
            }
        }
    } else {
        eligible = false;
        mismatches.push(("roots", "legacy_identities_missing"));
    }
    BaselineCheck {
        mismatches,
        migration_candidate: eligible && migration_needed,
        legacy_device_changed,
    }
}

impl BaselineCheck {
    pub fn error(&self) -> Error {
        let changes = self
            .mismatches
            .iter()
            .map(|(field, reason)| format!("{field}: {reason}"))
            .collect::<Vec<_>>()
            .join(", ");
        let next = if self.migration_candidate {
            "Verify the original roots and preview `vr sync baseline-migrate <pair>`; do not reset by default"
        } else {
            "Review both roots, branch and profile before considering a reset or rebind"
        };
        let code = if self.migration_candidate {
            ErrorCode::BaselineMigrationRequired
        } else {
            ErrorCode::BaselineResetRequired
        };
        let mut error = Error::new(code, format!("Baseline mismatch ({changes}). {next}"));
        error.details = Some(Box::new(serde_json::json!({
            "mismatches": self.mismatches.iter().map(|(field,reason)| serde_json::json!({"field":field,"reason":reason})).collect::<Vec<_>>(),
            "migrationCandidate": self.migration_candidate,
        })));
        error
    }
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
    let observed = roots(&pair)?;
    let git = git_identity(&pair.git_root)?;
    let baseline_before = load_baseline(store, &pair.id)?;
    if let Some(baseline) = &baseline_before {
        let check = check_baseline(baseline, &profile, &git, &observed);
        if !check.mismatches.is_empty() {
            return Err(check.error());
        }
    }
    let (private_snapshot, git_snapshot, scope) = scan_pair(&pair, &profile)?;
    if git_identity(&pair.git_root)? != git
        || roots(&pair)? != observed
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
        root_identities: Some(persistent(&observed)),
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
        || git_identity(git_root)? != plan.git
    {
        return Err(stale());
    }
    if let Some(recorded) = &plan.baseline_after.root_identities {
        // Legacy pending journals remain recoverable when their original
        // runtime device and object identities still match exactly.
        if roots(&plan.pair)?.iter().zip(recorded).any(|(root, old)| {
            !matches!(
                root.compare(old),
                Match::Current
                    | Match::Legacy {
                        device_changed: false
                    }
            )
        }) {
            return Err(stale());
        }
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
        root_identities: Some(persistent(&roots(pair)?)),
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
