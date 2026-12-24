//! KVM/QEMU through libvirt. A running guest gets an external, disk-only
//! snapshot (frozen through the QEMU guest agent when it has one, else
//! crash-consistent), so its disk images stop changing; restic saves them
//! with the guest's definition; then the overlays are merged back
//! (`blockcommit --active --pivot`) and removed. A stopped guest's images
//! are saved as they are; "stop" mode shuts the guest down cleanly first.
//! File-backed disks only (block and network disks are refused).

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform};

use super::{GuestRef, Prepared, RestoreCtx, Undo, run, which};
use crate::Agent;

const URI: &str = "qemu:///system";
/// The guest's definition and disk list, saved with its images.
const DOMAIN_XML: &str = "domain.xml";
const DISKS_JSON: &str = "disks.json";

fn virsh() -> Option<PathBuf> {
    which("virsh")
}

async fn v(args: &[&str], limit: Duration) -> Result<String, String> {
    let bin = virsh().ok_or("virsh is not installed")?;
    let mut a = vec!["-c", URI];
    a.extend_from_slice(args);
    run(&bin, &a, limit).await
}

const Q: Duration = super::LIST_LIMIT;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Disk {
    kind: String,
    device: String,
    target: String,
    source: String,
}

async fn disks(dom: &str) -> Result<Vec<Disk>, String> {
    let out = v(&["domblklist", dom, "--details"], Q).await?;
    Ok(parse_blklist(&out))
}

fn parse_blklist(out: &str) -> Vec<Disk> {
    out.lines()
        .skip_while(|l| !l.trim_start().starts_with("---"))
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 4).then(|| Disk {
                kind: f[0].into(),
                device: f[1].into(),
                target: f[2].into(),
                source: f[3..].join(" "),
            })
        })
        .collect()
}

/// The disks restic saves, or why this guest cannot be backed up.
fn file_disks(all: &[Disk]) -> Result<Vec<&Disk>, String> {
    let mut out = Vec::new();
    for d in all.iter().filter(|d| d.device == "disk") {
        if d.kind != "file" || d.source == "-" {
            return Err(format!(
                "disk {} is a {} disk; only file-backed disks are supported",
                d.target, d.kind
            ));
        }
        out.push(d);
    }
    Ok(out)
}

async fn state(dom: &str) -> Result<String, String> {
    Ok(v(&["domstate", dom], Q).await?.trim().to_string())
}

pub async fn list() -> Option<Result<Vec<Guest>, String>> {
    virsh()?;
    let r = async {
        let names = v(&["list", "--all", "--name"], Q).await?;
        let mut out = Vec::new();
        for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
            let st = state(name).await.unwrap_or_else(|_| "unknown".into());
            let info = v(&["dominfo", name], Q).await.unwrap_or_default();
            let mem = info.lines().find_map(|l| {
                let rest = l.strip_prefix("Max memory:")?;
                rest.split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
                    .map(|k| k * 1024)
            });
            let ds = disks(name).await.unwrap_or_default();
            let (modes, note, size) = match file_disks(&ds) {
                Ok(f) => (
                    if st == "running" {
                        vec![GuestMode::Snapshot, GuestMode::Stop]
                    } else {
                        vec![GuestMode::Snapshot]
                    },
                    None,
                    Some(
                        f.iter()
                            .filter_map(|d| std::fs::metadata(&d.source).ok())
                            .map(|m| {
                                #[cfg(unix)]
                                {
                                    use std::os::unix::fs::MetadataExt;
                                    m.blocks() * 512
                                }
                                #[cfg(not(unix))]
                                m.len()
                            })
                            .sum(),
                    ),
                ),
                Err(e) => (Vec::new(), Some(e), None),
            };
            out.push(Guest {
                platform: Platform::Libvirt,
                kind: GuestKind::Vm,
                id: name.to_string(),
                name: name.to_string(),
                state: st,
                disk_bytes: size,
                memory_bytes: mem,
                modes,
                note,
            });
        }
        Ok(out)
    }
    .await;
    Some(r.map_err(|e: String| format!("libvirt: {e}")))
}

