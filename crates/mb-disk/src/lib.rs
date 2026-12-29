//! Device providers, disk identification, formatting, mounting, SMART and
//! safe eject.
//!
//! [`Backend`] is what the hub uses. `Backend::Real` talks to the kernel and
//! system tools; `Backend::Fake` keeps disks in memory for tests and CI.
//! Both behave the same from the hub's point of view.

pub mod checks;
pub mod device;
pub mod diskd;
pub mod fake;
pub mod helper;
pub mod real;
pub mod smart;
pub mod watch;

use std::path::Path;

use serde::{Deserialize, Serialize};

pub use device::{BlockDevice, Partition};

/// GPT partition name of every partition MagpieBox creates. Only such
/// partitions are ever mounted to look for an identity file.
pub const PARTITION_NAME: &str = "magpiebox";
/// Signed identity file at the root of the MagpieBox filesystem.
pub const IDENTITY_FILE: &str = "mb-disk.json";
/// Self-describing catalog export (plan B.9.8).
pub const CATALOG_FILE: &str = "mb-catalog.json";

/// A filesystem MagpieBox mounts. It formats only ext4 and XFS (its own
/// disks); the others are the user's own disks, where it uses one folder
/// and never formats, checks or repairs anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Filesystem {
    Ext4,
    Xfs,
    Btrfs,
    /// Windows; mounted with the kernel's ntfs3 driver.
    Ntfs,
    Exfat,
}

impl Filesystem {
    pub fn as_str(self) -> &'static str {
        match self {
            Filesystem::Ext4 => "ext4",
            Filesystem::Xfs => "xfs",
            Filesystem::Btrfs => "btrfs",
            Filesystem::Ntfs => "ntfs",
            Filesystem::Exfat => "exfat",
        }
    }

    /// As blkid names it.
    pub fn parse(s: &str) -> Option<Filesystem> {
        match s {
            "ext4" => Some(Filesystem::Ext4),
            "xfs" => Some(Filesystem::Xfs),
            "btrfs" => Some(Filesystem::Btrfs),
            "ntfs" | "ntfs3" => Some(Filesystem::Ntfs),
            "exfat" => Some(Filesystem::Exfat),
            _ => None,
        }
    }

    /// `mount -t`.
    pub fn mount_type(self) -> &'static str {
        match self {
            Filesystem::Ntfs => "ntfs3",
            f => f.as_str(),
        }
    }

    /// MagpieBox formats (and checks and repairs) only its own filesystems.
    pub fn formattable(self) -> bool {
        matches!(self, Filesystem::Ext4 | Filesystem::Xfs)
    }

    /// For people.
    pub fn title(self) -> &'static str {
        match self {
            Filesystem::Ext4 => "ext4",
            Filesystem::Xfs => "XFS",
            Filesystem::Btrfs => "Btrfs",
            Filesystem::Ntfs => "NTFS (Windows)",
            Filesystem::Exfat => "exFAT",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FormatOptions {
    pub filesystem: Filesystem,
    /// Filesystem label, e.g. `MBX-03` (max 12 characters for XFS).
    pub label: String,
    pub fs_uuid: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DiskError {
    #[error("{tool}: {message}")]
    Tool { tool: String, message: String },
    #[error("I/O: {0}")]
    Io(String),
    #[error("{0} is still mounted")]
    StillMounted(String),
    #[error("SMART: {0}")]
    Smart(String),
    #[error("{0}")]
    Invalid(String),
}

impl DiskError {
    pub fn io(e: std::io::Error) -> DiskError {
        DiskError::Io(e.to_string())
    }
}

/// (free, total) bytes of the filesystem holding `dir` (any directory, not
/// only MagpieBox mounts; used for online destinations too).
pub async fn fs_space(dir: &Path) -> Result<(u64, u64), DiskError> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let s = nix::sys::statvfs::statvfs(&dir).map_err(|e| DiskError::Invalid(e.to_string()))?;
        let bs = s.fragment_size();
        Ok((s.blocks_available() * bs, s.blocks() * bs))
    })
    .await
    .map_err(|e| DiskError::Invalid(e.to_string()))?
}

