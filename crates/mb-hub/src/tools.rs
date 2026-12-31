//! The programs this hub runs (packaging/hub-tools.txt) and whether each
//! one is installed. install.sh installs all of them on every install and
//! upgrade; this is what an admin sees when one went missing since.

use crate::service::Caller;
use crate::state::AppState;
use mb_core::auth::Permission;
use mb_proto::tools::{self, Source};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Repairs a hub whose programs went missing.
pub const REPAIR: &str = "sudo bash /usr/local/share/magpiebox/install.sh --tools-only";

#[derive(Debug, Clone, Serialize)]
pub struct ToolState {
    pub program: String,
    pub used_for: String,
    /// What installs it, e.g. "package postgresql-client (apt.postgresql.org)".
    pub source: String,
    /// Where it is; none when it is missing.
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub tools: Vec<ToolState>,
    pub missing: usize,
    /// Whether missing programs are reported (`[tools] check`); a
    /// development hub may turn it off, and then `missing` is 0.
    pub checked: bool,
    /// Programs that run on the machine being backed up, never here.
    pub on_source_machines: usize,
    pub repair: &'static str,
}

/// `program` on the PATH (the service's, then the usual folders).
pub fn locate(program: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .chain(mb_db::PATH.split(':'))
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(program))
        .find(|p| p.is_file())
}

fn found(state: &AppState, program: &str) -> Option<PathBuf> {
    let configured = match program {
        "restic" => Some(state.cfg.backup.restic.clone()),
        "rclone" => Some(state.cfg.connections.rclone.clone()),
        "mb-hub" => std::env::current_exe().ok(),
        _ => None,
    };
    match configured {
        Some(p) if p.is_absolute() => p.is_file().then_some(p),
        Some(p) => locate(&p.to_string_lossy()),
        None => locate(program),
    }
}

/// Every program the hub itself runs, with its state.
pub fn check(state: &AppState) -> Status {
    let all = tools::all();
    let tools: Vec<ToolState> = all
        .iter()
        .filter(|t| t.source.on_hub() && !matches!(t.source, Source::Lib(_)))
        .map(|t| ToolState {
            program: t.program.to_string(),
            used_for: t.used_for.to_string(),
            source: t.source.describe(),
            path: found(state, t.program).map(|p| p.display().to_string()),
        })
        .collect();
    Status {
        missing: if state.cfg.tools.check {
            tools.iter().filter(|t| t.path.is_none()).count()
        } else {
            0
        },
        checked: state.cfg.tools.check,
        on_source_machines: all.iter().filter(|t| !t.source.on_hub()).count(),
        tools,
        repair: REPAIR,
    }
}

pub fn status(state: &AppState, caller: &Caller) -> crate::error::HubResult<Status> {
    caller.require(Permission::Read)?;
    Ok(check(state))
}

/// Logged once at start-up, so a missing program shows before a job needs it.
pub fn log_missing(state: &AppState) {
    if !state.cfg.tools.check {
        return;
    }
    let s = check(state);
    let missing: Vec<&str> = s
        .tools
        .iter()
        .filter(|t| t.path.is_none())
        .map(|t| t.program.as_str())
        .collect();
    if !missing.is_empty() {
        tracing::warn!(
            "programs MagpieBox uses are missing: {}; install them with: {REPAIR}",
            missing.join(", ")
        );
    }
}

/// A "not installed on this machine" message from a tool run on the hub,
/// with how to put it back.
pub fn hint(msg: String) -> String {
    if msg.contains("is not installed on this machine") && !msg.contains(REPAIR) {
        format!("{msg}; every hub has it: install it again with {REPAIR}")
    } else {
        msg
    }
}
