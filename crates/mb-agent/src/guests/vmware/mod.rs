//! VMware ESXi and vCenter, agentless (ADR-007 §1b), two ways in:
//! - SSH to an ESXi host's shell with a key MagpieBox made (`vim-cmd`;
//!   works on the free licence, whose API refuses changes);
//! - the vSphere API of an ESXi host or vCenter, with a user and password
//!   and the certificate pinned (snapshots need a licence that allows API
//!   changes, or the 60-day evaluation).
//!
//! Both do the same: a snapshot (quiesced by VMware Tools where they run)
//! freezes the disks, and `mb-agent vmware-export` streams the VM's files
//! as a tar into restic: the `.vmx`, the frozen disk chains and the NVRAM,
//! all in one folder. VMware's disk library (VDDK) is not used (its licence
//! does not allow shipping it), so every backup reads whole disks; restic
//! stores only what changed. Stop mode asks the guest to shut down (never
//! forced). A restore streams the files to a new folder on a datastore and
//! registers a copy with new UUIDs; nothing is staged on the agent.

mod api;
pub mod files;
mod shell;
pub mod tar;

use std::{collections::HashSet, time::Duration};

use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform, Remote};
use mb_restic::StdinSource;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;
use zeroize::Zeroizing;

use self::files::{DsPath, check_name};
use super::{GuestRef, Prepared, RestoreCtx, Undo, stream_file};
use crate::Agent;

/// Most calls.
const LIMIT: Duration = Duration::from_secs(120);
/// Snapshot removal (a consolidation), shutdown, registration.
const SLOW_LIMIT: Duration = Duration::from_secs(1800);
/// How long a VM gets to shut down in stop mode.
const SHUTDOWN_SECONDS: u64 = 300;
/// The text files of a VM (`.vmx`, descriptors) are a few KiB.
const TEXT_MAX: u64 = 1 << 20;
/// The first file of every backup.
const META: &str = "magpiebox.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    On,
    Off,
    Suspended,
}

/// A VM as either way in sees it.
#[derive(Debug, Clone)]
pub struct Vm {
    /// What the backend calls it: the VMID (`vim-cmd`) or a managed
    /// object id (API).
    pub handle: String,
    /// The instance UUID: the same through SSH, the API and vCenter; the
    /// BIOS UUID for a VM that has none (registered on a standalone host).
    pub id: String,
    pub name: String,
    pub power: Power,
    pub memory_mb: u64,
    pub committed: u64,
    pub vmx: DsPath,
    /// VMware Tools run in the guest (quiesced snapshots, clean shutdown).
    pub tools: bool,
}

#[derive(Debug, Clone)]
pub struct Snap {
    pub name: String,
    pub handle: String,
}

#[derive(Debug, Clone)]
pub struct Store {
    pub name: String,
    /// `/vmfs/volumes/<volume>` on the host.
    pub volume: String,
    pub free: u64,
}

/// How `mb-agent vmware-export` reaches the files (in its environment).
#[derive(Serialize, Deserialize)]
pub enum Reach {
    Ssh {
        dir: std::path::PathBuf,
        host: String,
        port: u16,
        user: String,
    },
    Api {
        url: String,
        pin: String,
        cookie: String,
        /// Datastore → its datacenter's inventory path.
        dcs: Vec<(String, String)>,
    },
}

/// One file of the backup: a text made here, or a datastore file.
#[derive(Serialize, Deserialize, Clone)]
pub struct Item {
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub from: Option<DsPath>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Export {
    reach: Reach,
    items: Vec<Item>,
}

const EXPORT_ENV: &str = "MB_VMWARE_EXPORT";

/// What the backup records about the VM (the first file).
#[derive(Serialize, Deserialize)]
struct Meta {
    name: String,
    id: String,
    /// The `.vmx` among the files.
    vmx: String,
    datastore: String,
    mode: String,
    /// `on`, `off` or `suspended` when it was backed up.
    state: String,
    /// `quiesced` or `crash` for a snapshot.
    #[serde(default)]
    consistency: String,
    /// All files after this one, in bytes.
    total: u64,
}

/// Either way in.
pub enum Conn {
    Shell(shell::Shell),
    Api(Box<api::Api>),
}

/// `ssh://` is an ESXi shell, `https://` the vSphere API.
pub async fn open(r: &Remote, tmp: &std::path::Path) -> Result<Conn, String> {
    if r.url.starts_with("ssh://") {
        Ok(Conn::Shell(shell::Shell::open(r, tmp).await?))
    } else {
        Ok(Conn::Api(Box::new(api::Api::login(r).await?)))
    }
}

impl Conn {
    async fn list(&self) -> Result<Vec<Vm>, String> {
        match self {
            Conn::Shell(s) => s.list().await,
            Conn::Api(a) => a.list().await,
        }
    }

