//! `mb-diskd`, the disk helper (ADR-012): root, in the host's mount
//! namespace, it formats, mounts, unmounts and powers off disks and mounts
//! shares for the hub, which has no mount rights of its own.
//!
//! It trusts nothing the hub sends. Disks must pass the eligibility rules
//! that hold whatever the admin allowed (whole, USB, not virtual, not in use
//! by the system), so the system disk is never touched. Mount points must
//! be the hub's own (`<disks root>/<id>`, `<run dir>/<name>[/mnt]`) and are
//! reached without following any symlink. Every mount is made in a staging
//! folder only this process uses and moved onto the target by file handle,
//! so a target swapped for a symlink between the check and the mount cannot
//! redirect it. Share options come from an allow-list and always get
//! `nosuid,nodev,noexec` (and `nosymfollow` on the mount). rclone runs as an
//! unprivileged user, never root.

use std::{
    collections::HashMap,
    os::fd::{AsFd, OwnedFd},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use mb_core::eligibility::{self, AllowRule, Eligibility};
use rustix::{
    fs::{AtFlags, CWD, Mode, OFlags, ResolveFlags, StatxAttributes, StatxFlags},
    mount::{MoveMountFlags, UnmountFlags},
};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::Command,
    sync::Mutex,
};

use crate::{
    DiskError, FormatOptions,
    device::BlockDevice,
    helper::{MAX_LINE, Reply, Request, ShareKind},
    real::RealOps,
};

#[derive(Debug, Clone)]
pub struct Config {
    pub socket: PathBuf,
    /// Disk mount points: `<disks_root>/<id>`.
    pub disks_root: PathBuf,
    /// Share mount points: `<net_root>/<name>` or `<net_root>/<name>/mnt`;
    /// SMB credentials and rclone configs are read only from below it.
    pub net_root: PathBuf,
    /// Where mounts are made before they are moved into place.
    pub stage: PathBuf,
    pub mount_tool: PathBuf,
    pub rclone: Option<PathBuf>,
    /// The unprivileged user rclone runs as (`magpiebox-fuse`).
    pub fuse_user: Option<(u32, u32)>,
}

struct State {
    cfg: Config,
    ops: RealOps,
    seq: AtomicU64,
    /// Unmounting changes the working directory (see [`unmount`]).
    cwd: Mutex<()>,
    rclone: Mutex<HashMap<PathBuf, Rclone>>,
}

struct Rclone {
    child: tokio::process::Child,
    stage: PathBuf,
}

fn io(what: &str) -> impl Fn(rustix::io::Errno) -> DiskError + '_ {
    move |e| DiskError::Io(format!("{what}: {e}"))
}

fn bad(m: impl Into<String>) -> DiskError {
    DiskError::Invalid(m.into())
}

/// Serve until the process is stopped.
pub async fn serve(cfg: Config, ops: RealOps) -> anyhow::Result<()> {
    if let Some(dir) = cfg.socket.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711))?;
    }
    let _ = std::fs::remove_file(&cfg.socket);
    std::fs::create_dir_all(&cfg.stage)?;
    // The rclone user must reach its own staging folder.
    std::fs::set_permissions(&cfg.stage, std::fs::Permissions::from_mode(0o711))?;
    // A mount can only be moved out of a private parent (/run is shared):
    // the staging folder becomes its own private mount.
    if !mounted_at(&cfg.stage) {
        rustix::mount::mount_bind(&cfg.stage, &cfg.stage)?;
    }
    rustix::mount::mount_change(&cfg.stage, rustix::mount::MountPropagationFlags::PRIVATE)?;
    let listener = UnixListener::bind(&cfg.socket)?;
    std::fs::set_permissions(&cfg.socket, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!(socket = %cfg.socket.display(), "disk helper listening");
    let st = Arc::new(State {
        cfg,
        ops,
        seq: AtomicU64::new(0),
        cwd: Mutex::new(()),
        rclone: Mutex::new(HashMap::new()),
    });
    loop {
        let (s, _) = listener.accept().await?;
        let st = st.clone();
        tokio::spawn(async move {
            if let Err(e) = connection(&st, s).await {
                tracing::warn!(error = %e, "disk helper connection");
            }
        });
    }
}

async fn connection(st: &State, s: UnixStream) -> anyhow::Result<()> {
    // Only root (the hub) may ask; the socket is 0600 root as well.
    if s.peer_cred()?.uid() != 0 {
        return Ok(());
    }
    let (r, mut w) = s.into_split();
    let mut line = String::new();
    tokio::io::BufReader::new(r)
        .take(MAX_LINE as u64)
        .read_line(&mut line)
        .await?;
    let reply = match serde_json::from_str::<Request>(&line) {
        Ok(req) => {
            let what = describe(&req);
            match handle(st, req).await {
                Ok(v) => {
                    tracing::info!("{what}: done");
                    Reply::ok(v)
                }
                Err(e) => {
                    tracing::warn!("{what}: {e}");
                    Reply::err(&e)
                }
            }
        }
        Err(e) => Reply::err(&bad(format!("bad request: {e}"))),
    };
    let mut out = serde_json::to_vec(&reply)?;
    out.push(b'\n');
    w.write_all(&out).await?;
    Ok(())
}

