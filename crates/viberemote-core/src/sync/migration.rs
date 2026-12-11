use super::{identity, io, plan, scan};
use crate::{
    error::{Error, ErrorCode, Result},
    model::{self, Pair},
    paths,
    store::Store,
};
use serde_json::{json, Value};

pub(super) fn migrate(store: &Store, pair: &Pair, apply: Option<&str>) -> Result<Value> {
    if apply.is_some_and(|token| token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Error::invalid(
            "Expected a review token from `sync baseline-migrate <pair>`",
        ));
    }
    let stale = || {
        Error::new(
            ErrorCode::PlanStale,
            "Baseline migration review changed; preview again",
        )
    };
    let state = store.load()?;
    let profile = state.profile(&pair.profile_id)?;
    paths::validate_pair_roots(&pair.private_root, &pair.git_root, store.root())?;
    let mut baseline = plan::load_baseline(store, &pair.id)?
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Pair has no baseline to migrate"))?;
    let git = scan::git_identity(&pair.git_root)?;
    let observed = identity::roots(pair)?;
    let check = plan::check_baseline(&baseline, profile, &git, &observed);
    let mut report = json!({
        "pairId": pair.id,
        "privateRoot": pair.private_root,
        "gitRoot": pair.git_root,
        "branch": baseline.branch,
        "profile": { "name": profile.name, "version": profile.version },
        "generation": baseline.generation,
        "preservedEntries": baseline.entries.len(),
        "projectFilesChanged": false,
        "applied": false,
    });
    if check.mismatches.is_empty() {
        if apply.is_some() {
            return Err(stale());
        }
        report["status"] = json!("alreadyCurrent");
        return Ok(report);
    }
    if !check.migration_candidate {
        return Err(check.error());
    }

    let mut anchors = Vec::new();
    if check.legacy_device_changed && !baseline.entries.is_empty() {
        let (private, git_files, _) = scan::scan_pair(pair, profile)?;
        anchors.extend(baseline.entries.iter().filter_map(|(name, saved)| {
            (private.files.get(name) == Some(saved) && git_files.files.get(name) == Some(saved))
                .then_some(name)
        }));
        if anchors.is_empty() {
            let mut error = Error::new(ErrorCode::BaselineResetRequired,
                "Legacy device number changed and no managed file still matches the recorded baseline on both sides. Cannot safely preserve the old baseline; review both roots before considering a reset");
            error.details = Some(Box::new(
                json!({"reason":"no_common_baseline_evidence","migrationCandidate":false}),
            ));
            return Err(error);
        }
    }
    if identity::roots(pair)? != observed || scan::git_identity(&pair.git_root)? != git {
        return Err(stale());
    }
    // Bind the approval to the state location, full baseline and pair, observed
    // identities, Git snapshot, and the corroborating files (if required).
    let review = serde_json::to_vec(&(store.root(), pair, &baseline, &observed, &git, &anchors))
        .map_err(|_| {
            Error::new(
                ErrorCode::InvalidState,
                "Cannot encode baseline migration review",
            )
        })?;
    let mut hash = blake3::Hasher::new_derive_key("viberemote sync baseline migration review v1");
    hash.update(&review);
    let token = hash.finalize().to_hex().to_string();
    report["legacyDeviceChanged"] = json!(check.legacy_device_changed);
    report["matchingBaselineFiles"] = json!(anchors.len());
    report["identityChanges"] = json!(check
        .mismatches
        .iter()
        .map(|(root, reason)| json!({"root":root,"reason":reason}))
        .collect::<Vec<_>>());
    if let Some(expected) = apply {
        if expected != token {
            return Err(stale());
        }
        baseline.root_identities = Some(identity::persistent(&observed));
        baseline.generation = baseline
            .generation
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorCode::InvalidState, "Baseline generation exhausted"))?;
        baseline.operation_id = model::new_id();
        io::save_json(&plan::baseline_path(store, &pair.id)?, &baseline)?;
        report["status"] = json!("migrated");
        report["generation"] = json!(baseline.generation);
        report["operationId"] = json!(baseline.operation_id);
        report["applied"] = json!(true);
    } else {
        report["status"] = json!("reviewRequired");
        report["reviewToken"] = json!(token);
        report["approval"] = json!("Confirm these are the original directories and subvolumes, not a clone or snapshot. Apply with `vr sync baseline-migrate <pair> --expected-review <reviewToken> --yes` to keep all common-file history.");
    }
    Ok(report)
}