    async fn find(&self, id: &str) -> Result<Vm, String> {
        self.list()
            .await?
            .into_iter()
            .find(|v| v.id.eq_ignore_ascii_case(id))
            .ok_or_else(|| format!("no VM with UUID {id} (removed, or on another host)"))
    }

    async fn stores(&self) -> Result<Vec<Store>, String> {
        match self {
            Conn::Shell(s) => s.stores().await,
            Conn::Api(a) => Ok(a.stores()),
        }
    }

    async fn snapshots(&self, vm: &Vm) -> Result<Vec<Snap>, String> {
        match self {
            Conn::Shell(s) => s.snapshots(vm).await,
            Conn::Api(a) => a.snapshots(vm).await,
        }
    }

    async fn snapshot(&self, vm: &Vm, name: &str, quiesce: bool) -> Result<Snap, String> {
        match self {
            Conn::Shell(s) => s.snapshot(vm, name, quiesce).await,
            Conn::Api(a) => a.snapshot(vm, name, quiesce).await,
        }
    }

    async fn remove_snapshot(&self, vm: &Vm, snap: &Snap) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.remove_snapshot(vm, snap).await,
            Conn::Api(a) => a.remove_snapshot(snap).await,
        }
    }

    async fn shutdown(&self, vm: &Vm) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.shutdown(vm).await,
            Conn::Api(a) => a.shutdown(vm).await,
        }
    }

    async fn power_on(&self, vm: &Vm) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.power_on(vm).await,
            Conn::Api(a) => a.power_on(vm).await,
        }
    }

    async fn size(&self, p: &DsPath) -> Result<Option<u64>, String> {
        match self {
            Conn::Shell(s) => s.size(p).await,
            Conn::Api(a) => a.size(p).await,
        }
    }

    async fn read_text(&self, p: &DsPath) -> Result<String, String> {
        let text = match self {
            Conn::Shell(s) => s.read_text(p, TEXT_MAX).await?,
            Conn::Api(a) => a.read_text(p, TEXT_MAX).await?,
        };
        Ok(text)
    }

    /// A thin, single-file copy of a disk and its parents (works on the
    /// disks a running VM holds read-only under a snapshot).
    async fn clone_disk(&self, from: &DsPath, to: &DsPath) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.clone_disk(from, to).await,
            Conn::Api(a) => a.clone_disk(from, to).await,
        }
    }

    async fn mkdir(&self, p: &DsPath) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.mkdir(p).await,
            Conn::Api(a) => a.mkdir(p).await,
        }
    }

    async fn write(
        &self,
        p: &DsPath,
        size: u64,
        data: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.write(p, size, data).await,
            Conn::Api(a) => a.write(p, size, data).await,
        }
    }

    async fn remove_dir(&self, p: &DsPath) -> Result<(), String> {
        match self {
            Conn::Shell(s) => s.remove_dir(p).await,
            Conn::Api(a) => a.remove_dir(p).await,
        }
    }

    /// Register a `.vmx`; returns the new VM's instance UUID.
    async fn register(&self, vmx: &DsPath, name: &str) -> Result<Vm, String> {
        match self {
            Conn::Shell(s) => s.register(vmx, name).await,
            Conn::Api(a) => a.register(vmx, name).await,
        }
    }

    fn reach(&self) -> Reach {
        match self {
            Conn::Shell(s) => s.reach(),
            Conn::Api(a) => a.reach(),
        }
    }

    async fn close(self) {
        if let Conn::Api(a) = self {
            a.logout().await;
        }
    }
}

pub async fn list(r: &Remote, tmp: &std::path::Path) -> Result<Vec<Guest>, String> {
    let c = open(r, tmp).await?;
    let vms = c.list().await;
    c.close().await;
    Ok(vms?.into_iter().map(guest).collect())
}