/// For the log: never options or contents (no secrets in the journal).
fn describe(r: &Request) -> String {
    match r {
        Request::Ping => "ping".into(),
        Request::Reprobe => "re-probe USB disks".into(),
        Request::Format { disk, .. } => format!("format {disk}"),
        Request::Mount { part, dir, .. } => format!("mount {part} on {}", dir.display()),
        Request::Remount { dir, read_only } => {
            format!(
                "remount {} {}",
                dir.display(),
                if *read_only { "ro" } else { "rw" }
            )
        }
        Request::Unmount { dir, .. } => format!("unmount {}", dir.display()),
        Request::PowerOff { disk } => format!("power off {disk}"),
        Request::Smart { disk, .. } => format!("smart {disk}"),
        Request::MountShare { kind, dir, .. } => {
            format!("mount {} share on {}", kind.fstype(), dir.display())
        }
        Request::RcloneMount { dir, .. } => format!("rclone mount on {}", dir.display()),
        Request::SelfTest { disk, long, .. } => {
            format!("{} self-test {disk}", if *long { "long" } else { "short" })
        }
        Request::CheckStart { disk, check } => format!("{} {disk}", check.name()),
        Request::CheckStatus { disk } => format!("check status {disk}"),
        Request::CheckStop { disk } => format!("stop check {disk}"),
    }
}

/// Mount sources of the host, from /proc/self/mountinfo.
fn mounted_sources() -> Vec<String> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (_, tail) = l.split_once(" - ")?;
            tail.split_whitespace().nth(1).map(str::to_string)
        })
        .collect()
}

/// A check that writes to the disk or needs it unmounted runs on it: the
/// disk must not be mounted or formatted meanwhile.
fn exclusive_check(st: &State, disk: &str) -> Result<(), DiskError> {
    match st.ops.check_status(disk) {
        Some(s)
            if s.state == crate::checks::CheckState::Running
                && s.check != crate::checks::Check::SurfaceScan =>
        {
            Err(bad(format!("a {} is running on {disk}", s.check.name())))
        }
        _ => Ok(()),
    }
}

