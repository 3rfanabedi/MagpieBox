//! Disk checks that run for hours (surface scan, erase test) or need the
//! disk unmounted (filesystem check), started by whoever has the rights
//! (`mb-diskd`, or the hub itself when it runs as root) and polled for
//! their status. One check per disk at a time; the last result stays
//! readable until the next check starts.
//!
//! The scans read and write the raw device with `O_DIRECT` in 1 MiB
//! pieces, so they do not fill the page cache. A piece that fails is read
//! again sector by sector to find the sectors that fail. The erase test
//! writes zeros to every sector (which makes the drive rewrite or replace
//! sectors it could not read) and then reads every sector back.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{DiskError, Filesystem};

/// One read or write.
const CHUNK: usize = 1024 * 1024;
/// Sectors listed by number; more are only counted.
pub const BAD_LISTED: usize = 1000;
/// A scan stops after this many failing sectors: the disk is failing and
/// reading the rest one sector at a time could take days.
pub const BAD_STOP: u64 = 10_000;
/// Quick scan: bytes read at each end of the disk (partition tables,
/// filesystem headers, and where a fake-capacity disk breaks).
pub const QUICK_EDGE: u64 = 64 * 1024 * 1024;
/// Quick scan: pieces of [`CHUNK`] read evenly spread in between.
pub const QUICK_PIECES: u64 = 256;
/// Lines of a filesystem check's output kept.
const OUTPUT_LINES: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    /// Read every sector; nothing is written.
    SurfaceScan,
    /// Read a sample in a minute or two (the first and last
    /// [`QUICK_EDGE`] bytes and [`QUICK_PIECES`] pieces spread over the
    /// disk); nothing is written. Run before a new disk is formatted.
    QuickScan,
    /// Write zeros to every sector, then read them back. Erases the disk.
    EraseTest,
    /// The filesystem on `part`; `repair` fixes what it finds.
    Filesystem {
        part: String,
        filesystem: Filesystem,
        repair: bool,
    },
}

