//! Phase 8 assurance: each backup job's copies against its copy-count rule
//! (`mb_planner::copies`, pure). This module gathers the facts from the
//! catalog, keeps the last result per job so a change raises one event
//! (`copies.below_rule`, `copies.rule_met`), and serves the 3-2-1 view.
//!
//! Re-checked after anything that changes copies (jobs, verifications,
//! disks, links) and every 10 minutes, since copies age out of a rule's
//! "newest snapshot" limit without any event.

use std::{collections::HashMap, sync::Arc, time::Duration};

use mb_core::{auth::Permission, events::EventType};
use mb_planner::copies::{self, CopyRule, Status};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::{
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::{AppState, Tx},
    util,
};

/// Storage that is away from this site by its nature.
const CLOUD: [&str; 6] = ["s3", "b2", "azure", "gcs", "gdrive", "onedrive"];
/// Re-checked at least this often (copies age out without an event).
const EVERY: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize)]
pub struct CopyView {
    pub destination_id: String,
    pub destination: String,
    pub kind: String,
    pub site_id: String,
    pub site: String,
    pub offsite: bool,
    pub offline: bool,
    pub snapshots: i64,
    pub newest: Option<String>,
    pub verified_at: Option<String>,
    pub verify_ok: Option<bool>,
    pub counts: bool,
    /// Why it does not count, in words.
    pub why_not: Option<String>,
    /// The last restore drill of this copy.
    pub last_drill: Option<DrillView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DrillView {
    pub at: String,
    pub ok: bool,
    pub files: i64,
    pub compared: i64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobCopies {
    pub job_id: String,
    pub job: String,
    pub enabled: bool,
    pub rule: Option<CopyRule>,
    /// The rule in words.
    pub rule_text: Option<String>,
    pub status: Status,
    pub counted: usize,
    /// What the rule is missing, in words.
    pub missing: Vec<String>,
    pub copies: Vec<CopyView>,
    /// Restore drills (off: `None`).
    pub drill: Option<crate::backup::drill::DrillSettings>,
}

struct Row {
    repo_id: String,
    destination_id: String,
    name: String,
    class: String,
    kind: String,
    site_id: String,
    state: String,
    enabled: bool,
    offsite_flag: bool,
    verified_at: Option<String>,
    verify_ok: Option<bool>,
    newest: Option<String>,
    snapshots: i64,
}

/// Names of sites: this hub's and linked hubs'.
fn site_names(
    c: &Connection,
    ours: &str,
    our_name: &str,
) -> rusqlite::Result<HashMap<String, String>> {
    let mut m = HashMap::from([(ours.to_string(), our_name.to_string())]);
    let mut st = c.prepare("SELECT site_id, name FROM peers")?;
    for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, name) = r?;
        m.entry(id).or_insert(name);
    }
    Ok(m)
}

fn rows(c: &Connection, source_id: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = c.prepare(
        "SELECT r.id, r.destination_id, d.name, d.class, d.kind, d.site_id, d.state, d.enabled, d.offsite,
                r.last_verify_at, r.last_verify_ok,
                (SELECT MAX(s.time) FROM snapshots s WHERE s.repo_id = r.id AND s.status = 'present'),
                (SELECT COUNT(*) FROM snapshots s WHERE s.repo_id = r.id AND s.status = 'present')
         FROM repositories r JOIN destinations d ON d.id = r.destination_id
         WHERE r.source_id = ?1 ORDER BY d.name",
    )?;
    st.query_map([source_id], |r| {
        Ok(Row {
            repo_id: r.get(0)?,
            destination_id: r.get(1)?,
            name: r.get(2)?,
            class: r.get(3)?,
            kind: r.get(4)?,
            site_id: r.get(5)?,
            state: r.get(6)?,
            enabled: r.get::<_, i64>(7)? != 0,
            offsite_flag: r.get::<_, i64>(8)? != 0,
            verified_at: r.get(9)?,
            verify_ok: r.get::<_, Option<i64>>(10)?.map(|v| v != 0),
            newest: r.get(11)?,
            snapshots: r.get(12)?,
        })
    })?
    .collect()
}

