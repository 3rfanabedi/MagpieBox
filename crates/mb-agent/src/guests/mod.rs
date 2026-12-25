//! Virtual machines and containers on this host (ADR-007 §1): what is
//! here (inventory), how one is turned into something restic can save
//! (a stream or files), and how a backup becomes a new guest again.
//!
//! Every platform command runs without a shell, with a time limit, and is
//! killed with the agent. Whatever a backup changes on a guest (a stopped
//! guest, a libvirt overlay disk) is undone afterwards, also when restic
//! fails; an agent that died mid-way undoes it at its next start
//! ([`recover`]).

mod hyperv;
mod incus;
mod libvirt;
mod proxmox;
mod ssh;
#[cfg(unix)]
mod virtualbox;
// VirtualBox keeps VMs per user, and the Windows agent runs as SYSTEM.
#[cfg(not(unix))]
#[path = "virtualbox_none.rs"]
mod virtualbox;
mod vmware;
mod xcpng;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::guest::{GuestKind, GuestMode, GuestRestore, Inventory, Platform, Remote};
use mb_restic::StdinSource;

use crate::Agent;

/// Where platform programs are looked for (service units have a short PATH).
const BIN_DIRS: &[&str] = &[
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
    "/usr/local/sbin",
    "/usr/local/bin",
    "/snap/bin",
];

pub(crate) fn which(name: &str) -> Option<PathBuf> {
    BIN_DIRS
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// Run a program and return its stdout; the error names the program and
/// the last line it wrote to stderr.
pub(crate) async fn run(prog: &Path, all: &[&str], limit: Duration) -> Result<String, String> {
    // `sh -c '…exec "$0" "$@"' prog args…` (a umask wrapper) is named
    // after the program it runs.
    let (named, args) = match all {
        ["-c", _, p, rest @ ..] if prog.ends_with("sh") => (Path::new(*p), rest),
        _ => (prog, all),
    };
    let name = named
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let out = tokio::process::Command::new(prog)
        .args(all)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let o = match tokio::time::timeout(limit, out).await {
        Err(_) => {
            return Err(format!(
                "{name} {} did not finish within {} s",
                args.first().unwrap_or(&""),
                limit.as_secs()
            ));
        }
        Ok(Err(e)) => return Err(format!("could not run {name}: {e}")),
        Ok(Ok(o)) => o,
    };
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&o.stderr);
        let last = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        Err(format!(
            "{name} {}: {}",
            args.first().unwrap_or(&""),
            if last.is_empty() {
                o.status.to_string()
            } else {
                last.to_string()
            }
        ))
    }
}

const LIST_LIMIT: Duration = Duration::from_secs(60);

/// What a connection reaches: as the hub says, or (older hubs) by its
/// address: `ssh://` is a Hyper-V host, `https://` an XCP-ng pool.
fn platform_of(r: &Remote) -> Platform {
    r.platform.unwrap_or(if r.url.starts_with("ssh://") {
        Platform::Hyperv
    } else {
        Platform::Xcpng
    })
}

/// Everything on this host that can be backed up, or a remote host's or
/// pool's VMs.
pub async fn inventory(agent: &Agent, remote: Option<&Remote>) -> Inventory {
    if let Some(r) = remote {
        let mut inv = Inventory::default();
        let tmp = agent.work_dir.join("tmp");
        let listed = match platform_of(r) {
            Platform::Hyperv => match hyperv::Host::open(Some(r), &tmp) {
                Ok(h) => hyperv::list(&h).await,
                Err(e) => Err(e),
            }
            .map_err(|e| format!("Hyper-V: {e}")),
            Platform::Vmware => vmware::list(r, &tmp)
                .await
                .map_err(|e| format!("VMware: {e}")),
            Platform::Xcpng => xcpng::list(r).await.map_err(|e| format!("XCP-ng: {e}")),
            p => Err(format!("{} is not reached through a connection", p.label())),
        };
        match listed {
            Ok(g) => inv.guests = g,
            Err(e) => inv.problems.push(e),
        }
        inv.guests.sort_by(|a, b| a.name.cmp(&b.name));
        return inv;
    }
    let mut inv = Inventory {
        mounts: crate::os::mounts(),
        ..Default::default()
    };
    let (p, l, i, x, v, h) = tokio::join!(
        proxmox::list(),
        libvirt::list(),
        incus::list(Platform::Incus),
        incus::list(Platform::Lxd),
        virtualbox::list(),
        local_hyperv(agent)
    );
    for r in [p, l, i, x, v, h].into_iter().flatten() {
        match r {
            Ok(mut g) => inv.guests.append(&mut g),
            Err(e) => inv.problems.push(e),
        }
    }
    inv.guests
        .sort_by(|a, b| (a.platform, &a.id).cmp(&(b.platform, &b.id)));
    inv
}