impl Check {
    /// Reads only: may run while the disk is mounted, never changes it.
    pub fn read_only(&self) -> bool {
        matches!(self, Check::SurfaceScan | Check::QuickScan)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Check::SurfaceScan => "surface scan",
            Check::QuickScan => "quick scan",
            Check::EraseTest => "erase test",
            Check::Filesystem { repair: false, .. } => "filesystem check",
            Check::Filesystem { repair: true, .. } => "filesystem repair",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    /// Finished; nothing wrong found.
    Passed,
    /// Finished; the filesystem check fixed what it found.
    Repaired,
    /// Finished; bad sectors or filesystem errors were found.
    FoundProblems,
    /// Could not run to the end (the disk went away, a tool failed).
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckStatus {
    pub check: Check,
    pub state: CheckState,
    /// Seconds since 1970 (UTC).
    pub started_unix: u64,
    pub finished_unix: Option<u64>,
    pub seconds_elapsed: u64,
    /// Erase test: 1 writes, 2 reads back. Others: 1 of 1.
    pub pass: u8,
    pub passes: u8,
    /// In this pass.
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub sector_size: u32,
    /// The first [`BAD_LISTED`] failing sectors (numbers of `sector_size`).
    pub bad_sectors: Vec<u64>,
    pub bad_count: u64,
    pub message: Option<String>,
    /// Filesystem check: the end of the tool's output.
    #[serde(default)]
    pub output: Vec<String>,
}

impl CheckStatus {
    pub fn new(check: Check, total_bytes: u64, sector_size: u32) -> CheckStatus {
        let passes = if check == Check::EraseTest { 2 } else { 1 };
        CheckStatus {
            check,
            state: CheckState::Running,
            started_unix: unix_now(),
            finished_unix: None,
            seconds_elapsed: 0,
            pass: 1,
            passes,
            bytes_done: 0,
            total_bytes,
            sector_size,
            bad_sectors: Vec::new(),
            bad_count: 0,
            message: None,
            output: Vec::new(),
        }
    }

    fn bad(&mut self, sector: u64) {
        if self.bad_sectors.len() < BAD_LISTED && !self.bad_sectors.contains(&sector) {
            self.bad_sectors.push(sector);
        }
        self.bad_count += 1;
    }

    fn finish(&mut self, state: CheckState, message: Option<String>) {
        self.state = state;
        self.message = message;
        self.finished_unix = Some(unix_now());
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Paths of the filesystem tools.
#[derive(Debug, Clone)]
pub struct FsTools {
    pub e2fsck: PathBuf,
    pub xfs_repair: PathBuf,
}

impl Default for FsTools {
    fn default() -> Self {
        FsTools {
            e2fsck: "/usr/sbin/e2fsck".into(),
            xfs_repair: "/usr/sbin/xfs_repair".into(),
        }
    }
}

#[derive(Debug)]
struct Run {
    status: Arc<Mutex<CheckStatus>>,
    stop: Arc<AtomicBool>,
}

/// The checks of this process, by device node.
#[derive(Debug, Default)]
pub struct Runner {
    runs: Mutex<HashMap<String, Run>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Runner {
    /// Start `check` on the whole disk `devnode` (`size` bytes, sectors of
    /// `sector_size`). The caller has checked that the disk may be used.
    pub fn start(
        &self,
        devnode: &str,
        size: u64,
        sector_size: u32,
        check: Check,
        tools: &FsTools,
    ) -> Result<CheckStatus, DiskError> {
        // Only MagpieBox's own filesystems are checked or repaired; a
        // user's disk (NTFS, exFAT, Btrfs) is theirs to repair.
        if let Check::Filesystem { filesystem, .. } = &check
            && !filesystem.formattable()
        {
            return Err(DiskError::Invalid(format!(
                "MagpieBox checks ext4 and XFS only, not {}",
                filesystem.title()
            )));
        }
        let mut runs = lock(&self.runs);
        if let Some(r) = runs.get(devnode)
            && lock(&r.status).state == CheckState::Running
        {
            return Err(DiskError::Invalid(format!(
                "a {} is already running on {devnode}",
                lock(&r.status).check.name()
            )));
        }
        let sector_size = if sector_size.is_power_of_two() && (512..=4096).contains(&sector_size) {
            sector_size
        } else {
            512
        };
        let status = Arc::new(Mutex::new(CheckStatus::new(
            check.clone(),
            size,
            sector_size,
        )));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp, dev, tools) = (
            status.clone(),
            stop.clone(),
            PathBuf::from(devnode),
            tools.clone(),
        );
        std::thread::Builder::new()
            .name("disk-check".into())
            .spawn(move || {
                let started = Instant::now();
                match &check {
                    Check::SurfaceScan => scan_device(&dev, &st, &sp, false, started),
                    Check::QuickScan => match open_device(&dev, false) {
                        Ok(f) => quick_scan(&f, &st, &sp, started),
                        Err(e) => lock(&st).finish(CheckState::Failed, Some(e)),
                    },
                    Check::EraseTest => scan_device(&dev, &st, &sp, true, started),
                    Check::Filesystem {
                        part,
                        filesystem,
                        repair,
                    } => fs_check(
                        &tools,
                        Path::new(part),
                        *filesystem,
                        *repair,
                        &st,
                        &sp,
                        started,
                    ),
                }
                lock(&st).seconds_elapsed = started.elapsed().as_secs();
            })
            .map_err(DiskError::io)?;
        let first = lock(&status).clone();
        runs.insert(devnode.to_string(), Run { status, stop });
        Ok(first)
    }

    /// The running or last check on `devnode`.
    pub fn status(&self, devnode: &str) -> Option<CheckStatus> {
        lock(&self.runs)
            .get(devnode)
            .map(|r| lock(&r.status).clone())
    }

    /// Ask the running check to stop (it stops within one piece).
    pub fn stop(&self, devnode: &str) -> bool {
        match lock(&self.runs).get(devnode) {
            Some(r) if lock(&r.status).state == CheckState::Running => {
                r.stop.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------- scans

/// Reads and writes at byte offsets (the device, or a test double).
pub trait Device {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()>;
    fn write_at(&self, buf: &[u8], offset: u64) -> std::io::Result<()>;
    fn sync(&self) -> std::io::Result<()>;
}

impl Device for std::fs::File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        FileExt::read_exact_at(self, buf, offset)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> std::io::Result<()> {
        FileExt::write_all_at(self, buf, offset)
    }
    fn sync(&self) -> std::io::Result<()> {
        self.sync_data()
    }
}

/// A buffer of `len` bytes aligned to 4096 (as `O_DIRECT` needs), without
/// unsafe code: a larger allocation and an aligned window into it.
struct Aligned {
    buf: Vec<u8>,
    start: usize,
    len: usize,
}

impl Aligned {
    fn new(len: usize) -> Aligned {
        let buf = vec![0u8; len + 4096];
        let start = buf.as_ptr().align_offset(4096).min(4096);
        Aligned { buf, start, len }
    }
    fn get(&mut self, n: usize) -> &mut [u8] {
        let n = n.min(self.len);
        &mut self.buf[self.start..self.start + n]
    }
}

fn open_device(dev: &Path, write: bool) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(rustix::fs::OFlags::DIRECT.bits() as i32)
        .open(dev)
        .map_err(|e| format!("could not open {}: {e}", dev.display()))
}

/// Where a quick scan reads on a disk of `total` bytes: (offset, length)
/// pieces in order, whole sectors, not overlapping.
pub fn quick_plan(total: u64, sector: u64) -> Vec<(u64, u64)> {
    let total = total - total % sector;
    let chunk = CHUNK as u64;
    if total <= 2 * QUICK_EDGE + QUICK_PIECES * chunk {
        // A small disk: read all of it.
        let mut v = Vec::new();
        let mut off = 0;
        while off < total {
            let n = (total - off).min(chunk);
            v.push((off, n));
            off += n;
        }
        return v;
    }
    let mut v = Vec::new();
    let mut add = |from: u64, to: u64| {
        let mut off = from;
        while off < to {
            let n = (to - off).min(chunk);
            v.push((off, n));
            off += n;
        }
    };
    add(0, QUICK_EDGE);
    let (lo, hi) = (QUICK_EDGE, total - QUICK_EDGE);
    let step = (hi - lo) / (QUICK_PIECES + 1);
    for i in 1..=QUICK_PIECES {
        let at = lo + step * i;
        let at = at - at % sector;
        add(at, (at + chunk).min(hi));
    }
    add(hi, total);
    v
}

/// The quick scan over any [`Device`]: read the pieces of [`quick_plan`];
/// a piece that fails is read sector by sector. `total_bytes` in the
/// status becomes the bytes it reads.
pub fn quick_scan(dev: &dyn Device, st: &Mutex<CheckStatus>, stop: &AtomicBool, started: Instant) {
    let (total, sector) = {
        let s = lock(st);
        (s.total_bytes, u64::from(s.sector_size))
    };
    let plan = quick_plan(total, sector);
    let reading: u64 = plan.iter().map(|p| p.1).sum();
    lock(st).total_bytes = reading;
    let mut buf = Aligned::new(CHUNK);
    let mut done = 0u64;
    let mut slow = 0u32;
    for (off, n) in plan {
        if stop.load(Ordering::Relaxed) {
            lock(st).finish(CheckState::Stopped, Some("stopped on request".into()));
            return;
        }
        let t = Instant::now();
        let piece = buf.get(n as usize);
        if dev.read_at(piece, off).is_err() {
            let mut s_off = off;
            while s_off < off + n {
                let one = &mut buf.get(n as usize)[..sector as usize];
                if dev.read_at(one, s_off).is_err() {
                    let mut s = lock(st);
                    s.bad(s_off / sector);
                    if s.bad_count >= BAD_STOP {
                        s.finish(
                            CheckState::FoundProblems,
                            Some(format!(
                                "stopped after {BAD_STOP} failing sectors: the disk is failing"
                            )),
                        );
                        return;
                    }
                }
                s_off += sector;
            }
        } else if t.elapsed() > Duration::from_secs(5) {
            // 1 MiB taking seconds: the drive is retrying reads.
            slow += 1;
        }
        done += n;
        let mut s = lock(st);
        s.bytes_done = done;
        s.seconds_elapsed = started.elapsed().as_secs();
    }
    let mut s = lock(st);
    if s.bad_count > 0 {
        let n = s.bad_count;
        s.finish(
            CheckState::FoundProblems,
            Some(format!(
                "{n} sector{} of the sample could not be read",
                if n == 1 { "" } else { "s" }
            )),
        );
    } else if slow >= 3 {
        s.finish(
            CheckState::FoundProblems,
            Some(format!(
                "{slow} pieces of the sample took more than 5 seconds each to read: the disk is struggling"
            )),
        );
    } else {
        s.finish(CheckState::Passed, None);
    }
}

fn scan_device(
    dev: &Path,
    st: &Mutex<CheckStatus>,
    stop: &AtomicBool,
    write: bool,
    started: Instant,
) {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(rustix::fs::OFlags::DIRECT.bits() as i32)
        .open(dev);
    match file {
        Ok(f) => scan(&f, st, stop, write, started),
        Err(e) => lock(st).finish(
            CheckState::Failed,
            Some(format!("could not open {}: {e}", dev.display())),
        ),
    }
}

/// The scan itself, over any [`Device`] (tests use one with bad sectors).
pub fn scan(
    dev: &dyn Device,
    st: &Mutex<CheckStatus>,
    stop: &AtomicBool,
    write: bool,
    started: Instant,
) {
    let (total, sector) = {
        let s = lock(st);
        (s.total_bytes, u64::from(s.sector_size))
    };
    // Whole sectors only.
    let total = total - total % sector;
    let mut buf = Aligned::new(CHUNK);
    let passes: &[bool] = if write { &[true, false] } else { &[false] };
    for (i, &writing) in passes.iter().enumerate() {
        {
            let mut s = lock(st);
            s.pass = u8::try_from(i + 1).unwrap_or(1);
            s.bytes_done = 0;
        }
        let mut off = 0u64;
        while off < total {
            if stop.load(Ordering::Relaxed) {
                lock(st).finish(CheckState::Stopped, Some("stopped on request".into()));
                return;
            }
            let n = usize::try_from((total - off).min(CHUNK as u64)).unwrap_or(CHUNK);
            let piece = buf.get(n);
            let ok = if writing {
                piece.fill(0);
                dev.write_at(piece, off).is_ok()
            } else {
                dev.read_at(piece, off).is_ok() && (!write || piece.iter().all(|b| *b == 0))
            };
            if !ok {
                // Find the sectors that fail, one at a time.
                let mut s_off = off;
                while s_off < off + n as u64 {
                    let one = &mut buf.get(n)[..sector as usize];
                    let good = if writing {
                        one.fill(0);
                        dev.write_at(one, s_off).is_ok()
                    } else {
                        dev.read_at(one, s_off).is_ok() && (!write || one.iter().all(|b| *b == 0))
                    };
                    if !good {
                        let mut s = lock(st);
                        s.bad(s_off / sector);
                        if s.bad_count >= BAD_STOP {
                            s.finish(
                                CheckState::FoundProblems,
                                Some(format!(
                                    "stopped after {BAD_STOP} failing sectors: the disk is failing"
                                )),
                            );
                            return;
                        }
                    }
                    s_off += sector;
                }
            }
            off += n as u64;
            let mut s = lock(st);
            s.bytes_done = off;
            s.seconds_elapsed = started.elapsed().as_secs();
        }
        if writing && let Err(e) = dev.sync() {
            lock(st).finish(
                CheckState::Failed,
                Some(format!("the disk did not confirm the writes: {e}")),
            );
            return;
        }
    }
    let mut s = lock(st);
    if s.bad_count == 0 {
        s.finish(CheckState::Passed, None);
    } else {
        let n = s.bad_count;
        s.finish(
            CheckState::FoundProblems,
            Some(format!(
                "{n} sector{} could not be {}",
                if n == 1 { "" } else { "s" },
                if write {
                    "written and read back"
                } else {
                    "read"
                }
            )),
        );
    }
}

// ---------------------------------------------------------------- filesystems

/// The command for a filesystem check: never anything but a check (`-n`)
/// unless `repair`.
/// None for a filesystem MagpieBox does not check (a user's disk).
pub fn fs_command(tools: &FsTools, part: &Path, fs: Filesystem, repair: bool) -> Option<Command> {
    let mut cmd = match fs {
        Filesystem::Ext4 => {
            let mut c = Command::new(&tools.e2fsck);
            c.arg("-f").arg(if repair { "-y" } else { "-n" });
            c
        }
        Filesystem::Xfs => {
            let mut c = Command::new(&tools.xfs_repair);
            if !repair {
                c.arg("-n");
            }
            c
        }
        Filesystem::Btrfs | Filesystem::Ntfs | Filesystem::Exfat => return None,
    };
    cmd.arg(part)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Some(cmd)
}

/// What a filesystem tool's exit code means.
pub fn fs_outcome(fs: Filesystem, repair: bool, code: Option<i32>) -> (CheckState, Option<String>) {
    use CheckState::*;
    match (fs, repair, code) {
        (_, _, Some(0)) => (Passed, None),
        // e2fsck: 1 and 2 = errors corrected; 4 = errors left (with -n:
        // errors found); 8 and up = it could not run.
        (Filesystem::Ext4, true, Some(1..=3)) => (Repaired, Some("errors were found and fixed".into())),
        (Filesystem::Ext4, false, Some(4)) => (FoundProblems, Some("the filesystem has errors: run the repair".into())),
        (Filesystem::Ext4, true, Some(c)) if c & 4 != 0 && c < 8 => {
            (FoundProblems, Some("some errors could not be fixed".into()))
        }
        // xfs_repair -n: 1 = corruption found. xfs_repair: 2 = the log
        // must be replayed by mounting first.
        (Filesystem::Xfs, false, Some(1)) => (FoundProblems, Some("the filesystem has errors: run the repair".into())),
        (Filesystem::Xfs, true, Some(2)) => (
            Failed,
            Some("the filesystem log must be replayed first: plug the disk in again so it is mounted, then repair".into()),
        ),
        (_, _, Some(c)) => (Failed, Some(format!("the check tool ended with code {c}"))),
        (_, _, None) => (Failed, Some("the check tool was stopped".into())),
    }
}

fn fs_check(
    tools: &FsTools,
    part: &Path,
    fs: Filesystem,
    repair: bool,
    st: &Arc<Mutex<CheckStatus>>,
    stop: &AtomicBool,
    started: Instant,
) {
    let Some(mut cmd) = fs_command(tools, part, fs, repair) else {
        lock(st).finish(
            CheckState::Failed,
            Some(format!("MagpieBox does not check {}", fs.title())),
        );
        return;
    };
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            lock(st).finish(
                CheckState::Failed,
                Some(format!("could not start the check: {e}")),
            );
            return;
        }
    };
    let mut readers = Vec::new();
    for out in [
        child
            .stdout
            .take()
            .map(|o| Box::new(o) as Box<dyn std::io::Read + Send>),
        child
            .stderr
            .take()
            .map(|o| Box::new(o) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let st = st.clone();
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let line: String = line.chars().take(300).collect();
                let mut s = lock(&st);
                s.output.push(line);
                if s.output.len() > OUTPUT_LINES {
                    s.output.remove(0);
                }
            }
        }));
    }
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) => {}
            Err(e) => {
                lock(st).finish(CheckState::Failed, Some(e.to_string()));
                return;
            }
        }
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            for r in readers {
                let _ = r.join();
            }
            lock(st).finish(CheckState::Stopped, Some("stopped on request".into()));
            return;
        }
        lock(st).seconds_elapsed = started.elapsed().as_secs();
        std::thread::sleep(Duration::from_millis(500));
    };
    for r in readers {
        let _ = r.join();
    }
    let (state, message) = fs_outcome(fs, repair, code);
    lock(st).finish(state, message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A disk in memory whose listed sectors fail to read, until written.
    struct Bad {
        data: RefCell<Vec<u8>>,
        bad: RefCell<Vec<u64>>,
        sector: u64,
        /// Sectors that fail to write too (worn out for good).
        dead: Vec<u64>,
    }

    impl Bad {
        fn hit(&self, off: u64, len: usize) -> Vec<u64> {
            let (a, b) = (off / self.sector, (off + len as u64).div_ceil(self.sector));
            (a..b).collect()
        }
    }

    impl Device for Bad {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
            if self
                .hit(offset, buf.len())
                .iter()
                .any(|s| self.bad.borrow().contains(s) || self.dead.contains(s))
            {
                return Err(std::io::Error::other("unreadable"));
            }
            let d = self.data.borrow();
            buf.copy_from_slice(&d[offset as usize..offset as usize + buf.len()]);
            Ok(())
        }
        fn write_at(&self, buf: &[u8], offset: u64) -> std::io::Result<()> {
            let hit = self.hit(offset, buf.len());
            if hit.iter().any(|s| self.dead.contains(s)) {
                return Err(std::io::Error::other("write failed"));
            }
            // Writing a pending sector fixes it.
            self.bad.borrow_mut().retain(|s| !hit.contains(s));
            self.data.borrow_mut()[offset as usize..offset as usize + buf.len()]
                .copy_from_slice(buf);
            Ok(())
        }
        fn sync(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn disk(size: usize, bad: &[u64], dead: &[u64]) -> Bad {
        Bad {
            data: RefCell::new(vec![7u8; size]),
            bad: RefCell::new(bad.to_vec()),
            sector: 512,
            dead: dead.to_vec(),
        }
    }

    fn run(d: &Bad, size: u64, check: Check) -> CheckStatus {
        let write = check == Check::EraseTest;
        let st = Mutex::new(CheckStatus::new(check, size, 512));
        scan(d, &st, &AtomicBool::new(false), write, Instant::now());
        lock(&st).clone()
    }

    #[test]
    fn the_quick_plan_reads_both_ends_and_a_spread_sample() {
        let tb = 4_000_787_030_016u64;
        let plan = super::quick_plan(tb, 512);
        let read: u64 = plan.iter().map(|p| p.1).sum();
        assert_eq!(read, 2 * QUICK_EDGE + QUICK_PIECES * CHUNK as u64);
        assert_eq!(plan[0].0, 0);
        let last = plan.last().unwrap();
        assert_eq!(
            last.0 + last.1,
            tb - tb % 512,
            "reads up to the last sector"
        );
        for w in plan.windows(2) {
            assert!(w[0].0 + w[0].1 <= w[1].0, "in order, no overlap: {w:?}");
        }
        assert!(plan.iter().all(|p| p.0 % 512 == 0 && p.1 % 512 == 0));
        // A small disk is read whole.
        let small = 3 * CHUNK as u64 + 4096;
        let plan = super::quick_plan(small, 512);
        assert_eq!(plan.iter().map(|p| p.1).sum::<u64>(), small);
    }

    #[test]
    fn a_quick_scan_finds_unreadable_sectors_in_its_sample_and_writes_nothing() {
        let size = 3 * CHUNK + 4096;
        let d = disk(size, &[5, 6150], &[]);
        let st = Mutex::new(CheckStatus::new(Check::QuickScan, size as u64, 512));
        super::quick_scan(&d, &st, &AtomicBool::new(false), Instant::now());
        let s = lock(&st).clone();
        assert_eq!(s.state, CheckState::FoundProblems, "{s:?}");
        assert_eq!(s.bad_sectors, vec![5, 6150]);
        assert_eq!(s.bytes_done, size as u64);
        assert!(
            d.data.borrow().iter().all(|b| *b == 7),
            "a scan never writes"
        );
        let clean = disk(size, &[], &[]);
        let st = Mutex::new(CheckStatus::new(Check::QuickScan, size as u64, 512));
        super::quick_scan(&clean, &st, &AtomicBool::new(false), Instant::now());
        assert_eq!(lock(&st).state, CheckState::Passed);
    }

    #[test]
    fn a_surface_scan_finds_unreadable_sectors_and_writes_nothing() {
        // 3 MiB and a bit: the last piece is short.
        let size = 3 * CHUNK + 4096;
        let d = disk(size, &[5, 2050, 6150], &[]);
        let s = run(&d, size as u64, Check::SurfaceScan);
        assert_eq!(s.state, CheckState::FoundProblems, "{s:?}");
        assert_eq!(s.bad_sectors, vec![5, 2050, 6150]);
        assert_eq!(s.bytes_done, size as u64);
        assert!(
            d.data.borrow().iter().all(|b| *b == 7),
            "a scan never writes"
        );
        let clean = disk(size, &[], &[]);
        assert_eq!(
            run(&clean, size as u64, Check::SurfaceScan).state,
            CheckState::Passed
        );
    }

    #[test]
    fn the_erase_test_fixes_pending_sectors_and_reports_dead_ones() {
        let size = 2 * CHUNK;
        // Pending sectors are rewritten and read back fine.
        let d = disk(size, &[3, 3000], &[]);
        let s = run(&d, size as u64, Check::EraseTest);
        assert_eq!(s.state, CheckState::Passed, "{s:?}");
        assert_eq!((s.pass, s.passes), (2, 2));
        assert!(
            d.data.borrow().iter().all(|b| *b == 0),
            "every sector is zero"
        );
        // A sector that cannot be written is reported once per pass.
        let d = disk(size, &[], &[100]);
        let s = run(&d, size as u64, Check::EraseTest);
        assert_eq!(s.state, CheckState::FoundProblems, "{s:?}");
        assert_eq!(s.bad_sectors, vec![100]);
    }

    #[test]
    fn a_scan_stops_when_asked() {
        let size = 4 * CHUNK;
        let d = disk(size, &[], &[]);
        let st = Mutex::new(CheckStatus::new(Check::SurfaceScan, size as u64, 512));
        scan(&d, &st, &AtomicBool::new(true), false, Instant::now());
        assert_eq!(lock(&st).state, CheckState::Stopped);
    }

    #[test]
    fn filesystem_checks_only_repair_when_asked() {
        let t = FsTools::default();
        let args = |fs, repair| -> Vec<String> {
            fs_command(&t, Path::new("/dev/sdz1"), fs, repair)
                .unwrap()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(args(Filesystem::Ext4, false), ["-f", "-n", "/dev/sdz1"]);
        assert_eq!(args(Filesystem::Ext4, true), ["-f", "-y", "/dev/sdz1"]);
        assert_eq!(args(Filesystem::Xfs, false), ["-n", "/dev/sdz1"]);
        assert_eq!(args(Filesystem::Xfs, true), ["/dev/sdz1"]);
        assert_eq!(
            fs_outcome(Filesystem::Ext4, false, Some(4)).0,
            CheckState::FoundProblems
        );
        assert_eq!(
            fs_outcome(Filesystem::Ext4, true, Some(1)).0,
            CheckState::Repaired
        );
        assert_eq!(
            fs_outcome(Filesystem::Ext4, true, Some(8)).0,
            CheckState::Failed
        );
        assert_eq!(
            fs_outcome(Filesystem::Xfs, false, Some(1)).0,
            CheckState::FoundProblems
        );
        assert_eq!(
            fs_outcome(Filesystem::Xfs, false, Some(0)).0,
            CheckState::Passed
        );
    }

    #[test]
    fn a_runner_keeps_one_check_per_disk_and_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("disk.img");
        std::fs::write(&img, vec![1u8; 2 * CHUNK]).unwrap();
        let r = Runner::default();
        // tmpfs has no O_DIRECT: the scan may fail to open; either way it
        // ends and its status stays readable.
        let dev = img.to_string_lossy().into_owned();
        r.start(
            &dev,
            2 * CHUNK as u64,
            512,
            Check::SurfaceScan,
            &FsTools::default(),
        )
        .unwrap();
        for _ in 0..100 {
            if r.status(&dev).unwrap().state != CheckState::Running {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = r.status(&dev).unwrap();
        assert!(
            matches!(s.state, CheckState::Passed | CheckState::Failed),
            "{s:?}"
        );
        assert!(!r.stop(&dev), "nothing running to stop");
    }
}
