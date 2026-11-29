//! Windows local-sync primitives. No Git/network writes are enabled here.
use crate::error::{Error, Result};
use std::{
    fs::OpenOptions,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
};

pub(crate) fn root_identity(path: &Path) -> Result<String> {
    // Read stable directory identity from an open handle rather than the path.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|e| Error::io("Open root identity handle", &e))?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` keeps the handle valid; `info` is writable for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::io(
            "Read root identity",
            &std::io::Error::last_os_error(),
        ));
    }
    Ok(format!(
        "{}:{}:{}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    // No POSIX directory fsync equivalent is provided here. Validate the
    // directory; payloads and journals are flushed individually before publication.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|e| Error::io("Open directory", &e))?;
    if !file
        .metadata()
        .map_err(|e| Error::io("Inspect directory", &e))?
        .is_dir()
    {
        return Err(Error::invalid("Expected directory"));
    }
    Ok(())
}