#[derive(Debug, Clone)]
pub enum Backend {
    Real(Box<real::RealOps>),
    Fake(fake::FakeDisks),
    /// Scans and file access here; formatting, mounting, power and SMART
    /// through the disk helper `mb-diskd` (ADR-012).
    Helper(Box<HelperDisks>),
}

#[derive(Debug, Clone)]
pub struct HelperDisks {
    pub local: real::RealOps,
    pub client: helper::Client,
}

impl Backend {
    /// Start change notifications.
    pub fn watch(&self) -> tokio::sync::watch::Receiver<u64> {
        match self {
            Backend::Real(r) => watch::spawn(r.roots.sys_class_block.clone()),
            Backend::Helper(h) => watch::spawn(h.local.roots.sys_class_block.clone()),
            Backend::Fake(f) => f.subscribe(),
        }
    }

    /// Current whole disks (blocking file reads; call from a blocking task).
    pub fn scan(&self) -> Vec<BlockDevice> {
        match self {
            Backend::Real(r) => r.scan(),
            Backend::Helper(h) => h.local.scan(),
            Backend::Fake(f) => f.scan(),
        }
    }

    pub async fn format(
        &self,
        disk_devnode: &str,
        opts: &FormatOptions,
    ) -> Result<String, DiskError> {
        match self {
            Backend::Real(r) => r.format(disk_devnode, opts).await,
            Backend::Helper(h) => h.client.format(disk_devnode, opts).await,
            Backend::Fake(f) => f.format(disk_devnode, opts).await,
        }
    }