/// Hyper-V on this machine, when its management service is installed.
async fn local_hyperv(agent: &Agent) -> Option<Result<Vec<mb_proto::guest::Guest>, String>> {
    if !cfg!(windows) || !Path::new(r"C:\Windows\System32\vmms.exe").exists() {
        return None;
    }
    let listed = match hyperv::Host::open(None, &agent.work_dir.join("tmp")) {
        Ok(h) => hyperv::list(&h).await,
        Err(e) => Err(e),
    };
    Some(listed.map_err(|e| format!("Hyper-V: {e}")))
}

/// What restic saves for one guest, and what to undo afterwards.
pub struct Prepared {
    pub paths: Vec<PathBuf>,
    pub stdin: Option<StdinSource>,
    pub undo: Undo,
}

pub enum Undo {
    Nothing,
    /// Start it again (it was stopped for the backup).
    Start(Platform, String),
    /// Merge libvirt overlay disks back and remove them.
    Commit(libvirt::Overlays),
    /// Remove the XAPI snapshot or start the VM again; log out.
    Xapi(xcpng::Pending),
    /// Merge the Hyper-V checkpoint or start the VM again; remove the
    /// configuration export.
    Hyperv(hyperv::Pending),
    /// Remove the VMware snapshot or start the VM again; log out.
    Vmware(Box<vmware::Pending>),
    /// Merge the VirtualBox snapshot or start the VM again.
    #[cfg_attr(not(unix), allow(dead_code))]
    Vbox(virtualbox::Pending),
}

pub struct GuestRef<'a> {
    pub platform: Platform,
    pub kind: GuestKind,
    pub id: &'a str,
    pub mode: GuestMode,
    pub remote: Option<&'a Remote>,
}

/// Get a guest ready for restic. `say` reports progress to the job log.
pub async fn prepare(
    agent: &Agent,
    g: &GuestRef<'_>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    match g.platform {
        Platform::Proxmox => proxmox::prepare(g),
        Platform::Libvirt => libvirt::prepare(agent, g, say).await,
        Platform::Incus | Platform::Lxd => incus::prepare(g, say).await,
        Platform::Virtualbox => virtualbox::prepare(agent, g, say).await,
        Platform::Hyperv => hyperv::prepare(agent, g, say).await,
        Platform::Vmware => vmware::prepare(agent, g, say).await,
        Platform::Xcpng => match g.remote {
            Some(r) => xcpng::prepare(agent, g, r, say).await,
            None => Err("the hub sent no XCP-ng connection".into()),
        },
    }
}

/// Undo what [`prepare`] did. Errors are for the log: the backup itself
/// already has its result.
pub async fn finish(undo: Undo, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    match undo {
        Undo::Nothing => Ok(()),
        Undo::Start(Platform::Libvirt, id) => libvirt::start(&id).await,
        Undo::Start(p, id) => incus::start(p, &id, say).await,
        Undo::Commit(o) => libvirt::commit(o, say).await,
        Undo::Xapi(p) => xcpng::finish(p, say).await,
        Undo::Vbox(p) => virtualbox::finish(p, say).await,
        Undo::Hyperv(p) => hyperv::finish(p, say).await,
        Undo::Vmware(p) => vmware::finish(p, say).await,
    }
}

