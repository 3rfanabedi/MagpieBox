//! Wrapper around the `restic` binary (plan Phase 3).
//!
//! * The version is checked once ([`MIN_VERSION`]); every run records it.
//! * Every call has a deadline ([`Timeouts`]); backups also stop when restic
//!   goes silent. Spike S3 showed restic can retry forever.
//! * Results are classified by exit code first (0 ok, 1 fatal, 3 partial
//!   backup, 10 no repository, 11 locked, 12 wrong password), then by the
//!   `exit_error` JSON line.
//! * The environment is cleared; restic gets only the repository password,
//!   an on-disk `TMPDIR` and its cache directory.
//! * Read-only work (snapshots, check, restore) can run with `--no-lock`; a
//!   lock attempt on a read-only mount would otherwise hang.

pub mod json;
pub mod orphans;
pub mod run;

use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::{process::Command, sync::watch};
use zeroize::Zeroizing;

pub use json::{BackupSummary, CheckSummary, ItemError, RestoreSummary, Snapshot, Status};
pub use run::Limits;

/// Clear `cmd`'s environment (nothing of the caller's leaks into restic),
/// keeping only what the system itself needs: on Windows a program without
/// `SystemRoot` cannot start networking or get random numbers, and hangs.
pub fn clean_env<C: std::borrow::BorrowMut<Command>>(mut cmd: C) -> C {
    let c = cmd.borrow_mut();
    c.env_clear();
    #[cfg(windows)]
    for k in ["SystemRoot", "windir", "SystemDrive"] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    cmd
}

