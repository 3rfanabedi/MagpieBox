//! Incus and LXD (the same API; LXD's command is `lxc`): `export` to
//! standard output, uncompressed, without the instance's own snapshots;
//! restored with `import` from standard input (tested with Incus 6.0.4).

use std::{path::PathBuf, time::Duration};

use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform};
use mb_restic::StdinSource;
use serde::Deserialize;

use super::{GuestRef, Prepared, RestoreCtx, Undo, run, stream_file, which};

/// The platform's command line tool.
fn tool(p: Platform) -> Option<PathBuf> {
    match p {
        Platform::Incus => which("incus"),
        // `lxc` is also LXC's old tool name; LXD's has `lxc query`.
        Platform::Lxd => which("lxd").and(which("lxc")),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct Instance {
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    state: Option<State>,
}

#[derive(Debug, Deserialize)]
struct State {
    #[serde(default)]
    disk: Option<std::collections::HashMap<String, Usage>>,
    #[serde(default)]
    memory: Option<Usage>,
}

#[derive(Debug, Deserialize)]
struct Usage {
    #[serde(default)]
    usage: u64,
}

pub async fn list(p: Platform) -> Option<Result<Vec<Guest>, String>> {
    let bin = tool(p)?;
    let r = async {
        let json = run(&bin, &["list", "--format", "json"], super::LIST_LIMIT).await?;
        let list: Vec<Instance> =
            serde_json::from_str(&json).map_err(|e| format!("unreadable instance list: {e}"))?;
        Ok(list
            .into_iter()
            .map(|i| {
                let kind = if i.kind == "virtual-machine" {
                    GuestKind::Vm
                } else {
                    GuestKind::Container
                };
                let disk = i
                    .state
                    .as_ref()
                    .and_then(|s| s.disk.as_ref())
                    .map(|d| d.values().map(|u| u.usage).sum::<u64>());
                Guest {
                    platform: p,
                    kind,
                    id: i.name.clone(),
                    name: i.name,
                    state: i.status.to_lowercase(),
                    disk_bytes: disk.filter(|d| *d > 0),
                    memory_bytes: i
                        .state
                        .as_ref()
                        .and_then(|s| s.memory.as_ref())
                        .map(|m| m.usage)
                        .filter(|m| *m > 0),
                    modes: vec![GuestMode::Snapshot, GuestMode::Stop],
                    note: None,
                }
            })
            .collect())
    }
    .await;
    Some(r.map_err(|e: String| format!("{}: {e}", p.label())))
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 63
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !n.starts_with('-')
}

const STOP_LIMIT: Duration = Duration::from_secs(300);

async fn state(bin: &std::path::Path, name: &str) -> Result<String, String> {
    let json = run(bin, &["list", name, "--format", "json"], super::LIST_LIMIT).await?;
    let list: Vec<Instance> = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    list.into_iter()
        .find(|i| i.name == name)
        .map(|i| i.status.to_lowercase())
        .ok_or_else(|| format!("{name} not found"))
}

pub async fn prepare(g: &GuestRef<'_>, say: &(dyn Fn(String) + Sync)) -> Result<Prepared, String> {
    let bin = tool(g.platform).ok_or_else(|| format!("{} is not installed", g.platform.label()))?;
    if !valid_name(g.id) {
        return Err(format!("{} is not an instance name", g.id));
    }
    let mut undo = Undo::Nothing;
    if g.mode == GuestMode::Stop && state(&bin, g.id).await? == "running" {
        say(format!("stopping {} for the backup", g.id));
        run(&bin, &["stop", g.id, "--timeout", "240"], STOP_LIMIT).await?;
        undo = Undo::Start(g.platform, g.id.to_string());
    }
    Ok(Prepared {
        paths: Vec::new(),
        stdin: Some(StdinSource {
            filename: format!("{}-{}.tar", g.platform.as_str(), g.id),
            env: Vec::new(),
            command: vec![
                bin.display().to_string(),
                "export".into(),
                g.id.to_string(),
                // The pipe restic reads; `--quiet` keeps progress off it.
                "/dev/stdout".into(),
                "--quiet".into(),
                "--instance-only".into(),
                "--compression".into(),
                "none".into(),
            ],
        }),
        undo,
    })
}

pub async fn start(p: Platform, name: &str, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    let bin = tool(p).ok_or("not installed")?;
    say(format!("starting {name} again"));
    run(&bin, &["start", name], STOP_LIMIT).await.map(drop)
}

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    let bin =
        tool(g.platform).ok_or_else(|| format!("{} is not installed here", g.platform.label()))?;
    if !valid_name(&g.new_id) {
        return Err("a new instance name: letters, digits and '-'".into());
    }
    if state(&bin, &g.new_id).await.is_ok() {
        return Err(format!("{} already exists; choose another name", g.new_id));
    }
    let file = &stream_file(g)?;
    let mut args = vec!["import", "/dev/stdin", g.new_id.as_str(), "--quiet"];
    if !g.storage.is_empty() {
        args.extend(["--storage", g.storage.as_str()]);
    }
    (ctx.say)(format!("importing as {}", g.new_id));
    ctx.pipe_into(file, &bin, &args).await?;
    // A copy must not reuse the original's MAC addresses.
    let conf = run(&bin, &["config", "show", &g.new_id], super::LIST_LIMIT).await?;
    for key in conf.lines().filter_map(|l| {
        let k = l.trim().split(':').next()?;
        (k.starts_with("volatile.") && k.ends_with(".hwaddr")).then(|| k.to_string())
    }) {
        run(
            &bin,
            &["config", "unset", &g.new_id, &key],
            super::LIST_LIMIT,
        )
        .await?;
    }
    if g.start {
        run(&bin, &["start", &g.new_id], STOP_LIMIT).await?;
    }
    Ok(format!(
        "restored as {}{}",
        g.new_id,
        if g.start { " and started it" } else { "" }
    ))
}
