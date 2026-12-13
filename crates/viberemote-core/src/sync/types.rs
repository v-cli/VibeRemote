use crate::model::{Pair, Profile};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    PrivateToGit,
    GitToPrivate,
    Bidirectional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Private,
    Git,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Fingerprint {
    pub hash: String,
    pub size: u64,
    pub mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub root_identity: String,
    pub files: BTreeMap<String, Fingerprint>,
    pub directories: BTreeSet<String>,
    pub ignore_files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitIdentity {
    pub head: Option<String>,
    pub branch: Option<String>,
    pub index: Option<String>,
}
impl GitIdentity {
    pub fn branch_key(&self) -> String {
        self.branch
            .clone()
            .unwrap_or_else(|| format!("detached:{}", self.head.as_deref().unwrap_or("none")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Baseline {
    pub schema_version: u32,
    pub pair_id: String,
    pub profile: Profile,
    pub branch: String,
    /// Private root, Git worktree root, and .git directory, respectively.
    /// Btrfs uses a versioned persistent identity; old dev:inode identities
    /// require review. Missing identities are historical recovery evidence only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_identities: Option<[String; 3]>,
    pub generation: u64,
    pub entries: BTreeMap<String, Fingerprint>,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Operation {
    pub path: String,
    pub source: Side,
    pub before: Option<Fingerprint>,
    pub after: Fingerprint,
}
impl Operation {
    pub fn target(&self) -> Side {
        if self.source == Side::Private {
            Side::Git
        } else {
            Side::Private
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Issue {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plan {
    pub schema_version: u32,
    pub id: String,
    pub created_at: String,
    pub pair: Pair,
    pub profile: Profile,
    pub direction: Direction,
    pub git: GitIdentity,
    pub private_snapshot: Snapshot,
    pub git_snapshot: Snapshot,
    pub baseline_before: Option<Baseline>,
    pub baseline_after: Baseline,
    pub operations: Vec<Operation>,
    pub conflicts: Vec<Issue>,
    pub deferred: Vec<Issue>,
}

impl Plan {
    /// Binds the complete saved plan, not merely its ID, to a review.
    pub fn review_token(&self) -> crate::error::Result<String> {
        let bytes = serde_json::to_vec(self).map_err(|_| {
            crate::error::Error::new(
                crate::error::ErrorCode::InvalidState,
                "Could not encode sync review",
            )
        })?;
        let mut hash = blake3::Hasher::new_derive_key("viberemote saved sync plan review v1");
        hash.update(&bytes);
        Ok(hash.finalize().to_hex().to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Applying,
    Committed,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Journal {
    pub schema_version: u32,
    pub plan: Plan,
    pub phase: Phase,
    pub started: usize,
    pub created_directories: Vec<(Side, String)>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub operation_id: String,
    pub phase: Phase,
    pub copied: usize,
    pub already_completed: bool,
    pub backup_retained: bool,
}