async fn handle(st: &State, req: Request) -> Result<Option<serde_json::Value>, DiskError> {
    match req {
        Request::Ping => Ok(Some(json!("pong"))),
        // Read-only for the disks: udev reads their signatures again.
        Request::Reprobe => {
            st.ops.reprobe().await?;
            Ok(None)
        }
        Request::Format {
            disk,
            filesystem,
            label,
            fs_uuid,
        } => {
            check_label(&label)?;
            check_uuid(&fs_uuid)?;
            eligible_disk(st, |d| d.devnode == disk)?;
            exclusive_check(st, &disk)?;
            let part = st
                .ops
                .format(
                    &disk,
                    &FormatOptions {
                        filesystem,
                        label,
                        fs_uuid,
                    },
                )
                .await?;
            Ok(Some(json!(part)))
        }
        Request::Mount {
            part,
            dir,
            filesystem,
            read_only,
        } => mount_disk(st, &part, &dir, filesystem, read_only).await,
        Request::Remount { dir, read_only } => {
            // A remount changes the flags of the host's mount only; the
            // hub's own namespace keeps its copy's. So: unmount, and mount
            // the same partition again with the new mode (a new mount
            // reaches the hub).
            let target = open_target(st, &dir)?;
            if !is_mount_root(&target)? {
                return Err(bad(format!("{} is not mounted", dir.display())));
            }
            drop(target);
            let (part, fstype) =
                source_of(&dir).ok_or_else(|| bad(format!("{} is not mounted", dir.display())))?;
            let filesystem = crate::Filesystem::parse(&fstype)
                .ok_or_else(|| bad(format!("{} is not a MagpieBox disk", dir.display())))?;
            unmount(st, &dir, false, false).await?;
            mount_disk(st, &part, &dir, filesystem, read_only).await
        }
        Request::Unmount { dir, lazy } => unmount(st, &dir, lazy, true).await,
        Request::PowerOff { disk } => {
            eligible_disk(st, |d| d.name == disk)?;
            st.ops.power_off(&disk).await?;
            Ok(None)
        }
        Request::Smart { disk, preferred } => {
            if let Some(p) = &preferred
                && (!(1..=32).contains(&p.len())
                    || !p
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ",_".contains(c)))
            {
                return Err(bad("bad device type"));
            }
            // Read-only: any whole disk, the system disk included.
            if !st.ops.scan().iter().any(|d| d.devnode == disk) {
                return Err(bad(format!("{disk} is not a disk")));
            }
            let r = st.ops.smart(&disk, preferred.as_deref()).await?;
            Ok(Some(
                serde_json::to_value(r).map_err(|e| DiskError::Smart(e.to_string()))?,
            ))
        }
        Request::MountShare {
            kind,
            what,
            dir,
            options,
        } => {
            let target = open_target(st, &dir)?;
            not_mounted(&target)?;
            check_source(kind, &what)?;
            let opts = share_options(st, kind, &options)?;
            let stage = new_stage(st, "share", None)?;
            let res = async {
                let mut cmd = Command::new(&st.cfg.mount_tool);
                cmd.env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .args(["-t", kind.fstype(), "-o", &opts, "--", &what])
                    .arg(&stage);
                run(cmd, "mount", Duration::from_secs(120)).await?;
                harden_mount(st, &stage, &opts).await?;
                attach(&stage, &target)
            }
            .await;
            finish_stage(&stage, res.is_err());
            res.map(|()| None)
        }
        Request::RcloneMount {
            remote,
            config,
            dir,
        } => rclone_mount(st, &remote, &config, &dir).await,
        Request::SelfTest {
            disk,
            preferred,
            long,
        } => {
            if let Some(p) = &preferred
                && p != "sat"
                && p != "auto"
            {
                return Err(bad("bad device type"));
            }
            // The drive tests itself: fine while MagpieBox has it mounted.
            own_mounts_ok(st, |d| d.devnode == disk)?;
            st.ops.self_test(&disk, preferred.as_deref(), long).await?;
            Ok(None)
        }
        Request::CheckStart { disk, check } => {
            // A surface scan only reads: fine while MagpieBox has the disk
            // mounted. The other checks need it unmounted (below).
            let d = if check == crate::checks::Check::SurfaceScan {
                own_mounts_ok(st, |d| d.devnode == disk)?
            } else {
                eligible_disk(st, |d| d.devnode == disk)?
            };
            if check != crate::checks::Check::SurfaceScan {
                let mounted = mounted_sources();
                if let Some(p) = d.partitions.iter().find(|p| mounted.contains(&p.devnode)) {
                    return Err(bad(format!("{} is mounted: unmount it first", p.devnode)));
                }
                if mounted.contains(&d.devnode) {
                    return Err(bad(format!("{} is mounted", d.devnode)));
                }
            }
            if let crate::checks::Check::Filesystem { part, .. } = &check
                && !d.partitions.iter().any(|p| &p.devnode == part)
            {
                return Err(bad(format!("{part} is not a partition of {disk}")));
            }
            let s = st.ops.check_start(&disk, check)?;
            Ok(Some(
                serde_json::to_value(s).map_err(|e| DiskError::Invalid(e.to_string()))?,
            ))
        }
        Request::CheckStatus { disk } => Ok(st
            .ops
            .check_status(&disk)
            .and_then(|s| serde_json::to_value(s).ok())),
        Request::CheckStop { disk } => Ok(Some(json!(st.ops.check_stop(&disk)))),
    }
}

// ---------------------------------------------------------------- disks

/// Mount points of the host as (source, target), from /proc/self/mountinfo.
fn mount_points() -> Vec<(String, String)> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (head, tail) = l.split_once(" - ")?;
            let target = head.split_whitespace().nth(4)?;
            let source = tail.split_whitespace().nth(1)?;
            Some((source.to_string(), target.to_string()))
        })
        .collect()
}

/// As [`eligible_disk`], but a disk that is in use only because MagpieBox
/// mounted it (every mount of it below the disks root) counts as well:
/// for what only reads the disk or runs inside the drive.
fn own_mounts_ok(
    st: &State,
    pick: impl Fn(&BlockDevice) -> bool,
) -> Result<BlockDevice, DiskError> {
    let d = st
        .ops
        .scan()
        .into_iter()
        .find(|d| pick(d))
        .ok_or_else(|| bad("no such disk"))?;
    if d.in_use_reason.as_deref() == Some("mounted") {
        let ours = |t: &str| {
            Path::new(t)
                .parent()
                .is_some_and(|p| p == st.cfg.disks_root.as_path())
        };
        let mut nodes = vec![d.devnode.clone()];
        nodes.extend(d.partitions.iter().map(|p| p.devnode.clone()));
        let mounts: Vec<_> = mount_points()
            .into_iter()
            .filter(|(src, _)| nodes.contains(src))
            .collect();
        if !mounts.is_empty() && mounts.iter().all(|(_, t)| ours(t)) {
            let mut f = d.facts();
            f.in_use_by_system = false;
            return match eligibility::check(&[AllowRule::AnyUsb], &f) {
                Eligibility::Eligible => Ok(d),
                Eligibility::Never { reason } => Err(bad(format!("{}: {reason}", d.devnode))),
                Eligibility::NotAllowed => Err(bad(format!("{}: not allowed", d.devnode))),
            };
        }
    }
    eligible_disk(st, |x| x.devnode == d.devnode)
}

