use super::types::*;
use crate::{
    error::{Error, ErrorCode, Result},
    paths,
    policy::validate_relative,
    store,
};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const FILE_LIMIT: u64 = 128 * 1024 * 1024;
pub const JSON_LIMIT: u64 = 32 * 1024 * 1024;

pub fn stale() -> Error {
    Error::new(ErrorCode::PlanStale, "Plan no longer matches roots, policy, baseline, Git identity or file content; generate a new plan")
}
pub fn recovery() -> Error {
    Error::new(ErrorCode::RecoveryRequired, "An unfinished sync may have changed files. Run `sync pending`, then inspect/recover its operation using the owning state directory")
}
pub fn conflict() -> Error {
    Error::new(ErrorCode::RecoveryConflict, "Recovery evidence or current files differ from recorded before/after states; no unverified content will be overwritten. Preserve artifacts and inspect manually")
}

pub fn validate_id(id: &str) -> Result<()> {
    if uuid::Uuid::parse_str(id).is_err() || id.len() != 36 {
        return Err(Error::invalid("Expected an operation/plan UUID"));
    }
    Ok(())
}

/// Enumerate UUID-named entries only; payloads are read separately for the requested page.
pub fn saved_plan_ids(directory: &Path) -> Result<Vec<String>> {
    paths::check_no_links(directory)?;
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io("List saved plans", &error)),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| Error::io("List saved plans", &error))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if validate_id(id).is_ok() {
            ids.push(id.to_owned());
        }
    }
    Ok(ids)
}

pub fn directory(path: &Path) -> Result<()> {
    // Shared storage helper persists every newly-created ancestor as well.
    store::create_private_directory(path)?;
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}
pub fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        crate::windows::sync_dir(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(|e| Error::io("Flush directory", &e))
    }
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    paths::check_no_links(path)?;
    store::check_regular_file(path)?;
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("Read sync metadata", &e)),
    };
    let bytes = store::read_bounded(&mut file, JSON_LIMIT)?;
    serde_json::from_slice(&bytes).map(Some).map_err(|_| {
        Error::new(
            ErrorCode::InvalidState,
            "Invalid or unsupported sync metadata; do not discard recovery evidence",
        )
    })
}

pub fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|_| Error::new(ErrorCode::InvalidState, "Cannot encode sync metadata"))?;
    if bytes.len() as u64 + 1 > JSON_LIMIT {
        return Err(Error::new(
            ErrorCode::InvalidState,
            "Sync metadata size limit exceeded",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Missing metadata parent"))?;
    directory(parent)?;
    store::atomic_write(
        parent,
        path.file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::invalid("Invalid metadata filename"))?,
        &bytes,
    )
}

pub fn remove(path: &Path) -> Result<()> {
    paths::check_no_links(path)?;
    store::check_regular_file(path)?;
    match fs::remove_file(path) {
        Ok(()) => sync_dir(path.parent().expect("parent")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("Remove recorded file", &e)),
    }
}

pub fn safe_path(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_relative(relative)?;
    let path = root.join(relative);
    paths::check_no_links(&path)?;
    Ok(path)
}

pub fn root_identity(root: &Path) -> Result<String> {
    paths::check_no_links(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(root).map_err(|e| Error::io("Inspect root identity", &e))?;
        Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        crate::windows::root_identity(root)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(Error::new(
            ErrorCode::FeatureUnavailable,
            "Directory identity is unavailable on this platform",
        ))
    }
}

fn mode(meta: &fs::Metadata) -> Result<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o7000 != 0 {
            return Err(Error::blocked("Special permission bits are not supported"));
        }
        Ok(meta.mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        Ok(if meta.permissions().readonly() {
            0o444
        } else {
            0o644
        })
    }
}