fn guest(v: Vm) -> Guest {
    let mut modes = vec![GuestMode::Snapshot];
    if v.tools || v.power != Power::On {
        modes.push(GuestMode::Stop);
    }
    let note = match v.power {
        Power::On if !v.tools => Some(
            "VMware Tools are not running: crash-consistent snapshots, and stop mode will not work"
                .to_string(),
        ),
        Power::Suspended => Some("suspended: backed up without its memory".into()),
        _ => None,
    };
    Guest {
        platform: Platform::Vmware,
        kind: GuestKind::Vm,
        id: v.id.to_ascii_lowercase(),
        name: v.name,
        state: match v.power {
            Power::On => "running",
            Power::Off => "stopped",
            Power::Suspended => "suspended",
        }
        .into(),
        disk_bytes: (v.committed > 0).then_some(v.committed),
        memory_bytes: (v.memory_mb > 0).then_some(v.memory_mb << 20),
        modes,
        note,
    }
}

/// `564d…-…` (SSH) or `52 aa …` style: hex digits and dashes or spaces.
fn is_uuid(s: &str) -> bool {
    let hex = s.chars().filter(char::is_ascii_hexdigit).count();
    hex == 32
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-' || c == ' ')
}

fn tag_prefix(agent: &Agent) -> String {
    format!("magpiebox-{}-", agent.state.name)
}

/// What a backup changed: undone by [`finish`].
pub struct Pending {
    conn: Conn,
    vm: Vm,
    snapshot: Option<Snap>,
    restart: bool,
    /// The temporary folder of disk copies, removed after the backup.
    stage: Option<DsPath>,
}

pub async fn prepare(
    agent: &Agent,
    g: &GuestRef<'_>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    let r = g.remote.ok_or("the hub sent no VMware connection")?;
    if !is_uuid(g.id) {
        return Err(format!("{} is not a VMware instance UUID", g.id));
    }
    let conn = open(r, &agent.work_dir.join("tmp")).await?;
    let vm = match conn.find(g.id).await {
        Ok(v) => v,
        Err(e) => {
            conn.close().await;
            return Err(e);
        }
    };
    let mut p = Pending {
        conn,
        vm,
        snapshot: None,
        restart: false,
        stage: None,
    };
    match prepare_in(agent, g, &mut p, say).await {
        Ok((meta, items)) => {
            let reach = p.conn.reach();
            let env = serde_json::to_string(&Export { reach, items }).map_err(|e| e.to_string())?;
            let exe = std::env::current_exe().map_err(|e| format!("own binary: {e}"))?;
            let exe = exe.display().to_string();
            let exe = exe.trim_end_matches(" (deleted)").to_string();
            say(format!(
                "streaming {} ({} files, {} MiB)",
                meta.name,
                meta_files(&env),
                meta.total >> 20
            ));
            Ok(Prepared {
                paths: Vec::new(),
                stdin: Some(StdinSource {
                    filename: format!("vmware-{}.tar", g.id),
                    command: vec![exe, "vmware-export".into()],
                    env: vec![(EXPORT_ENV.into(), Zeroizing::new(env))],
                }),
                undo: Undo::Vmware(Box::new(p)),
            })
        }
        Err(e) => {
            let _ = finish(Box::new(p), say).await;
            Err(e)
        }
    }
}

fn meta_files(env: &str) -> usize {
    serde_json::from_str::<Export>(env).map_or(0, |e| e.items.len())
}

