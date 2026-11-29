//! Saved-plan inventory. Only the requested page is deserialized; pruning never deletes operations.
use crate::{
    error::{Error, ErrorCode, Result},
    paths, store,
    sync::{coordination::Coordinator, io},
    Service,
};
use serde_json::{json, Value};
use std::{fs, path::Path};

#[derive(Clone, Copy)]
pub enum Kind {
    Sync,
    Git,
}
impl Kind {
    fn dirs(self) -> (&'static str, &'static str) {
        match self {
            Self::Sync => ("plans", "operations"),
            Self::Git => ("git-plans", "git-operations"),
        }
    }
    fn require_supported(self) -> Result<()> {
        match self {
            Self::Git => crate::git::require_supported(),
            Self::Sync if !crate::sync::FILE_SYNC_SUPPORTED => Err(Error::new(
                ErrorCode::FeatureUnavailable,
                "File sync is unavailable on this platform",
            )),
            _ => Ok(()),
        }
    }
}

fn walk_files(dir: &Path, mut visit: impl FnMut(&Path, u64) -> Result<()>) -> Result<()> {
    paths::check_no_links(dir)?;
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("Inspect history directory", &e)),
        Ok(meta) if !meta.is_dir() => return Err(Error::blocked("Invalid history directory")),
        _ => {}
    }
    for entry in walkdir::WalkDir::new(dir).min_depth(1).follow_links(false) {
        let entry = entry.map_err(|_| Error::blocked("Cannot inspect history"))?;
        paths::check_no_links(entry.path())?;
        if entry.file_type().is_dir() {
            continue;
        }
        store::check_regular_file(entry.path())?;
        let size = entry
            .metadata()
            .map_err(|_| Error::blocked("Cannot measure history file"))?
            .len();
        visit(entry.path(), size)?;
    }
    Ok(())
}

impl Service {
    /// Compatibility shortcuts for callers interested only in the first page.
    pub fn sync_plans(&self) -> Result<Vec<Value>> {
        self.first_page(Kind::Sync)
    }
    pub fn git_plans(&self) -> Result<Vec<Value>> {
        self.first_page(Kind::Git)
    }
    fn first_page(&self, kind: Kind) -> Result<Vec<Value>> {
        let mut page = self.plan_history(kind, 0, 100, false)?;
        Ok(std::mem::take(
            page["plans"].as_array_mut().expect("plan history array"),
        ))
    }
    pub fn plan_history(
        &self,
        kind: Kind,
        offset: usize,
        limit: usize,
        usage: bool,
    ) -> Result<Value> {
        kind.require_supported()?;
        if !(1..=100).contains(&limit) {
            return Err(Error::invalid("Page size must be 1..100"));
        }
        let (plans, ops) = kind.dirs();
        let dir = self.store.root().join(plans);
        let mut files = Vec::new();
        let mut bytes = 0u64;
        for id in io::saved_plan_ids(&dir)? {
            let path = dir.join(format!("{id}.json"));
            store::check_regular_file(&path)?;
            let meta =
                fs::symlink_metadata(path).map_err(|e| Error::io("Inspect saved plan", &e))?;
            let modified = meta
                .modified()
                .map_err(|e| Error::io("Read plan timestamp", &e))?;
            files.push((modified, id));
            bytes = bytes.saturating_add(meta.len());
        }
        files.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = files.len();
        let rows = files
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, id)| match kind {
                Kind::Sync => self.sync_plan_summary(&id),
                Kind::Git => self.git_plan_summary(&id),
            })
            .collect::<Result<Vec<_>>>()?;
        let end = offset.saturating_add(rows.len());
        let mut result = json!({"plans":rows,"total":total,"offset":offset,"nextOffset":(end<total).then_some(end),"savedPlanBytes":bytes});
        if usage {
            let mut size = 0u64;
            walk_files(&self.store.root().join(ops), |_, n| {
                size = size.saturating_add(n);
                Ok(())
            })?;
            result["operationBytes"] = json!(size);
        }
        Ok(result)
    }

    /// Only exact, unapplied plan IDs. Never prune operation directories, baselines, or receipts.
    pub fn prune_plan(&self, kind: Kind, id: &str, yes: bool) -> Result<Value> {
        kind.require_supported()?;
        io::validate_id(id)?;
        let inspect = || -> Result<Value> {
            let (plans, ops) = kind.dirs();
            let summary = match kind {
                Kind::Sync => self.sync_plan_summary(id)?,
                Kind::Git => self.git_plan_summary(id)?,
            };
            let op = self.store.root().join(ops).join(id);
            paths::check_no_links(&op)?;
            match fs::symlink_metadata(&op) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io("Inspect plan evidence", &e)),
                Ok(_) => {
                    return Err(Error::blocked(
                        "Operation evidence exists; this plan must be retained",
                    ))
                }
            }
            // Normally the journal already protects a verified fetch. Also handle a missing journal conservatively.
            if matches!(kind, Kind::Git) {
                walk_files(&self.store.root().join("git-verified-fetches"), |p, _| {
                    if io::read_json::<String>(p)?.as_deref() == Some(id) {
                        return Err(Error::blocked(
                            "Verified fetch receipt references this plan",
                        ));
                    }
                    Ok(())
                })?;
            }
            if yes {
                io::remove(&self.store.root().join(plans).join(format!("{id}.json")))?;
            }
            Ok(json!({"plan":summary,"removed":yes,"preview":!yes}))
        };
        if !yes {
            if Coordinator::peek()?.is_some() {
                return Err(io::recovery());
            }
            return inspect();
        }
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        inspect()
    }
}