fn eligible_disk(
    st: &State,
    pick: impl Fn(&BlockDevice) -> bool,
) -> Result<BlockDevice, DiskError> {
    let d = st
        .ops
        .scan()
        .into_iter()
        .find(|d| pick(d))
        .ok_or_else(|| bad("no such disk"))?;
    // Any USB disk counts here: the admin's allow-rules are the hub's
    // policy. What can never be touched is decided here as well.
    match eligibility::check(&[AllowRule::AnyUsb], &d.facts()) {
        Eligibility::Eligible => Ok(d),
        Eligibility::Never { reason } => Err(bad(format!("{}: {reason}", d.devnode))),
        Eligibility::NotAllowed => Err(bad(format!("{}: not allowed", d.devnode))),
    }
}

fn check_label(l: &str) -> Result<(), DiskError> {
    let ok = (1..=16).contains(&l.len())
        && !l.starts_with('-')
        && l.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    if ok {
        Ok(())
    } else {
        Err(bad("bad filesystem label"))
    }
}

fn check_uuid(u: &str) -> Result<(), DiskError> {
    let ok = u.len() == 36 && u.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(bad("bad filesystem UUID"))
    }
}

async fn mount_disk(
    st: &State,
    part: &str,
    dir: &Path,
    filesystem: crate::Filesystem,
    read_only: bool,
) -> Result<Option<serde_json::Value>, DiskError> {
    let target = open_target(st, dir)?;
    not_mounted(&target)?;
    let d = eligible_disk(st, |d| d.partitions.iter().any(|p| p.devnode == part))?;
    exclusive_check(st, &d.devnode)?;
    let stage = new_stage(st, "disk", None)?;
    let res = async {
        st.ops.mount(part, &stage, filesystem, read_only).await?;
        attach(&stage, &target)
    }
    .await;
    finish_stage(&stage, res.is_err());
    res.map(|()| None)
}

/// The partition and filesystem type mounted at `dir` (this namespace).
fn source_of(dir: &Path) -> Option<(String, String)> {
    let want = dir.display().to_string();
    let mi = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    mi.lines()
        .rev()
        .filter(|l| l.split_whitespace().nth(4) == Some(want.as_str()))
        .filter_map(|l| {
            let (_, tail) = l.split_once(" - ")?;
            let mut t = tail.split_whitespace();
            let fstype = t.next()?.to_string();
            Some((t.next()?.to_string(), fstype))
        })
        .next()
}

// ---------------------------------------------------------- mount points

fn name_ok(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// `dir` split into one of the hub's roots and the part below it, if it is
/// one of the mount points the hub may use.
fn split_target<'a>(cfg: &'a Config, dir: &'a Path) -> Result<(&'a Path, PathBuf), DiskError> {
    let not_ours = || bad(format!("{} is not a MagpieBox mount point", dir.display()));
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(not_ours());
    }
    let names = |root: &Path| -> Option<Vec<String>> {
        let rest = dir.strip_prefix(root).ok()?;
        rest.components()
            .map(|c| match c {
                Component::Normal(n) => n.to_str().filter(|n| name_ok(n)).map(str::to_string),
                _ => None,
            })
            .collect()
    };
    if let Some(n) = names(&cfg.disks_root)
        && n.len() == 1
    {
        return Ok((&cfg.disks_root, PathBuf::from(&n[0])));
    }
    if let Some(n) = names(&cfg.net_root)
        && (n.len() == 1 || (n.len() == 2 && n[1] == "mnt"))
    {
        return Ok((&cfg.net_root, n.iter().collect()));
    }
    Err(not_ours())
}

const PATH_FLAGS: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const NO_LINKS: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_MAGICLINKS);

/// A handle on the mount point, reached without following any symlink and
/// without leaving the root it belongs to.
fn open_target(st: &State, dir: &Path) -> Result<OwnedFd, DiskError> {
    let (root, rel) = split_target(&st.cfg, dir)?;
    let root_fd = rustix::fs::openat2(CWD, root, PATH_FLAGS, Mode::empty(), NO_LINKS)
        .map_err(io("mount root"))?;
    rustix::fs::openat2(
        &root_fd,
        &rel,
        PATH_FLAGS,
        Mode::empty(),
        NO_LINKS | ResolveFlags::BENEATH,
    )
    .map_err(|e| {
        bad(format!(
            "{}: {e} (create the folder first; no symlinks)",
            dir.display()
        ))
    })
}