pub fn fingerprint(path: &Path) -> Result<Option<Fingerprint>> {
    paths::check_no_links(path)?;
    store::check_regular_file(path)?;
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("Open managed file", &e)),
    };
    #[cfg(target_os = "linux")]
    {
        use xattr::FileExt;
        if file
            .list_xattr()
            .map_err(|e| Error::io("Inspect extended attributes", &e))?
            .next()
            .is_some()
        {
            return Err(Error::blocked("Files with extended attributes/ACLs are unsupported; sync will not silently discard their metadata"));
        }
    }
    let before = file
        .metadata()
        .map_err(|e| Error::io("Inspect managed file", &e))?;
    #[cfg(windows)]
    if before.permissions().readonly() {
        return Err(Error::blocked(
            "Read-only files are unsupported by Windows sync; clear the attribute explicitly before planning",
        ));
    }
    if before.len() > FILE_LIMIT {
        return Err(Error::blocked("Managed file exceeds 128 MiB limit"));
    }
    let mut hash = blake3::Hasher::new();
    let mut buffer = [0; 64 * 1024];
    let mut size = 0;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| Error::io("Hash managed file", &e))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > FILE_LIMIT {
            return Err(Error::blocked("Managed file grew beyond its size limit"));
        }
        hash.update(&buffer[..n]);
    }
    let after = file
        .metadata()
        .map_err(|e| Error::io("Recheck managed file", &e))?;
    if before.len() != size
        || after.len() != size
        || before.modified().ok() != after.modified().ok()
        || mode(&before)? != mode(&after)?
    {
        return Err(stale());
    }
    Ok(Some(Fingerprint {
        hash: hash.finalize().to_hex().to_string(),
        size,
        mode: mode(&after)?,
    }))
}

/// Preserve bytes and Unix rwx bits only; never invoke Git filters or normalize lines.
pub fn stage(source: &Path, destination: &Path, expected: &Fingerprint) -> Result<()> {
    if fingerprint(source)?.as_ref() != Some(expected) {
        return Err(stale());
    }
    let mut input = File::open(source).map_err(|e| Error::io("Open staging source", &e))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options
        .open(destination)
        .map_err(|e| Error::io("Create exclusive staging payload", &e))?;
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        let count = input
            .read(&mut buffer)
            .map_err(|e| Error::io("Read staging source", &e))?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > FILE_LIMIT {
            return Err(stale());
        }
        output
            .write_all(&buffer[..count])
            .map_err(|e| Error::io("Stage bytes", &e))?;
        if destination.extension().is_some_and(|s| s == "tmp") {
            failpoint("temporary-partial");
        }
    }
    set_mode(destination, expected.mode)?;
    output
        .flush()
        .map_err(|e| Error::io("Flush staged payload", &e))?;
    output
        .sync_all()
        .map_err(|e| Error::io("Sync staged payload", &e))?;
    if fingerprint(destination)?.as_ref() != Some(expected) {
        return Err(stale());
    }
    sync_dir(destination.parent().expect("parent"))
}

pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| Error::io("Set file permissions", &e))?;
    }
    #[cfg(windows)]
    {
        let mut permissions = fs::metadata(path)
            .map_err(|e| Error::io("Read file permissions", &e))?
            .permissions();
        permissions.set_readonly(mode & 0o222 == 0);
        fs::set_permissions(path, permissions)
            .map_err(|e| Error::io("Set file permissions", &e))?;
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

pub fn side_root(pair: &crate::model::Pair, side: Side) -> &Path {
    match side {
        Side::Private => &pair.private_root,
        Side::Git => &pair.git_root,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use xattr::FileExt;
    #[test]
    fn extended_attributes_are_rejected_instead_of_silently_lost() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        temp.as_file()
            .set_xattr("user.vr-test", b"metadata")
            .unwrap();
        assert_eq!(
            fingerprint(temp.path()).unwrap_err().code,
            ErrorCode::SecurityBlocked
        );
    }
}

/// Compiled out of normal builds. Simulates abrupt death without Drop/rollback.
pub fn failpoint(point: &str) {
    #[cfg(feature = "test-hooks")]
    {
        if std::env::var("VR_TEST_CRASH").ok().as_deref() == Some(point) {
            std::process::exit(86);
        }
        if std::env::var("VR_TEST_PAUSE").ok().as_deref() == Some(point) {
            let marker =
                std::path::PathBuf::from(std::env::var_os("VR_TEST_MARKER").expect("test marker"));
            std::fs::write(&marker, point).expect("write test marker");
            while marker.exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    let _ = point;
}
