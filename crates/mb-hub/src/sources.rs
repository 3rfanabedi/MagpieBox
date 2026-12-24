//! Sources: everything MagpieBox can back up from, in one list (the hub's
//! own files, agents' machines and their virtualization platforms, storage
//! connections, hypervisors, database servers). Each can be tested, and
//! its files browsed, so the user sees what the connection can reach
//! before choosing what a backup job saves. The connections themselves
//! are kept where they always were (`/agents`, `/destinations`,
//! `/hypervisors`, `/databases`).

use std::{path::Path, sync::Arc, time::Duration};

use mb_core::auth::Permission;
use mb_proto::{
    agent::{JobResult, Producer, Task},
    fs::Listing,
};
use serde::Serialize;

use crate::{
    agents, databases,
    disks::catalog,
    error::{HubError, HubResult},
    hypervisors,
    service::Caller,
    state::AppState,
};

#[derive(Debug, Clone, Serialize)]
pub struct SourceView {
    /// `files` (the hub or an agent's machine), `host` (an agent's own
    /// virtualization platforms), `storage`, `hypervisor`, `database`.
    pub kind: &'static str,
    /// The connection's id (`hub` for this hub's files).
    pub id: String,
    pub name: String,
    pub detail: String,
    /// `ok`, `offline`, `warning`.
    pub state: &'static str,
    /// Where its tools run: the agent, or the hub.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Backup jobs that use it.
    pub jobs: usize,
}

/// Which source a backup job reads from.
pub fn source_of(j: &crate::backup::store::SourceRow) -> (&'static str, String) {
    match &j.producer {
        Some(Producer::Databases(s)) => ("database", s.connection_id.clone()),
        Some(Producer::Guests(g)) => match &g.hypervisor_id {
            Some(h) => ("hypervisor", h.clone()),
            None => ("host", j.agent_id.clone().unwrap_or_default()),
        },
        _ => match (&j.storage_id, &j.agent_id) {
            (Some(s), _) => ("storage", s.clone()),
            (None, Some(a)) => ("files", a.clone()),
            (None, None) => ("files", "hub".into()),
        },
    }
}

pub async fn list(state: &Arc<AppState>, caller: &Caller) -> HubResult<Vec<SourceView>> {
    caller.require(Permission::Read)?;
    let (agents, dests, hvs, dbs, jobs) = state
        .db
        .call(|c| {
            Ok((
                agents::list(c)?,
                catalog::list_online(c)?,
                hypervisors::list(c)?,
                databases::list(c)?,
                crate::backup::store::sources(c)?,
            ))
        })
        .await?;
    let used = |kind: &str, id: &str| {
        jobs.iter()
            .filter(|j| {
                let (k, i) = source_of(j);
                k == kind && i == id
            })
            .count()
    };
    let mut out = vec![SourceView {
        kind: "files",
        id: "hub".into(),
        name: "This hub".into(),
        detail: format!("files on {}", crate::backup::hub_hostname(state)),
        state: "ok",
        agent_id: None,
        jobs: used("files", "hub"),
    }];
    for a in agents.iter().filter(|a| a.revoked_at.is_none()) {
        let st = if a.offline { "offline" } else { "ok" };
        out.push(SourceView {
            kind: "files",
            id: a.id.clone(),
            name: a.name.clone(),
            detail: format!(
                "files on {} ({})",
                a.host.hostname,
                if a.host.os_release.is_empty() {
                    &a.host.os
                } else {
                    &a.host.os_release
                }
            ),
            state: st,
            agent_id: Some(a.id.clone()),
            jobs: used("files", &a.id),
        });
        if !a.host.platforms.is_empty() {
            out.push(SourceView {
                kind: "host",
                id: a.id.clone(),
                name: a.name.clone(),
                detail: format!(
                    "virtual machines and containers ({})",
                    a.host.platforms.join(", ")
                ),
                state: st,
                agent_id: Some(a.id.clone()),
                jobs: used("host", &a.id),
            });
        }
    }
    for d in dests.iter().filter(|d| d.state.as_str() != "retired") {
        if !d.use_from || !crate::destinations::spec_of(d).is_ok_and(|s| s.can_be_source()) {
            continue;
        }
        out.push(SourceView {
            kind: "storage",
            id: d.id.clone(),
            name: d.display(),
            detail: format!("{}, read-only", storage_word(&d.kind)),
            state: if d.health == "warning" {
                "warning"
            } else {
                "ok"
            },
            agent_id: None,
            jobs: used("storage", &d.id),
        });
    }
    for h in &hvs {
        out.push(SourceView {
            kind: "hypervisor",
            id: h.id.clone(),
            name: h.name.clone(),
            detail: format!("{} at {}", h.kind, h.url),
            state: "ok",
            agent_id: (!h.agent_id.is_empty()).then(|| h.agent_id.clone()),
            jobs: used("hypervisor", &h.id),
        });
    }
    for d in &dbs {
        let label = mb_proto::db::Engine::parse(&d.engine).map_or(d.engine.as_str(), |e| e.label());
        out.push(SourceView {
            kind: "database",
            id: d.id.clone(),
            name: d.name.clone(),
            detail: format!(
                "{label} at {}",
                if d.address.is_empty() {
                    "the local server"
                } else {
                    &d.address
                }
            ),
            state: "ok",
            agent_id: d.agent_id.clone(),
            jobs: used("database", &d.id),
        });
    }
    Ok(out)
}

