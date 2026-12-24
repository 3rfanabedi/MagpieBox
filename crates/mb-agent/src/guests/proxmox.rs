//! Proxmox VE: `vzdump --stdout` per guest, uncompressed so restic can
//! deduplicate between runs; restored with `qmrestore` / `pct restore`.

use std::time::Duration;

use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform};
use mb_restic::StdinSource;
use serde::Deserialize;

use super::{GuestRef, Prepared, RestoreCtx, Undo, run, stream_file, which};

#[derive(Debug, Deserialize)]
struct Resource {
    #[serde(rename = "type")]
    kind: String,
    vmid: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    node: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    maxdisk: Option<u64>,
    #[serde(default)]
    maxmem: Option<u64>,
    #[serde(default)]
    template: Option<u8>,
}

fn node_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().split('.').next().unwrap_or("").to_string())
        .unwrap_or_default()
}

pub async fn list() -> Option<Result<Vec<Guest>, String>> {
    let pvesh = which("pvesh")?;
    which("vzdump")?;
    let r = async {
        let json = run(
            &pvesh,
            &["get", "/cluster/resources", "--type", "vm", "--output-format", "json"],
            super::LIST_LIMIT,
        )
        .await?;
        let list: Vec<Resource> =
            serde_json::from_str(&json).map_err(|e| format!("Proxmox: unreadable guest list: {e}"))?;
        let node = node_name();
        Ok(list
            .into_iter()
            // In a cluster, each node's agent backs up the guests on it.
            .filter(|r| r.node == node && (r.kind == "qemu" || r.kind == "lxc"))
            .map(|r| {
                let kind = if r.kind == "lxc" { GuestKind::Container } else { GuestKind::Vm };
                Guest {
                    platform: Platform::Proxmox,
                    kind,
                    id: r.vmid.to_string(),
                    name: r.name.unwrap_or_else(|| format!("guest {}", r.vmid)),
                    state: r.status,
                    disk_bytes: r.maxdisk.filter(|d| *d > 0),
                    memory_bytes: r.maxmem.filter(|m| *m > 0),
                    modes: vec![GuestMode::Snapshot, GuestMode::Suspend, GuestMode::Stop],
                    note: match (kind, r.template) {
                        (_, Some(1)) => Some("template".into()),
                        (GuestKind::Container, _) => Some(
                            "snapshot mode needs storage with snapshots (ZFS, LVM-thin, Ceph); vzdump uses suspend otherwise".into(),
                        ),
                        _ => None,
                    },
                }
            })
            .collect())
    }
    .await;
    Some(r.map_err(|e: String| format!("Proxmox: {e}")))
}

/// The file name inside the snapshot.
pub fn file_name(kind: GuestKind, id: &str) -> String {
    match kind {
        GuestKind::Vm => format!("vzdump-qemu-{id}.vma"),
        GuestKind::Container => format!("vzdump-lxc-{id}.tar"),
    }
}

/// The agent runs with umask 077, which vzdump and pct give the folders
/// they create; tar of an unprivileged container (mapped to uid 100000)
/// then cannot open them. Proxmox's tools run under 022, as from a shell.
const SH: &str = "/bin/sh";
const UMASK_022: &str = "umask 022 && exec \"$0\" \"$@\"";

fn with_umask<'a>(prog: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    let mut v = vec!["-c", UMASK_022, prog];
    v.extend_from_slice(args);
    v
}

pub fn prepare(g: &GuestRef<'_>) -> Result<Prepared, String> {
    let vzdump = which("vzdump").ok_or("vzdump is not installed")?;
    if !g.id.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("{} is not a Proxmox VMID", g.id));
    }
    Ok(Prepared {
        paths: Vec::new(),
        stdin: Some(StdinSource {
            filename: file_name(g.kind, g.id),
            env: Vec::new(),
            command: [SH, "-c", UMASK_022]
                .into_iter()
                .map(String::from)
                .chain([
                    vzdump.display().to_string(),
                    g.id.to_string(),
                    "--stdout".into(),
                    "1".into(),
                    "--mode".into(),
                    g.mode.as_str().into(),
                    // restic compresses and deduplicates; a compressed dump
                    // would be new data every time.
                    "--compress".into(),
                    "0".into(),
                ])
                .collect(),
        }),
        undo: Undo::Nothing,
    })
}

const RESTORE_LIMIT: Duration = Duration::from_secs(60);

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    let pvesh = which("pvesh").ok_or("this is not a Proxmox VE host")?;
    // Fails when the VMID is taken: nothing is ever overwritten.
    run(
        &pvesh,
        &["get", "/cluster/nextid", "--vmid", &g.new_id],
        RESTORE_LIMIT,
    )
    .await
    .map_err(|_| format!("VMID {} is already in use; choose a free one", g.new_id))?;
    let file = &stream_file(g)?;
    let mut args: Vec<&str> = Vec::new();
    match g.kind {
        GuestKind::Vm => {
            let qmrestore = which("qmrestore").ok_or("qmrestore is not installed")?;
            let qmrestore = qmrestore.display().to_string();
            args.extend(["-", g.new_id.as_str(), "--unique", "1"]);
            if !g.storage.is_empty() {
                args.extend(["--storage", g.storage.as_str()]);
            }
            (ctx.say)(format!("restoring VM {} with qmrestore", g.new_id));
            ctx.pipe_into(file, SH.as_ref(), &with_umask(&qmrestore, &args))
                .await?;
        }
        GuestKind::Container => {
            // From a pipe, pct restore needs `--rootfs storage:size`, and
            // the size is only in the archive (tested on PVE 9.2).
            let pct = which("pct").ok_or("pct is not installed")?;
            let pct = pct.display().to_string();
            let tmp = ctx
                .agent
                .work_dir
                .join("tmp")
                .join(format!("restore-{}.tar", g.new_id));
            (ctx.say)(format!(
                "writing the container archive to {}",
                tmp.display()
            ));
            let t = tmp.display().to_string();
            let r = async {
                ctx.dump_to_file(file, &tmp).await?;
                let mut a = vec!["restore", g.new_id.as_str(), t.as_str(), "--unique", "1"];
                if !g.storage.is_empty() {
                    a.extend(["--storage", g.storage.as_str()]);
                }
                (ctx.say)(format!("restoring container {} with pct restore", g.new_id));
                run(
                    SH.as_ref(),
                    &with_umask(&pct, &a),
                    Duration::from_secs(24 * 3600),
                )
                .await
                .map(drop)
            }
            .await;
            let _ = std::fs::remove_file(&tmp);
            r?;
        }
    }
    if g.start {
        let prog = if g.kind == GuestKind::Vm { "qm" } else { "pct" };
        let p = which(prog).ok_or("cannot start it")?.display().to_string();
        run(
            SH.as_ref(),
            &with_umask(&p, &["start", &g.new_id]),
            Duration::from_secs(300),
        )
        .await?;
    }
    Ok(format!(
        "restored as {} {}{}",
        if g.kind == GuestKind::Vm {
            "VM"
        } else {
            "container"
        },
        g.new_id,
        if g.start { " and started it" } else { "" }
    ))
}
