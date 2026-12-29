//! In-memory disks for tests and CI (plan B.4 "fake provider"). Behaves like
//! the real backend from the hub's point of view: plug/unplug, format,
//! mount, files, SMART, power-off.
//!
//! With [`FakeDisks::with_data_root`] each formatted disk also gets a real
//! directory, and "mounting" puts a symlink to it at the mount point, so
//! tools such as restic can write real repositories onto fake disks.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tokio::sync::watch;

use crate::{
    DiskError, FormatOptions, PARTITION_NAME,
    checks::{Check, CheckState, CheckStatus},
    device::{BlockDevice, Partition},
    smart,
};

#[derive(Debug, Clone)]
struct FakeDisk {
    dev: BlockDevice,
    /// Files on the MagpieBox partition (only if formatted by us).
    files: HashMap<String, Vec<u8>>,
    smart: smart::SmartReport,
    mounted_at: Option<(PathBuf, bool)>,
    /// Real directory holding the filesystem's contents (data-root mode).
    content: Option<PathBuf>,
    /// Sectors that cannot be read until written (pending).
    bad: Vec<u64>,
    /// Sectors that cannot be written either.
    dead: Vec<u64>,
    fs_errors: bool,
    check: Option<(CheckStatus, std::time::Instant)>,
}

/// How long a fake disk check takes.
const FAKE_CHECK: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Debug, Default)]
struct World {
    disks: HashMap<String, FakeDisk>,
    next_seq: u64,
    log: Vec<String>,
}

/// Shared handle: tests keep one to plug/unplug, the hub gets another.
#[derive(Debug, Clone)]
pub struct FakeDisks {
    world: Arc<Mutex<World>>,
    changed: Arc<watch::Sender<u64>>,
    data_root: Option<PathBuf>,
}

impl Default for FakeDisks {
    fn default() -> Self {
        let (tx, _) = watch::channel(0);
        FakeDisks {
            world: Arc::default(),
            changed: Arc::new(tx),
            data_root: None,
        }
    }
}

/// A plausible healthy SMART report for fake disks.
pub fn healthy_smart(serial: &str) -> smart::SmartReport {
    smart::SmartReport {
        device_type: "auto".into(),
        model: Some("FAKE DISK".into()),
        serial: Some(serial.into()),
        wwn: None,
        passed: Some(true),
        power_on_hours: Some(100),
        temperature_c: Some(30),
        reallocated_sectors: Some(0),
        pending_sectors: Some(0),
        offline_uncorrectable: Some(0),
        reported_uncorrectable: Some(0),
        udma_crc_errors: Some(0),
        exit_status: 0,
        self_test: None,
    }
}

/// A blank fake USB disk.
pub fn blank_usb_disk(name: &str, serial: &str, size_bytes: u64) -> BlockDevice {
    BlockDevice {
        name: name.into(),
        devnode: format!("/dev/{name}"),
        majmin: "8:16".into(),
        diskseq: None,
        size_bytes,
        read_only: false,
        model: Some("FAKE DISK".into()),
        serial: Some(serial.into()),
        wwn: Some(format!("0x5000{:012x}", serial.len() as u64 * 7919)),
        bus: Some("ata".into()),
        usb: true,
        usb_driver: Some("uas".into()),
        usb_vendor_id: Some("abcd".into()),
        usb_product_id: Some("0001".into()),
        usb_serial: None,
        usb_port: Some("pci-0000:00:14.0-usb-0:1".into()),
        id_path: None,
        part_table: None,
        whole_disk_fs: None,
        partitions: Vec::new(),
        virtual_or_optical: false,
        in_use_by_system: false,
        in_use_reason: None,
    }
}

/// A USB disk the user formatted and uses for their own files: one
/// partition with `fs` (as blkid names it: `ntfs`, `exfat`, `ext4`…).
pub fn user_usb_disk(
    name: &str,
    serial: &str,
    size_bytes: u64,
    fs: &str,
    fs_uuid: &str,
) -> BlockDevice {
    let mut d = blank_usb_disk(name, serial, size_bytes);
    d.part_table = Some("gpt".into());
    d.partitions = vec![Partition {
        name: format!("{name}1"),
        devnode: format!("/dev/{name}1"),
        majmin: "8:17".into(),
        size_bytes: size_bytes.saturating_sub(2 * 1024 * 1024),
        fs_type: Some(fs.into()),
        fs_uuid: Some(fs_uuid.into()),
        fs_label: Some("MyFiles".into()),
        part_name: Some("Basic data partition".into()),
        part_type: None,
    }];
    d
}

