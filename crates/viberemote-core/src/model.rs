use crate::error::{Error, ErrorCode, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};
use uuid::Uuid;

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_PROFILE: &str = "default";

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn timestamp() -> String {
    Utc::now().to_rfc3339()
}

/// Names are selectors only; never join them to a filesystem path.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 80
        || name.starts_with('-')
        || name
            .chars()
            .any(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        || matches!(name, "." | "..")
        || Uuid::parse_str(name).is_ok()
    {
        return Err(Error::invalid(
            "Name must be 1–80 bytes of letters, digits, '-', '_' or '.', not a UUID or path",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pair {
    pub id: String,
    pub name: String,
    pub private_root: PathBuf,
    pub git_root: PathBuf,
    pub profile_id: String,
    pub version: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rules {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub preserve: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub version: u64,
    pub rules: Rules,
    pub created_at: String,
    pub updated_at: String,
}

impl Profile {
    pub fn default_profile() -> Self {
        Self {
            id: DEFAULT_PROFILE.into(),
            name: DEFAULT_PROFILE.into(),
            version: 1,
            rules: Rules::default(),
            created_at: "1970-01-01T00:00:00Z".into(),
            updated_at: "1970-01-01T00:00:00Z".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct State {
    pub schema_version: u32,
    pub revision: u64,
    pub pairs: Vec<Pair>,
    pub profiles: Vec<Profile>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            pairs: vec![],
            profiles: vec![Profile::default_profile()],
        }
    }
}

impl State {
    pub fn pair(&self, selector: &str) -> Result<&Pair> {
        self.pairs
            .iter()
            .find(|p| p.id == selector || p.name == selector)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "Pair not found"))
    }

    pub fn profile(&self, selector: &str) -> Result<&Profile> {
        self.profiles
            .iter()
            .find(|p| p.id == selector || p.name == selector)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "Profile not found"))
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(Error::new(
                ErrorCode::UnsupportedSchema,
                "Unsupported state schema; use a compatible CLI or explicit migration",
            ));
        }
        let invalid = || {
            Error::new(
                ErrorCode::InvalidState,
                "State integrity validation failed; do not overwrite it",
            )
        };
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for profile in &self.profiles {
            if (profile.id != DEFAULT_PROFILE && Uuid::parse_str(&profile.id).is_err())
                || !ids.insert(profile.id.clone())
                || !names.insert(profile.name.clone())
                || validate_name(&profile.name).is_err()
                || profile.version == 0
            {
                return Err(invalid());
            }
            crate::policy::Policy::new(&profile.rules).map_err(|_| invalid())?;
        }
        if self.profile(DEFAULT_PROFILE).ok() != Some(&Profile::default_profile()) {
            return Err(invalid());
        }
        names.clear();
        for pair in &self.pairs {
            if Uuid::parse_str(&pair.id).is_err()
                || !ids.insert(pair.id.clone())
                || !names.insert(pair.name.clone())
                || validate_name(&pair.name).is_err()
                || pair.version == 0
                || !self.profiles.iter().any(|p| p.id == pair.profile_id)
                || !pair.private_root.is_absolute()
                || !pair.git_root.is_absolute()
                || crate::paths::overlaps(&pair.private_root, &pair.git_root)
            {
                return Err(invalid());
            }
            for path in [&pair.private_root, &pair.git_root] {
                if path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(invalid());
                }
            }
        }
        for (i, left) in self.pairs.iter().enumerate() {
            for right in &self.pairs[i + 1..] {
                if pair_overlaps(left, &right.private_root, &right.git_root) {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

pub fn pair_overlaps(existing: &Pair, private: &std::path::Path, git: &std::path::Path) -> bool {
    use crate::paths::overlaps;
    overlaps(&existing.git_root, git)
        || overlaps(&existing.private_root, git)
        || overlaps(&existing.git_root, private)
        || (existing.private_root != private && overlaps(&existing.private_root, private))
}
