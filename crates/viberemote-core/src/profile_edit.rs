//! Compare-and-apply for a narrowly scoped profile edit. The receipt detects
//! stale reviews; it is not a credential or a substitute for confirmation.
use crate::error::{Error, ErrorCode, Result};
use crate::model::{new_id, timestamp, validate_name, Profile, Rules, State, DEFAULT_PROFILE};
use crate::{bump, policy::Policy, Service};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename_all = "kebab-case")]
pub enum ExcludeTarget {
    CurrentPair {
        #[serde(rename = "profileName")]
        profile_name: String,
    },
    SharedProfile,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairReference {
    id: String,
    name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludePreview {
    pair_id: String,
    profile: Profile,
    proposed_rules: Rules,
    referenced_by: Vec<PairReference>,
    changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<ExcludeTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_token: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludeApplied {
    pair_id: String,
    profile: Profile,
    affected_pair_ids: Vec<String>,
    project_files_changed: bool,
}

impl Service {
    pub fn preview_exclude(
        &self,
        pair: &str,
        exclude: &str,
        target: Option<ExcludeTarget>,
    ) -> Result<ExcludePreview> {
        let state = self.store.load()?;
        let pair = state.pair(pair)?;
        let profile = state.profile(&pair.profile_id)?;
        let (proposed_rules, changed) = proposed_rules(profile, exclude)?;
        let review_token = match &target {
            Some(target) => {
                validate_target(&state, profile, target)?;
                changed
                    .then(|| review_token(self.store.root(), &state, &pair.id, exclude, target))
                    .transpose()?
            }
            None => None,
        };
        Ok(ExcludePreview {
            pair_id: pair.id.clone(),
            profile: profile.clone(),
            proposed_rules,
            referenced_by: state
                .pairs
                .iter()
                .filter(|p| p.profile_id == profile.id)
                .map(|p| PairReference {
                    id: p.id.clone(),
                    name: p.name.clone(),
                })
                .collect(),
            changed,
            target,
            review_token,
        })
    }

    pub fn apply_exclude(
        &self,
        pair: &str,
        exclude: &str,
        target: &ExcludeTarget,
        expected_review: &str,
    ) -> Result<ExcludeApplied> {
        if expected_review.len() != 64 || !expected_review.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::invalid(
                "Expected a review token from a scoped exclude preview",
            ));
        }
        // The Store lock covers the snapshot check and both changes in the
        // current-pair case. No new profile survives a failed rebind.
        self.store.transaction(|state| {
            let stale = || {
                Error::new(
                    ErrorCode::PlanStale,
                    "Profile review changed; preview again before applying",
                )
            };
            let pair = state.pair(pair).map_err(|_| stale())?;
            let pair_id = pair.id.clone();
            if review_token(self.store.root(), state, &pair_id, exclude, target)? != expected_review
            {
                return Err(stale());
            }
            let profile = state.profile(&pair.profile_id)?;
            validate_target(state, profile, target)?;
            let (rules, changed) = proposed_rules(profile, exclude)?;
            if !changed {
                return Err(Error::invalid("This exclude rule is already present"));
            }
            let profile_id = profile.id.clone();
            let now = timestamp();
            let (profile, affected_pair_ids) = match target {
                ExcludeTarget::CurrentPair { profile_name } => {
                    let profile = Profile {
                        id: new_id(),
                        name: profile_name.clone(),
                        version: 1,
                        rules,
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    };
                    let selected = state
                        .pairs
                        .iter_mut()
                        .find(|p| p.id == pair_id)
                        .expect("resolved pair");
                    bump(&mut selected.version)?;
                    selected.profile_id = profile.id.clone();
                    selected.updated_at = now;
                    state.profiles.push(profile.clone());
                    (profile, vec![pair_id.clone()])
                }
                ExcludeTarget::SharedProfile => {
                    let profile = state
                        .profiles
                        .iter_mut()
                        .find(|p| p.id == profile_id)
                        .expect("resolved profile");
                    bump(&mut profile.version)?;
                    profile.rules = rules;
                    profile.updated_at = now;
                    let affected = state
                        .pairs
                        .iter()
                        .filter(|p| p.profile_id == profile_id)
                        .map(|p| p.id.clone())
                        .collect();
                    (profile.clone(), affected)
                }
            };
            Ok(ExcludeApplied {
                pair_id,
                profile,
                affected_pair_ids,
                project_files_changed: false,
            })
        })
    }
}

fn proposed_rules(profile: &Profile, exclude: &str) -> Result<(Rules, bool)> {
    // Policy accepts one optional trailing slash; do not rewrite old rules.
    fn trim_slash(rule: &str) -> &str {
        rule.strip_suffix('/').unwrap_or(rule)
    }
    let mut rules = profile.rules.clone();
    let changed = !rules
        .exclude
        .iter()
        .any(|rule| trim_slash(rule) == trim_slash(exclude));
    if changed {
        rules.exclude.push(exclude.to_owned());
    }
    Policy::new(&rules)?;
    Ok((rules, changed))
}

fn validate_target(state: &State, profile: &Profile, target: &ExcludeTarget) -> Result<()> {
    match target {
        ExcludeTarget::CurrentPair { profile_name } => {
            validate_name(profile_name)?;
            if state.profiles.iter().any(|p| p.name == *profile_name) {
                return Err(Error::new(
                    ErrorCode::AlreadyExists,
                    "A profile with that name already exists",
                ));
            }
        }
        ExcludeTarget::SharedProfile if profile.id == DEFAULT_PROFILE => {
            return Err(Error::blocked("The built-in default profile is immutable; choose current-pair with a new profile name"));
        }
        ExcludeTarget::SharedProfile => {}
    }
    Ok(())
}

fn review_token(
    root: &Path,
    state: &State,
    pair_id: &str,
    exclude: &str,
    target: &ExcludeTarget,
) -> Result<String> {
    let mut hash = blake3::Hasher::new_derive_key("viberemote profile exclude review v1");
    let root = root.as_os_str().as_encoded_bytes();
    hash.update(&(root.len() as u64).to_le_bytes());
    hash.update(root);
    // The entire state (including revision) deliberately makes even unrelated
    // state edits invalidate a review, and catches replacement at the same revision.
    let snapshot = serde_json::to_vec(&(state, pair_id, exclude, target))
        .map_err(|_| Error::new(ErrorCode::InvalidState, "Could not encode profile review"))?;
    hash.update(&snapshot);
    Ok(hash.finalize().to_hex().to_string())
}