async fn prepare_in(
    agent: &Agent,
    g: &GuestRef<'_>,
    p: &mut Pending,
    say: &(dyn Fn(String) + Sync),
) -> Result<(Meta, Vec<Item>), String> {
    let prefix = tag_prefix(agent);
    for s in p.conn.snapshots(&p.vm).await? {
        if s.name.starts_with(&prefix) {
            say(format!(
                "removing a snapshot left by an earlier backup of {}",
                p.vm.name
            ));
            p.conn.remove_snapshot(&p.vm, &s).await?;
        }
    }
    // A temporary copy left by an agent that stopped mid-backup.
    let old = DsPath {
        ds: p.vm.vmx.ds.clone(),
        path: stage_name(agent, &p.vm.id),
    };
    if p.conn.size(&old).await.ok().flatten().is_some() {
        say(format!("removing a temporary copy left in {old}"));
        p.conn.remove_dir(&old).await?;
    }
    let mut consistency = String::new();
    let state = match p.vm.power {
        Power::On => "on",
        Power::Off => "off",
        Power::Suspended => "suspended",
    };
    if p.vm.power == Power::On {
        match g.mode {
            GuestMode::Stop => {
                if !p.vm.tools {
                    return Err(format!(
                        "{} has no running VMware Tools, so it cannot be asked to shut down; use snapshot mode",
                        p.vm.name
                    ));
                }
                say(format!("shutting {} down for the backup", p.vm.name));
                p.conn.shutdown(&p.vm).await?;
                p.restart = true;
            }
            _ => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let name = format!("{prefix}{now}");
                let mut snap = None;
                if p.vm.tools {
                    match p.conn.snapshot(&p.vm, &name, true).await {
                        Ok(s) => {
                            consistency = "quiesced".into();
                            snap = Some(s);
                        }
                        Err(e) => say(format!(
                            "a quiesced snapshot failed ({e}); taking a crash-consistent one"
                        )),
                    }
                }
                if snap.is_none() {
                    snap = Some(p.conn.snapshot(&p.vm, &name, false).await?);
                    consistency = "crash".into();
                }
                p.snapshot = snap;
                say(format!(
                    "{} snapshot of {} taken",
                    if consistency == "quiesced" {
                        "quiesced (application-consistent)"
                    } else {
                        "crash-consistent"
                    },
                    p.vm.name
                ));
            }
        }
    } else {
        say(format!("{} is {state}: backed up as it is", p.vm.name));
    }
    let stores = p.conn.stores().await?;
    let mut dss = files::Datastores::default();
    for s in &stores {
        dss.add(&s.name, &s.volume);
    }
    let vmx_text = p.conn.read_text(&p.vm.vmx).await?;
    // A running VM holds its disks (also the ones a snapshot froze) so
    // that nothing else can open them: they are copied on the datastore
    // first, and the VM is let go before the copies are streamed.
    let stage = if p.snapshot.is_some() || p.restart {
        let dir = DsPath {
            ds: p.vm.vmx.ds.clone(),
            path: stage_name(agent, &p.vm.id),
        };
        let free = stores
            .iter()
            .find(|s| s.name == dir.ds)
            .map_or(0, |s| s.free);
        let need = p.vm.committed + (1 << 30);
        if free < need {
            return Err(format!(
                "{} has {} GiB free; the temporary copy of {} needs about {} GiB",
                dir.ds,
                free >> 30,
                p.vm.name,
                need >> 30
            ));
        }
        p.conn.mkdir(&dir).await?;
        p.stage = Some(dir.clone());
        Some(dir)
    } else {
        None
    };
    let (vmx_new, mut items, skipped) = collect(
        &p.conn,
        &dss,
        &p.vm.vmx,
        &vmx_text,
        p.snapshot.is_some(),
        stage.as_ref(),
        say,
    )
    .await?;
    for s in skipped {
        say(format!(
            "independent disk {s} skipped (snapshots do not cover it; use stop mode to include it)"
        ));
    }
    // The copies are made: let the VM go now, not after the upload.
    if let Some(s) = p.snapshot.take() {
        say(format!("removing the snapshot of {}", p.vm.name));
        if let Err(e) = p.conn.remove_snapshot(&p.vm, &s).await {
            say(format!(
                "removing the snapshot failed ({e}); trying again after the backup"
            ));
            p.snapshot = Some(s);
        }
    }
    if p.restart {
        say(format!("starting {} again", p.vm.name));
        match p.conn.power_on(&p.vm).await {
            Ok(()) => p.restart = false,
            Err(e) => say(format!(
                "starting it failed ({e}); trying again after the backup"
            )),
        }
    }
    let vmx_name = p.vm.vmx.file().to_string();
    items.insert(
        0,
        Item {
            name: vmx_name.clone(),
            size: vmx_new.len() as u64,
            from: None,
            text: Some(vmx_new),
        },
    );
    let mut seen = HashSet::new();
    for i in &items {
        if !seen.insert(i.name.to_ascii_lowercase()) {
            return Err(format!(
                "two of the VM's files are both called {}; rename one",
                i.name
            ));
        }
    }
    let meta = Meta {
        name: p.vm.name.clone(),
        id: p.vm.id.clone(),
        vmx: vmx_name,
        datastore: p.vm.vmx.ds.clone(),
        mode: g.mode.as_str().into(),
        state: state.into(),
        consistency,
        total: items.iter().map(|i| i.size).sum(),
    };
    let json = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    items.insert(
        0,
        Item {
            name: META.into(),
            size: json.len() as u64,
            from: None,
            text: Some(json),
        },
    );
    Ok((meta, items))
}