fn unusable(r: &Row) -> Option<String> {
    match r.state.as_str() {
        "retired" => Some(format!("{} is retired", r.name)),
        "lost" => Some(format!("{} is marked lost", r.name)),
        "quarantine" => Some(format!("{} is in quarantine", r.name)),
        _ if !r.enabled => Some(format!("{} is turned off", r.name)),
        _ => None,
    }
}

/// Every backup job's copies, assessed (`only`: one job).
pub fn gather(
    c: &Connection,
    our_site: &str,
    our_name: &str,
    only: Option<&str>,
) -> HubResult<Vec<JobCopies>> {
    let names = site_names(c, our_site, our_name)?;
    let now = util::now();
    let mut out = Vec::new();
    let mut st =
        c.prepare("SELECT id, name, enabled, copy_rule, drill FROM sources ORDER BY name")?;
    /// id, name, enabled, copy rule, drill settings
    type JobFacts = (String, String, bool, Option<String>, Option<String>);
    let jobs: Vec<JobFacts> = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, i64>(2)? != 0,
                r.get(3)?,
                r.get(4)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut last = c.prepare(
        "SELECT at, ok, files, compared, detail FROM restore_drills WHERE repo_id = ?1 ORDER BY at DESC LIMIT 1",
    )?;
    for (id, name, enabled, rule, drill) in jobs {
        if only.is_some_and(|o| o != id) {
            continue;
        }
        let rule: Option<CopyRule> = rule.and_then(|j| serde_json::from_str(&j).ok());
        let rs = rows(c, &id)?;
        let facts: Vec<copies::Copy> = rs
            .iter()
            .map(|r| copies::Copy {
                destination: r.destination_id.clone(),
                site: r.site_id.clone(),
                offsite: offsite(r, our_site),
                offline: r.class == "removable" || (r.kind == "peer" && removable_peer(c, r)),
                newest: r.newest.as_deref().and_then(util::parse_rfc3339),
                verified: r
                    .verified_at
                    .as_deref()
                    .and_then(util::parse_rfc3339)
                    .zip(r.verify_ok),
                unusable: unusable(r),
            })
            .collect();
        let a = copies::assess(rule.as_ref(), &facts, now);
        let views = rs
            .iter()
            .zip(&facts)
            .zip(&a.copies)
            .map(|((r, f), why)| CopyView {
                destination_id: r.destination_id.clone(),
                destination: r.name.clone(),
                kind: r.kind.clone(),
                site_id: r.site_id.clone(),
                site: names
                    .get(&r.site_id)
                    .cloned()
                    .unwrap_or_else(|| r.site_id.clone()),
                offsite: f.offsite,
                offline: f.offline,
                snapshots: r.snapshots,
                newest: r.newest.clone(),
                verified_at: r.verified_at.clone(),
                verify_ok: r.verify_ok,
                counts: why.is_none(),
                why_not: why.as_ref().map(copies::NotCounted::describe),
                last_drill: last
                    .query_row([&r.repo_id], |x| {
                        Ok(DrillView {
                            at: x.get(0)?,
                            ok: x.get::<_, i64>(1)? != 0,
                            files: x.get(2)?,
                            compared: x.get(3)?,
                            detail: x.get(4)?,
                        })
                    })
                    .optional()
                    .ok()
                    .flatten(),
            })
            .collect();
        out.push(JobCopies {
            job_id: id,
            job: name,
            enabled,
            rule_text: rule.as_ref().map(CopyRule::describe),
            rule,
            status: a.status,
            counted: a.counted(),
            missing: a
                .shortfalls
                .iter()
                .map(copies::Shortfall::describe)
                .collect(),
            copies: views,
            drill: drill.and_then(|j| serde_json::from_str(&j).ok()),
        });
    }
    Ok(out)
}

fn offsite(r: &Row, our_site: &str) -> bool {
    r.offsite_flag || r.site_id != our_site || CLOUD.contains(&r.kind.as_str())
}