/// Undo what a backup interrupted by a crash left behind.
pub async fn recover(agent: &Agent) {
    libvirt::recover(agent).await;
}

/// Restore a guest backup as a new guest. `dump` makes the `restic dump`
/// command for a file of the snapshot; `restore_files` restores the whole
/// snapshot into a directory.
pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    names_ok(g)?;
    match g.platform {
        Platform::Proxmox => proxmox::restore(ctx, g).await,
        Platform::Libvirt => libvirt::restore(ctx, g).await,
        Platform::Incus | Platform::Lxd => incus::restore(ctx, g).await,
        Platform::Xcpng => xcpng::restore(ctx, g).await,
        Platform::Virtualbox => virtualbox::restore(ctx, g).await,
        Platform::Hyperv => hyperv::restore(ctx, g).await,
        Platform::Vmware => vmware::restore(ctx, g).await,
    }
}

/// Every platform passes the new name and the storage to a command; one
/// starting with '-' would be read as an option there.
fn names_ok(g: &GuestRestore) -> Result<(), String> {
    for (what, v) in [("new guest id or name", &g.new_id), ("storage", &g.storage)] {
        if v.starts_with('-') {
            return Err(format!("the {what} may not start with '-'"));
        }
    }
    Ok(())
}

/// What the user confirms for a connection: the SHA-256 of an HTTPS
/// server's certificate (XCP-ng, vSphere), or an SSH server's host key
/// line (`ssh://`: Hyper-V, ESXi).
pub async fn fingerprint(url: &str) -> Result<String, String> {
    if url.starts_with("ssh://") {
        hyperv::host_key(url).await
    } else {
        xcpng::fingerprint(url).await
    }
}

/// `mb-agent xapi-export`: an XCP-ng export to standard output, for restic.
pub async fn xapi_export() -> Result<(), String> {
    xcpng::export_to_stdout().await
}

/// `mb-agent vmware-export`: a VMware VM's files as a tar on standard
/// output, for restic.
pub async fn vmware_export() -> Result<(), String> {
    vmware::export_to_stdout().await
}

pub struct RestoreCtx<'a> {
    pub agent: &'a Agent,
    pub restic: &'a mb_restic::Restic,
    pub repo: &'a mb_restic::Repo,
    pub snapshot_id: &'a str,
    pub cancel: tokio::sync::watch::Receiver<bool>,
    pub say: &'a (dyn Fn(String) + Sync),
}

