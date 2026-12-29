//! Real disk operations: external tools by absolute path, with timeouts.
//! Never a shell; arguments are passed as a vector.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::process::Command;

use crate::{
    DiskError, Filesystem, FormatOptions, PARTITION_NAME,
    checks::{self, Check, CheckStatus},
    device, smart,
};

/// Paths of the tools MagpieBox runs. Defaults are Debian/Ubuntu paths;
/// a non-login service does not have `/usr/sbin` in `PATH`.
#[derive(Debug, Clone)]
pub struct Tools {
    pub wipefs: PathBuf,
    pub parted: PathBuf,
    pub partprobe: PathBuf,
    pub mkfs_ext4: PathBuf,
    pub mkfs_xfs: PathBuf,
    pub mount: PathBuf,
    pub umount: PathBuf,
    pub udevadm: PathBuf,
    pub smartctl: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            wipefs: "/usr/sbin/wipefs".into(),
            parted: "/usr/sbin/parted".into(),
            partprobe: "/usr/sbin/partprobe".into(),
            mkfs_ext4: "/usr/sbin/mkfs.ext4".into(),
            mkfs_xfs: "/usr/sbin/mkfs.xfs".into(),
            mount: "/usr/bin/mount".into(),
            umount: "/usr/bin/umount".into(),
            udevadm: "/usr/bin/udevadm".into(),
            smartctl: "/usr/sbin/smartctl".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RealOps {
    pub tools: Tools,
    pub roots: device::Roots,
    pub sys_block: PathBuf,
    pub fs_tools: checks::FsTools,
    /// Disk checks started by this process (shared by its clones).
    pub checks: std::sync::Arc<checks::Runner>,
}

impl Default for RealOps {
    fn default() -> Self {
        RealOps {
            tools: Tools::default(),
            roots: device::Roots::default(),
            sys_block: "/sys/block".into(),
            fs_tools: checks::FsTools::default(),
            checks: std::sync::Arc::default(),
        }
    }
}

async fn run(tool: &Path, args: &[&str], timeout: Duration) -> Result<String, DiskError> {
    let name = tool.display().to_string();
    let fut = Command::new(tool)
        .args(args)
        .env("LC_ALL", "C")
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| DiskError::Tool {
            tool: name.clone(),
            message: format!("timed out after {}s", timeout.as_secs()),
        })?
        .map_err(|e| DiskError::Tool {
            tool: name.clone(),
            message: e.to_string(),
        })?;
    if !out.status.success() {
        return Err(DiskError::Tool {
            tool: name,
            message: format!(
                "exit {}: {}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `/dev/sdb` → `/dev/sdb1`; `/dev/nvme0n1` → `/dev/nvme0n1p1`.
pub fn first_partition(disk_devnode: &str) -> String {
    if disk_devnode.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{disk_devnode}p1")
    } else {
        format!("{disk_devnode}1")
    }
}

const T_SHORT: Duration = Duration::from_secs(60);
const T_MKFS: Duration = Duration::from_secs(30 * 60);

impl RealOps {
    pub fn scan(&self) -> Vec<device::BlockDevice> {
        device::scan(&self.roots)
    }

    /// Have udev read every USB disk's partition table and filesystem
    /// signatures again, and wait until it has. Reads only; it is what
    /// `udevadm trigger` does after a disk was read before it was ready.
    pub async fn reprobe(&self) -> Result<(), DiskError> {
        let t = &self.tools;
        run(
            &t.udevadm,
            &[
                "trigger",
                "--action=change",
                "--subsystem-match=block",
                "--property-match=ID_BUS=usb",
            ],
            T_SHORT,
        )
        .await?;
        run(&t.udevadm, &["settle", "--timeout=30"], T_SHORT).await?;
        Ok(())
    }

    /// Partition and format. The caller has already checked state, typed
    /// confirmation, eligibility and that nothing on the disk is in use.
    pub async fn format(
        &self,
        disk_devnode: &str,
        opts: &FormatOptions,
    ) -> Result<String, DiskError> {
        // Before anything is written: only MagpieBox's own filesystems.
        if !opts.filesystem.formattable() {
            return Err(DiskError::Invalid(format!(
                "MagpieBox formats ext4 or XFS, not {}",
                opts.filesystem.title()
            )));
        }
        let t = &self.tools;
        run(&t.wipefs, &["--all", "--force", disk_devnode], T_SHORT).await?;
        run(
            &t.parted,
            &[
                "--script",
                "--align",
                "optimal",
                disk_devnode,
                "mklabel",
                "gpt",
                "mkpart",
                PARTITION_NAME,
                "1MiB",
                "100%",
            ],
            T_SHORT,
        )
        .await?;
        let _ = run(&t.partprobe, &[disk_devnode], T_SHORT).await;
        run(&t.udevadm, &["settle", "--timeout=30"], T_SHORT).await?;
        let part = first_partition(disk_devnode);
        run(&t.wipefs, &["--all", "--force", &part], T_SHORT).await?;
        match opts.filesystem {
            f @ (Filesystem::Btrfs | Filesystem::Ntfs | Filesystem::Exfat) => {
                return Err(DiskError::Invalid(format!("cannot format {}", f.title())));
            }
            Filesystem::Ext4 => {
                run(
                    &t.mkfs_ext4,
                    &[
                        "-F",
                        "-q",
                        "-m",
                        "0",
                        "-L",
                        &opts.label,
                        "-U",
                        &opts.fs_uuid,
                        "-E",
                        "lazy_itable_init=1,lazy_journal_init=1",
                        &part,
                    ],
                    T_MKFS,
                )
                .await?;
            }
            Filesystem::Xfs => {
                let uuid_opt = format!("uuid={}", opts.fs_uuid);
                run(
                    &t.mkfs_xfs,
                    &["-f", "-q", "-L", &opts.label, "-m", &uuid_opt, &part],
                    T_MKFS,
                )
                .await?;
            }
        }
        run(&t.udevadm, &["settle", "--timeout=30"], T_SHORT).await?;
        Ok(part)
    }

    pub async fn mount(
        &self,
        part_devnode: &str,
        dir: &Path,
        fs: Filesystem,
        read_only: bool,
    ) -> Result<(), DiskError> {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(DiskError::io)?;
        let mode = if read_only { "ro" } else { "rw" };
        // nosymfollow: a symlink planted on a disk (taken away and changed)
        // is never followed, so no write leaves the disk.
        let mut opts = format!("nosuid,nodev,noexec,nosymfollow,noatime,{mode}");
        // Windows and Mac filesystems keep no Unix owners: everything on
        // them is root's and private, like on MagpieBox's own disks.
        if matches!(fs, Filesystem::Ntfs | Filesystem::Exfat) {
            opts.push_str(",uid=0,gid=0,fmask=0077,dmask=0077");
        }
        let dir_s = dir.display().to_string();
        run(
            &self.tools.mount,
            &["-t", fs.mount_type(), "-o", &opts, part_devnode, &dir_s],
            T_SHORT,
        )
        .await?;
        Ok(())
    }

    pub async fn remount(&self, dir: &Path, read_only: bool) -> Result<(), DiskError> {
        let opts = if read_only {
            "remount,ro"
        } else {
            "remount,rw"
        };
        let dir_s = dir.display().to_string();
        run(&self.tools.mount, &["-o", opts, &dir_s], T_SHORT).await?;
        Ok(())
    }

    pub async fn unmount(&self, dir: &Path) -> Result<(), DiskError> {
        let dir_s = dir.display().to_string();
        run(&self.tools.umount, &[&dir_s], Duration::from_secs(300)).await?;
        let mi = tokio::fs::read_to_string(&self.roots.mountinfo)
            .await
            .unwrap_or_default();
        if mi
            .lines()
            .any(|l| l.split_whitespace().nth(4) == Some(dir_s.as_str()))
        {
            return Err(DiskError::StillMounted(dir_s));
        }
        let _ = tokio::fs::remove_dir(dir).await;
        Ok(())
    }

    /// Flush and detach the SCSI device so the drive spins down; after this
    /// the kernel forgets the device until it is plugged in again.
    pub async fn power_off(&self, disk_name: &str) -> Result<(), DiskError> {
        if disk_name.contains('/') || disk_name.contains("..") {
            return Err(DiskError::Invalid("bad device name".into()));
        }
        let delete = self.sys_block.join(disk_name).join("device/delete");
        tokio::fs::write(&delete, b"1").await.map_err(DiskError::io)
    }

    pub async fn read_file(&self, dir: &Path, name: &str) -> Result<Option<Vec<u8>>, DiskError> {
        match tokio::fs::read(dir.join(name)).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(DiskError::io(e)),
        }
    }

    /// Write via a temporary file + fsync + rename + directory fsync.
    pub async fn write_file(&self, dir: &Path, name: &str, data: &[u8]) -> Result<(), DiskError> {
        use tokio::io::AsyncWriteExt;
        let tmp = dir.join(format!(".{name}.tmp"));
        let mut f = tokio::fs::File::create(&tmp).await.map_err(DiskError::io)?;
        f.write_all(data).await.map_err(DiskError::io)?;
        f.sync_all().await.map_err(DiskError::io)?;
        drop(f);
        tokio::fs::rename(&tmp, dir.join(name))
            .await
            .map_err(DiskError::io)?;
        tokio::fs::File::open(dir)
            .await
            .map_err(DiskError::io)?
            .sync_all()
            .await
            .map_err(DiskError::io)?;
        Ok(())
    }

    /// Sub-folders of `dir` on a mounted disk, for the folder picker.
    pub async fn list_dirs(&self, dir: &Path) -> Result<Vec<String>, DiskError> {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || list_dirs_in(&dir))
            .await
            .map_err(|e| DiskError::Invalid(e.to_string()))?
    }

    /// Make `rel` (and its parents) below `dir` on a writable mount: the
    /// folder MagpieBox uses on a user's disk.
    pub async fn make_dirs(&self, dir: &Path, rel: &str) -> Result<(), DiskError> {
        check_rel(rel)?;
        tokio::fs::create_dir_all(dir.join(rel))
            .await
            .map_err(DiskError::io)
    }

    /// Free and total bytes of a mounted filesystem.
    pub async fn space(&self, dir: &Path) -> Result<(u64, u64), DiskError> {
        crate::fs_space(dir).await
    }

    /// Start a disk check on the whole disk `disk_devnode`. The caller has
    /// checked that the disk may be used for it.
    pub fn check_start(&self, disk_devnode: &str, check: Check) -> Result<CheckStatus, DiskError> {
        let dev = self
            .scan()
            .into_iter()
            .find(|d| d.devnode == disk_devnode)
            .ok_or_else(|| DiskError::Invalid(format!("{disk_devnode} is not a disk")))?;
        let sector = std::fs::read_to_string(
            self.sys_block
                .join(&dev.name)
                .join("queue/logical_block_size"),
        )
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(512);
        self.checks
            .start(disk_devnode, dev.size_bytes, sector, check, &self.fs_tools)
    }

    pub fn check_status(&self, disk_devnode: &str) -> Option<CheckStatus> {
        self.checks.status(disk_devnode)
    }

    pub fn check_stop(&self, disk_devnode: &str) -> bool {
        self.checks.stop(disk_devnode)
    }

    /// Ask the drive to start its short or long self-test.
    pub async fn self_test(
        &self,
        disk_devnode: &str,
        preferred: Option<&str>,
        long: bool,
    ) -> Result<(), DiskError> {
        let mut args = vec!["--json", "-t", if long { "long" } else { "short" }];
        if preferred == Some("sat") {
            args.extend(["-d", "sat"]);
        }
        args.push(disk_devnode);
        let out = Command::new(&self.tools.smartctl)
            .args(&args)
            .env("LC_ALL", "C")
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(T_SHORT, out)
            .await
            .map_err(|_| DiskError::Tool {
                tool: "smartctl".into(),
                message: "timed out".into(),
            })?
            .map_err(DiskError::io)?;
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        // Exit bits 0-2: command line, device open or command failure.
        let status = v["smartctl"]["exit_status"].as_i64().unwrap_or(-1);
        if status < 0 || status & 0b111 != 0 {
            let msg = v["smartctl"]["messages"][0]["string"]
                .as_str()
                .unwrap_or("the drive refused the self-test")
                .to_string();
            return Err(DiskError::Tool {
                tool: "smartctl".into(),
                message: msg,
            });
        }
        Ok(())
    }

    /// Run smartctl; `preferred` is the device type learned earlier.
    pub async fn smart(
        &self,
        disk_devnode: &str,
        preferred: Option<&str>,
    ) -> Result<smart::SmartReport, DiskError> {
        let order: Vec<&str> = match preferred {
            Some("sat") => vec!["sat", "auto"],
            _ => vec!["auto", "sat"],
        };
        let mut last = None;
        for dtype in order {
            let mut args = vec!["--json", "-i", "-H", "-A", "-c", "-l", "selftest"];
            if dtype == "sat" {
                args.extend(["-d", "sat"]);
            }
            args.push(disk_devnode);
            // smartctl uses non-zero exit bits for warnings; parse regardless.
            let out = Command::new(&self.tools.smartctl)
                .args(&args)
                .env("LC_ALL", "C")
                .kill_on_drop(true)
                .output();
            let out = match tokio::time::timeout(T_SHORT, out).await {
                Ok(Ok(o)) => o,
                Ok(Err(e)) => return Err(DiskError::io(e)),
                Err(_) => {
                    last = Some(DiskError::Tool {
                        tool: "smartctl".into(),
                        message: "timed out".into(),
                    });
                    continue;
                }
            };
            match smart::parse(&String::from_utf8_lossy(&out.stdout), dtype) {
                Ok(r) => return Ok(r),
                Err(e) => last = Some(DiskError::Smart(e.to_string())),
            }
        }
        Err(last.unwrap_or_else(|| DiskError::Smart("no attempt".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_names() {
        assert_eq!(first_partition("/dev/sdb"), "/dev/sdb1");
        assert_eq!(first_partition("/dev/nvme0n1"), "/dev/nvme0n1p1");
        assert_eq!(first_partition("/dev/mmcblk0"), "/dev/mmcblk0p1");
    }
}

/// Folders a person would pick from: not hidden ones, not the system's
/// own (Windows' recycle bin and volume information, lost+found), not
/// links. At most 1000, sorted.
pub(crate) fn list_dirs_in(dir: &Path) -> Result<Vec<String>, DiskError> {
    const SKIP: [&str; 4] = [
        "$RECYCLE.BIN",
        "System Volume Information",
        "lost+found",
        "RECYCLER",
    ];
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map_err(DiskError::io)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && !SKIP.iter().any(|s| s.eq_ignore_ascii_case(n)))
        .collect();
    v.sort_by_key(|n| n.to_lowercase());
    v.truncate(1000);
    Ok(v)
}

/// A folder path below a mount: plain names only (no `..`, no absolute
/// path, no control characters), at most 8 levels.
pub fn check_rel(rel: &str) -> Result<(), DiskError> {
    let parts: Vec<&str> = rel.split('/').collect();
    let ok = !rel.is_empty()
        && parts.len() <= 8
        && parts.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.len() <= 120
                && !p
                    .chars()
                    .any(|c| c.is_control() || "\\:*?\"<>|".contains(c))
        });
    if ok {
        Ok(())
    } else {
        Err(DiskError::Invalid(format!(
            "{rel:?} is not a plain folder path such as Backups/MagpieBox"
        )))
    }
}

#[cfg(test)]
mod folder_tests {
    #![allow(clippy::unwrap_used)]
    use super::{check_rel, list_dirs_in};

    #[test]
    fn folder_paths_stay_below_the_mount() {
        for ok in [
            "Backups",
            "Backups/MagpieBox",
            "My backups/2026",
            "a/b/c/d/e/f/g/h",
        ] {
            assert!(check_rel(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "/Backups",
            "Backups/",
            "../etc",
            "Backups/../..",
            "./x",
            "a//b",
            "a\\b",
            "C:",
            "a/b/c/d/e/f/g/h/i",
            "x\ny",
            "what?",
            "a\"b",
        ] {
            assert!(check_rel(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_picker_lists_folders_people_choose_from() {
        let d = tempfile::tempdir().unwrap();
        for n in [
            "Photos",
            "backups",
            ".hidden",
            "$RECYCLE.BIN",
            "System Volume Information",
            "lost+found",
        ] {
            std::fs::create_dir(d.path().join(n)).unwrap();
        }
        std::fs::write(d.path().join("notes.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(d.path().join("Photos"), d.path().join("link")).unwrap();
        assert_eq!(list_dirs_in(d.path()).unwrap(), ["backups", "Photos"]);
    }
}