/// A linked hub's destination that is a USB disk there.
fn removable_peer(c: &Connection, r: &Row) -> bool {
    c.query_row(
        "SELECT settings FROM destinations WHERE id = ?1",
        [&r.destination_id],
        |x| x.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    .is_some_and(|v| v["removable"] == true)
}

/// Compare with the last result per job and raise an event on a change.
fn record(tx: &mut Tx<'_>, j: &JobCopies) -> HubResult<()> {
    let now_status = match j.status {
        Status::NoRule => {
            tx.conn
                .execute("DELETE FROM copy_status WHERE source_id = ?1", [&j.job_id])?;
            return Ok(());
        }
        Status::Met => "met",
        Status::NotMet => "not_met",
    };
    let detail = j.missing.join(", ");
    let before: Option<String> = tx
        .conn
        .query_row(
            "SELECT status FROM copy_status WHERE source_id = ?1",
            [&j.job_id],
            |r| r.get(0),
        )
        .optional()?;
    if before.as_deref() == Some(now_status) {
        tx.conn.execute(
            "UPDATE copy_status SET detail = ?2 WHERE source_id = ?1",
            params![j.job_id, detail],
        )?;
        return Ok(());
    }
    tx.conn.execute(
        "INSERT INTO copy_status (source_id, status, detail, since) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (source_id) DO UPDATE SET status = ?2, detail = ?3, since = ?4",
        params![j.job_id, now_status, detail, util::now_str()],
    )?;
    let rule = j.rule_text.clone().unwrap_or_default();
    let payload = serde_json::json!({ "source_id": j.job_id, "missing": j.missing });
    let ev = match (before.as_deref(), now_status) {
        (_, "not_met") => NewEvent::new(
            EventType::CopiesBelowRule,
            format!("{} has too few good copies", j.job),
            format!(
                "Its rule asks for {rule}; it has {detail}. Back it up to more destinations, plug in its disks, or check why a copy does not count (Copies page)."
            ),
        ),
        // Met for the first time: quiet (no news); met again: say so.
        (None, _) => return Ok(()),
        _ => NewEvent::new(
            EventType::CopiesRuleMet,
            format!("{} has enough copies again", j.job),
            format!("Its rule ({rule}) is met again."),
        ),
    };
    tx.emit(ev.with_payload(payload))?;
    Ok(())
}

/// Assess every job and record changes.
pub async fn check(state: &Arc<AppState>) -> HubResult<()> {
    let (site, name) = (state.site_id.clone(), state.cfg.site.name.clone());
    state
        .write(move |tx| {
            for j in gather(tx.conn, &site, &name, None)? {
                record(tx, &j)?;
            }
            Ok(())
        })
        .await
}

/// Families of events after which copies may have changed.
fn relevant(t: &str) -> bool {
    [
        "job.",
        "verify.",
        "disk.",
        "peer.",
        "retention.",
        "fallback.",
    ]
    .iter()
    .any(|p| t.starts_with(p))
        && !t.starts_with("job.started")
}

pub async fn run(state: Arc<AppState>) {
    let mut events = state.bus.subscribe();
    loop {
        if let Err(e) = check(&state).await {
            tracing::warn!(error = %e, "copy check failed");
        }
        let wait = tokio::time::sleep(EVERY);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                () = &mut wait => break,
                ev = events.recv() => match ev {
                    Ok(e) if relevant(&e.event_type) => {
                        // Let a burst of events settle, then check once.
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        while events.try_recv().is_ok() {}
                        break;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
            }
        }
    }
}

/// Set or clear a job's copy rule.
pub async fn set_rule(
    state: &Arc<AppState>,
    caller: &Caller,
    source_id: &str,
    rule: Option<CopyRule>,
) -> HubResult<JobCopies> {
    caller.require(Permission::ManageSources)?;
    if let Some(r) = &rule {
        r.validate()
            .map_err(|e| HubError::BadRequest(e.to_string()))?;
    }
    let (id, actor, ip) = (
        source_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
    );
    let json = rule
        .as_ref()
        .map(|r| serde_json::to_string(r).unwrap_or_default());
    let text = rule.as_ref().map(CopyRule::describe);
    state
        .write(move |tx| {
            let name: String = tx
                .conn
                .query_row("SELECT name FROM sources WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or(HubError::NotFound)?;
            tx.conn.execute(
                "UPDATE sources SET copy_rule = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, json, util::now_str()],
            )?;
            tx.audit(
                &actor,
                "source.copy_rule_set",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "rule": text }),
            )?;
            Ok(())
        })
        .await?;
    check(state).await?;
    let (site, name, id) = (
        state.site_id.clone(),
        state.cfg.site.name.clone(),
        source_id.to_string(),
    );
    state
        .db
        .call(move |c| gather(c, &site, &name, Some(&id)))
        .await?
        .pop()
        .ok_or(HubError::NotFound)
}

