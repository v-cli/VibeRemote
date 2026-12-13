//! Controlled local sync on Linux and Windows, with deletion disabled.

mod apply;
pub(crate) mod coordination;
mod identity;
pub(crate) mod io;
mod migration;
mod plan;
pub(crate) mod scan;
pub(crate) mod types;
use crate::{error::Result, model, Service};
use coordination::Coordinator;
pub use coordination::Pending;
pub use types::{Baseline, Direction, Journal, Outcome, Phase, Plan};

/// Whether this build exposes the local file-sync workflow.
pub const FILE_SYNC_SUPPORTED: bool = cfg!(any(target_os = "linux", windows));

impl Service {
    /// Saves review metadata only; --preview callers can request no saved plan.
    pub fn sync_plan(&self, pair: &str, direction: Direction, save: bool) -> Result<Plan> {
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        // Resolve pair before creating any state files on an unknown selector.
        let state = self.store.load()?;
        let selected = state.pair(pair)?;
        coordinator.check_roots(
            &selected.private_root,
            &selected.git_root,
            self.store.root(),
        )?;
        let _lock = self.store.lock()?;
        let plan = plan::build(
            &self.store,
            pair,
            direction,
            model::new_id(),
            model::timestamp(),
        )?;
        if save {
            io::save_json(&apply::plan_path(&self.store, &plan.id)?, &plan)?;
        }
        Ok(plan)
    }
    pub fn sync_show(&self, id: &str) -> Result<Plan> {
        apply::load_plan(&self.store, id)
    }
    pub(crate) fn sync_plan_summary(&self, id: &str) -> Result<serde_json::Value> {
        let plan = self.sync_show(id)?;
        Ok(serde_json::json!({
            "id": plan.id, "createdAt": plan.created_at,
            "pairId": plan.pair.id, "pairName": plan.pair.name,
            "direction": plan.direction,
            "operations": plan.operations.len(), "conflicts": plan.conflicts.len(),
            "deferred": plan.deferred.len()
        }))
    }
    pub fn sync_apply(&self, id: &str) -> Result<Outcome> {
        self.sync_apply_reviewed(id, None)
    }
    pub fn sync_apply_reviewed(&self, id: &str, expected_review: Option<&str>) -> Result<Outcome> {
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        apply::apply(&self.store, &coordinator, id, expected_review)
    }
    pub fn sync_pending(&self) -> Result<Option<Pending>> {
        Coordinator::peek()
    }
    pub fn sync_inspect(&self, id: &str) -> Result<Journal> {
        apply::inspect(&self.store, id)
    }
    pub fn sync_recover(&self, id: &str) -> Result<Outcome> {
        let coordinator = Coordinator::acquire(&self.store)?;
        let _lock = self.store.lock()?;
        apply::recover(&self.store, &coordinator, id)
    }
    pub fn sync_migrate_baseline(
        &self,
        selector: &str,
        review_token: Option<&str>,
    ) -> Result<serde_json::Value> {
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let _lock = self.store.lock()?;
        let state = self.store.load()?;
        let pair = state.pair(selector)?;
        coordinator.check_roots(&pair.private_root, &pair.git_root, self.store.root())?;
        migration::migrate(&self.store, pair, review_token)
    }
    pub fn sync_reset_baseline(&self, selector: &str) -> Result<Baseline> {
        let coordinator = Coordinator::acquire(&self.store)?;
        coordinator.require_clear()?;
        let state = self.store.load()?;
        let pair = state.pair(selector)?;
        coordinator.check_roots(&pair.private_root, &pair.git_root, self.store.root())?;
        let _lock = self.store.lock()?;
        plan::reset(&self.store, selector)
    }
}