fn storage_word(kind: &str) -> &str {
    match kind {
        "local_path" => "a folder on the hub",
        "nfs" => "NFS share",
        "smb" => "SMB share",
        "sftp" => "SFTP",
        "s3" => "S3 bucket",
        "b2" => "Backblaze B2 bucket",
        "azure" => "Azure Blob container",
        "gcs" => "Google Cloud Storage bucket",
        "webdav" => "WebDAV (Nextcloud, ownCloud)",
        "gdrive" => "Google Drive",
        "onedrive" => "OneDrive",
        "rclone" => "rclone remote",
        k => k,
    }
}

/// A path below a storage connection's root: relative, no `..`.
fn relative(path: &str) -> HubResult<&str> {
    let p = path.trim_start_matches('/');
    if p.split('/').any(|s| s == "..") || p.contains('\0') {
        return Err(HubError::BadRequest("a path inside the source".into()));
    }
    Ok(p)
}

const LIST_LIMIT: Duration = Duration::from_secs(60);

/// One folder of a file source (`files` or `storage`), as the account
/// MagpieBox uses there sees it.
pub async fn browse(
    state: &Arc<AppState>,
    caller: &Caller,
    kind: &str,
    id: &str,
    path: &str,
) -> HubResult<Listing> {
    // Folder names can be private: only those who set up backups see them.
    caller.require(Permission::ManageSources)?;
    match (kind, id) {
        ("files", "hub") => {
            let p = path.to_string();
            tokio::task::spawn_blocking(move || {
                if p.is_empty() {
                    mb_proto::fs::roots()
                } else {
                    mb_proto::fs::list(Path::new(&p))
                }
            })
            .await
            .map_err(|e| HubError::Internal(e.into()))
        }
        ("files", agent_id) => {
            let agent = live_agent(state, agent_id).await?;
            match agents::ask(
                state,
                &agent,
                Task::ListDir {
                    path: path.to_string(),
                },
                agents::POLL_WAIT + LIST_LIMIT,
                "listing a folder",
            )
            .await?
            {
                JobResult::Listing(l) => Ok(l),
                JobResult::Failed { message, .. } => Err(HubError::BadRequest(message)),
                _ => Err(HubError::Internal(anyhow::anyhow!(
                    "unexpected answer to a folder listing"
                ))),
            }
        }
        ("storage", sid) => {
            let rel = relative(path)?.to_string();
            let (mut session, root) = open_storage(state, sid).await?;
            let shown = if rel.is_empty() {
                "/".to_string()
            } else {
                format!("/{rel}")
            };
            let dir = root.join(&rel);
            let mut l = tokio::task::spawn_blocking(move || mb_proto::fs::list(&dir))
                .await
                .map_err(|e| HubError::Internal(e.into()))?;
            session.close(state).await;
            // Paths inside the source, as a backup job names them.
            l.path = shown;
            Ok(l)
        }
        _ => Err(HubError::BadRequest(
            "only files and storage are browsed; databases and guests are listed by their \
             inventory"
                .into(),
        )),
    }
}

async fn live_agent(state: &Arc<AppState>, id: &str) -> HubResult<agents::AgentRow> {
    let aid = id.to_string();
    let agent = state
        .db
        .call(move |c| Ok(agents::get(c, &aid)?))
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or(HubError::NotFound)?;
    if agent.offline {
        return Err(HubError::Conflict(format!(
            "agent {} is offline",
            agent.name
        )));
    }
    if state.agents.busy(&agent.id) {
        return Err(HubError::Conflict(format!(
            "agent {} is running a job; look again when it is done",
            agent.name
        )));
    }
    Ok(agent)
}

/// A storage connection mounted read-only, and its root folder.
async fn open_storage(
    state: &Arc<AppState>,
    id: &str,
) -> HubResult<(crate::storage::Session, std::path::PathBuf)> {
    let sid = id.to_string();
    let d = state
        .db
        .call(move |c| catalog::get(c, &sid)?.ok_or(HubError::NotFound))
        .await?;
    crate::destinations::check_usable(&d)?;
    let spec = crate::destinations::spec_of(&d)?;
    if !spec.can_be_source() {
        return Err(HubError::BadRequest(format!(
            "{} cannot be read as a source",
            d.display()
        )));
    }
    let mount = state.cfg.connections.run_dir.join(format!("browse-{id}"));
    let session =
        crate::storage::Session::open(state, id, &spec, crate::storage::Mode::Source, Some(&mount))
            .await?;
    let root = match &session.access {
        crate::storage::Access::Dir(d) => d.clone(),
        crate::storage::Access::Backend { .. } => {
            return Err(HubError::BadRequest(format!(
                "{} cannot be read as a source",
                d.display()
            )));
        }
    };
    Ok((session, root))
}

