use crate::{
    error::{Error, ErrorCode, Result},
    model::{State, SCHEMA_VERSION},
    paths,
};
use fs2::FileExt;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

pub fn legacy_home() -> Result<PathBuf> {
    match env::var_os("VIBE_HOME") {
        Some(value) if !value.is_empty() => paths::absolute(Path::new(&value)),
        Some(_) => Err(Error::invalid("VIBE_HOME must not be empty")),
        None => dirs::home_dir()
            .map(|p| p.join(".v-cli"))
            .ok_or_else(|| Error::invalid("Home directory unavailable; specify --state-dir")),
    }
}

impl Store {
    pub fn resolve(explicit: Option<&Path>) -> Result<Self> {
        let root = if let Some(value) = explicit {
            value.to_path_buf()
        } else if let Some(value) = env::var_os("VIBEREMOTE_HOME") {
            if value.is_empty() {
                return Err(Error::invalid("VIBEREMOTE_HOME must not be empty"));
            }
            PathBuf::from(value)
        } else {
            legacy_home()?.join("vr")
        };
        Self::new(&root)
    }

    pub fn new(root: &Path) -> Result<Self> {
        let root = paths::absolute(root)?;
        paths::check_no_links(&root)?;
        if root.exists() && !root.is_dir() {
            return Err(Error::invalid("State path is not a directory"));
        }
        let root = paths::canonical_location(&root)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn exists(&self) -> bool {
        self.root.join("state.json").exists()
    }

    /// Reading a fresh store does not create a directory, lock or default file.
    pub fn load(&self) -> Result<State> {
        paths::check_no_links(&self.root)?;
        let path = self.root.join("state.json");
        check_regular_file(&path)?;
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
            Err(e) => return Err(Error::io("Read state", &e)),
        };
        let bytes = read_bounded(&mut file, MAX_STATE_BYTES)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
            Error::new(
                ErrorCode::InvalidState,
                "State is not valid JSON; repair from a backup, never overwrite it",
            )
        })?;
        if value.get("schemaVersion").and_then(|v| v.as_u64()) != Some(SCHEMA_VERSION as u64) {
            return Err(Error::new(
                ErrorCode::UnsupportedSchema,
                "Unsupported state schema; explicit migration is required",
            ));
        }
        let state: State = serde_json::from_value(value).map_err(|_| {
            Error::new(
                ErrorCode::InvalidState,
                "State fields are invalid or unknown; use a compatible CLI",
            )
        })?;
        state.validate()?;
        self.validate_location(&state)?;
        Ok(state)
    }

    fn validate_location(&self, state: &State) -> Result<()> {
        for pair in &state.pairs {
            if paths::overlaps(&pair.private_root, &self.root)
                || paths::overlaps(&pair.git_root, &self.root)
            {
                return Err(Error::new(
                    ErrorCode::InvalidState,
                    "State directory overlaps a stored project root",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn lock(&self) -> Result<File> {
        paths::check_no_links(&self.root)?;
        create_private_directory(&self.root)?;
        let lock_path = self.root.join("state.lock");
        check_regular_file(&lock_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options
            .open(lock_path)
            .map_err(|e| Error::io("Open state lock", &e))?;
        lock.try_lock_exclusive().map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                Error::new(
                    ErrorCode::StateBusy,
                    "Another VibeRemote process is updating state; retry later",
                )
            } else {
                Error::io("Lock state", &e)
            }
        })?;
        Ok(lock)
    }

    pub fn transaction<T>(&self, update: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let lock = self.lock()?;
        // File close releases the lock on all success/error paths and after a process exit.
        let mut state = self.load()?;
        let value = update(&mut state)?;
        state.revision = state
            .revision
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorCode::InvalidState, "State revision overflow"))?;
        state.validate()?;
        self.validate_location(&state)?;
        let bytes = serde_json::to_vec_pretty(&state)
            .map_err(|_| Error::new(ErrorCode::InvalidState, "Could not encode state"))?;
        if bytes.len() as u64 + 1 > MAX_STATE_BYTES {
            return Err(Error::new(
                ErrorCode::InvalidState,
                "State exceeds the supported size limit",
            ));
        }
        atomic_write(&self.root, "state.json", &bytes)?;
        drop(lock);
        Ok(value)
    }
}

pub fn read_bounded(reader: &mut impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io("Read file", &e))?;
    if bytes.len() as u64 > limit {
        return Err(Error::new(
            ErrorCode::InvalidState,
            "Input file exceeds its size limit",
        ));
    }
    Ok(bytes)
}

pub(crate) fn check_regular_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if paths::is_link_like(&meta) || !meta.is_file() {
                return Err(Error::blocked(
                    "State files must be ordinary files, not links or special files",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return Err(Error::blocked("Hard-linked state files are not supported"));
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("Inspect state file", &e)),
    }
}

