//! Conservative single-writer domain: serializes all sync roots under the same HOME,
//! even when invocations use different VR state directories. A durable pending marker
//! survives process death and prevents another Pair from bypassing recovery.
use super::io::*;
use crate::{
    error::{Error, ErrorCode, Result},
    paths,
    store::Store,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pending {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub state_directory: PathBuf,
    pub operation_id: String,
    pub private_root: PathBuf,
    pub git_root: PathBuf,
}

pub struct Coordinator {
    pub root: PathBuf,
    _lock: File,
}
impl Coordinator {
    pub(crate) fn location() -> Result<PathBuf> {
        if !super::FILE_SYNC_SUPPORTED {
            return Err(Error::new(
                ErrorCode::FeatureUnavailable,
                "File sync is enabled only on Linux and Windows",
            ));
        }
        // Windows known-folder APIs need not honor USERPROFILE/HOME overrides.
        // Only Windows test-hook builds may isolate the coordinator this way.
        #[cfg(all(windows, feature = "test-hooks"))]
        let test_home = std::env::var_os("VR_TEST_HOME").map(PathBuf::from);
        #[cfg(not(all(windows, feature = "test-hooks")))]
        let test_home: Option<PathBuf> = None;
        let home = test_home.or_else(dirs::home_dir).ok_or_else(|| {
            Error::invalid("A user home directory is required for the shared sync coordinator")
        })?;
        paths::canonical_location(&home.join(".local/state/viberemote-sync"))
    }
    pub fn peek() -> Result<Option<Pending>> {
        Self::read_pending(&Self::location()?)
    }
    pub fn acquire(owner: &Store) -> Result<Self> {
        let root = Self::location()?;
        // Check before creating coordination metadata: HOME itself may have been configured
        // as a Private root using an external --state-dir in an older version.
        let state = owner.load()?;
        if paths::overlaps(owner.root(), &root)
            || state.pairs.iter().any(|p| {
                paths::overlaps(&p.private_root, &root) || paths::overlaps(&p.git_root, &root)
            })
        {
            return Err(Error::blocked(
                "Projects and state must not overlap the shared sync coordination directory",
            ));
        }
        directory(&root)?;
        let store = Store::new(&root)?;
        let lock = store.lock()?;
        sync_dir(root.parent().expect("parent"))?;
        Ok(Self { root, _lock: lock })
    }
    pub fn pending(&self) -> Result<Option<Pending>> {
        Self::read_pending(&self.root)
    }
    fn read_pending(root: &Path) -> Result<Option<Pending>> {
        let value: Option<Pending> = read_json(&root.join("pending.json"))?;
        if let Some(p) = &value {
            validate_id(&p.operation_id)?;
            if p.kind.as_deref().is_some_and(|kind| kind != "git")
                || p.schema_version != 1
                || !p.state_directory.is_absolute()
                || !p.private_root.is_absolute()
                || !p.git_root.is_absolute()
            {
                return Err(Error::new(
                    ErrorCode::InvalidState,
                    "Invalid coordinator pending record",
                ));
            }
        }
        Ok(value)
    }
    pub fn require_clear(&self) -> Result<()> {
        if self.pending()?.is_some() {
            return Err(recovery());
        }
        Ok(())
    }
    pub fn check_roots(&self, private: &Path, git: &Path, state: &Path) -> Result<()> {
        if paths::overlaps(private, &self.root)
            || paths::overlaps(git, &self.root)
            || paths::overlaps(state, &self.root)
        {
            return Err(Error::blocked(
                "Projects and state must not overlap the shared sync coordination directory",
            ));
        }
        Ok(())
    }
    pub fn publish(&self, pending: &Pending) -> Result<()> {
        save_json(&self.root.join("pending.json"), pending)
    }
    pub fn clear(&self) -> Result<()> {
        remove(&self.root.join("pending.json"))
    }
}