fn is_mount_root(fd: &OwnedFd) -> Result<bool, DiskError> {
    let s = rustix::fs::statx(fd, "", AtFlags::EMPTY_PATH, StatxFlags::BASIC_STATS)
        .map_err(io("statx"))?;
    let attrs = s.stx_attributes;
    let known = s.stx_attributes_mask;
    if !known.contains(StatxAttributes::MOUNT_ROOT) {
        return Err(bad("this kernel does not report mount points (statx)"));
    }
    Ok(attrs.contains(StatxAttributes::MOUNT_ROOT))
}

fn not_mounted(fd: &OwnedFd) -> Result<(), DiskError> {
    if is_mount_root(fd)? {
        return Err(bad("something is already mounted there"));
    }
    Ok(())
}

/// Set `nosymfollow` (and again `nosuid,nodev,noexec`) on the mount at
/// `stage`: a symlink the share's server plants is then never followed, so
/// it cannot steer a write off the share onto the hub. A bind remount
/// changes only this mount's flags and works for every file system;
/// `mount.cifs` and `mount.nfs` would hand the word to the kernel's file
/// system driver, which refuses it.
async fn harden_mount(st: &State, stage: &Path, opts: &str) -> Result<(), DiskError> {
    let ro = opts.split(',').any(|o| o.trim() == "ro");
    let flags = format!(
        "remount,bind,nosuid,nodev,noexec,nosymfollow,{}",
        if ro { "ro" } else { "rw" }
    );
    let mut cmd = Command::new(&st.cfg.mount_tool);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .args(["-o", &flags, "--"])
        .arg(stage);
    run(cmd, "mount", Duration::from_secs(30)).await
}

/// A fresh staging folder (0700; for rclone owned by its user).
fn new_stage(st: &State, what: &str, owner: Option<(u32, u32)>) -> Result<PathBuf, DiskError> {
    let n = st.seq.fetch_add(1, Ordering::Relaxed);
    let d = st
        .cfg
        .stage
        .join(format!("{what}-{}-{n}", std::process::id()));
    std::fs::create_dir(&d).map_err(DiskError::io)?;
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).map_err(DiskError::io)?;
    if let Some((u, g)) = owner {
        std::os::unix::fs::chown(&d, Some(u), Some(g)).map_err(DiskError::io)?;
    }
    Ok(d)
}

fn finish_stage(stage: &Path, failed: bool) {
    if failed {
        // Mounted in staging but not moved: take it down again.
        let _ = rustix::mount::unmount(stage, UnmountFlags::DETACH);
    }
    let _ = std::fs::remove_dir(stage);
}

/// Move the mount at `stage` onto the folder `target` is a handle on.
fn attach(stage: &Path, target: &OwnedFd) -> Result<(), DiskError> {
    rustix::mount::move_mount(
        CWD,
        stage,
        target.as_fd(),
        "",
        MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
    )
    .map_err(io("moving the mount into place"))
}

/// Unmount through the parent folder's handle: umount(2) has no handle
/// form, so the helper works in that folder and names the last part with
/// `UMOUNT_NOFOLLOW`. No symlink is followed anywhere on the way.
async fn unmount(
    st: &State,
    dir: &Path,
    lazy: bool,
    remove_dir: bool,
) -> Result<Option<serde_json::Value>, DiskError> {
    let target = open_target(st, dir)?;
    if !is_mount_root(&target)? {
        return Err(DiskError::Tool {
            tool: "umount".into(),
            message: format!("{}: not mounted", dir.display()),
        });
    }
    drop(target);
    let rc = st.rclone.lock().await.remove(dir);
    let parent = dir.parent().ok_or_else(|| bad("no parent folder"))?;
    let name = dir
        .file_name()
        .ok_or_else(|| bad("no folder name"))?
        .to_os_string();
    let parent_fd = if parent == st.cfg.disks_root || parent == st.cfg.net_root {
        rustix::fs::openat2(CWD, parent, PATH_FLAGS, Mode::empty(), NO_LINKS)
    } else {
        open_target(st, parent).map_err(|_| rustix::io::Errno::NOENT)
    }
    .map_err(io("parent folder"))?;
    let mut flags = UnmountFlags::NOFOLLOW;
    if lazy {
        flags |= UnmountFlags::DETACH;
    }
    let res = {
        let _g = st.cwd.lock().await;
        let r = rustix::process::fchdir(&parent_fd)
            .and_then(|()| rustix::mount::unmount(name.as_os_str(), flags));
        let _ = rustix::process::chdir("/");
        r
    };
    let mut value = None;
    if let Some(mut rc) = rc {
        // rclone (another user): stop it, hand back its config (a refreshed
        // OAuth token), remove its folder.
        if let Some(pid) = rc.child.id().and_then(|p| i32::try_from(p).ok()) {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGTERM,
            );
        }
        if tokio::time::timeout(Duration::from_secs(15), rc.child.wait())
            .await
            .is_err()
        {
            let _ = rc.child.start_kill();
        }
        if let Ok(c) = std::fs::read_to_string(rc.stage.join("rclone.conf")) {
            value = Some(json!({ "rclone_config": c }));
        }
        let _ = rustix::mount::unmount(rc.stage.join("mnt"), UnmountFlags::DETACH);
        let _ = std::fs::remove_dir_all(&rc.stage);
    }
    match res {
        Ok(()) => {
            if remove_dir {
                let _ = rustix::fs::unlinkat(&parent_fd, name.as_os_str(), AtFlags::REMOVEDIR);
            }
            Ok(value)
        }
        Err(rustix::io::Errno::BUSY) => Err(DiskError::StillMounted(dir.display().to_string())),
        Err(e) => Err(DiskError::Tool {
            tool: "umount".into(),
            message: format!("{}: {e}", dir.display()),
        }),
    }
}