/// What a test found: whether the connection works, and what it can
/// reach, in sentences.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TestReport {
    pub ok: bool,
    pub summary: String,
    pub can: Vec<String>,
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

fn folders(l: &Listing) -> String {
    let dirs = l.entries.iter().filter(|e| e.dir).count();
    let files = l.entries.len() - dirs + l.more;
    format!(
        "{} folder{} and {files} file{}",
        dirs,
        if dirs == 1 { "" } else { "s" },
        if files == 1 { "" } else { "s" }
    )
}

pub async fn test(
    state: &Arc<AppState>,
    caller: &Caller,
    kind: &str,
    id: &str,
) -> HubResult<TestReport> {
    caller.require(Permission::ManageSources)?;
    let mut r = TestReport::default();
    let failed = |r: &mut TestReport, e: HubError| {
        r.ok = false;
        r.summary = "The connection does not work".into();
        r.problems.push(match e {
            HubError::BadRequest(m) | HubError::Conflict(m) | HubError::Unreachable(m) => m,
            e => e.to_string(),
        });
    };
    match kind {
        "files" | "storage" => match browse(state, caller, kind, id, "").await {
            Ok(l) => {
                r.ok = l.error.is_none();
                r.summary = if r.ok {
                    format!("Connected: the top folder ({}) can be read", l.path)
                } else {
                    "Connected, but the top folder cannot be read".into()
                };
                r.can.push(format!(
                    "{} shows {}",
                    if l.path.is_empty() {
                        "the machine"
                    } else {
                        &l.path
                    },
                    folders(&l)
                ));
                if kind == "storage" {
                    r.notes
                        .push("it is mounted read-only while a job reads it".into());
                }
                if let Some(e) = l.error {
                    r.problems.push(e);
                }
            }
            Err(e) => failed(&mut r, e),
        },
        "host" => match agents::inventory(state, caller, id, true).await {
            Ok(v) => guests(&mut r, &v["inventory"]),
            Err(e) => failed(&mut r, e),
        },
        "hypervisor" => match hypervisors::inventory(state, caller, id, true).await {
            Ok(v) => guests(&mut r, &v["inventory"]),
            Err(e) => failed(&mut r, e),
        },
        "database" => match databases::inventory(state, caller, id, true).await {
            Ok(v) => {
                let inv = &v["inventory"];
                let problems: Vec<String> = strings(&inv["problems"]);
                r.ok = problems.is_empty();
                r.summary = if r.ok {
                    format!(
                        "Logged in to {}",
                        inv["server_version"].as_str().unwrap_or("the server")
                    )
                } else {
                    "The login does not work".into()
                };
                let dbs = inv["databases"].as_array().cloned().unwrap_or_default();
                let mine = dbs.iter().filter(|d| d["system"] != true).count();
                if r.ok {
                    r.can.push(format!(
                        "it can back up {} database{} ({} of the engine's own)",
                        mine,
                        if mine == 1 { "" } else { "s" },
                        dbs.len() - mine
                    ));
                    let methods = strings(&inv["methods"]);
                    r.can.push(format!("ways: {}", methods.join(", ")));
                    if inv["logs"] == true {
                        r.can
                            .push("its change log can be saved (point in time)".into());
                    }
                }
                r.problems = problems;
                r.notes = strings(&inv["notes"]);
            }
            Err(e) => failed(&mut r, e),
        },
        _ => return Err(HubError::NotFound),
    }
    Ok(r)
}

fn strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

fn guests(r: &mut TestReport, inv: &serde_json::Value) {
    let g = inv["guests"].as_array().cloned().unwrap_or_default();
    r.problems = strings(&inv["problems"]);
    r.ok = r.problems.is_empty() || !g.is_empty();
    r.summary = if r.ok {
        "Connected: the guests can be listed".into()
    } else {
        "The guests could not be listed".into()
    };
    let mut by: std::collections::BTreeMap<String, usize> = Default::default();
    for x in &g {
        let k = format!(
            "{} {}",
            x["platform"].as_str().unwrap_or("?"),
            x["kind"].as_str().unwrap_or("guest")
        );
        *by.entry(k).or_default() += 1;
    }
    if g.is_empty() {
        r.can.push("no virtual machines or containers yet".into());
    }
    for (k, n) in by {
        r.can.push(format!("{n} × {k}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_paths_stay_inside() {
        assert_eq!(relative("/photos/2026").unwrap(), "photos/2026");
        assert_eq!(relative("").unwrap(), "");
        assert!(relative("../etc").is_err() && relative("a/../../b").is_err());
    }
}