impl FakeDisks {
    /// Fake disks whose filesystems are real directories under `root`.
    pub fn with_data_root(root: PathBuf) -> FakeDisks {
        FakeDisks {
            data_root: Some(root),
            ..FakeDisks::default()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, World> {
        match self.world.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn bump(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Attach a disk. Each attach gets a new `diskseq`, like the kernel.
    pub fn plug(&self, mut dev: BlockDevice, smart: smart::SmartReport) {
        {
            let mut w = self.lock();
            w.next_seq += 1;
            dev.diskseq = Some(w.next_seq);
            let (files, mut content) = w
                .disks
                .remove(&dev.name)
                .map(|d| (d.files, d.content))
                .unwrap_or_default();
            // A user's disk already has a filesystem (and their files).
            if content.is_none()
                && let (Some(root), [p]) = (&self.data_root, dev.partitions.as_slice())
                && p.part_name.as_deref() != Some(PARTITION_NAME)
                && let Some(uuid) = &p.fs_uuid
            {
                let dir = root.join(format!("user-{uuid}"));
                if std::fs::create_dir_all(&dir).is_ok() {
                    content = Some(dir);
                }
            }
            w.log.push(format!("plug {}", dev.name));
            w.disks.insert(
                dev.name.clone(),
                FakeDisk {
                    dev,
                    files,
                    smart,
                    mounted_at: None,
                    content,
                    bad: Vec::new(),
                    dead: Vec::new(),
                    fs_errors: false,
                    check: None,
                },
            );
        }
        self.bump();
    }

    /// What the kernel and udev report about a plugged disk changes, as
    /// after a late spin-up or a new probe (same `diskseq`: no re-plug).
    pub fn change(&self, name: &str, f: impl FnOnce(&mut BlockDevice)) {
        {
            let mut w = self.lock();
            w.log.push(format!("change {name}"));
            if let Some(d) = w.disks.get_mut(name) {
                f(&mut d.dev);
            }
        }
        self.bump();
    }

    /// The hub asked for the disks to be probed again.
    pub fn reprobed(&self) {
        self.lock().log.push("reprobe".into());
        self.bump();
    }

    /// Re-plug a disk that was unplugged, keeping its contents.
    pub fn replug(&self, disk: Detached) {
        {
            let mut w = self.lock();
            w.next_seq += 1;
            let mut d = disk.0;
            d.dev.diskseq = Some(w.next_seq);
            d.mounted_at = None;
            w.log.push(format!("plug {}", d.dev.name));
            w.disks.insert(d.dev.name.clone(), d);
        }
        self.bump();
    }

    /// Detach; returns the disk so a test can plug it in again later.
    pub fn unplug(&self, name: &str) -> Option<Detached> {
        let d = {
            let mut w = self.lock();
            w.log.push(format!("unplug {name}"));
            w.disks.remove(name)
        };
        self.bump();
        d.map(Detached)
    }

    pub fn log(&self) -> Vec<String> {
        self.lock().log.clone()
    }

    pub fn file(&self, name: &str, file: &str) -> Option<Vec<u8>> {
        let w = self.lock();
        let d = w.disks.get(name)?;
        match &d.content {
            Some(c) => std::fs::read(c.join(file)).ok(),
            None => d.files.get(file).cloned(),
        }
    }

    /// Data-root mode: the directory holding a disk's filesystem contents.
    pub fn content_dir(&self, name: &str) -> Option<PathBuf> {
        self.lock().disks.get(name)?.content.clone()
    }

    pub fn is_mounted(&self, name: &str) -> bool {
        self.lock()
            .disks
            .get(name)
            .is_some_and(|d| d.mounted_at.is_some())
    }

    pub fn scan(&self) -> Vec<BlockDevice> {
        let mut v: Vec<_> = self.lock().disks.values().map(|d| d.dev.clone()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn by_devnode<'a>(w: &'a mut World, devnode: &str) -> Result<&'a mut FakeDisk, DiskError> {
        let name = devnode
            .trim_start_matches("/dev/")
            .trim_end_matches(char::is_numeric);
        w.disks
            .get_mut(name)
            .ok_or_else(|| DiskError::Invalid(format!("no such device {devnode}")))
    }

    fn by_dir<'a>(w: &'a mut World, dir: &Path) -> Result<&'a mut FakeDisk, DiskError> {
        w.disks
            .values_mut()
            .find(|d| d.mounted_at.as_ref().is_some_and(|(p, _)| p == dir))
            .ok_or_else(|| DiskError::Invalid(format!("nothing mounted at {}", dir.display())))
    }

    /// The disk mounted at `path` or above it, and the part below the mount.
    fn by_path<'a>(
        w: &'a mut World,
        path: &Path,
    ) -> Result<(&'a mut FakeDisk, PathBuf), DiskError> {
        let d = w
            .disks
            .values_mut()
            .find(|d| {
                d.mounted_at
                    .as_ref()
                    .is_some_and(|(p, _)| path.starts_with(p))
            })
            .ok_or_else(|| DiskError::Invalid(format!("nothing mounted at {}", path.display())))?;
        let rel = match &d.mounted_at {
            Some((p, _)) => path
                .strip_prefix(p)
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            None => PathBuf::new(),
        };
        Ok((d, rel))
    }

    pub async fn format(
        &self,
        disk_devnode: &str,
        opts: &FormatOptions,
    ) -> Result<String, DiskError> {
        {
            let mut w = self.lock();
            let d = Self::by_devnode(&mut w, disk_devnode)?;
            if d.mounted_at.is_some() {
                return Err(DiskError::Invalid("device is mounted".into()));
            }
            d.files.clear();
            if let Some(root) = &self.data_root {
                if let Some(old) = d.content.take() {
                    let _ = std::fs::remove_dir_all(old);
                }
                let dir = root.join(&opts.fs_uuid);
                std::fs::create_dir_all(&dir).map_err(DiskError::io)?;
                d.content = Some(dir);
            }
            d.dev.part_table = Some("gpt".into());
            d.dev.whole_disk_fs = None;
            d.dev.partitions = vec![Partition {
                name: format!("{}1", d.dev.name),
                devnode: format!("{}1", d.dev.devnode),
                majmin: "8:17".into(),
                size_bytes: d.dev.size_bytes.saturating_sub(2 * 1024 * 1024),
                fs_type: Some(opts.filesystem.as_str().into()),
                fs_uuid: Some(opts.fs_uuid.clone()),
                fs_label: Some(opts.label.clone()),
                part_name: Some(PARTITION_NAME.into()),
                part_type: None,
            }];
            w.log.push(format!("format {disk_devnode} {}", opts.label));
        }
        self.bump();
        Ok(format!("{disk_devnode}1"))
    }

    pub async fn mount(&self, part: &str, dir: &Path, read_only: bool) -> Result<(), DiskError> {
        let mut w = self.lock();
        let d = Self::by_devnode(&mut w, part)?;
        let p = d.dev.partitions.first();
        let ours = p.and_then(|p| p.part_name.as_deref()) == Some(PARTITION_NAME);
        let supported = p
            .and_then(|p| p.fs_type.as_deref())
            .and_then(crate::Filesystem::parse)
            .is_some();
        if !ours && !supported {
            return Err(DiskError::Invalid(
                "fake backend mounts MagpieBox partitions and supported filesystems only".into(),
            ));
        }
        if d.mounted_at.is_some() {
            return Err(DiskError::Invalid("already mounted".into()));
        }
        if let Some(content) = &d.content {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent).map_err(DiskError::io)?;
            }
            let _ = std::fs::remove_file(dir);
            std::os::unix::fs::symlink(content, dir).map_err(DiskError::io)?;
        }
        d.mounted_at = Some((dir.to_path_buf(), read_only));
        w.log.push(format!(
            "mount {part} {}",
            if read_only { "ro" } else { "rw" }
        ));
        Ok(())
    }

    pub async fn remount(&self, dir: &Path, read_only: bool) -> Result<(), DiskError> {
        let mut w = self.lock();
        let d = Self::by_dir(&mut w, dir)?;
        d.mounted_at = Some((dir.to_path_buf(), read_only));
        w.log
            .push(format!("remount {}", if read_only { "ro" } else { "rw" }));
        Ok(())
    }

    pub async fn unmount(&self, dir: &Path) -> Result<(), DiskError> {
        let mut w = self.lock();
        let d = Self::by_dir(&mut w, dir)?;
        if d.content.is_some() {
            let _ = std::fs::remove_file(dir);
        }
        d.mounted_at = None;
        w.log.push("unmount".into());
        Ok(())
    }

    pub async fn power_off(&self, disk_name: &str) -> Result<(), DiskError> {
        // The kernel removes the device; the fake keeps contents for replug.
        self.lock().log.push(format!("power_off {disk_name}"));
        Ok(())
    }

    pub async fn read_file(&self, dir: &Path, name: &str) -> Result<Option<Vec<u8>>, DiskError> {
        let mut w = self.lock();
        let (d, rel) = Self::by_path(&mut w, dir)?;
        match &d.content {
            Some(c) => match std::fs::read(c.join(&rel).join(name)) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(DiskError::io(e)),
            },
            None => Ok(d.files.get(&rel.join(name).display().to_string()).cloned()),
        }
    }

    pub async fn write_file(&self, dir: &Path, name: &str, data: &[u8]) -> Result<(), DiskError> {
        let mut w = self.lock();
        let (d, rel) = Self::by_path(&mut w, dir)?;
        if d.mounted_at.as_ref().is_some_and(|(_, ro)| *ro) {
            return Err(DiskError::Invalid("read-only file system".into()));
        }
        match &d.content {
            Some(c) => std::fs::write(c.join(&rel).join(name), data).map_err(DiskError::io),
            None => {
                d.files
                    .insert(rel.join(name).display().to_string(), data.to_vec());
                Ok(())
            }
        }
    }

    /// Sub-folders of `dir` (a mounted disk, or a folder on it).
    pub async fn list_dirs(&self, dir: &Path) -> Result<Vec<String>, DiskError> {
        let mut w = self.lock();
        let (d, rel) = Self::by_path(&mut w, dir)?;
        match &d.content {
            Some(c) => crate::real::list_dirs_in(&c.join(rel)),
            None => Ok(Vec::new()),
        }
    }

    /// Make `rel` (and its parents) below `dir`, on a writable mount.
    pub async fn make_dirs(&self, dir: &Path, rel: &str) -> Result<(), DiskError> {
        crate::real::check_rel(rel)?;
        let mut w = self.lock();
        let (d, below) = Self::by_path(&mut w, dir)?;
        if d.mounted_at.as_ref().is_some_and(|(_, ro)| *ro) {
            return Err(DiskError::Invalid("read-only file system".into()));
        }
        match &d.content {
            Some(c) => std::fs::create_dir_all(c.join(below).join(rel)).map_err(DiskError::io),
            None => Ok(()),
        }
    }

    pub async fn space(&self, dir: &Path) -> Result<(u64, u64), DiskError> {
        let mut w = self.lock();
        let (d, _) = Self::by_path(&mut w, dir)?;
        let total = d.dev.size_bytes;
        let used: u64 = match &d.content {
            Some(c) => du(c),
            None => d.files.values().map(|f| f.len() as u64).sum(),
        };
        Ok((total.saturating_sub(used), total))
    }

    pub async fn smart(&self, devnode: &str) -> Result<smart::SmartReport, DiskError> {
        let mut w = self.lock();
        Ok(Self::by_devnode(&mut w, devnode)?.smart.clone())
    }

    /// Test helper: sectors that cannot be read (pending) and sectors that
    /// cannot be written either; SMART counts the pending ones.
    pub fn set_bad_sectors(&self, name: &str, pending: &[u64], dead: &[u64]) {
        let mut w = self.lock();
        if let Some(d) = w.disks.get_mut(name) {
            d.bad = pending.to_vec();
            d.dead = dead.to_vec();
            d.smart.pending_sectors = Some(pending.len() as u64);
        }
    }

    /// Test helper: the filesystem has errors until repaired.
    pub fn set_fs_errors(&self, name: &str, errors: bool) {
        if let Some(d) = self.lock().disks.get_mut(name) {
            d.fs_errors = errors;
        }
    }

    pub fn self_test(&self, devnode: &str, long: bool) -> Result<(), DiskError> {
        let mut w = self.lock();
        let d = Self::by_devnode(&mut w, devnode)?;
        let passed = d.bad.is_empty() && d.dead.is_empty();
        d.smart.self_test = Some(smart::SelfTest {
            running: false,
            remaining_percent: None,
            status: Some("completed".into()),
            short_minutes: Some(2),
            long_minutes: Some(600),
            last: Some(smart::SelfTestResult {
                kind: if long {
                    "Extended offline"
                } else {
                    "Short offline"
                }
                .into(),
                passed,
                status: if passed {
                    "Completed without error".into()
                } else {
                    "Completed: read failure".into()
                },
                lifetime_hours: d.smart.power_on_hours,
                lba_first_error: d.bad.first().or(d.dead.first()).copied(),
            }),
        });
        Ok(())
    }

    pub fn check_start(&self, devnode: &str, check: Check) -> Result<CheckStatus, DiskError> {
        let mut w = self.lock();
        let d = Self::by_devnode(&mut w, devnode)?;
        if let Some((s, _)) = &d.check
            && s.state == CheckState::Running
        {
            return Err(DiskError::Invalid(format!(
                "a {} is already running",
                s.check.name()
            )));
        }
        if !check.read_only() && d.mounted_at.is_some() {
            return Err(DiskError::Invalid(format!(
                "{devnode} is mounted: unmount it first"
            )));
        }
        let s = CheckStatus::new(check, d.dev.size_bytes, 512);
        d.check = Some((s.clone(), std::time::Instant::now()));
        w.log.push(format!("check {} {devnode}", s.check.name()));
        Ok(s)
    }

    pub fn check_status(&self, devnode: &str) -> Option<CheckStatus> {
        let mut w = self.lock();
        let d = Self::by_devnode(&mut w, devnode).ok()?;
        let (mut s, started) = d.check.clone()?;
        if s.state == CheckState::Running {
            let f = (started.elapsed().as_secs_f64() / FAKE_CHECK.as_secs_f64()).min(1.0);
            s.bytes_done = (s.total_bytes as f64 * f) as u64;
            s.seconds_elapsed = started.elapsed().as_secs();
            if f >= 1.0 {
                match s.check.clone() {
                    Check::SurfaceScan | Check::QuickScan => {
                        for b in d.bad.iter().chain(&d.dead) {
                            s.bad_sectors.push(*b);
                        }
                        s.bad_count = s.bad_sectors.len() as u64;
                    }
                    Check::EraseTest => {
                        s.pass = 2;
                        // Writing fixes pending sectors: the drive reallocates
                        // the ones it had to replace.
                        let fixed = d.bad.len() as u64;
                        d.bad.clear();
                        d.smart.pending_sectors = Some(0);
                        d.smart.reallocated_sectors =
                            Some(d.smart.reallocated_sectors.unwrap_or(0) + fixed);
                        s.bad_sectors = d.dead.clone();
                        s.bad_count = d.dead.len() as u64;
                        // Every byte is zero: no partition, no files.
                        d.files.clear();
                        if let Some(c) = d.content.take() {
                            let _ = std::fs::remove_dir_all(c);
                        }
                        d.dev.partitions.clear();
                    }
                    Check::Filesystem { repair, .. } => {
                        if d.fs_errors {
                            if repair {
                                d.fs_errors = false;
                                s.state = CheckState::Repaired;
                            } else {
                                s.state = CheckState::FoundProblems;
                            }
                        }
                        s.output = vec![format!("fake fsck of {devnode}: done")];
                    }
                }
                if s.state == CheckState::Running {
                    s.state = if s.bad_count > 0 {
                        CheckState::FoundProblems
                    } else {
                        CheckState::Passed
                    };
                }
                s.finished_unix = Some(s.started_unix + s.seconds_elapsed);
                d.check = Some((s.clone(), started));
            }
        }
        Some(s)
    }

    pub fn check_stop(&self, devnode: &str) -> bool {
        let mut w = self.lock();
        let Ok(d) = Self::by_devnode(&mut w, devnode) else {
            return false;
        };
        match &mut d.check {
            Some((s, _)) if s.state == CheckState::Running => {
                s.state = CheckState::Stopped;
                s.message = Some("stopped on request".into());
                true
            }
            _ => false,
        }
    }

    /// Test helper: tamper with a disk's partition (simulates a clone or a
    /// re-format outside MagpieBox).
    pub fn set_fs_uuid(&self, name: &str, fs_uuid: &str) {
        let mut w = self.lock();
        if let Some(p) = w
            .disks
            .get_mut(name)
            .and_then(|d| d.dev.partitions.first_mut())
        {
            p.fs_uuid = Some(fs_uuid.into());
        }
    }
}

fn du(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => du(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// A disk that is currently unplugged (kept by the test).
#[derive(Debug, Clone)]
pub struct Detached(FakeDisk);

impl Detached {
    /// Change what SMART reports at the next plug-in.
    pub fn set_smart(&mut self, f: impl FnOnce(&mut smart::SmartReport)) {
        f(&mut self.0.smart);
    }

    /// Simulate a block-level clone or a re-format outside MagpieBox.
    pub fn set_fs_uuid(&mut self, fs_uuid: &str) {
        if let Some(p) = self.0.dev.partitions.first_mut() {
            p.fs_uuid = Some(fs_uuid.into());
        }
    }
}
