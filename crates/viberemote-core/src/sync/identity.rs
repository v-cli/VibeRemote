use super::io::root_identity;
use crate::{
    error::{Error, Result},
    model::Pair,
};
use serde::Serialize;
use std::path::Path;

pub(super) const ROOTS: [&str; 3] = ["privateRoot", "gitRoot", "gitMetadata"];
const BTRFS: &str = "btrfs-v1:";

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Identity {
    pub persistent: String,
    legacy: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Match {
    Current,
    Legacy { device_changed: bool },
    Changed(&'static str),
}

impl Identity {
    pub fn compare(&self, recorded: &str) -> Match {
        if recorded == self.persistent {
            return Match::Current;
        }
        if let Some(stable) = self.persistent.strip_prefix(BTRFS) {
            if let Some(old) = recorded.strip_prefix(BTRFS) {
                let filesystem = |value: &str| value.rsplit_once(':').map(|(fs, _)| fs.to_owned());
                return Match::Changed(if filesystem(old) == filesystem(stable) {
                    "inode_or_creation_time_changed"
                } else {
                    "filesystem_or_subvolume_changed"
                });
            }
            // The old Btrfs identity has no filesystem/subvolume evidence. A
            // matching inode AND birth time is only a migration candidate, never
            // enough to use a baseline automatically after a device change.
            if let Some((old_dev, old_object)) = recorded.split_once(':') {
                let (_, current_object) = self.legacy.split_once(':').expect("Linux dev:inode");
                if old_dev.parse::<u64>().is_ok()
                    && old_object.contains('@')
                    && old_object == current_object
                {
                    return Match::Legacy {
                        device_changed: recorded != self.legacy,
                    };
                }
            }
            return Match::Changed("inode_or_creation_time_changed");
        }
        Match::Changed("directory_identity_changed")
    }
}

pub(super) fn roots(pair: &Pair) -> Result<[Identity; 3]> {
    Ok([
        directory(&pair.private_root)?,
        directory(&pair.git_root)?,
        directory(&pair.git_root.join(".git"))?,
    ])
}

pub(super) fn persistent(roots: &[Identity; 3]) -> [String; 3] {
    roots.each_ref().map(|root| root.persistent.clone())
}

fn birth(meta: &std::fs::Metadata) -> Option<u128> {
    meta.created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|t| t.as_nanos())
}

fn directory(path: &Path) -> Result<Identity> {
    let id = root_identity(path)?;
    #[cfg(target_os = "linux")]
    return linux::directory(path, id);
    #[cfg(not(target_os = "linux"))]
    {
        let meta = std::fs::metadata(path).map_err(|e| Error::io("Inspect baseline root", &e))?;
        let legacy = birth(&meta).map_or_else(|| id.clone(), |time| format!("{id}@{time}"));
        Ok(Identity {
            persistent: legacy.clone(),
            legacy,
        })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        fs::OpenOptions,
        mem::MaybeUninit,
        os::{
            fd::AsRawFd,
            unix::fs::{MetadataExt, OpenOptionsExt},
        },
    };

    // Linux UAPI: <linux/btrfs.h>. Only the stable fields needed by VR
    // are named; the zeroed tail includes optional input/output flags.
    #[repr(C)]
    struct FsInfo {
        max_id: u64,
        num_devices: u64,
        fsid: [u8; 16],
        rest: [u8; 992],
    }
    #[repr(C)]
    struct InoLookup {
        treeid: u64,
        objectid: u64,
        name: [u8; 4080],
    }
    const FS_INFO: libc::Ioctl = libc::_IOR::<FsInfo>(0x94, 31);
    const INO_LOOKUP: libc::Ioctl = libc::_IOWR::<InoLookup>(0x94, 18);

    pub(super) fn directory(path: &Path, id: String) -> Result<Identity> {
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| Error::io("Open baseline root", &e))?;
        let meta = fd
            .metadata()
            .map_err(|e| Error::io("Inspect baseline root", &e))?;
        if id != format!("{}:{}", meta.dev(), meta.ino()) {
            return Err(super::super::io::stale());
        }
        let time = birth(&meta);
        let legacy = time.map_or_else(|| id.clone(), |time| format!("{id}@{time}"));
        let raw = fd.as_raw_fd();
        let mut stat = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: raw is a live directory fd; stat points to writable statfs storage.
        if unsafe { libc::fstatfs(raw, stat.as_mut_ptr()) } != 0 {
            return Err(Error::io(
                "Inspect baseline filesystem",
                &std::io::Error::last_os_error(),
            ));
        }
        // SAFETY: fstatfs succeeded and initialized the structure.
        if unsafe { stat.assume_init() }.f_type != libc::BTRFS_SUPER_MAGIC {
            return Ok(Identity {
                persistent: legacy.clone(),
                legacy,
            });
        }
        let time = time.ok_or_else(|| Error::blocked("Btrfs root creation time unavailable"))?;
        let mut fs = FsInfo {
            max_id: 0,
            num_devices: 0,
            fsid: [0; 16],
            rest: [0; 992],
        };
        // treeid=0, objectid=BTRFS_FIRST_FREE_OBJECTID: unprivileged query
        // for the subvolume containing this very fd, not a path search.
        let mut subvol = InoLookup {
            treeid: 0,
            objectid: 256,
            name: [0; 4080],
        };
        // SAFETY: these ioctl buffers match the UAPI layout and size; the fd is live.
        if unsafe { libc::ioctl(raw, FS_INFO, &mut fs) } != 0 {
            return Err(Error::io(
                "Read Btrfs filesystem UUID",
                &std::io::Error::last_os_error(),
            ));
        }
        // SAFETY: as above, with a writable InoLookup buffer.
        if unsafe { libc::ioctl(raw, INO_LOOKUP, &mut subvol) } != 0 {
            return Err(Error::io(
                "Read Btrfs subvolume ID",
                &std::io::Error::last_os_error(),
            ));
        }
        let uuid = uuid::Uuid::from_bytes(fs.fsid);
        if uuid.is_nil() || subvol.treeid == 0 {
            return Err(Error::blocked(
                "Btrfs filesystem or subvolume identity unavailable",
            ));
        }
        Ok(Identity {
            persistent: format!("{BTRFS}{uuid}:{}:{}@{time}", subvol.treeid, meta.ino()),
            legacy,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btrfs_comparison_distinguishes_mount_device_from_directory_replacement() {
        let id = Identity {
            persistent: "btrfs-v1:fs:257:100@200".into(),
            legacy: "59:100@200".into(),
        };
        for (recorded, expected) in [
            ("btrfs-v1:fs:257:100@200", Match::Current),
            (
                "59:100@200",
                Match::Legacy {
                    device_changed: false,
                },
            ),
            (
                "60:100@200",
                Match::Legacy {
                    device_changed: true,
                },
            ),
            ("59:100", Match::Changed("inode_or_creation_time_changed")),
            (
                "59:100@201",
                Match::Changed("inode_or_creation_time_changed"),
            ),
            (
                "btrfs-v1:fs:257:100@201",
                Match::Changed("inode_or_creation_time_changed"),
            ),
            (
                "btrfs-v1:fs:258:100@200",
                Match::Changed("filesystem_or_subvolume_changed"),
            ),
            (
                "btrfs-v1:other:257:100@200",
                Match::Changed("filesystem_or_subvolume_changed"),
            ),
        ] {
            assert_eq!(id.compare(recorded), expected, "{recorded}");
        }
    }
}
