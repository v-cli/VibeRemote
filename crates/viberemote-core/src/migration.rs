//! Read-only legacy inventory. Never execute or print hook bodies or remote URLs.
use crate::{
    error::{Error, ErrorCode, Result},
    paths,
    store::{legacy_home, read_bounded},
};
use serde::Serialize;
use std::{
    fs::{self, File},
    path::Path,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyInventory {
    pub legacy_home: std::path::PathBuf,
    pub config_exists: bool,
    pub config_valid: bool,
    pub project_count: usize,
    pub snapshot_hook_candidates: usize,
    pub shadow_repositories_present: bool,
    pub sync_logs_present: bool,
    pub automatic_migration_supported: bool,
    pub actions: Vec<&'static str>,
}

pub fn inspect(home: Option<&Path>) -> Result<LegacyInventory> {
    let home = match home {
        Some(path) => paths::absolute(path)?,
        None => legacy_home()?,
    };
    paths::check_no_links(&home)?;
    let config = home.join("config.toml");
    let mut config_exists = false;
    let mut config_valid = true;
    let mut project_count = 0;
    let mut snapshot_hook_candidates = 0;
    match fs::symlink_metadata(&config) {
        Ok(meta) => {
            config_exists = true;
            if paths::is_link_like(&meta) || !meta.is_file() {
                return Err(Error::blocked(
                    "Legacy config must be a regular non-linked file",
                ));
            }
            let mut file = File::open(config).map_err(|e| Error::io("Read legacy config", &e))?;
            let bytes = read_bounded(&mut file, 4 * 1024 * 1024)?;
            let value = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| toml::from_str::<toml::Value>(s).ok());
            if let Some(value) = value {
                project_count = value
                    .get("vr")
                    .and_then(|v| v.get("projects"))
                    .and_then(|v| v.as_table())
                    .map_or(0, |v| v.len());
                if let Some(hooks) = value.get("hooks").and_then(|v| v.as_table()) {
                    for event in ["after-save", "after-restore"] {
                        if let Some(commands) = hooks.get(event).and_then(|v| v.as_array()) {
                            snapshot_hook_candidates += commands
                                .iter()
                                .filter_map(|v| v.as_str())
                                .filter(|cmd| {
                                    let words = cmd.split_whitespace().collect::<Vec<_>>();
                                    words.windows(2).any(|p| {
                                        let executable = p[0].trim_matches(['\'', '"']);
                                        let name = executable
                                            .rsplit(['/', '\\'])
                                            .next()
                                            .unwrap_or(executable);
                                        matches!(
                                            name,
                                            "vr" | "viberemote" | "vr.exe" | "viberemote.exe"
                                        ) && matches!(p[1], "push" | "pull" | "watch")
                                    })
                                })
                                .count();
                        }
                    }
                }
            } else {
                config_valid = false;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io("Inspect legacy config", &e)),
    }
    let exists = |name: &str| -> Result<bool> {
        match fs::symlink_metadata(home.join(name)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(Error::new(
                ErrorCode::IoError,
                "Could not inspect legacy storage",
            )),
        }
    };
    Ok(LegacyInventory {
        config_exists, config_valid, project_count, snapshot_hook_candidates,
        shadow_repositories_present: exists("git-sync")?, sync_logs_present: exists("sync-log")?,
        legacy_home: home, automatic_migration_supported: false,
        actions: vec![
            "Review old vr/viberemote snapshot hooks manually; no hooks were changed",
            "Keep old shadow repositories and remote history until independently backed up",
            "Create explicit Private/Git pairs; old project names are insufficient to infer paths",
            "VibeHub database import requires the later GUI migration; do not copy old baselines blindly",
            "Hook detection is advisory, not a shell parser; custom wrappers and storage paths require manual review",
        ],
    })
}