/// End a process and everything it started (`taskkill /T /F`): Windows has
/// no process-group signal for a service's children.
#[cfg(windows)]
pub fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("taskkill.exe")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Oldest restic MagpieBox runs with (decision 2026-10-25).
pub const MIN_VERSION: Version = Version {
    major: 0,
    minor: 18,
    patch: 0,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// Parse `restic version` output: `restic 0.18.0 compiled with go1.24.4 …`.
    pub fn parse_output(s: &str) -> Option<Version> {
        let v = s.split_whitespace().nth(1)?;
        let v = v.trim_start_matches('v');
        let mut it = v
            .split(|c: char| !c.is_ascii_digit())
            .take(3)
            .map(str::parse::<u32>);
        Some(Version {
            major: it.next()?.ok()?,
            minor: it.next()?.ok()?,
            patch: it.next().and_then(Result::ok).unwrap_or(0),
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ResticError {
    #[error("could not run restic: {0}")]
    Spawn(String),
    #[error("restic {found} is too old; MagpieBox needs {min} or newer")]
    TooOld { found: Version, min: Version },
    #[error("restic did not finish within {0:?}")]
    Timeout(Duration),
    #[error("storage unreachable: {0}")]
    Unreachable(String),
    /// The storage refused more data (HTTP 507: its space or a quota is
    /// used up); restic would retry forever, so it is stopped at once.
    #[error("the storage is full: {0}")]
    Full(String),
    #[error("restic printed nothing for {0:?} and was stopped")]
    Idle(Duration),
    #[error("cancelled")]
    Cancelled,
    #[error("repository does not exist: {0}")]
    RepoMissing(String),
    #[error("repository is locked: {0}")]
    Locked(String),
    #[error("wrong repository password")]
    WrongPassword,
    #[error("restic failed (exit {code}): {message}")]
    Failed { code: i32, message: String },
    #[error("unexpected restic output: {0}")]
    Parse(String),
    #[error("{0}")]
    Invalid(String),
}

/// A restore error that only means a file's mode was not set:
/// `chmod <path>: operation not permitted`.
fn mode_not_kept(e: &json::ItemError) -> bool {
    e.during == "restore"
        && e.message.starts_with("chmod ")
        && e.message.ends_with(": operation not permitted")
}

fn classify(o: &run::Output) -> ResticError {
    let code = o.exit_error.as_ref().map(|e| e.0).or(o.code).unwrap_or(-1);
    match code {
        10 => ResticError::RepoMissing(o.reason()),
        11 => ResticError::Locked(o.reason()),
        12 => ResticError::WrongPassword,
        130 => ResticError::Cancelled,
        _ => ResticError::Failed {
            code,
            message: o.reason(),
        },
    }
}

/// Deadlines per kind of call. Generous: they exist to catch hangs, not to
/// limit big repositories.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// init, snapshots, forget.
    pub quick: Duration,
    pub backup: Duration,
    /// A backup prints a progress line every 5 s; silence means a hang.
    pub backup_idle: Duration,
    pub check: Duration,
    pub prune: Duration,
    pub restore: Duration,
    /// [`Restic::probe`]: is the storage there and does it accept us?
    pub probe: Duration,
    /// Give up when restic keeps retrying a failing backend this long.
    pub unreachable: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        const H: u64 = 3600;
        Timeouts {
            quick: Duration::from_secs(10 * 60),
            backup: Duration::from_secs(48 * H),
            backup_idle: Duration::from_secs(30 * 60),
            check: Duration::from_secs(48 * H),
            prune: Duration::from_secs(24 * H),
            restore: Duration::from_secs(48 * H),
            probe: Duration::from_secs(60),
            unreachable: Duration::from_secs(10 * 60),
        }
    }
}

/// A repository and its password. `Debug` never shows the password.
pub struct Repo {
    /// A directory, or a restic backend URL such as `sftp:user@host:/path`,
    /// `rest:https://host/`, `s3:https://host/bucket/prefix`, `rclone:remote:path`.
    pub location: PathBuf,
    password: Zeroizing<String>,
    /// Backend credentials (e.g. `AWS_SECRET_ACCESS_KEY`), only ever given
    /// to restic through its environment.
    env: Vec<(String, Zeroizing<String>)>,
    /// Global arguments for the backend, e.g. `-o sftp.command=…` or
    /// `--cacert <file>`.
    args: Vec<OsString>,
    /// Speed limits for this repository's traffic (none by default).
    bandwidth: Bandwidth,
}

/// restic's `--limit-upload` / `--limit-download`, in KiB/s; 0 = no limit.
/// restic applies them to everything it sends to or reads from the
/// repository's backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bandwidth {
    #[serde(default)]
    pub upload_kib: u32,
    #[serde(default)]
    pub download_kib: u32,
}

impl Bandwidth {
    /// The slowest limit accepted (KiB/s), below which a job would crawl.
    pub const MIN_KIB: u32 = 16;
    /// The fastest limit accepted (KiB/s), about 80 Gbit/s.
    pub const MAX_KIB: u32 = 10_000_000;

    pub fn is_unlimited(&self) -> bool {
        self.upload_kib == 0 && self.download_kib == 0
    }

    /// Each limit is 0 (none) or within [`Self::MIN_KIB`]..=[`Self::MAX_KIB`].
    pub fn check(&self) -> Result<(), String> {
        for (what, v) in [("upload", self.upload_kib), ("download", self.download_kib)] {
            if v != 0 && !(Self::MIN_KIB..=Self::MAX_KIB).contains(&v) {
                return Err(format!(
                    "the {what} limit must be 0 (none) or {}-{} KiB/s",
                    Self::MIN_KIB,
                    Self::MAX_KIB
                ));
            }
        }
        Ok(())
    }

    /// restic's global options for these limits.
    pub fn args(&self) -> Vec<OsString> {
        let mut a = Vec::new();
        if self.upload_kib > 0 {
            a.push(format!("--limit-upload={}", self.upload_kib).into());
        }
        if self.download_kib > 0 {
            a.push(format!("--limit-download={}", self.download_kib).into());
        }
        a
    }
}

impl Repo {
    pub fn new(location: PathBuf, password: Zeroizing<String>) -> Repo {
        Repo {
            location,
            password,
            env: Vec::new(),
            args: Vec::new(),
            bandwidth: Bandwidth::default(),
        }
    }

    /// The same repository with these speed limits.
    pub fn with_bandwidth(mut self, bandwidth: Bandwidth) -> Repo {
        self.bandwidth = bandwidth;
        self
    }

    pub fn bandwidth(&self) -> Bandwidth {
        self.bandwidth
    }

    /// The same password and backend settings at another location (one
    /// password per source, one repository per destination).
    pub fn with_location(&self, location: PathBuf) -> Repo {
        Repo {
            location,
            password: self.password.clone(),
            env: self.env.clone(),
            args: self.args.clone(),
            bandwidth: self.bandwidth,
        }
    }

    /// The same password with these backend credentials and options.
    pub fn with_backend(
        &self,
        location: PathBuf,
        env: Vec<(String, Zeroizing<String>)>,
        args: Vec<OsString>,
    ) -> Repo {
        Repo {
            location,
            password: self.password.clone(),
            env,
            args,
            bandwidth: self.bandwidth,
        }
    }
}

impl Repo {
    /// The repository password, for handing a job to an agent (which runs
    /// restic itself). Never log it.
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Backend credentials, for a process that serves this repository.
    pub fn env(&self) -> &[(String, Zeroizing<String>)] {
        &self.env
    }

    /// Backend options (e.g. `-o sftp.command=…`, `--cacert <file>`).
    pub fn args(&self) -> &[OsString] {
        &self.args
    }
}

impl fmt::Debug for Repo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repo")
            .field("location", &self.location)
            .field("password", &"<redacted>")
            .field(
                "env",
                &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .field("args", &self.args)
            .finish()
    }
}

/// What [`Restic::probe`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// Reachable, credentials accepted, a repository is there.
    Repository,
    /// Reachable and accepted, no repository yet (restic exit 10).
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    /// Normal locking (needs a writable repository).
    Normal,
    /// `--no-lock`: for read-only mounts. Only for commands that do not
    /// modify the repository.
    None,
}