pub(crate) fn create_private_directory(root: &Path) -> Result<()> {
    paths::check_no_links(root)?;
    #[cfg(unix)]
    let missing = {
        let mut missing = Vec::new();
        let mut current = root;
        while !current.exists() {
            missing.push(current.to_path_buf());
            current = current
                .parent()
                .ok_or_else(|| Error::invalid("Directory has no existing ancestor"))?;
        }
        missing
    };
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options
        .create(root)
        .map_err(|e| Error::io("Create state directory", &e))?;
    paths::check_no_links(root)?;
    // A durable file is insufficient if one of its newly-created ancestor entries
    // can disappear after power loss. This applies to the state root as well as journals.
    #[cfg(unix)]
    for path in missing {
        for directory in [Some(path.as_path()), path.parent()].into_iter().flatten() {
            File::open(directory)
                .and_then(|f| f.sync_all())
                .map_err(|e| Error::io("Flush new state directory hierarchy", &e))?;
        }
    }
    Ok(())
}

pub(crate) fn atomic_write(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(root)
        .map_err(|e| Error::io("Create state staging file", &e))?;
    temp.write_all(bytes)
        .map_err(|e| Error::io("Write state staging file", &e))?;
    temp.write_all(b"\n")
        .map_err(|e| Error::io("Finish state staging file", &e))?;
    temp.as_file()
        .sync_all()
        .map_err(|e| Error::io("Flush state staging file", &e))?;
    check_regular_file(&root.join(name))?;
    temp.persist(root.join(name))
        .map_err(|e| Error::io("Publish state", &e.error))?;
    #[cfg(unix)]
    File::open(root)
        .and_then(|f| f.sync_all())
        .map_err(|e| Error::io("Flush state directory (state may already be published)", &e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{new_id, timestamp, Profile, Rules};

    #[test]
    fn reads_are_side_effect_free_and_failed_transaction_preserves_state() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(&temp.path().join("new")).unwrap();
        assert_eq!(store.load().unwrap().revision, 0);
        assert!(!store.root().exists());
        store.transaction(|_| Ok(())).unwrap();
        let before = fs::read(store.root().join("state.json")).unwrap();
        let result: Result<()> = store.transaction(|s| {
            s.pairs.clear();
            Err(Error::invalid("abort"))
        });
        assert!(result.is_err());
        assert_eq!(before, fs::read(store.root().join("state.json")).unwrap());
    }

    #[test]
    fn unknown_schema_and_fields_are_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path()).unwrap();
        for bytes in [
            br#"{"schemaVersion":999}"#.as_slice(),
            br#"{"schemaVersion":1,"revision":0,"pairs":[],"profiles":[],"future":true}"#,
        ] {
            fs::write(temp.path().join("state.json"), bytes).unwrap();
            assert!(store.transaction(|_| Ok(())).is_err());
            assert_eq!(fs::read(temp.path().join("state.json")).unwrap(), bytes);
        }
    }

    #[test]
    fn lock_contention_is_reported_without_lost_updates() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path()).unwrap();
        let lock = File::create(temp.path().join("state.lock")).unwrap();
        lock.lock_exclusive().unwrap();
        assert_eq!(
            store.transaction(|_| Ok(())).unwrap_err().code,
            ErrorCode::StateBusy
        );
        drop(lock);
        store
            .transaction(|state| {
                state.profiles.push(Profile {
                    id: new_id(),
                    name: "test".into(),
                    version: 1,
                    rules: Rules::default(),
                    created_at: timestamp(),
                    updated_at: timestamp(),
                });
                Ok(())
            })
            .unwrap();
        assert_eq!(store.load().unwrap().profiles.len(), 2);
    }

    #[test]
    fn orphan_staging_files_and_stale_lock_contents_do_not_change_authority() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path()).unwrap();
        store.transaction(|_| Ok(())).unwrap();
        fs::write(temp.path().join(".tmp-orphan"), b"partial state bytes").unwrap();
        fs::write(temp.path().join("state.lock"), b"stale process metadata").unwrap();
        assert_eq!(store.load().unwrap().revision, 1);
        store.transaction(|_| Ok(())).unwrap();
        assert_eq!(store.load().unwrap().revision, 2);
    }

    #[cfg(unix)]
    #[test]
    fn hard_linked_state_is_not_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path()).unwrap();
        store.transaction(|_| Ok(())).unwrap();
        fs::hard_link(
            temp.path().join("state.json"),
            temp.path().join("alias.json"),
        )
        .unwrap();
        let before = fs::read(temp.path().join("state.json")).unwrap();
        assert_eq!(
            store.transaction(|_| Ok(())).unwrap_err().code,
            ErrorCode::SecurityBlocked
        );
        assert_eq!(fs::read(temp.path().join("state.json")).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn state_links_are_refused_and_permissions_are_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(&temp.path().join("store")).unwrap();
        store.transaction(|_| Ok(())).unwrap();
        assert_eq!(
            fs::metadata(store.root()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.root().join("state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        fs::rename(
            store.root().join("state.json"),
            temp.path().join("real.json"),
        )
        .unwrap();
        symlink(
            temp.path().join("real.json"),
            store.root().join("state.json"),
        )
        .unwrap();
        assert_eq!(store.load().unwrap_err().code, ErrorCode::SecurityBlocked);
    }
}
