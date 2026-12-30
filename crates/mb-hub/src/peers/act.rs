//! Actions a same-organisation hub takes on this hub through the link
//! (ADR-010): run, verify, eject and cancel with the `operate` level; turn
//! backup jobs on or off with `admin`; destructive actions (delete a backup
//! job, retire a disk) only when the link allows them, and then only after
//! an admin here approves each one with the typed confirmation. Partner
//! links act on nothing but their own backups.
//!
//! Each action runs here as `user at site (linked hub)` with the role the
//! link grants, through the same functions as this hub's own API, so the
//! same checks and audit entries apply.

use std::sync::Arc;

use mb_core::{auth::Role, events::EventType};
use mb_proto::peer::LinkKind;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Peer;
use crate::{
    audit::Actor,
    backup::{self, store},
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    users::User,
    util,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    BackupNow {
        job_id: String,
        destination_id: String,
    },
    Verify {
        destination_id: String,
    },
    Eject {
        destination_id: String,
    },
    Cancel {
        run_id: String,
    },
    SetJobEnabled {
        job_id: String,
        enabled: bool,
    },
    DeleteJob {
        job_id: String,
    },
    RetireDisk {
        destination_id: String,
    },
}

impl Action {
    /// The link level it needs, and whether it destroys something.
    fn needs(&self) -> (&'static str, bool) {
        match self {
            Action::BackupNow { .. }
            | Action::Verify { .. }
            | Action::Eject { .. }
            | Action::Cancel { .. } => ("operate", false),
            Action::SetJobEnabled { .. } => ("admin", false),
            Action::DeleteJob { .. } | Action::RetireDisk { .. } => ("admin", true),
        }
    }