/// Turn a job's restore drills on (with their settings) or off.
pub async fn set_drill(
    state: &Arc<AppState>,
    caller: &Caller,
    source_id: &str,
    drill: Option<crate::backup::drill::DrillSettings>,
) -> HubResult<JobCopies> {
    caller.require(Permission::ManageSources)?;
    if let Some(d) = &drill {
        d.validate().map_err(HubError::BadRequest)?;
    }
    let (id, actor, ip) = (
        source_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
    );
    let json = drill
        .as_ref()
        .map(|d| serde_json::to_string(d).unwrap_or_default());
    state
        .write(move |tx| {
            let name: String = tx
                .conn
                .query_row("SELECT name FROM sources WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or(HubError::NotFound)?;
            tx.conn.execute(
                "UPDATE sources SET drill = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, json, util::now_str()],
            )?;
            tx.audit(
                &actor,
                "source.drill_set",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "drill": drill }),
            )?;
            Ok(())
        })
        .await?;
    state.scheduler.kick.notify_one();
    let (site, name, id) = (
        state.site_id.clone(),
        state.cfg.site.name.clone(),
        source_id.to_string(),
    );
    state
        .db
        .call(move |c| gather(c, &site, &name, Some(&id)))
        .await?
        .pop()
        .ok_or(HubError::NotFound)
}

/// A restore drill of one copy now.
pub async fn drill_now(
    state: &Arc<AppState>,
    caller: &Caller,
    source_id: &str,
    destination_id: &str,
) -> HubResult<crate::backup::store::JobRow> {
    caller.require(Permission::RunJobs)?;
    let (sid, did, by) = (
        source_id.to_string(),
        destination_id.to_string(),
        crate::backup::caller_name(&caller.actor),
    );
    let j = state
        .write(move |tx| {
            let repo: String = tx
                .conn
                .query_row(
                    "SELECT id FROM repositories WHERE source_id = ?1 AND destination_id = ?2",
                    params![sid, did],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| HubError::Conflict("this job has no copy there yet".into()))?;
            Ok(crate::backup::store::insert_job(
                tx.conn,
                mb_core::job::JobKind::Drill,
                &by,
                &crate::backup::store::NewJob {
                    source_id: Some(&sid),
                    destination_id: Some(&did),
                    repo_id: Some(&repo),
                    ..Default::default()
                },
            )?)
        })
        .await?;
    state.backups.enqueue(j.id.clone());
    Ok(j)
}

/// Mark a destination as kept offsite (or not).
pub async fn set_offsite(
    state: &Arc<AppState>,
    caller: &Caller,
    destination_id: &str,
    offsite: bool,
) -> HubResult<()> {
    caller.require(Permission::ManageDisks)?;
    let (id, actor, ip) = (
        destination_id.to_string(),
        caller.actor.clone(),
        caller.ip.clone(),
    );
    state
        .write(move |tx| {
            let name: String = tx
                .conn
                .query_row("SELECT name FROM destinations WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or(HubError::NotFound)?;
            tx.conn.execute(
                "UPDATE destinations SET offsite = ?2 WHERE id = ?1",
                params![id, offsite],
            )?;
            tx.audit(
                &actor,
                "destination.offsite_set",
                Some(&name),
                Some(&ip),
                serde_json::json!({ "offsite": offsite }),
            )?;
            Ok(())
        })
        .await?;
    check(state).await
}

/// The 3-2-1 view.
pub async fn list(state: &Arc<AppState>, caller: &Caller) -> HubResult<Vec<JobCopies>> {
    caller.require(Permission::Read)?;
    let (site, name) = (state.site_id.clone(), state.cfg.site.name.clone());
    state.db.call(move |c| gather(c, &site, &name, None)).await
}