/// `--read-data-subset n/m`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subset {
    pub n: u32,
    pub m: u32,
}

#[derive(Debug, Clone, Default)]
pub struct BackupSpec {
    /// Absolute paths.
    pub paths: Vec<PathBuf>,
    /// restic `--exclude` patterns.
    pub excludes: Vec<String>,
    pub tags: Vec<String>,
    pub host: String,
    pub one_file_system: bool,
    /// Decide "unchanged" by size and mtime only: for network mounts
    /// (rclone, FUSE) whose inode numbers and ctimes are not stable.
    pub ignore_inode: bool,
    /// Instead of `paths`: save a command's standard output as one file
    /// (`--stdin-from-command`; a failing command fails the backup).
    pub stdin: Option<StdinSource>,
    /// Read every file again, even those whose size and time look
    /// unchanged (`--force`, a full backup).
    pub force: bool,
}

/// A command whose output is backed up, e.g. a database dump.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StdinSource {
    /// File name in the snapshot, e.g. `postgres-app.dump` (restic 0.18
    /// refuses names with a directory part).
    pub filename: String,
    /// Program and arguments (no shell).
    pub command: Vec<String>,
    /// Extra environment for restic and so the command: secrets it needs
    /// stay out of the process list. Never serialized or printed.
    #[serde(skip)]
    pub env: Vec<(String, zeroize::Zeroizing<String>)>,
}

impl std::fmt::Debug for StdinSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdinSource")
            .field("filename", &self.filename)
            .field("command", &self.command)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct BackupOutcome {
    pub summary: BackupSummary,
    pub snapshot_id: String,
    /// Snapshot created, but not everything was saved: exit code 3 (some
    /// files could not be read) or a source path that does not exist.
    pub partial: bool,
    /// restic 0.18 skips a missing source path and still exits 0; it only
    /// says so in a plain-text line.
    pub missing_paths: Vec<String>,
    pub item_errors: Vec<ItemError>,
    pub item_errors_dropped: u64,
}