    pub async fn mount(
        &self,
        part: &str,
        dir: &Path,
        fs: Filesystem,
        read_only: bool,
    ) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.mount(part, dir, fs, read_only).await,
            Backend::Helper(h) => {
                tokio::fs::create_dir_all(dir)
                    .await
                    .map_err(DiskError::io)?;
                h.client
                    .call(&helper::Request::Mount {
                        part: part.into(),
                        dir: dir.into(),
                        filesystem: fs,
                        read_only,
                    })
                    .await
                    .map(drop)
            }
            Backend::Fake(f) => f.mount(part, dir, read_only).await,
        }
    }

    pub async fn remount(&self, dir: &Path, read_only: bool) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.remount(dir, read_only).await,
            Backend::Helper(h) => h
                .client
                .call(&helper::Request::Remount {
                    dir: dir.into(),
                    read_only,
                })
                .await
                .map(drop),
            Backend::Fake(f) => f.remount(dir, read_only).await,
        }
    }

    pub async fn unmount(&self, dir: &Path) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.unmount(dir).await,
            Backend::Helper(h) => h
                .client
                .call(&helper::Request::Unmount {
                    dir: dir.into(),
                    lazy: false,
                })
                .await
                .map(drop),
            Backend::Fake(f) => f.unmount(dir).await,
        }
    }

    /// Ask the system to read the USB disks again (see `RealOps::reprobe`).
    pub async fn reprobe(&self) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.reprobe().await,
            Backend::Helper(h) => h.client.call(&helper::Request::Reprobe).await.map(drop),
            Backend::Fake(f) => {
                f.reprobed();
                Ok(())
            }
        }
    }

    pub async fn power_off(&self, disk_name: &str) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.power_off(disk_name).await,
            Backend::Helper(h) => h
                .client
                .call(&helper::Request::PowerOff {
                    disk: disk_name.into(),
                })
                .await
                .map(drop),
            Backend::Fake(f) => f.power_off(disk_name).await,
        }
    }

    pub async fn read_file(&self, dir: &Path, name: &str) -> Result<Option<Vec<u8>>, DiskError> {
        match self {
            Backend::Real(r) => r.read_file(dir, name).await,
            Backend::Helper(h) => h.local.read_file(dir, name).await,
            Backend::Fake(f) => f.read_file(dir, name).await,
        }
    }

    pub async fn write_file(&self, dir: &Path, name: &str, data: &[u8]) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.write_file(dir, name, data).await,
            Backend::Helper(h) => h.local.write_file(dir, name, data).await,
            Backend::Fake(f) => f.write_file(dir, name, data).await,
        }
    }

    /// Sub-folders of `dir` on a mounted disk (the hub reads its mounts
    /// itself; the helper only mounts).
    pub async fn list_dirs(&self, dir: &Path) -> Result<Vec<String>, DiskError> {
        match self {
            Backend::Real(r) => r.list_dirs(dir).await,
            Backend::Helper(h) => h.local.list_dirs(dir).await,
            Backend::Fake(f) => f.list_dirs(dir).await,
        }
    }

    /// Make the folder `rel` below `dir` (a writable mount).
    pub async fn make_dirs(&self, dir: &Path, rel: &str) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.make_dirs(dir, rel).await,
            Backend::Helper(h) => h.local.make_dirs(dir, rel).await,
            Backend::Fake(f) => f.make_dirs(dir, rel).await,
        }
    }

    pub async fn space(&self, dir: &Path) -> Result<(u64, u64), DiskError> {
        match self {
            Backend::Real(r) => r.space(dir).await,
            Backend::Helper(h) => h.local.space(dir).await,
            Backend::Fake(f) => f.space(dir).await,
        }
    }

    pub async fn smart(
        &self,
        disk_devnode: &str,
        preferred: Option<&str>,
    ) -> Result<smart::SmartReport, DiskError> {
        match self {
            Backend::Real(r) => r.smart(disk_devnode, preferred).await,
            Backend::Helper(h) => h.client.smart(disk_devnode, preferred).await,
            Backend::Fake(f) => f.smart(disk_devnode).await,
        }
    }

    /// Ask the drive to start its short or long self-test.
    pub async fn self_test(
        &self,
        disk_devnode: &str,
        preferred: Option<&str>,
        long: bool,
    ) -> Result<(), DiskError> {
        match self {
            Backend::Real(r) => r.self_test(disk_devnode, preferred, long).await,
            Backend::Helper(h) => h
                .client
                .call(&helper::Request::SelfTest {
                    disk: disk_devnode.into(),
                    preferred: preferred.map(str::to_string),
                    long,
                })
                .await
                .map(drop),
            Backend::Fake(f) => f.self_test(disk_devnode, long),
        }
    }

    /// Start a disk check (surface scan, erase test, filesystem check).
    pub async fn check_start(
        &self,
        disk_devnode: &str,
        check: checks::Check,
    ) -> Result<checks::CheckStatus, DiskError> {
        match self {
            Backend::Real(r) => r.check_start(disk_devnode, check),
            Backend::Helper(h) => {
                let v = h
                    .client
                    .call(&helper::Request::CheckStart {
                        disk: disk_devnode.into(),
                        check,
                    })
                    .await?
                    .ok_or_else(|| DiskError::Invalid("the disk helper sent no status".into()))?;
                serde_json::from_value(v).map_err(|e| DiskError::Invalid(e.to_string()))
            }
            Backend::Fake(f) => f.check_start(disk_devnode, check),
        }
    }

    /// The running or last check on the disk.
    pub async fn check_status(
        &self,
        disk_devnode: &str,
    ) -> Result<Option<checks::CheckStatus>, DiskError> {
        match self {
            Backend::Real(r) => Ok(r.check_status(disk_devnode)),
            Backend::Helper(h) => match h
                .client
                .call(&helper::Request::CheckStatus {
                    disk: disk_devnode.into(),
                })
                .await?
            {
                Some(v) if !v.is_null() => serde_json::from_value(v)
                    .map(Some)
                    .map_err(|e| DiskError::Invalid(e.to_string())),
                _ => Ok(None),
            },
            Backend::Fake(f) => Ok(f.check_status(disk_devnode)),
        }
    }

    /// Ask the running check to stop; false when none runs.
    pub async fn check_stop(&self, disk_devnode: &str) -> Result<bool, DiskError> {
        match self {
            Backend::Real(r) => Ok(r.check_stop(disk_devnode)),
            Backend::Helper(h) => Ok(h
                .client
                .call(&helper::Request::CheckStop {
                    disk: disk_devnode.into(),
                })
                .await?
                .and_then(|v| v.as_bool())
                .unwrap_or(false)),
            Backend::Fake(f) => Ok(f.check_stop(disk_devnode)),
        }
    }
}