/// The temporary folder of a VM's disk copies: one per agent and VM, so a
/// leftover is found again.
fn stage_name(agent: &Agent, id: &str) -> String {
    let who: String = agent
        .state
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let id: String = id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect();
    format!("magpiebox-{who}-{id}")
}

/// `web-000002.vmdk` → `web.vmdk`: a copy holds the whole chain.
fn base_disk_name(file: &str) -> String {
    let stem = file.strip_suffix(".vmdk").unwrap_or(file);
    match stem.rsplit_once('-') {
        Some((b, n)) if n.len() == 6 && n.bytes().all(|c| c.is_ascii_digit()) => {
            format!("{b}.vmdk")
        }
        _ => format!("{stem}.vmdk"),
    }
}

/// The files of the backup after the `.vmx`, and the `.vmx` rewritten to
/// name them: every disk as the snapshot froze it (with `snapshot`, the
/// parents of the deltas the VM now writes to), its descriptors flattened,
/// and the NVRAM. With `stage`, each disk is first copied there as one
/// thin file (chains merged) and the copy is what gets read; without it,
/// the files are read where they are, chains as they are. Independent
/// disks are left out of snapshots (and returned).
async fn collect(
    conn: &Conn,
    dss: &files::Datastores,
    vmx: &DsPath,
    text: &str,
    snapshot: bool,
    stage: Option<&DsPath>,
    say: &(dyn Fn(String) + Sync),
) -> Result<(String, Vec<Item>, Vec<String>), String> {
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    let mut out = text.to_string();
    let mut done = HashSet::new();
    for d in files::vmx_disks(text) {
        if d.independent && snapshot {
            out = files::vmx_set(&out, &format!("{}.present", d.device), "FALSE");
            skipped.push(d.device.clone());
            continue;
        }
        let mut cur = dss.resolve(vmx, &d.file)?;
        if snapshot && !d.independent {
            let desc = files::descriptor(&conn.read_text(&cur).await?)
                .map_err(|e| format!("{cur}: {e}"))?;
            let parent = desc
                .parent
                .ok_or_else(|| format!("{cur}: the snapshot left no delta disk"))?;
            cur = dss.resolve(&cur, &parent)?;
        }
        if let Some(dir) = stage {
            let to = DsPath {
                ds: dir.ds.clone(),
                path: format!("{}/{}", dir.path, base_disk_name(cur.file())),
            };
            say(format!("copying {cur} for the backup"));
            conn.clone_disk(&cur, &to).await?;
            cur = to;
        }
        out = files::vmx_set(&out, &format!("{}.fileName", d.device), cur.file());
        // The chain down to the base disk.
        loop {
            if !done.insert(cur.clone()) {
                break;
            }
            let text = conn.read_text(&cur).await?;
            let desc = files::descriptor(&text).map_err(|e| format!("{cur}: {e}"))?;
            let flat = files::flatten_descriptor(&text);
            items.push(Item {
                name: cur.file().to_string(),
                size: flat.len() as u64,
                from: None,
                text: Some(flat),
            });
            for e in &desc.extents {
                let f = dss.resolve(&cur, e)?;
                let size = conn
                    .size(&f)
                    .await?
                    .ok_or_else(|| format!("{f} is missing"))?;
                items.push(Item {
                    name: f.file().to_string(),
                    size,
                    from: Some(f),
                    text: None,
                });
            }
            match desc.parent {
                Some(par) => cur = dss.resolve(&cur, &par)?,
                None => break,
            }
        }
    }
    if let Some(nv) = files::vmx_get(text, "nvram").filter(|n| !n.is_empty()) {
        let f = dss.resolve(vmx, nv)?;
        if let Some(size) = conn.size(&f).await? {
            out = files::vmx_set(&out, "nvram", f.file());
            items.push(Item {
                name: f.file().to_string(),
                size,
                from: Some(f),
                text: None,
            });
        }
    }
    // A suspended VM's memory is not in the backup.
    out = files::vmx_drop(&out, |k| k == "checkpoint.vmstate");
    Ok((out, items, skipped))
}