#[derive(Debug, Clone)]
pub struct CheckOutcome {
    pub ok: bool,
    pub summary: CheckSummary,
    pub messages: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Restic {
    binary: PathBuf,
    version: Version,
    tmp_dir: PathBuf,
    cache_dir: PathBuf,
    pub timeouts: Timeouts,
}

fn is_snapshot_id(s: &str) -> bool {
    (8..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Restic {
    /// Find out the version of `binary` and refuse anything older than
    /// [`MIN_VERSION`]. `tmp_dir` must be on disk (not a small tmpfs).
    pub async fn detect(
        binary: &Path,
        tmp_dir: &Path,
        cache_dir: &Path,
    ) -> Result<Restic, ResticError> {
        let mut cmd = Command::new(binary);
        clean_env(&mut cmd).arg("version");
        let o = run::run(cmd, Limits::new(Duration::from_secs(30)), None, &mut |_| {
            true
        })
        .await?;
        let version = Version::parse_output(&o.stdout)
            .ok_or_else(|| ResticError::Parse(format!("version: {}", o.stdout.trim())))?;
        if version < MIN_VERSION {
            return Err(ResticError::TooOld {
                found: version,
                min: MIN_VERSION,
            });
        }
        Ok(Restic {
            binary: binary.to_path_buf(),
            version,
            tmp_dir: tmp_dir.to_path_buf(),
            cache_dir: cache_dir.to_path_buf(),
            timeouts: Timeouts::default(),
        })
    }

    pub fn version(&self) -> Version {
        self.version
    }

    pub fn timeouts(&self) -> Timeouts {
        self.timeouts
    }

    pub fn set_timeouts(&mut self, t: Timeouts) {
        self.timeouts = t;
    }

    fn limits(&self, timeout: Duration) -> Limits {
        Limits::new(timeout).unreachable_after(self.timeouts.unreachable)
    }

    fn cmd(&self, repo: &Repo, lock: Lock) -> Command {
        let mut cmd = Command::new(&self.binary);
        clean_env(&mut cmd)
            .env("RESTIC_PASSWORD", repo.password.as_str())
            // TMPDIR on Linux, TMP/TEMP on Windows.
            .env("TMPDIR", &self.tmp_dir)
            .env("TMP", &self.tmp_dir)
            .env("TEMP", &self.tmp_dir)
            .env("RESTIC_CACHE_DIR", &self.cache_dir);
        for (k, v) in &repo.env {
            cmd.env(k, v.as_str());
        }
        cmd.args(&repo.args);
        cmd.args(repo.bandwidth.args());
        cmd.arg("--json").arg("--repo").arg(&repo.location);
        if lock == Lock::None {
            cmd.arg("--no-lock");
        }
        cmd
    }

    /// Is the storage reachable, and does it accept the credentials? Reads
    /// the repository config only; bounded by [`Timeouts::probe`].
    pub async fn probe(&self, repo: &Repo) -> Result<Probe, ResticError> {
        let mut cmd = self.cmd(repo, Lock::None);
        cmd.arg("cat").arg("config");
        let limits = Limits::new(self.timeouts.probe).unreachable_after(self.timeouts.probe / 2);
        let o = run::run(cmd, limits, None, &mut |_| false).await?;
        match o.code {
            Some(0) => Ok(Probe::Repository),
            _ => match classify(&o) {
                ResticError::RepoMissing(_) => Ok(Probe::Empty),
                e => Err(e),
            },
        }
    }

    async fn simple(
        &self,
        cmd: Command,
        timeout: Duration,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<run::Output, ResticError> {
        let o = run::run(cmd, self.limits(timeout), cancel, &mut |_| true).await?;
        if o.code == Some(0) {
            Ok(o)
        } else {
            Err(classify(&o))
        }
    }

    pub async fn init(&self, repo: &Repo) -> Result<(), ResticError> {
        let mut cmd = self.cmd(repo, Lock::Normal);
        cmd.arg("init");
        self.simple(cmd, self.timeouts.quick, None).await.map(drop)
    }

    /// A command on `repo` that also reads `from` (`--from-repo`). restic
    /// gives both repositories the same environment and options, so at
    /// least one of them must be a plain directory.
    fn cmd_from(&self, repo: &Repo, from: &Repo) -> Result<Command, ResticError> {
        let is_dir = |r: &Repo| r.env.is_empty() && r.args.is_empty() && r.location.is_absolute();
        if !is_dir(repo) && !is_dir(from) {
            return Err(ResticError::Invalid(
                "copying between two network storages is not supported; one side must be a directory".into(),
            ));
        }
        let mut cmd = self.cmd(repo, Lock::Normal);
        for (k, v) in &from.env {
            cmd.env(k, v.as_str());
        }
        cmd.env("RESTIC_FROM_PASSWORD", from.password.as_str())
            .args(&from.args)
            .arg("--from-repo")
            .arg(&from.location);
        Ok(cmd)
    }

    /// `init` with the chunker parameters of `from`, so `restic copy`
    /// between the two stores shared data only once.
    pub async fn init_like(&self, repo: &Repo, from: &Repo) -> Result<(), ResticError> {
        let mut cmd = self.cmd_from(repo, from)?;
        cmd.arg("init").arg("--copy-chunker-params");
        self.simple(cmd, self.timeouts.quick, None).await.map(drop)
    }

    /// Copy snapshots `ids` of `from` into `repo`. Snapshots already copied
    /// are skipped; the copies name their `original`.
    pub async fn copy(
        &self,
        repo: &Repo,
        from: &Repo,
        ids: &[String],
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<(), ResticError> {
        if let Some(bad) = ids.iter().find(|i| !is_snapshot_id(i)) {
            return Err(ResticError::Invalid(format!("bad snapshot id {bad:?}")));
        }
        let mut cmd = self.cmd_from(repo, from)?;
        cmd.arg("copy").arg("--").args(ids);
        self.simple(cmd, self.timeouts.backup, cancel)
            .await
            .map(drop)
    }

    /// `restic dump` of one file, for piping into another program (a guest
    /// restore). The caller spawns it, reads stdout and waits for it;
    /// stderr is piped for error messages. Killed when dropped.
    pub fn dump_command(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        file: &str,
    ) -> Result<Command, ResticError> {
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        if !file.starts_with('/') || file.contains('\0') {
            return Err(ResticError::Invalid("bad file in snapshot".into()));
        }
        let mut cmd = self.cmd(repo, Lock::None);
        cmd.arg("dump")
            .arg("--")
            .arg(snapshot_id)
            .arg(file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        Ok(cmd)
    }

    /// The size of one file in a snapshot (`restic ls`), e.g. to upload a
    /// `restic dump` to a server that needs a Content-Length.
    pub async fn file_size(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        file: &str,
    ) -> Result<u64, ResticError> {
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        if !file.starts_with('/') || file.contains('\0') {
            return Err(ResticError::Invalid("bad file in snapshot".into()));
        }
        let mut cmd = self.cmd(repo, Lock::None);
        cmd.arg("ls").arg("--").arg(snapshot_id).arg(file);
        let o = self.simple(cmd, self.timeouts.quick, None).await?;
        json::file_size(&o.stdout, file)
            .ok_or_else(|| ResticError::Parse(format!("{file} is not a file in the snapshot")))
    }

    /// The entries of one folder of a snapshot (not recursive). Read
    /// without a lock: listing never changes the repository.
    pub async fn ls(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        dir: &str,
    ) -> Result<Vec<json::Node>, ResticError> {
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        if !dir.starts_with('/') || dir.contains('\0') {
            return Err(ResticError::Invalid("bad folder in snapshot".into()));
        }
        let mut cmd = self.cmd(repo, Lock::None);
        cmd.arg("ls").arg("--").arg(snapshot_id).arg(dir);
        let o = self.simple(cmd, self.timeouts.quick, None).await?;
        Ok(json::ls_nodes(&o.stdout, dir))
    }

    /// Every file and folder of a snapshot, one JSON line each (restic's
    /// `node` lines), written to `out` as restic prints them: a snapshot
    /// with millions of files never sits in memory. Returns how many.
    pub async fn ls_all_to(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        out: &std::path::Path,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<u64, ResticError> {
        use std::io::Write;
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        let file = std::fs::File::create(out)
            .map_err(|e| ResticError::Spawn(format!("{}: {e}", out.display())))?;
        let mut w = std::io::BufWriter::new(file);
        let (mut n, mut failed) = (0u64, None);
        let mut cmd = self.cmd(repo, Lock::None);
        cmd.arg("ls").arg("--").arg(snapshot_id);
        let o = run::run(cmd, self.limits(self.timeouts.restore), cancel, &mut |l| {
            if failed.is_none() && l.contains("\"struct_type\":\"node\"") {
                match writeln!(w, "{l}") {
                    Ok(()) => n += 1,
                    Err(e) => failed = Some(e),
                }
            }
            false
        })
        .await?;
        if o.code != Some(0) {
            return Err(classify(&o));
        }
        if let Some(e) = failed.or_else(|| w.flush().err()) {
            return Err(ResticError::Spawn(format!("{}: {e}", out.display())));
        }
        Ok(n)
    }

    /// Files and folders whose name matches `pattern` (`*` and `?`
    /// allowed), in every snapshot of the repository.
    pub async fn find(
        &self,
        repo: &Repo,
        pattern: &str,
        ignore_case: bool,
    ) -> Result<Vec<json::FindHits>, ResticError> {
        if pattern.is_empty() || pattern.contains('\0') {
            return Err(ResticError::Invalid("bad pattern".into()));
        }
        let mut cmd = self.cmd(repo, Lock::None);
        cmd.arg("find");
        if ignore_case {
            cmd.arg("--ignore-case");
        }
        cmd.arg("--").arg(pattern);
        let o = self.simple(cmd, self.timeouts.restore, None).await?;
        serde_json::from_str(o.stdout.trim())
            .map_err(|e| ResticError::Parse(format!("find printed no list: {e}")))
    }

    /// Remove stale locks (left by a restic that was stopped).
    pub async fn unlock(&self, repo: &Repo) -> Result<(), ResticError> {
        let mut cmd = self.cmd(repo, Lock::Normal);
        cmd.arg("unlock");
        self.simple(cmd, self.timeouts.quick, None).await.map(drop)
    }

    pub async fn backup(
        &self,
        repo: &Repo,
        spec: &BackupSpec,
        progress: &mut (dyn FnMut(&Status) + Send),
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<BackupOutcome, ResticError> {
        match &spec.stdin {
            Some(s) if s.command.is_empty() || s.filename.is_empty() => {
                return Err(ResticError::Invalid(
                    "a stdin backup needs a command and a file name".into(),
                ));
            }
            Some(_) => {}
            None if spec.paths.is_empty() || spec.paths.iter().any(|p| !p.is_absolute()) => {
                return Err(ResticError::Invalid("backup paths must be absolute".into()));
            }
            None => {}
        }
        let mut cmd = self.cmd(repo, Lock::Normal);
        // One progress line a second: the page shows the file being read.
        cmd.env("RESTIC_PROGRESS_FPS", "1").arg("backup");
        let mut flag = |name: &str, v: &str| {
            let mut a = OsString::from(format!("--{name}="));
            a.push(v);
            cmd.arg(a);
        };
        flag("host", &spec.host);
        for t in &spec.tags {
            flag("tag", t);
        }
        for e in &spec.excludes {
            flag("exclude", e);
        }
        if let Some(s) = &spec.stdin {
            flag("stdin-filename", &s.filename);
        }
        // restic refuses --one-file-system on Windows (drive letters are
        // separate already) and reads open files there through a VSS
        // snapshot (needs Administrator or SYSTEM, which the service is).
        if spec.one_file_system && !cfg!(windows) {
            cmd.arg("--one-file-system");
        }
        if cfg!(windows) && spec.stdin.is_none() {
            cmd.arg("--use-fs-snapshot");
        }
        if spec.ignore_inode {
            cmd.arg("--ignore-inode").arg("--ignore-ctime");
        }
        if spec.force && spec.stdin.is_none() {
            cmd.arg("--force");
        }
        match &spec.stdin {
            Some(s) => cmd
                .envs(s.env.iter().map(|(k, v)| (k, v.as_str())))
                .arg("--stdin-from-command")
                .arg("--")
                .args(&s.command),
            None => cmd.arg("--").args(&spec.paths),
        };

        let limits = Limits {
            idle: Some(self.timeouts.backup_idle),
            ..self.limits(self.timeouts.backup)
        };
        let o = run::run(
            cmd,
            limits,
            cancel,
            &mut |line| match json::parse_backup_line(line) {
                json::BackupLine::Status(s) => {
                    progress(&s);
                    false
                }
                _ => true,
            },
        )
        .await?;
        if !(o.code == Some(0) || o.code == Some(3)) {
            return Err(classify(&o));
        }
        let summary: BackupSummary = json::last_summary(&o.stdout)
            .ok_or_else(|| ResticError::Parse("backup printed no summary".into()))?;
        let snapshot_id = summary
            .snapshot_id
            .clone()
            .ok_or_else(|| ResticError::Parse("backup summary has no snapshot id".into()))?;
        let missing_paths: Vec<String> = o
            .messages
            .iter()
            .filter_map(|m| m.strip_suffix(" does not exist, skipping"))
            .map(str::to_string)
            .collect();
        Ok(BackupOutcome {
            summary,
            snapshot_id,
            partial: o.code == Some(3) || !missing_paths.is_empty(),
            missing_paths,
            item_errors: o.item_errors,
            item_errors_dropped: o.item_errors_dropped,
        })
    }

    pub async fn snapshots(&self, repo: &Repo, lock: Lock) -> Result<Vec<Snapshot>, ResticError> {
        let mut cmd = self.cmd(repo, lock);
        cmd.arg("snapshots");
        let o = self.simple(cmd, self.timeouts.quick, None).await?;
        serde_json::from_str(o.stdout.trim()).map_err(|e| ResticError::Parse(e.to_string()))
    }

    /// What a restore of `snapshot_id` (or of the `include` paths in it)
    /// writes at most: the sum of its file sizes, from `restic ls`. Sparse
    /// files count at full size, hard links once per name.
    pub async fn restore_size(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        include: &[String],
        lock: Lock,
    ) -> Result<u64, ResticError> {
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        if include
            .iter()
            .any(|p| !p.starts_with('/') || p.contains('\0'))
        {
            return Err(ResticError::Invalid("bad path in snapshot".into()));
        }
        let mut cmd = self.cmd(repo, lock);
        cmd.arg("ls").arg("--recursive").arg("--").arg(snapshot_id);
        cmd.args(include);
        let mut total: u64 = 0;
        let mut count = |line: &str| {
            total = total.saturating_add(json::ls_file_size(line));
            false
        };
        let o = run::run(cmd, self.limits(self.timeouts.check), None, &mut count).await?;
        if o.code != Some(0) {
            return Err(classify(&o));
        }
        Ok(total)
    }

    /// The distinct data in one snapshot, uncompressed (`stats --mode
    /// raw-data`): a lower bound for what a full restore writes. Identical
    /// blocks count once, so all-zero runs of sparse files hardly count and
    /// repeated content may restore larger.
    pub async fn unique_data_size(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        lock: Lock,
    ) -> Result<u64, ResticError> {
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        let mut cmd = self.cmd(repo, lock);
        cmd.arg("stats")
            .arg("--mode=raw-data")
            .arg("--")
            .arg(snapshot_id);
        let o = self.simple(cmd, self.timeouts.check, None).await?;
        #[derive(serde::Deserialize)]
        struct Raw {
            total_size: u64,
            #[serde(default)]
            total_uncompressed_size: Option<u64>,
        }
        let line = o
            .stdout
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with('{'));
        let r: Raw = serde_json::from_str(line.unwrap_or("").trim())
            .map_err(|e| ResticError::Parse(e.to_string()))?;
        Ok(r.total_uncompressed_size
            .unwrap_or(r.total_size)
            .max(r.total_size))
    }

    /// After "repository is locked": remove the locks restic itself calls
    /// stale (a process on this host that is gone, or older than 30 min
    /// from another host; never a live one) and say whether to try again.
    /// An interrupted run (a disk pulled out, a cut link, a crash) leaves
    /// its lock, and restic refuses `check` and `prune` until it is
    /// removed (Phase 8 acceptance run: a stale lock blocked the check).
    async fn cleared(&self, repo: &Repo, why: &str) -> bool {
        tracing::info!(reason = %why, "repository locked; removing stale locks");
        self.unlock(repo).await.is_ok()
    }

    /// `check`, optionally reading a subset of the data. Damage is a normal
    /// result (`ok: false`), not an error. Stale locks are removed once.
    pub async fn check(
        &self,
        repo: &Repo,
        subset: Option<Subset>,
        lock: Lock,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<CheckOutcome, ResticError> {
        match self.check_once(repo, subset, lock, cancel.clone()).await {
            Err(ResticError::Locked(why)) if self.cleared(repo, &why).await => {
                self.check_once(repo, subset, lock, cancel).await
            }
            r => r,
        }
    }

    async fn check_once(
        &self,
        repo: &Repo,
        subset: Option<Subset>,
        lock: Lock,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<CheckOutcome, ResticError> {
        let mut cmd = self.cmd(repo, lock);
        cmd.arg("check");
        if let Some(Subset { n, m }) = subset {
            if n == 0 || n > m {
                return Err(ResticError::Invalid(format!("bad subset {n}/{m}")));
            }
            cmd.arg(format!("--read-data-subset={n}/{m}"));
        }
        let o = run::run(cmd, self.limits(self.timeouts.check), cancel, &mut |_| true).await?;
        let summary: Option<CheckSummary> = json::last_summary(&o.stdout);
        match (o.code, summary) {
            (Some(0), Some(s)) => Ok(CheckOutcome {
                ok: s.num_errors == 0,
                summary: s,
                messages: o.messages,
            }),
            (Some(1), Some(s)) if s.num_errors > 0 => Ok(CheckOutcome {
                ok: false,
                summary: s,
                messages: o.messages,
            }),
            (Some(0), None) => Err(ResticError::Parse("check printed no summary".into())),
            _ => Err(classify(&o)),
        }
    }

    /// Remove these snapshots (no prune). restic ignores unknown IDs, so
    /// callers confirm with [`Restic::snapshots`] afterwards.
    pub async fn forget(&self, repo: &Repo, ids: &[String]) -> Result<(), ResticError> {
        if ids.is_empty() {
            return Ok(());
        }
        if let Some(bad) = ids.iter().find(|i| !is_snapshot_id(i)) {
            return Err(ResticError::Invalid(format!("bad snapshot id {bad:?}")));
        }
        let run = || {
            let mut cmd = self.cmd(repo, Lock::Normal);
            cmd.arg("forget").arg("--").args(ids);
            self.simple(cmd, self.timeouts.quick, None)
        };
        match run().await {
            Err(ResticError::Locked(why)) if self.cleared(repo, &why).await => {
                run().await.map(drop)
            }
            r => r.map(drop),
        }
    }

    /// Stale locks are removed once (see [`Restic::check`]).
    pub async fn prune(
        &self,
        repo: &Repo,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<(), ResticError> {
        let run = |cancel| {
            let mut cmd = self.cmd(repo, Lock::Normal);
            cmd.arg("prune");
            self.simple(cmd, self.timeouts.prune, cancel)
        };
        match run(cancel.clone()).await {
            Err(ResticError::Locked(why)) if self.cleared(repo, &why).await => {
                run(cancel).await.map(drop)
            }
            r => r.map(drop),
        }
    }

    /// Restore a snapshot into `target` (absolute; the caller makes sure it
    /// is new or empty); with `include`, only those paths of the snapshot
    /// (each with what is below it), at their place under `target`.
    pub async fn restore(
        &self,
        repo: &Repo,
        snapshot_id: &str,
        target: &Path,
        include: &[String],
        lock: Lock,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<RestoreSummary, ResticError> {
        if include
            .iter()
            .any(|p| !p.starts_with('/') || p.contains('\0'))
        {
            return Err(ResticError::Invalid("bad path in snapshot".into()));
        }
        if !is_snapshot_id(snapshot_id) {
            return Err(ResticError::Invalid("bad snapshot id".into()));
        }
        if !target.is_absolute() {
            return Err(ResticError::Invalid(
                "restore target must be absolute".into(),
            ));
        }
        let mut cmd = self.cmd(repo, lock);
        let mut t = OsString::from("--target=");
        t.push(target);
        // --sparse: holes stay holes, so a large sparse file cannot fill the
        // target (finding F-013).
        cmd.arg("restore").arg("--sparse").arg(t);
        for p in include {
            cmd.arg(format!("--include={p}"));
        }
        cmd.arg("--").arg(snapshot_id);
        let o = run::run(cmd, self.limits(self.timeouts.restore), cancel, &mut |_| {
            true
        })
        .await?;
        let mut modes_not_kept = Vec::new();
        if o.code != Some(0) {
            // restic counts a mode it may not set as an error and exits 1,
            // though the file itself was written. Only that case is a
            // success with a warning; any other error fails the restore.
            let only_modes = o.code == Some(1)
                && o.item_errors_dropped == 0
                && !o.item_errors.is_empty()
                && o.item_errors.iter().all(mode_not_kept);
            if !only_modes {
                return Err(classify(&o));
            }
            modes_not_kept = o.item_errors.iter().map(|e| e.item.clone()).collect();
        }
        let mut s: RestoreSummary = json::last_summary(&o.stdout)
            .ok_or_else(|| ResticError::Parse("restore printed no summary".into()))?;
        s.modes_not_kept = modes_not_kept;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = Version::parse_output("restic 0.18.0 compiled with go1.24.4 on linux/amd64\n");
        assert_eq!(v, Some(MIN_VERSION));
        let dev =
            Version::parse_output("restic 0.18.1-dev (compiled manually) compiled with go1.25")
                .unwrap();
        assert!(dev > MIN_VERSION);
        assert!(Version::parse_output("restic 0.16.4 compiled").unwrap() < MIN_VERSION);
        assert_eq!(Version::parse_output("garbage"), None);
        assert_eq!(MIN_VERSION.to_string(), "0.18.0");
    }

    #[test]
    fn only_refused_modes_make_a_restore_a_warning() {
        let e = |during: &str, message: &str| json::ItemError {
            item: "/srv/x/suid".into(),
            during: during.into(),
            message: message.into(),
        };
        assert!(mode_not_kept(&e(
            "restore",
            "chmod /t/srv/x/suid: operation not permitted"
        )));
        assert!(!mode_not_kept(&e(
            "restore",
            "open /t/srv/x/a: no space left on device"
        )));
        assert!(!mode_not_kept(&e(
            "restore",
            "chmod /t/srv/x/a: input/output error"
        )));
        assert!(!mode_not_kept(&e(
            "archival",
            "chmod /t/a: operation not permitted"
        )));
    }

    #[test]
    fn speed_limits_become_restic_options_and_follow_the_repository() {
        let none = Bandwidth::default();
        assert!(none.is_unlimited() && none.args().is_empty() && none.check().is_ok());
        let b = Bandwidth {
            upload_kib: 1250,
            download_kib: 0,
        };
        assert_eq!(b.args(), vec![OsString::from("--limit-upload=1250")]);
        let both = Bandwidth {
            upload_kib: 64,
            download_kib: 4096,
        };
        assert_eq!(
            both.args(),
            vec![
                OsString::from("--limit-upload=64"),
                OsString::from("--limit-download=4096")
            ]
        );
        for bad in [1, 15, Bandwidth::MAX_KIB + 1] {
            let b = Bandwidth {
                upload_kib: bad,
                download_kib: 0,
            };
            assert!(b.check().is_err(), "{bad}");
            let b = Bandwidth {
                upload_kib: 0,
                download_kib: bad,
            };
            assert!(b.check().is_err(), "{bad}");
        }
        let r = Repo::new("/x".into(), Zeroizing::new("pw".into())).with_bandwidth(b);
        let r = r.with_backend("sftp:u@h:/r".into(), vec![], vec![]);
        assert_eq!(r.with_location("/y".into()).bandwidth(), b);
        let j: Bandwidth = serde_json::from_str(r#"{"upload_kib":512}"#).unwrap();
        assert_eq!(j.upload_kib, 512);
        assert!(serde_json::from_str::<Bandwidth>(r#"{"up":1}"#).is_err());
    }

    #[test]
    fn repo_debug_hides_password() {
        let r = Repo::new("/x".into(), Zeroizing::new("hunter2".into()));
        assert!(!format!("{r:?}").contains("hunter2"));
        let r = r.with_backend(
            "s3:https://h/b".into(),
            vec![(
                "AWS_SECRET_ACCESS_KEY".into(),
                Zeroizing::new("s3cr3t".into()),
            )],
            vec![],
        );
        let d = format!("{:?}", r.with_location("s3:https://h/b/x".into()));
        assert!(
            d.contains("AWS_SECRET_ACCESS_KEY") && !d.contains("s3cr3t") && !d.contains("hunter2")
        );
    }

    #[test]
    fn exit_codes() {
        let o = |code: i32| run::Output {
            code: Some(code),
            exit_error: Some((code, "boom\nmore".into())),
            ..Default::default()
        };
        assert!(matches!(classify(&o(10)), ResticError::RepoMissing(m) if m == "boom"));
        assert!(matches!(classify(&o(11)), ResticError::Locked(_)));
        assert!(matches!(classify(&o(12)), ResticError::WrongPassword));
        assert!(matches!(
            classify(&o(1)),
            ResticError::Failed { code: 1, .. }
        ));
        // A failing stdin command: its own error line is the reason.
        let o = run::Output {
            code: Some(1),
            exit_error: Some((1, "unable to save snapshot: failed to save /x.tar: Fatal: command failed: exit status 255".into())),
            last_error_line: Some("ERROR: Backup of VM 9101 failed - tar: exit code 2".into()),
            ..Default::default()
        };
        assert!(
            o.reason()
                .ends_with("exit status 255: ERROR: Backup of VM 9101 failed - tar: exit code 2")
        );
    }

    #[test]
    fn snapshot_ids() {
        assert!(is_snapshot_id("deadbeef"));
        assert!(!is_snapshot_id("--prune"));
        assert!(!is_snapshot_id("latest"));
    }
}