/// Overlay disks a running guest writes to during its backup. They sit
/// next to the guest's images (QEMU runs as its own user and must reach
/// them); `record` in the agent's directory lists them for [`recover`].
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Overlays {
    dom: String,
    disks: Vec<(String, PathBuf)>,
    #[serde(skip)]
    record: PathBuf,
}

fn records(agent: &Agent) -> PathBuf {
    agent.work_dir.join("libvirt-overlays")
}

fn overlay_for(d: &Disk) -> PathBuf {
    let src = Path::new(&d.source);
    let dir = src.parent().unwrap_or(Path::new("/"));
    let stem = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dir.join(format!(".{stem}.mb-overlay.qcow2"))
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 200
        && !n.contains('/')
        && !n.starts_with('-')
        && !n.chars().any(char::is_control)
}

const STOP_LIMIT: Duration = Duration::from_secs(300);

pub async fn prepare(
    agent: &Agent,
    g: &GuestRef<'_>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    if !valid_name(g.id) {
        return Err(format!("{} is not a domain name", g.id));
    }
    let all = disks(g.id).await?;
    let files: Vec<Disk> = file_disks(&all)?.into_iter().cloned().collect();
    let stage = agent.work_dir.join("libvirt").join(g.id);
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let xml = v(&["dumpxml", "--inactive", g.id], Q).await?;
    std::fs::write(stage.join(DOMAIN_XML), xml).map_err(|e| e.to_string())?;
    std::fs::write(
        stage.join(DISKS_JSON),
        serde_json::to_vec_pretty(&files).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let mut paths = vec![stage];
    paths.extend(files.iter().map(|d| PathBuf::from(&d.source)));

    let st = state(g.id).await?;
    if st != "running" {
        return Ok(Prepared {
            paths,
            stdin: None,
            undo: Undo::Nothing,
        });
    }
    if g.mode == GuestMode::Stop {
        say(format!("shutting {} down for the backup", g.id));
        v(&["shutdown", g.id], Q).await?;
        let until = tokio::time::Instant::now() + STOP_LIMIT;
        while state(g.id).await? != "shut off" {
            if tokio::time::Instant::now() > until {
                return Err(format!(
                    "{} did not shut down within {} s (it was not forced off)",
                    g.id,
                    STOP_LIMIT.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        return Ok(Prepared {
            paths,
            stdin: None,
            undo: Undo::Start(Platform::Libvirt, g.id.to_string()),
        });
    }

    let record = records(agent).join(format!("{}.json", g.id));
    if record.exists() {
        return Err(format!(
            "{} still runs on overlay disks from an earlier backup; they are merged at the agent's next start",
            g.id
        ));
    }
    let mut specs = Vec::new();
    let mut overlays = Vec::new();
    for d in all.iter().filter(|d| d.source != "-") {
        if d.device == "disk" {
            let o = overlay_for(d);
            if o.exists() {
                return Err(format!(
                    "{} exists; remove it if no guest uses it",
                    o.display()
                ));
            }
            specs.push(format!(
                "{},snapshot=external,file={}",
                d.target,
                o.display()
            ));
            overlays.push((d.target.clone(), o));
        } else {
            specs.push(format!("{},snapshot=no", d.target));
        }
    }
    let snap = format!("mb-{}", std::process::id());
    let mut args = vec![
        "snapshot-create-as",
        "--domain",
        g.id,
        "--name",
        snap.as_str(),
        "--disk-only",
        "--atomic",
        "--no-metadata",
    ];
    for s in &specs {
        args.extend(["--diskspec", s.as_str()]);
    }
    let o = Overlays {
        dom: g.id.to_string(),
        disks: overlays,
        record,
    };
    // Written first: a crash right after the snapshot is still recovered.
    std::fs::create_dir_all(records(agent)).map_err(|e| e.to_string())?;
    std::fs::write(&o.record, serde_json::to_vec(&o).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    let mut quiesced = args.clone();
    quiesced.push("--quiesce");
    if let Err(e) = v(&quiesced, STOP_LIMIT).await {
        say(format!(
            "{}: no file-system freeze ({e}); the copy is crash-consistent",
            g.id
        ));
        if let Err(e) = v(&args, STOP_LIMIT).await {
            let _ = std::fs::remove_file(&o.record);
            return Err(e);
        }
    }
    Ok(Prepared {
        paths,
        stdin: None,
        undo: Undo::Commit(o),
    })
}

pub async fn start(dom: &str) -> Result<(), String> {
    v(&["start", dom], STOP_LIMIT).await.map(drop)
}

const COMMIT_LIMIT: Duration = Duration::from_secs(24 * 3600);

/// Merge the overlays back into the images the guest started with.
pub async fn commit(o: Overlays, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    let mut errors = Vec::new();
    for (target, file) in &o.disks {
        match v(
            &[
                "blockcommit",
                &o.dom,
                target,
                "--active",
                "--pivot",
                "--wait",
            ],
            COMMIT_LIMIT,
        )
        .await
        {
            Ok(_) => {
                let _ = std::fs::remove_file(file);
            }
            Err(e) => errors.push(format!("{target}: {e}")),
        }
    }
    if errors.is_empty() {
        let _ = std::fs::remove_file(&o.record);
        say(format!("{}: disks merged back", o.dom));
        Ok(())
    } else {
        Err(format!(
            "{} keeps running on its overlay disks ({}); the agent tries again at its next start",
            o.dom,
            errors.join("; ")
        ))
    }
}

/// Overlays left by an agent that stopped mid-backup: merge them for
/// running guests (a guest that is off keeps working on them).
pub async fn recover(agent: &Agent) {
    let Ok(files) = std::fs::read_dir(records(agent)) else {
        return;
    };
    for e in files.flatten() {
        let record = e.path();
        let Some(mut o) = std::fs::read(&record)
            .ok()
            .and_then(|b| serde_json::from_slice::<Overlays>(&b).ok())
        else {
            continue;
        };
        o.record = record.clone();
        let dom = o.dom.clone();
        let Ok(ds) = disks(&dom).await else { continue };
        // Only the overlays the guest still runs on.
        o.disks.retain(|(t, f)| {
            ds.iter()
                .any(|d| &d.target == t && Path::new(&d.source) == f)
        });
        if o.disks.is_empty() {
            let _ = std::fs::remove_file(&record);
            continue;
        }
        if state(&dom).await.as_deref() != Ok("running") {
            tracing::warn!(domain = %dom, "guest is off and still uses backup overlay disks; they are merged when it runs and the agent restarts");
            continue;
        }
        let r = commit(o, &|m| tracing::info!("{m}")).await;
        if let Err(e) = r {
            tracing::warn!(domain = %dom, error = %e, "could not merge leftover overlay disks");
        }
    }
}

/// The definition for a copy: new name, no UUID or MAC addresses (libvirt
/// makes new ones), disks at their restored paths.
fn rewrite(xml: &str, name: &str, moves: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut named = false;
    for line in xml.lines() {
        let t = line.trim();
        if t.starts_with("<uuid>") || t.starts_with("<mac address=") {
            continue;
        }
        if !named && t.starts_with("<name>") {
            let indent = &line[..line.len() - line.trim_start().len()];
            out.push_str(&format!("{indent}<name>{}</name>\n", xml_escape(name)));
            named = true;
            continue;
        }
        let mut l = line.to_string();
        for (from, to) in moves {
            l = l.replace(
                &format!("file='{}'", xml_escape(from)),
                &format!("file='{}'", xml_escape(to)),
            );
        }
        out.push_str(&l);
        out.push('\n');
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('\'', "&apos;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find(&p, name) {
                return Some(f);
            }
        } else if e.file_name() == name {
            return Some(p);
        }
    }
    None
}

/// Where restored guests' images go.
const IMAGES: &str = "/var/lib/libvirt/images";

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    if !valid_name(&g.new_id) || g.new_id.contains(' ') {
        return Err("a new domain name: no spaces or '/'".into());
    }
    if state(&g.new_id).await.is_ok() {
        return Err(format!(
            "a guest named {} already exists; choose another name",
            g.new_id
        ));
    }
    let base = if g.storage.is_empty() {
        PathBuf::from(IMAGES)
    } else {
        PathBuf::from(IMAGES).join(&g.storage)
    };
    let home = base.join(&g.new_id);
    if home.exists() {
        return Err(format!("{} already exists", home.display()));
    }
    let staging = base.join(format!(".mb-restore-{}", g.new_id));
    let _ = std::fs::remove_dir_all(&staging);
    (ctx.say)(format!("restoring the images into {}", home.display()));
    let r = async {
        ctx.restore_files(&staging).await?;
        let xml_file = find(&staging, DOMAIN_XML).ok_or("the backup has no domain definition")?;
        let list: Vec<Disk> = std::fs::read(xml_file.with_file_name(DISKS_JSON))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or("the backup has no disk list")?;
        std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        let mut moves = Vec::new();
        for d in &list {
            let from = staging.join(d.source.trim_start_matches('/'));
            let ext = Path::new(&d.source)
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_else(|| "img".into());
            let to = home.join(format!("{}.{ext}", d.target));
            std::fs::rename(&from, &to).map_err(|e| format!("{}: {e}", from.display()))?;
            moves.push((d.source.clone(), to.display().to_string()));
        }
        let xml = rewrite(
            &std::fs::read_to_string(&xml_file).map_err(|e| e.to_string())?,
            &g.new_id,
            &moves,
        );
        let def = home.join(DOMAIN_XML);
        std::fs::write(&def, xml).map_err(|e| e.to_string())?;
        v(&["define", &def.display().to_string()], Q).await?;
        if g.start {
            start(&g.new_id).await?;
        }
        Ok::<_, String>(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&staging);
    if r.is_err() && state(&g.new_id).await.is_err() {
        let _ = std::fs::remove_dir_all(&home);
    }
    r?;
    Ok(format!(
        "restored as {} in {}{}",
        g.new_id,
        home.display(),
        if g.start { " and started it" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blklist_and_rewrite() {
        let out = " Type   Device   Target   Source\n------------------------------------------\n file   disk     vda      /var/lib/libvirt/images/a b.qcow2\n file   cdrom    sda      -\n block  disk     vdb      /dev/vg/x\n";
        let d = parse_blklist(out);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].source, "/var/lib/libvirt/images/a b.qcow2");
        assert!(file_disks(&d).unwrap_err().contains("vdb"));
        assert_eq!(file_disks(&d[..2]).unwrap().len(), 1);

        let xml = "<domain type='kvm'>\n  <name>web</name>\n  <uuid>1234</uuid>\n  <devices>\n    <disk type='file' device='disk'>\n      <source file='/img/web.qcow2'/>\n    </disk>\n    <interface type='network'>\n      <mac address='52:54:00:aa:bb:cc'/>\n    </interface>\n  </devices>\n</domain>\n";
        let x = rewrite(
            xml,
            "web-copy",
            &[("/img/web.qcow2".into(), "/img/web-copy/vda.qcow2".into())],
        );
        assert!(x.contains("<name>web-copy</name>"));
        assert!(!x.contains("uuid") && !x.contains("mac address"));
        assert!(x.contains("file='/img/web-copy/vda.qcow2'"));
    }
}