pub async fn finish(p: Box<Pending>, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    let mut errs = Vec::new();
    if let Some(s) = &p.snapshot {
        say(format!("removing the snapshot of {}", p.vm.name));
        if let Err(e) = p.conn.remove_snapshot(&p.vm, s).await {
            errs.push(format!("removing the snapshot: {e}"));
        }
    }
    if p.restart {
        say(format!("starting {} again", p.vm.name));
        if let Err(e) = p.conn.power_on(&p.vm).await {
            errs.push(format!("starting it: {e}"));
        }
    }
    if let Some(d) = &p.stage
        && let Err(e) = p.conn.remove_dir(d).await
    {
        errs.push(format!("removing the temporary copy {d}: {e}"));
    }
    p.conn.close().await;
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

/// `mb-agent vmware-export`: the backup's tar on standard output.
pub async fn export_to_stdout() -> Result<(), String> {
    let env =
        Zeroizing::new(std::env::var(EXPORT_ENV).map_err(|_| format!("{EXPORT_ENV} is not set"))?);
    // Programs this process starts get an environment without it.
    let e: Export = serde_json::from_str(&env).map_err(|e| format!("{EXPORT_ENV}: {e}"))?;
    let mut out = tokio::io::stdout();
    match &e.reach {
        Reach::Ssh { .. } => shell::export(&e.reach, &e.items, &mut out).await?,
        Reach::Api { .. } => api::export(&e.reach, &e.items, &mut out).await?,
    }
    tar::finish(&mut out).await
}

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    let r = g
        .remote
        .as_ref()
        .ok_or("the hub sent no VMware connection")?;
    check_name(&g.new_id)?;
    let file = stream_file(g)?;
    let conn = open(r, &ctx.agent.work_dir.join("tmp")).await?;
    let out = restore_in(ctx, g, &conn, &file).await;
    conn.close().await;
    out
}