    /// The permission a user of the requesting hub needs to ask for it.
    pub fn local_permission(&self) -> mb_core::auth::Permission {
        use mb_core::auth::Permission::*;
        match self {
            Action::BackupNow { .. } | Action::Verify { .. } | Action::Cancel { .. } => RunJobs,
            Action::Eject { .. } => OperateDisks,
            Action::SetJobEnabled { .. } | Action::DeleteJob { .. } => ManageSources,
            Action::RetireDisk { .. } => ManageDisks,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActRequest {
    #[serde(flatten)]
    pub action: Action,
    /// Who asked, on the requesting hub.
    pub user: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActAnswer {
    /// `done`, or `pending` (waiting for an admin here).
    pub status: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

fn level_rank(l: &str) -> u8 {
    match l {
        "admin" => 2,
        "operate" => 1,
        _ => 0,
    }
}

/// The caller this hub's functions see for `user` of peer `p`.
fn caller_for(p: &Peer, user: &str, ip: &str) -> Caller {
    let role = if p.level == "admin" {
        Role::Admin
    } else if p.level == "operate" {
        Role::Operator
    } else {
        Role::Viewer
    };
    let username: String = user.chars().filter(|c| !c.is_control()).take(64).collect();
    Caller {
        user: User {
            id: format!("peer:{}", p.id),
            username: format!("{username}@{}", p.name),
            role,
            password_hash: String::new(),
            totp_secret_enc: None,
            totp_last_step: None,
            totp_enabled: false,
            disabled: false,
            created_at: p.paired_at.clone().unwrap_or_default(),
        },
        role,
        actor: Actor::Peer {
            site: p.name.clone(),
            username,
        },
        ip: ip.to_string(),
    }
}

async fn describe(state: &Arc<AppState>, a: &Action) -> HubResult<String> {
    let a = a.clone();
    state
        .db
        .call(move |c| {
            let job = |id: &str| -> rusqlite::Result<String> {
                Ok(store::source(c, id)?.map_or_else(|| id.to_string(), |s| s.name))
            };
            let dest = |id: &str| -> rusqlite::Result<String> {
                Ok(crate::disks::catalog::get(c, id)?
                    .map_or_else(|| id.to_string(), |d| d.display()))
            };
            Ok(match &a {
                Action::BackupNow {
                    job_id,
                    destination_id,
                } => {
                    format!("back up {} to {}", job(job_id)?, dest(destination_id)?)
                }
                Action::Verify { destination_id } => format!("verify {}", dest(destination_id)?),
                Action::Eject { destination_id } => format!("eject {}", dest(destination_id)?),
                Action::Cancel { run_id } => {
                    format!("cancel run {}", &run_id[..8.min(run_id.len())])
                }
                Action::SetJobEnabled { job_id, enabled } => format!(
                    "{} backup job {}",
                    if *enabled { "turn on" } else { "turn off" },
                    job(job_id)?
                ),
                Action::DeleteJob { job_id } => format!("delete backup job {}", job(job_id)?),
                Action::RetireDisk { destination_id } => {
                    format!("retire {}", dest(destination_id)?)
                }
            })
        })
        .await
}

/// Run `a` here for `caller`.
async fn run(
    state: &Arc<AppState>,
    caller: &Caller,
    a: &Action,
) -> HubResult<Option<serde_json::Value>> {
    let v = |j: store::JobRow| Some(serde_json::to_value(j).unwrap_or_default());
    Ok(match a {
        Action::BackupNow {
            job_id,
            destination_id,
        } => v(backup::backup_now(state, caller, job_id, destination_id).await?),
        Action::Verify { destination_id } => {
            v(backup::verify_now(state, caller, destination_id).await?)
        }
        Action::Eject { destination_id } => {
            crate::disks::eject(state, caller, destination_id).await?;
            None
        }
        Action::Cancel { run_id } => v(backup::cancel_job(state, caller, run_id).await?),
        Action::SetJobEnabled { job_id, enabled } => {
            let id = job_id.clone();
            let s = state
                .db
                .call(move |c| store::source(c, &id)?.ok_or(HubError::NotFound))
                .await?;
            let input = store::SourceInput {
                name: s.name,
                paths: s.paths,
                storage_id: s.storage_id,
                excludes: s.excludes,
                one_file_system: Some(s.one_file_system),
                policy_id: s.policy_id,
                enabled: Some(*enabled),
                agent_id: s.agent_id,
                producer: s.producer,
                hooks: s.hooks,
                backup_type: Some(s.backup_type),
                dest_folders: Some(s.dest_folders),
                bandwidth: Some(s.bandwidth),
            };
            backup::update_source(state, caller, job_id, input).await?;
            None
        }
        Action::DeleteJob { job_id } => {
            backup::delete_source(state, caller, job_id).await?;
            None
        }
        Action::RetireDisk { destination_id } => {
            crate::disks::admin_transition(
                state,
                caller,
                destination_id,
                mb_core::disk::DiskEvent::Retire,
            )
            .await?;
            None
        }
    })
}

/// A request from linked hub `p`.
pub async fn handle(
    state: &Arc<AppState>,
    p: &Peer,
    req: ActRequest,
    ip: &str,
) -> HubResult<ActAnswer> {
    if p.kind() != LinkKind::Organisation {
        return Err(HubError::Forbidden);
    }
    let (level, destructive) = req.action.needs();
    if level_rank(&p.level) < level_rank(level) {
        return Err(HubError::Conflict(format!(
            "this link lets {} only {} here; this needs {level}",
            p.name, p.level
        )));
    }
    let what = describe(state, &req.action).await?;
    let caller = caller_for(p, &req.user, ip);
    if destructive {
        if !p.allow_destructive {
            return Err(HubError::Conflict(format!(
                "this link does not allow destructive actions ({what})"
            )));
        }
        // Queued until an admin here approves it.
        let (pid, json, who, name, w) = (
            p.id.clone(),
            serde_json::to_string(&req.action).unwrap_or_default(),
            caller.actor.name(),
            p.name.clone(),
            what.clone(),
        );
        let id = state
            .write(move |tx| {
                let id = util::new_id();
                tx.conn.execute(
                    "INSERT INTO peer_approvals (id, peer_id, action, summary, requested_by, created_at, state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending')",
                    params![id, pid, json, w, who, util::now_str()],
                )?;
                tx.emit(
                    NewEvent::new(
                        EventType::PeerApprovalRequested,
                        format!("{name} asks to {w}"),
                        format!("{who} asks to {w} on this hub. An admin here must approve it under Sites."),
                    )
                    .with_payload(serde_json::json!({ "approval_id": id, "peer_id": pid })),
                )?;
                Ok(id)
            })
            .await?;
        return Ok(ActAnswer {
            status: "pending".into(),
            message: format!(
                "waiting for an admin of {} to approve: {what}",
                state.site_name()
            ),
            run: None,
            approval_id: Some(id),
        });
    }
    let run = run(state, &caller, &req.action).await?;
    Ok(ActAnswer {
        status: "done".into(),
        message: format!("{what}: done"),
        run,
        approval_id: None,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub id: String,
    pub peer_id: String,
    pub peer: String,
    pub summary: String,
    pub requested_by: String,
    pub created_at: String,
    pub state: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<String>,
    pub result: Option<String>,
}

pub async fn approvals(state: &Arc<AppState>) -> HubResult<Vec<Approval>> {
    state
        .db
        .call(|c| {
            let mut st = c.prepare(
                "SELECT a.id, a.peer_id, COALESCE(p.name, '?'), a.summary, a.requested_by, a.created_at, a.state,
                        a.decided_by, a.decided_at, a.result
                 FROM peer_approvals a LEFT JOIN peers p ON p.id = a.peer_id
                 ORDER BY a.created_at DESC LIMIT 100",
            )?;
            let rows = st.query_map([], |r| {
                Ok(Approval {
                    id: r.get(0)?,
                    peer_id: r.get(1)?,
                    peer: r.get(2)?,
                    summary: r.get(3)?,
                    requested_by: r.get(4)?,
                    created_at: r.get(5)?,
                    state: r.get(6)?,
                    decided_by: r.get(7)?,
                    decided_at: r.get(8)?,
                    result: r.get(9)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
}

/// An admin here decides on a queued destructive action; approving needs
/// the summary typed as the confirmation.
pub async fn decide(
    state: &Arc<AppState>,
    admin: &Caller,
    id: &str,
    approve: bool,
    confirm: &str,
) -> HubResult<Approval> {
    admin.require(mb_core::auth::Permission::ManagePeers)?;
    let aid = id.to_string();
    let (peer_id, json, summary, who) = state
        .db
        .call(move |c| {
            c.query_row(
                "SELECT peer_id, action, summary, requested_by FROM peer_approvals WHERE id = ?1 AND state = 'pending'",
                [&aid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            )
            .optional()?
            .ok_or(HubError::NotFound)
        })
        .await?;
    if approve && confirm.trim() != summary {
        return Err(HubError::BadRequest(format!(
            "type \"{summary}\" to confirm"
        )));
    }
    let mut outcome: Result<String, String> = Ok("refused".into());
    if approve {
        let pid = peer_id.clone();
        let p = state
            .db
            .call(move |c| Ok(super::get(c, &pid)?))
            .await?
            .filter(|p| p.state == "active")
            .ok_or_else(|| HubError::Conflict("the link was removed meanwhile".into()))?;
        let action: Action =
            serde_json::from_str(&json).map_err(|e| HubError::Internal(e.into()))?;
        let user = who.split(" at ").next().unwrap_or(&who).to_string();
        let caller = caller_for(&p, &user, &admin.ip);
        outcome = run(state, &caller, &action)
            .await
            .map(|_| "done".to_string())
            .map_err(|e| e.to_string());
    }
    let (aid, actor, ip) = (id.to_string(), admin.actor.clone(), admin.ip.clone());
    let st = match (&outcome, approve) {
        (_, false) => "refused",
        (Ok(_), true) => "approved",
        (Err(_), true) => "failed",
    };
    let result = match &outcome {
        Ok(m) => m.clone(),
        Err(e) => e.clone(),
    };
    state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE peer_approvals SET state = ?2, decided_by = ?3, decided_at = ?4, result = ?5 WHERE id = ?1",
                params![aid, st, actor.name(), util::now_str(), result],
            )?;
            tx.audit(
                &actor,
                if approve { "peer.action_approved" } else { "peer.action_refused" },
                Some(&summary),
                Some(&ip),
                serde_json::json!({ "approval_id": aid, "requested_by": who, "result": result }),
            )?;
            Ok(())
        })
        .await?;
    if let Err(e) = outcome {
        return Err(HubError::Conflict(e));
    }
    approvals(state)
        .await?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or(HubError::NotFound)
}

/// On the requesting hub: send `action` to linked hub `id` for `caller`.
pub async fn send(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    action: Action,
) -> HubResult<ActAnswer> {
    caller.require(action.local_permission())?;
    let pid = id.to_string();
    let p = state
        .db
        .call(move |c| super::get(c, &pid)?.ok_or(HubError::NotFound))
        .await?;
    if p.state != "active" {
        return Err(HubError::Conflict("the link is not active".into()));
    }
    let token = super::outgoing_token(state, &p.id)
        .await?
        .ok_or_else(|| HubError::Conflict("the secret for this link is missing".into()))?;
    let (client, _) = super::pin::client(p.pin.as_deref(), std::time::Duration::from_secs(60))
        .map_err(HubError::Internal)?;
    let req = ActRequest {
        action,
        user: caller.user.username.clone(),
    };
    let ans: ActAnswer = super::post_json(
        &client,
        &format!("{}/api/v1/peer/act", p.url),
        Some(&token),
        &req,
    )
    .await?;
    let (actor, ip, name, msg) = (
        caller.actor.clone(),
        caller.ip.clone(),
        p.name.clone(),
        ans.message.clone(),
    );
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "peer.action_sent",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "answer": msg }),
            )?;
            Ok(())
        })
        .await?;
    state.peers_kick.notify_one();
    Ok(ans)
}