// --------------------------------------------------------------- shares

const NFS_OPTIONS: &[&str] = &[
    "rw",
    "ro",
    "soft",
    "softerr",
    "hard",
    "timeo",
    "retrans",
    "vers",
    "nfsvers",
    "v3",
    "v4",
    "v4.0",
    "v4.1",
    "v4.2",
    "proto",
    "port",
    "mountport",
    "mountproto",
    "mountvers",
    "nolock",
    "lock",
    "local_lock",
    "sec",
    "rsize",
    "wsize",
    "nconnect",
    "actimeo",
    "acregmin",
    "acregmax",
    "acdirmin",
    "acdirmax",
    "noac",
    "ac",
    "lookupcache",
    "intr",
    "nointr",
    "noatime",
    "relatime",
    "nodiratime",
    "nosuid",
    "nodev",
    "noexec",
    "retry",
    "bg",
    "fg",
    "resvport",
    "noresvport",
    "namlen",
    "fsc",
    "nofsc",
    "clientaddr",
    "mounthost",
    "addr",
    "cto",
    "nocto",
    "sharecache",
    "nosharecache",
    "max_connect",
    "trunkdiscovery",
    "notrunkdiscovery",
];
const CIFS_OPTIONS: &[&str] = &[
    "rw",
    "ro",
    "credentials",
    "guest",
    "vers",
    "sec",
    "seal",
    "uid",
    "gid",
    "forceuid",
    "forcegid",
    "noforceuid",
    "noforcegid",
    "file_mode",
    "dir_mode",
    "iocharset",
    "cache",
    "actimeo",
    "noperm",
    "perm",
    "nounix",
    "unix",
    "serverino",
    "noserverino",
    "nobrl",
    "brl",
    "soft",
    "hard",
    "port",
    "rsize",
    "wsize",
    "echo_interval",
    "mfsymlinks",
    "nocase",
    "noatime",
    "relatime",
    "nosuid",
    "nodev",
    "noexec",
    "handletimeout",
    "nosharesock",
    "resilienthandles",
    "multichannel",
    "max_channels",
    "noacl",
    "acl",
    "user_xattr",
    "nouser_xattr",
    "domain",
];

fn check_source(kind: ShareKind, what: &str) -> Result<(), DiskError> {
    let shape = match kind {
        ShareKind::Nfs => what.contains(":/"),
        ShareKind::Cifs => what.starts_with("//"),
    };
    let ok = shape
        && (3..=512).contains(&what.len())
        && !what.starts_with('-')
        && !what
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ',');
    if ok {
        Ok(())
    } else {
        Err(bad(format!("bad {} share address", kind.fstype())))
    }
}

/// The admin's and the hub's options, checked; `nosuid,nodev,noexec` added.
/// (`nosymfollow` is set on the mount afterwards: see [`harden_mount`].)
fn share_options(st: &State, kind: ShareKind, options: &str) -> Result<String, DiskError> {
    let allowed = match kind {
        ShareKind::Nfs => NFS_OPTIONS,
        ShareKind::Cifs => CIFS_OPTIONS,
    };
    let mut out: Vec<String> = Vec::new();
    for o in options.split(',').map(str::trim).filter(|o| !o.is_empty()) {
        let (k, v) = o.split_once('=').map_or((o, None), |(k, v)| (k, Some(v)));
        let k = k.to_ascii_lowercase();
        if matches!(k.as_str(), "suid" | "dev" | "exec" | "symfollow") {
            continue;
        }
        if !allowed.contains(&k.as_str()) {
            return Err(bad(format!(
                "the {} mount option {k:?} is not allowed",
                kind.fstype()
            )));
        }
        if let Some(v) = v {
            if v.is_empty() || v.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(bad(format!("bad value for the mount option {k}")));
            }
            if k == "credentials" {
                below(&st.cfg.net_root, Path::new(v), 3)?;
            }
        }
        out.push(o.to_string());
    }
    for f in ["nosuid", "nodev", "noexec"] {
        if !out.iter().any(|o| o == f) {
            out.push(f.into());
        }
    }
    Ok(out.join(","))
}

