use super::{
    coordination::{Coordinator, Pending},
    io::*,
    plan, scan,
    types::*,
};
use crate::{
    error::{Error, ErrorCode, Result},
    store::Store,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn plan_path(store: &Store, id: &str) -> Result<PathBuf> {
    validate_id(id)?;
    Ok(store.root().join("plans").join(format!("{id}.json")))
}
pub fn operation_dir(store: &Store, id: &str) -> Result<PathBuf> {
    validate_id(id)?;
    Ok(store.root().join("operations").join(id))
}
pub fn load_plan(store: &Store, id: &str) -> Result<Plan> {
    let plan: Plan = read_json(&plan_path(store, id)?)?
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Saved plan not found"))?;
    if plan.schema_version != 1 || plan.id != id {
        return Err(Error::new(
            ErrorCode::InvalidState,
            "Plan identity/schema mismatch",
        ));
    }
    Ok(plan)
}
fn directories(plan: &Plan) -> Vec<(Side, String)> {
    let (left, right) = plan::expected_snapshots(plan);
    let mut dirs: Vec<_> = left
        .directories
        .difference(&plan.private_snapshot.directories)
        .map(|s| (Side::Private, s.clone()))
        .chain(
            right
                .directories
                .difference(&plan.git_snapshot.directories)
                .map(|s| (Side::Git, s.clone())),
        )
        .collect();
    dirs.sort_by(|a, b| {
        a.1.matches('/')
            .count()
            .cmp(&b.1.matches('/').count())
            .then(a.1.cmp(&b.1))
    });
    dirs
}
fn outcome(journal: &Journal, already_completed: bool) -> Outcome {
    Outcome {
        operation_id: journal.plan.id.clone(),
        phase: journal.phase,
        copied: if journal.phase == Phase::Committed {
            journal.plan.operations.len()
        } else {
            0
        },
        already_completed,
        backup_retained: true,
    }
}
fn pending(store: &Store, plan: &Plan) -> Pending {
    Pending {
        kind: None,
        schema_version: 1,
        state_directory: store.root().to_path_buf(),
        operation_id: plan.id.clone(),
        private_root: plan.pair.private_root.clone(),
        git_root: plan.pair.git_root.clone(),
    }
}

pub fn inspect(store: &Store, id: &str) -> Result<Journal> {
    let path = operation_dir(store, id)?.join("journal.json");
    let journal: Journal = read_json(&path)?
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Operation journal not found"))?;
    if journal.schema_version != 1
        || journal.plan != load_plan(store, id)?
        || journal.started > journal.plan.operations.len()
        || journal.created_directories != directories(&journal.plan)
    {
        return Err(Error::new(
            ErrorCode::InvalidState,
            "Journal integrity validation failed",
        ));
    }
    Ok(journal)
}

pub fn apply(
    store: &Store,
    coordinator: &Coordinator,
    id: &str,
    expected_review: Option<&str>,
) -> Result<Outcome> {
    coordinator.require_clear()?;
    let saved = load_plan(store, id)?;
    if let Some(expected) = expected_review {
        if saved.review_token()? != expected {
            return Err(stale());
        }
    }
    coordinator.check_roots(&saved.pair.private_root, &saved.pair.git_root, store.root())?;
    let dir = operation_dir(store, id)?;
    if read_json::<Journal>(&dir.join("journal.json"))?.is_some() {
        let journal = inspect(store, id)?;
        return if journal.phase == Phase::Committed {
            Ok(outcome(&journal, true))
        } else {
            Err(recovery())
        };
    }
    let current = plan::build(
        store,
        &saved.pair.id,
        saved.direction,
        saved.id.clone(),
        saved.created_at.clone(),
    )?;
    if current != saved {
        return Err(stale());
    }
    if !saved.conflicts.is_empty() {
        return Err(Error::new(ErrorCode::SyncConflict, "Plan contains conflicts or blocked deletions; no files were changed. Resolve files manually and generate a new plan"));
    }
    directory(&dir)?;
    // All payloads/undo images are durable BEFORE publishing write intent.
    for (i, op) in saved.operations.iter().enumerate() {
        let source = safe_path(side_root(&saved.pair, op.source), &op.path)?;
        let target = safe_path(side_root(&saved.pair, op.target()), &op.path)?;
        match fs::symlink_metadata(temp_path(&target, id, i)) {
            Ok(_) => {
                return Err(Error::blocked(
                    "Reserved operation temporary already exists; nothing was written to projects",
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io("Inspect planned temporary path", &e)),
        }
        stage(&source, &dir.join(format!("{i}.after")), &op.after)?;
        if let Some(before) = &op.before {
            let target = safe_path(side_root(&saved.pair, op.target()), &op.path)?;
            stage(&target, &dir.join(format!("{i}.before")), before)?;
        }
    }
    failpoint("staged");
    if plan::build(
        store,
        &saved.pair.id,
        saved.direction,
        saved.id.clone(),
        saved.created_at.clone(),
    )? != saved
    {
        return Err(stale());
    }
    let mut journal = Journal {
        schema_version: 1,
        created_directories: directories(&saved),
        plan: saved,
        phase: Phase::Applying,
        started: 0,
    };
    save_json(&dir.join("journal.json"), &journal)?;
    coordinator.publish(&pending(store, &journal.plan))?;
    failpoint("prepared");
    match apply_active(store, coordinator, &dir, &mut journal) {
        Ok(()) => Ok(outcome(&journal, false)),
        Err(error) => Err(Error::new(ErrorCode::RecoveryRequired,
            format!("Sync stopped ({:?}); files or baseline may already have changed. Recovery evidence is retained. Run `sync pending` and `sync recover {} --rollback --yes` with the owning --state-dir", error.code, id))),
    }
}

fn apply_active(
    store: &Store,
    coordinator: &Coordinator,
    dir: &Path,
    journal: &mut Journal,
) -> Result<()> {
    for (side, relative) in &journal.created_directories {
        let path = safe_path(side_root(&journal.plan.pair, *side), relative)?;
        fs::create_dir(&path).map_err(|e| Error::io("Create planned directory", &e))?;
        sync_dir(path.parent().expect("parent"))?;
    }
    failpoint("directories");
    for i in 0..journal.plan.operations.len() {
        let op = &journal.plan.operations[i];
        plan::validate_roots(&journal.plan, store)?;
        let source = safe_path(side_root(&journal.plan.pair, op.source), &op.path)?;
        let target = safe_path(side_root(&journal.plan.pair, op.target()), &op.path)?;
        if fingerprint(&source)?.as_ref() != Some(&op.after) || fingerprint(&target)? != op.before {
            return Err(stale());
        }
        // Durable intent precedes temp creation and rename; recovery handles either side of rename.
        journal.started = i + 1;
        save_json(&dir.join("journal.json"), journal)?;
        failpoint(&format!("intent:{i}"));
        install(
            &dir.join(format!("{i}.after")),
            &target,
            &op.after,
            op.before.as_ref(),
            &temp_path(&target, &journal.plan.id, i),
        )?;
        failpoint(&format!("written:{i}"));
    }
    let plan = &journal.plan;
    plan::validate_roots(plan, store)?;
    let (left, right, _) = scan::scan_pair(&plan.pair, &plan.profile)?;
    if (left, right) != plan::expected_snapshots(plan) {
        return Err(stale());
    }
    if plan::load_baseline(store, &plan.pair.id)? != plan.baseline_before {
        return Err(stale());
    }
    failpoint("verified");
    save_json(
        &plan::baseline_path(store, &plan.pair.id)?,
        &plan.baseline_after,
    )?;
    failpoint("baseline");
    journal.phase = Phase::Committed;
    save_json(&dir.join("journal.json"), journal)?;
    failpoint("committed");
    coordinator.clear()
}

fn temp_path(target: &Path, id: &str, index: usize) -> PathBuf {
    target
        .parent()
        .expect("parent")
        .join(format!(".viberemote-{id}-{index}.tmp"))
}

fn install(
    payload: &Path,
    target: &Path,
    after: &Fingerprint,
    before: Option<&Fingerprint>,
    temp: &Path,
) -> Result<()> {
    // Temp is same-directory for atomic rename across arbitrary state/project mount points.
    stage(payload, temp, after)?;
    failpoint("temporary");
    if fingerprint(target)?.as_ref() != before {
        return Err(stale());
    }
    fs::rename(temp, target).map_err(|e| Error::io("Publish managed file", &e))?;
    sync_dir(target.parent().expect("parent"))
}

pub fn recover(store: &Store, coordinator: &Coordinator, id: &str) -> Result<Outcome> {
    let mut journal = inspect(store, id)?;
    let expected_pending = pending(store, &journal.plan);
    coordinator.check_roots(
        &journal.plan.pair.private_root,
        &journal.plan.pair.git_root,
        store.root(),
    )?;
    if let Some(active) = coordinator.pending()? {
        if active != expected_pending {
            return Err(recovery());
        }
    }
    if journal.phase != Phase::Applying {
        if coordinator.pending()?.is_some() {
            let baseline = plan::load_baseline(store, &journal.plan.pair.id)?;
            let expected = if journal.phase == Phase::Committed {
                Some(journal.plan.baseline_after.clone())
            } else {
                journal.plan.baseline_before.clone()
            };
            if baseline != expected {
                return Err(conflict());
            }
            coordinator.clear()?;
        }
        return Ok(outcome(&journal, true));
    }
    let plan = &journal.plan;
    plan::validate_roots(plan, store).map_err(|_| conflict())?;
    let baseline = plan::load_baseline(store, &plan.pair.id)?;
    if baseline != plan.baseline_before && baseline.as_ref() != Some(&plan.baseline_after) {
        return Err(conflict());
    }
    let dir = operation_dir(store, id)?;
    // Validate ALL undo images and all started targets before the first rollback write.
    for (i, op) in plan.operations.iter().take(journal.started).enumerate() {
        let target = safe_path(side_root(&plan.pair, op.target()), &op.path)?;
        let current = fingerprint(&target)?;
        if current != op.before && current.as_ref() != Some(&op.after) {
            return Err(conflict());
        }
        if let Some(before) = &op.before {
            if fingerprint(&dir.join(format!("{i}.before")))?.as_ref() != Some(before) {
                return Err(conflict());
            }
        }
        // This exact reserved name was checked absent before publishing intent.
        // A killed copy can leave partial bytes; only this owned ordinary file may be cleaned.
        let temp = temp_path(&target, id, i);
        crate::paths::check_no_links(&temp)?;
        crate::store::check_regular_file(&temp)?;
    }
    coordinator.publish(&expected_pending)?;
    for (i, op) in plan
        .operations
        .iter()
        .take(journal.started)
        .enumerate()
        .rev()
    {
        let target = safe_path(side_root(&plan.pair, op.target()), &op.path)?;
        let current = fingerprint(&target)?;
        if current != op.before && current.as_ref() != Some(&op.after) {
            return Err(conflict());
        }
        let temp = temp_path(&target, id, i);
        remove(&temp)?;
        if current != op.before {
            if let Some(before) = &op.before {
                install(
                    &dir.join(format!("{i}.before")),
                    &target,
                    before,
                    Some(&op.after),
                    &temp,
                )?;
            } else {
                remove(&target)?;
            }
        }
        failpoint(&format!("rollback:{i}"));
    }
    for (side, relative) in journal.created_directories.iter().rev() {
        let path = safe_path(side_root(&plan.pair, *side), relative)?;
        match fs::remove_dir(&path) {
            Ok(()) => sync_dir(path.parent().expect("parent"))?,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(e) => return Err(Error::io("Remove empty created directory", &e)),
        }
    }
    let base_path = plan::baseline_path(store, &plan.pair.id)?;
    if let Some(before) = &plan.baseline_before {
        save_json(&base_path, before)?;
    } else {
        remove(&base_path)?;
    }
    failpoint("rollback-baseline");
    journal.phase = Phase::RolledBack;
    save_json(&dir.join("journal.json"), &journal)?;
    coordinator.clear()?;
    Ok(outcome(&journal, false))
}