async fn restore_in(
    ctx: &RestoreCtx<'_>,
    g: &GuestRestore,
    conn: &Conn,
    file: &str,
) -> Result<String, String> {
    use tokio::io::AsyncReadExt;
    let say = ctx.say;
    if conn.list().await?.iter().any(|v| v.name == g.new_id) {
        return Err(format!("a VM called {} already exists", g.new_id));
    }
    let mut dump = ctx
        .restic
        .dump_command(ctx.repo, ctx.snapshot_id, file)
        .map_err(|e| e.to_string())?
        .spawn()
        .map_err(|e| format!("could not start restic: {e}"))?;
    let mut rd = dump.stdout.take().ok_or("no restic output")?;
    let first = tar::next(&mut rd)
        .await?
        .filter(|e| e.name == META && e.size <= TEXT_MAX)
        .ok_or("the backup does not start with MagpieBox's VM description")?;
    let mut buf = vec![0u8; usize::try_from(first.size).unwrap_or(0)];
    rd.read_exact(&mut buf)
        .await
        .map_err(|e| format!("reading the backup: {e}"))?;
    tar::skip(&mut rd, tar::padding(first.size) as u64).await?;
    let meta: Meta =
        serde_json::from_slice(&buf).map_err(|e| format!("the VM description: {e}"))?;
    let ds = if g.storage.is_empty() {
        meta.datastore.clone()
    } else {
        g.storage.clone()
    };
    let stores = conn.stores().await?;
    let store = stores.iter().find(|s| s.name == ds).ok_or_else(|| {
        format!(
            "no datastore {ds} here; choose one of: {}",
            stores
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    // Restored disks are written in full (thick).
    let need = meta.total + meta.total / 20 + (1 << 30);
    if store.free < need {
        return Err(format!(
            "{ds} has {} GiB free; the copy needs about {} GiB",
            store.free >> 30,
            need >> 30
        ));
    }
    let dir = DsPath {
        ds: ds.clone(),
        path: g.new_id.clone(),
    };
    conn.mkdir(&dir).await?;
    say(format!("writing {} to {dir}", meta.name));
    let mut cancel = ctx.cancel.clone();
    let written = tokio::select! {
        r = write_files(conn, &dir, &meta, &mut rd, say) => r,
        _ = super::cancelled(&mut cancel) => Err("cancelled".to_string()),
    };
    let _ = dump.kill().await;
    let vmx = match written {
        Ok(v) => v,
        Err(e) => {
            say(format!("removing the incomplete copy in {dir}"));
            let _ = conn.remove_dir(&dir).await;
            return Err(e);
        }
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seed = format!("{}/{}/{nanos}/{}", meta.id, g.new_id, std::process::id());
    let (text, mut notes) = files::vmx_for_copy(&vmx, &g.new_id, seed.as_bytes());
    let vmx_path = DsPath {
        ds: ds.clone(),
        path: format!("{}/{}.vmx", g.new_id, g.new_id),
    };
    let reg = async {
        let mut data = text.as_bytes();
        conn.write(&vmx_path, text.len() as u64, &mut data).await?;
        conn.register(&vmx_path, &g.new_id).await
    };
    let vm = match reg.await {
        Ok(v) => v,
        Err(e) => {
            say(format!("removing the incomplete copy in {dir}"));
            let _ = conn.remove_dir(&dir).await;
            return Err(e);
        }
    };
    if g.start
        && let Err(e) = conn.power_on(&vm).await
    {
        notes.push(format!("not started: {e}"));
    }
    let mut msg = format!("restored as {} ({})", g.new_id, vm.id);
    for n in notes {
        msg.push_str("; ");
        msg.push_str(&n);
    }
    Ok(msg)
}

/// The files after the description, into `dir` (named after the new
/// VM); returns the `.vmx`. The NVRAM is renamed after the VM too.
async fn write_files<R: AsyncRead + Unpin + Send>(
    conn: &Conn,
    dir: &DsPath,
    meta: &Meta,
    rd: &mut R,
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    use tokio::io::AsyncReadExt;
    let mut vmx = None;
    let mut done = 0u64;
    let mut told = 0u64;
    while let Some(e) = tar::next(rd).await? {
        if !e.file {
            tar::skip(rd, e.size + tar::padding(e.size) as u64).await?;
            continue;
        }
        if e.name.contains('/') || e.name.starts_with('.') || e.name.contains("..") {
            return Err(format!("{}: unexpected file in the backup", e.name));
        }
        if e.name == meta.vmx {
            if e.size > TEXT_MAX {
                return Err("the backup's .vmx is too large".into());
            }
            let mut b = vec![0u8; usize::try_from(e.size).unwrap_or(0)];
            rd.read_exact(&mut b)
                .await
                .map_err(|x| format!("reading the backup: {x}"))?;
            vmx = Some(String::from_utf8_lossy(&b).into_owned());
        } else {
            let nvram = vmx
                .as_deref()
                .and_then(|v| files::vmx_get(v, "nvram"))
                .is_some_and(|n| n == e.name);
            let name = if nvram {
                let n = format!("{}.nvram", dir.path);
                vmx = vmx.map(|v| files::vmx_set(&v, "nvram", &n));
                n
            } else {
                e.name.clone()
            };
            let to = DsPath {
                ds: dir.ds.clone(),
                path: format!("{}/{name}", dir.path),
            };
            let mut part = (&mut *rd).take(e.size);
            conn.write(&to, e.size, &mut part).await?;
            if part.limit() != 0 {
                return Err("the backup ends too early".into());
            }
        }
        tar::skip(rd, tar::padding(e.size) as u64).await?;
        done += e.size;
        if done - told >= 8 << 30 {
            told = done;
            say(format!(
                "{} of {} GiB written",
                done >> 30,
                meta.total >> 30
            ));
        }
    }
    vmx.ok_or_else(|| "the backup holds no .vmx".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_are_named_after_the_base_disk() {
        assert_eq!(base_disk_name("web-000002.vmdk"), "web.vmdk");
        assert_eq!(base_disk_name("web_1.vmdk"), "web_1.vmdk");
        assert_eq!(base_disk_name("db-2024.vmdk"), "db-2024.vmdk");
    }

    #[test]
    fn uuids() {
        assert!(is_uuid("5285e6b4-1c8b-6d2a-9c3f-0123456789ab"));
        assert!(is_uuid("52 85 e6 b4 1c 8b 6d 2a-9c 3f 01 23 45 67 89 ab"));
        assert!(!is_uuid("5285e6b4; rm -rf /"));
        assert!(!is_uuid("1"));
    }
}

/// Against VMware's simulator (`vcsim -esx`), when `MB_TEST_VCSIM` names
/// it (`https://127.0.0.1:port`) and its VM `MB_TEST_VCSIM_VM` was given
/// real files and powered off (see docs/dev/vmware-testing.md).
#[cfg(test)]
mod vcsim {
    use super::*;

    #[tokio::test]
    async fn backup_and_restore_through_the_api() {
        let (Ok(url), Ok(vm_name)) = (
            std::env::var("MB_TEST_VCSIM"),
            std::env::var("MB_TEST_VCSIM_VM"),
        ) else {
            return;
        };
        let fp = crate::guests::xcpng::fingerprint(&url).await.unwrap();
        let r = Remote {
            platform: Some(Platform::Vmware),
            url,
            fingerprint: fp,
            username: "user".into(),
            password: "pass".into(),
        };
        let tmp = tempfile::tempdir().unwrap();
        let conn = open(&r, tmp.path()).await.unwrap();
        let vm = conn
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|v| v.name == vm_name)
            .unwrap();
        assert_eq!(vm.power, Power::Off);
        let found = conn.find(&vm.id).await.unwrap();
        assert_eq!(found.handle, vm.handle);
        // Snapshots work through the API (vcsim does not make delta files).
        let s = conn.snapshot(&vm, "magpiebox-test-1", false).await.unwrap();
        assert!(
            conn.snapshots(&vm)
                .await
                .unwrap()
                .iter()
                .any(|x| x.name == s.name)
        );
        conn.remove_snapshot(&vm, &s).await.unwrap();
        assert!(conn.snapshots(&vm).await.unwrap().is_empty());

        let mut dss = files::Datastores::default();
        for s in conn.stores().await.unwrap() {
            dss.add(&s.name, &s.volume);
        }
        let text = conn.read_text(&vm.vmx).await.unwrap();
        let (vmx, mut items, skipped) = collect(&conn, &dss, &vm.vmx, &text, false, None, &|_| {})
            .await
            .unwrap();
        assert!(skipped.is_empty());
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(
            names.contains(&"disk1.vmdk") && names.contains(&"disk1-flat.vmdk"),
            "{names:?}"
        );
        let flat_size = items
            .iter()
            .find(|i| i.name == "disk1-flat.vmdk")
            .unwrap()
            .size;
        items.insert(
            0,
            Item {
                name: vm.vmx.file().into(),
                size: vmx.len() as u64,
                from: None,
                text: Some(vmx),
            },
        );
        let meta = Meta {
            name: vm.name.clone(),
            id: vm.id.clone(),
            vmx: vm.vmx.file().into(),
            datastore: vm.vmx.ds.clone(),
            mode: "snapshot".into(),
            state: "off".into(),
            consistency: String::new(),
            total: items.iter().map(|i| i.size).sum(),
        };
        let mut out = Vec::new();
        api::export(&conn.reach(), &items, &mut out).await.unwrap();
        tar::finish(&mut out).await.unwrap();

        let new = format!("{vm_name}-copy");
        let dir = DsPath {
            ds: vm.vmx.ds.clone(),
            path: new.clone(),
        };
        conn.mkdir(&dir).await.unwrap();
        assert!(conn.mkdir(&dir).await.is_err(), "a second mkdir must fail");
        let mut rd = &out[..];
        let say = |_m: String| {};
        let back = write_files(&conn, &dir, &meta, &mut rd, &say)
            .await
            .unwrap();
        assert!(back.contains("disk1.vmdk"));
        let (text, _) = files::vmx_for_copy(&back, &new, new.as_bytes());
        let vmx_path = DsPath {
            ds: dir.ds.clone(),
            path: format!("{new}/{new}.vmx"),
        };
        conn.write(&vmx_path, text.len() as u64, &mut text.as_bytes())
            .await
            .unwrap();
        // vcsim opens these on registration (ESXi makes them itself).
        let log = DsPath {
            ds: dir.ds.clone(),
            path: format!("{new}/vmware.log"),
        };
        conn.write(&log, 0, &mut &b""[..]).await.unwrap();
        let copy = conn.register(&vmx_path, &new).await.unwrap();
        assert_eq!(copy.name, new);
        assert_ne!(copy.id, vm.id);
        let disk = DsPath {
            ds: dir.ds.clone(),
            path: format!("{new}/disk1-flat.vmdk"),
        };
        assert_eq!(conn.size(&disk).await.unwrap(), Some(flat_size));
        conn.close().await;
    }
}