/// `p` is a plain path at most `depth` levels below `root`.
fn below(root: &Path, p: &Path, depth: usize) -> Result<(), DiskError> {
    let rest = p
        .strip_prefix(root)
        .map_err(|_| bad(format!("{} is not under {}", p.display(), root.display())))?;
    let n = rest.components().count();
    let plain = rest
        .components()
        .all(|c| matches!(c, Component::Normal(x) if x.to_str().is_some_and(name_ok)));
    if p.is_absolute() && plain && (1..=depth).contains(&n) {
        Ok(())
    } else {
        Err(bad(format!("{} is not a MagpieBox file", p.display())))
    }
}

// --------------------------------------------------------------- rclone

async fn rclone_mount(
    st: &State,
    remote: &str,
    config: &Path,
    dir: &Path,
) -> Result<Option<serde_json::Value>, DiskError> {
    let rclone = st
        .cfg
        .rclone
        .clone()
        .ok_or_else(|| bad("rclone is not installed for the disk helper"))?;
    let (uid, gid) = st
        .cfg
        .fuse_user
        .ok_or_else(|| bad("the system user magpiebox-fuse is missing (run install.sh again)"))?;
    if !(3..=2048).contains(&remote.len())
        || remote.starts_with('-')
        || !remote.contains(':')
        || remote.chars().any(char::is_control)
    {
        return Err(bad("bad rclone remote"));
    }
    below(&st.cfg.net_root, config, 3)?;
    let target = open_target(st, dir)?;
    not_mounted(&target)?;
    // The hub's config, read without following links, copied for rclone's
    // user (rclone may write a refreshed token into it).
    let conf_fd = rustix::fs::openat2(
        CWD,
        config,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        NO_LINKS,
    )
    .map_err(io("rclone config"))?;
    let mut text = String::new();
    std::io::Read::read_to_string(
        &mut std::io::Read::take(std::fs::File::from(conf_fd), MAX_LINE as u64),
        &mut text,
    )
    .map_err(DiskError::io)?;
    let stage = new_stage(st, "rclone", Some((uid, gid)))?;
    let own = |p: &Path| std::os::unix::fs::chown(p, Some(uid), Some(gid)).map_err(DiskError::io);
    let conf = stage.join("rclone.conf");
    let mnt = stage.join("mnt");
    let cache = stage.join("cache");
    let log = stage.join("log");
    let files = stage.join("files");
    let prepared = (|| {
        std::fs::create_dir(&files).map_err(DiskError::io)?;
        own(&files)?;
        // The config names files in the hub's 0700 run folder (an SSH key,
        // known_hosts, a service account): rclone's user gets copies.
        let mut out = String::new();
        for (i, line) in text.lines().enumerate() {
            let named = line
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .filter(|(_, v)| v.starts_with(&*st.cfg.net_root.to_string_lossy()));
            match named {
                Some((k, v)) => {
                    below(&st.cfg.net_root, Path::new(v), 3)?;
                    let src = rustix::fs::openat2(
                        CWD,
                        v,
                        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                        NO_LINKS,
                    )
                    .map_err(io("a file the rclone config names"))?;
                    let mut data = Vec::new();
                    std::io::Read::read_to_end(
                        &mut std::io::Read::take(std::fs::File::from(src), MAX_LINE as u64),
                        &mut data,
                    )
                    .map_err(DiskError::io)?;
                    let name = Path::new(v)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned());
                    let copy = files.join(format!("{i}-{}", name.unwrap_or_default()));
                    std::fs::write(&copy, &data).map_err(DiskError::io)?;
                    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600))
                        .map_err(DiskError::io)?;
                    own(&copy)?;
                    out.push_str(&format!("{k} = {}\n", copy.display()));
                }
                None => {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        std::fs::write(&conf, &out).map_err(DiskError::io)?;
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600))
            .map_err(DiskError::io)?;
        for d in [&mnt, &cache] {
            std::fs::create_dir(d).map_err(DiskError::io)?;
        }
        std::fs::File::create(&log).map_err(DiskError::io)?;
        for p in [&conf, &mnt, &cache, &log] {
            own(p)?;
        }
        Ok::<_, DiskError>(())
    })();
    if let Err(e) = prepared {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }
    let logf = std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .map_err(DiskError::io)?;
    let mut cmd = Command::new(&rclone);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &stage)
        .env("RCLONE_CONFIG", &conf)
        .env("RCLONE_CACHE_DIR", &cache)
        .args([
            "mount",
            "--read-only",
            "--allow-other",
            "--vfs-cache-mode",
            "off",
        ])
        .args([
            "--dir-cache-time",
            "1m",
            "--contimeout",
            "30s",
            "--timeout",
            "5m",
        ])
        .args(["--low-level-retries", "3", "--retries", "1"])
        .arg(remote)
        .arg(&mnt)
        .current_dir(&stage)
        .uid(uid)
        .gid(gid)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(logf)
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(DiskError::Io(format!("could not run rclone: {e}")));
        }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let failed = loop {
        if mounted_at(&mnt) {
            break None;
        }
        if let Ok(Some(_)) = child.try_wait() {
            let why = std::fs::read_to_string(&log).unwrap_or_default();
            break Some(
                why.lines()
                    .rev()
                    .find(|l| l.contains("ERROR") || l.contains("CRITICAL") || l.contains("Fatal"))
                    .or_else(|| why.lines().rev().find(|l| !l.trim().is_empty()))
                    .unwrap_or("rclone mount exited")
                    .trim()
                    .to_string(),
            );
        }
        if tokio::time::Instant::now() > deadline {
            break Some(format!("{remote} was not mounted within 60s"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let res = match failed {
        Some(m) => Err(DiskError::Tool {
            tool: "rclone".into(),
            message: m,
        }),
        None => attach(&mnt, &target),
    };
    if let Err(e) = res {
        let _ = child.start_kill();
        let _ = child.wait().await;
        let _ = rustix::mount::unmount(&mnt, UnmountFlags::DETACH);
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }
    st.rclone
        .lock()
        .await
        .insert(dir.to_path_buf(), Rclone { child, stage });
    Ok(None)
}

fn mounted_at(p: &Path) -> bool {
    let want = p.display().to_string();
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .any(|l| l.split_whitespace().nth(4) == Some(want.as_str()))
}

async fn run(mut cmd: Command, tool: &str, limit: Duration) -> Result<(), DiskError> {
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(limit, cmd.output())
        .await
        .map_err(|_| DiskError::Tool {
            tool: tool.into(),
            message: format!("did not finish within {}s", limit.as_secs()),
        })?
        .map_err(DiskError::io)?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(DiskError::Tool {
        tool: tool.into(),
        message: err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("failed")
            .trim()
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            socket: "/run/x/s".into(),
            disks_root: "/run/magpiebox/mnt".into(),
            net_root: "/run/magpiebox/net".into(),
            stage: "/run/x/stage".into(),
            mount_tool: "/usr/bin/mount".into(),
            rclone: None,
            fuse_user: None,
        }
    }

    #[test]
    fn only_the_hubs_mount_points() {
        let c = cfg();
        for ok in [
            "/run/magpiebox/mnt/01a1d738-bd8b",
            "/run/magpiebox/net/src-01a1",
            "/run/magpiebox/net/01a1d95c/mnt",
        ] {
            assert!(split_target(&c, Path::new(ok)).is_ok(), "{ok}");
        }
        for bad in [
            "/etc",
            "/run/magpiebox/mnt",
            "/run/magpiebox/mnt/a/b",
            "/run/magpiebox/mnt/../../etc",
            "/run/magpiebox/mnt/.hidden",
            "/run/magpiebox/net/a/b",
            "/run/magpiebox/net/a/mnt/c",
            "run/magpiebox/mnt/x",
            "/run/magpiebox/mnt/x y",
        ] {
            assert!(split_target(&c, Path::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn share_options_are_allow_listed_and_hardened() {
        let st = State {
            cfg: cfg(),
            ops: RealOps::default(),
            seq: AtomicU64::new(0),
            cwd: Mutex::new(()),
            rclone: Mutex::new(HashMap::new()),
        };
        assert_eq!(
            share_options(&st, ShareKind::Nfs, "rw,soft,vers=3,nolock").unwrap(),
            "rw,soft,vers=3,nolock,nosuid,nodev,noexec"
        );
        assert_eq!(
            share_options(
                &st,
                ShareKind::Cifs,
                "ro,nosuid,nodev,soft,credentials=/run/magpiebox/net/s1/smb.cred,suid"
            )
            .unwrap(),
            "ro,nosuid,nodev,soft,credentials=/run/magpiebox/net/s1/smb.cred,noexec"
        );
        for refused in [
            "bind",
            "remount",
            "x-mount.mkdir",
            "rw,helper=/tmp/x",
            "credentials=/etc/shadow",
            "credentials=/run/magpiebox/net/../../etc/shadow",
            "password=secret",
        ] {
            let k = if refused.contains("credentials") || refused.contains("password") {
                ShareKind::Cifs
            } else {
                ShareKind::Nfs
            };
            assert!(share_options(&st, k, refused).is_err(), "{refused}");
        }
        assert!(check_source(ShareKind::Nfs, "server:/export").is_ok());
        assert!(check_source(ShareKind::Nfs, "-oremount:/x").is_err());
        assert!(check_source(ShareKind::Cifs, "//srv/share x").is_err());
        assert!(check_label("MBX-03").is_ok() && check_label("-L").is_err());
        assert!(check_uuid("abf172d1-4b00-49c2-8260-5885e8330f1f").is_ok());
        assert!(check_uuid("--force").is_err());
    }
}