impl RestoreCtx<'_> {
    /// `restic dump <file> | prog args…`; the program reads the stream on
    /// its standard input.
    pub async fn pipe_into(&self, file: &str, prog: &Path, args: &[&str]) -> Result<(), String> {
        use tokio::io::AsyncReadExt;
        let mut dump = self
            .restic
            .dump_command(self.repo, self.snapshot_id, file)
            .map_err(|e| e.to_string())?
            .spawn()
            .map_err(|e| format!("could not start restic: {e}"))?;
        let stdout = dump.stdout.take().ok_or("no restic output")?;
        let stdin: std::process::Stdio = stdout.try_into().map_err(|e| format!("pipe: {e}"))?;
        let mut target = tokio::process::Command::new(prog)
            .args(args)
            .stdin(stdin)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", prog.display()))?;
        let mut terr = target.stderr.take();
        let mut derr = dump.stderr.take();
        let mut cancel = self.cancel.clone();
        let waited = tokio::select! {
            r = async { tokio::join!(dump.wait(), target.wait()) } => Some(r),
            _ = cancelled(&mut cancel) => None,
        };
        let Some((d, t)) = waited else {
            let _ = dump.kill().await;
            let _ = target.kill().await;
            return Err("cancelled".into());
        };
        let tail = |b: &[u8]| {
            String::from_utf8_lossy(b)
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let mut te = Vec::new();
        if let Some(e) = terr.as_mut() {
            let _ = e.take(64 * 1024).read_to_end(&mut te).await;
        }
        let mut de = Vec::new();
        if let Some(e) = derr.as_mut() {
            let _ = e.take(64 * 1024).read_to_end(&mut de).await;
        }
        let name = prog
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match (d, t) {
            (Ok(d), _) if !d.success() => Err(format!("restic dump failed: {}", tail(&de))),
            (_, Ok(t)) if !t.success() => Err(format!("{name} failed: {}", tail(&te))),
            (Ok(_), Ok(_)) => Ok(()),
            (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
        }
    }

    /// `restic dump <file> > path` (a new private file).
    pub async fn dump_to_file(&self, file: &str, path: &Path) -> Result<(), String> {
        use tokio::io::AsyncReadExt;
        let out = crate::os::create_private(path)
            .map_err(|e| format!("could not create {}: {e}", path.display()))?;
        let mut cmd = self
            .restic
            .dump_command(self.repo, self.snapshot_id, file)
            .map_err(|e| e.to_string())?;
        let mut child = cmd
            .stdout(out)
            .spawn()
            .map_err(|e| format!("could not start restic: {e}"))?;
        let mut err = child.stderr.take();
        let mut cancel = self.cancel.clone();
        let st = tokio::select! {
            s = child.wait() => s.map_err(|e| e.to_string())?,
            _ = cancelled(&mut cancel) => {
                let _ = child.kill().await;
                return Err("cancelled".into());
            }
        };
        if st.success() {
            return Ok(());
        }
        let mut b = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.take(64 * 1024).read_to_end(&mut b).await;
        }
        Err(format!(
            "restic dump failed: {}",
            String::from_utf8_lossy(&b).lines().last().unwrap_or("")
        ))
    }

    /// The whole snapshot into `dir` (absolute paths below it).
    pub async fn restore_files(&self, dir: &Path) -> Result<(), String> {
        self.restic
            .restore(
                self.repo,
                self.snapshot_id,
                dir,
                &[],
                mb_restic::Lock::None,
                Some(self.cancel.clone()),
            )
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

/// Resolves when the hub cancels (the guard of `borrow` is never held
/// across an await, so the future stays `Send`).
async fn cancelled(rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The single file of a stream backup, as `restic dump` names it: restic
/// on Windows records a stream as `C:\\name`, but it sits at `/name` in the
/// snapshot.
fn stream_file(g: &GuestRestore) -> Result<String, String> {
    match g.paths.as_slice() {
        [one] if one.starts_with('/') => Ok(one.clone()),
        [one] if one.as_bytes().get(1..3) == Some(b":\\") && !one[3..].contains('\\') => {
            Ok(format!("/{}", &one[3..]))
        }
        _ => Err("the backup does not hold a single guest stream".into()),
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    fn g(p: &str) -> GuestRestore {
        GuestRestore {
            platform: Platform::Hyperv,
            kind: GuestKind::Vm,
            new_id: "n".into(),
            storage: String::new(),
            start: false,
            paths: vec![p.into()],
            remote: None,
        }
    }

    #[test]
    fn stream_files_from_linux_and_windows_agents() {
        assert_eq!(stream_file(&g("/vm.tar")).unwrap(), "/vm.tar");
        assert_eq!(stream_file(&g(r"C:\vm.tar")).unwrap(), "/vm.tar");
        assert!(stream_file(&g(r"C:\Users\x")).is_err());
        assert!(stream_file(&g("vm.tar")).is_err());
    }

    #[test]
    fn names_that_read_as_options_are_refused() {
        let mut x = g("/vm.tar");
        assert!(names_ok(&x).is_ok());
        x.new_id = "--help".into();
        assert!(names_ok(&x).is_err());
        x.new_id = "web-2".into();
        x.storage = "-x".into();
        assert!(names_ok(&x).is_err());
        x.storage = "local-lvm".into();
        assert!(names_ok(&x).is_ok());
    }
}
