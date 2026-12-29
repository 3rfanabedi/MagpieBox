//! Planner and scheduler (plan Phase 4, B.7).
//!
//! Every tick (and whenever a disk is plugged in or a job ends):
//! 1. due cron occurrences become `planned` backup jobs (one pending run
//!    per schedule; a newer run supersedes an older one still waiting);
//! 2. pending jobs past their window become `missed`;
//! 3. jobs that a destination available *now* can take start there (a
//!    plugged-in disk, even one that was not requested, or an online
//!    destination);
//! 4. the rest are planned onto removable disks: one open plug request per
//!    disk ("please plug in MBX-03"), with the planner's reason;
//! 5. open requests get their reminders and escalation.
//!
//! All decisions come from `mb_planner::choose::plan`; this module only
//! gathers its inputs and applies its output.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use jiff::{SignedDuration, Timestamp};
use mb_core::{
    auth::Permission,
    events::EventType,
    job::{JobEvent, JobKind, JobState},
};
use mb_planner::{
    choose::{self, Class, DueJob, Health, Plan, Weights},
    cron::{Builder, Cron},
    reminders::Reminders,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    backup::store::{self, JobRow},
    destinations::{self, DestinationView},
    disks::label::human_size,
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    util,
};

/// Smallest size estimate for a backup (empty history, tiny sources).
const MIN_ESTIMATE: u64 = 64 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Scheduler {
    pub kick: Notify,
    /// "{destination}:{plugged since}" already told it was not requested.
    told_not_requested: Mutex<HashSet<String>>,
    /// Measured size of sources with no snapshot yet: id -> (bytes, when).
    source_sizes: Mutex<HashMap<String, (u64, Instant)>>,
}

/// A measured source size is reused for this long.
const SIZE_TTL: Duration = Duration::from_secs(6 * 3600);
/// Time spent walking one source; a larger tree counts what was seen.
pub(crate) const SIZE_BUDGET: Duration = Duration::from_secs(10);

impl Scheduler {
    fn first_time(&self, key: String) -> bool {
        match self.told_not_requested.lock() {
            Ok(mut g) => g.insert(key),
            Err(p) => p.into_inner().insert(key),
        }
    }

    /// Sizes of the sources that have no snapshot yet, measured on disk so a
    /// first backup is not planned with the minimum guess. Cached.
    async fn first_sizes(&self, state: &Arc<AppState>) -> HubResult<HashMap<String, u64>> {
        let sources: Vec<(String, Vec<String>)> = state
            .db
            .call(|c| {
                let mut st = c.prepare(
                    "SELECT s.id FROM sources s WHERE s.enabled = 1
                       AND NOT EXISTS (SELECT 1 FROM snapshots n WHERE n.source_id = s.id)",
                )?;
                let ids: Vec<String> = st
                    .query_map([], |r| r.get(0))?
                    .filter_map(Result::ok)
                    .collect();
                let mut out = Vec::new();
                for id in ids {
                    // Only folders on this hub can be measured here; agent
                    // and command sources start from the minimum estimate.
                    if let Some(src) = store::source(c, &id)?
                        && src.agent_id.is_none()
                        && src.storage_id.is_none()
                        && src.producer.is_none()
                    {
                        out.push((id, src.paths));
                    }
                }
                Ok(out)
            })
            .await?;
        let mut out = HashMap::new();
        for (id, paths) in sources {
            let cached = self
                .lock_sizes()
                .get(&id)
                .filter(|(_, at)| at.elapsed() < SIZE_TTL)
                .map(|(b, _)| *b);
            let bytes = match cached {
                Some(b) => b,
                None => {
                    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                    let b = tokio::task::spawn_blocking(move || tree_size(&paths, SIZE_BUDGET))
                        .await
                        .map_err(|e| HubError::Internal(e.into()))?;
                    self.lock_sizes().insert(id.clone(), (b, Instant::now()));
                    b
                }
            };
            out.insert(id, bytes);
        }
        Ok(out)
    }

    fn lock_sizes(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u64, Instant)>> {
        self.source_sizes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Bytes of regular files under `paths` (symlinks not followed), stopping
/// after `budget`.
pub(crate) fn tree_size(paths: &[PathBuf], budget: Duration) -> u64 {
    let start = Instant::now();
    let mut total = 0u64;
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        if start.elapsed() > budget {
            break;
        }
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if md.is_file() {
            total = total.saturating_add(md.len());
        } else if md.is_dir()
            && let Ok(rd) = std::fs::read_dir(&p)
        {
            stack.extend(rd.filter_map(Result::ok).map(|e| e.path()));
        }
    }
    total
}

fn ts(s: &str) -> Option<Timestamp> {
    s.parse().ok()
}

fn now_ts() -> Timestamp {
    Timestamp::now()
}

// ------------------------------------------------------------- schedules

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Targets {
    /// Any registered USB disk; the planner chooses (rotation).
    Any(AnyClass),
    /// One of these destinations (USB disks and/or online).
    Destinations(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnyClass {
    Removable,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRow {
    pub id: String,
    pub name: String,
    pub source_id: String,
    pub cron: String,
    pub window_hours: u32,
    pub targets: Targets,
    pub eject_after: bool,
    pub reminders: String,
    pub escalate_after_hours: Option<u32>,
    pub enabled: bool,
    pub last_due_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Removed, kept only for the history of its jobs.
    pub removed_at: Option<String>,
    /// Runs to online destinations read the next 1/12 of the data back.
    pub check_data: bool,
    /// Always-online storage used when no destination is there at the due
    /// time (ADR-007 §4); the backup moves on when its destination returns.
    pub fallback_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleInput {
    pub name: String,
    pub source_id: String,
    /// A cron line, or…
    pub cron: Option<String>,
    /// …what the UI builder produces (decision 2026-10-25).
    pub builder: Option<Builder>,
    pub window_hours: u32,
    pub targets: Targets,
    #[serde(default)]
    pub eject_after: bool,
    /// e.g. "4h, 24h, every 24h"; default that.
    pub reminders: Option<String>,
    pub escalate_after_hours: Option<u32>,
    pub enabled: Option<bool>,
    /// Default true (decision 2026-10-25); off for paid cloud storage.
    pub check_data: Option<bool>,
    pub fallback_id: Option<String>,
    /// Setting a fallback needs this: the user agrees that a fallback
    /// backup is a full one when the fallback holds nothing for the source,
    /// and that it is removed from the fallback once it has been moved.
    #[serde(default)]
    pub fallback_accepted: bool,
}

pub const DEFAULT_REMINDERS: &str = "4h, 24h, every 24h";

impl ScheduleInput {
    fn validated(&self, c: &Connection) -> HubResult<(String, Cron, String, String)> {
        let name = self.name.trim().to_string();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(HubError::BadRequest(
                "name must be 1-64 printable characters".into(),
            ));
        }
        let cron = match (&self.cron, &self.builder) {
            (Some(c), _) if !c.trim().is_empty() => Cron::parse(c),
            (_, Some(b)) => b.to_cron(),
            _ => {
                return Err(HubError::BadRequest(
                    "give a cron line or use the schedule builder".into(),
                ));
            }
        }
        .map_err(|e| HubError::BadRequest(format!("schedule: {e}")))?;
        if !(1..=8784).contains(&self.window_hours) {
            return Err(HubError::BadRequest(
                "the window must be 1 hour to 366 days".into(),
            ));
        }
        let reminders = Reminders::parse(self.reminders.as_deref().unwrap_or(DEFAULT_REMINDERS))
            .map_err(|e| HubError::BadRequest(e.to_string()))?
            .to_string();
        if self
            .escalate_after_hours
            .is_some_and(|h| h == 0 || h > 8784)
        {
            return Err(HubError::BadRequest(
                "escalate after 1 hour to 366 days".into(),
            ));
        }
        if store::source(c, &self.source_id)?.is_none() {
            return Err(HubError::BadRequest("unknown source".into()));
        }
        if let Targets::Destinations(ids) = &self.targets {
            if ids.is_empty() {
                return Err(HubError::BadRequest(
                    "choose at least one destination".into(),
                ));
            }
            for id in ids {
                match crate::disks::catalog::get(c, id)? {
                    Some(d) if d.name.is_some() && !d.stores() => {
                        return Err(HubError::BadRequest(format!(
                            "{} is only backed up from, not used to store backups",
                            d.display()
                        )));
                    }
                    Some(d) if d.name.is_some() => {}
                    _ => return Err(HubError::BadRequest(format!("unknown destination {id}"))),
                }
            }
        }
        if let Some(fb) = &self.fallback_id {
            self.check_fallback(c, fb)?;
        }
        let targets =
            serde_json::to_string(&self.targets).map_err(|e| HubError::Internal(e.into()))?;
        Ok((name, cron, reminders, targets))
    }

    fn check_fallback(&self, c: &Connection, fb: &str) -> HubResult<()> {
        let bad = |m: &str| Err(HubError::BadRequest(m.into()));
        let Some(d) = crate::disks::catalog::get(c, fb)? else {
            return bad("unknown fallback storage");
        };
        if !d.is_online() {
            return bad("the fallback must be an always-online storage, not a USB disk");
        }
        if !d.stores() {
            return bad("the fallback is only backed up from, not used to store backups");
        }
        if !self.fallback_accepted {
            return bad(
                "a fallback backup is a full backup when the fallback holds nothing for this source, \
                 and it is removed from the fallback once moved; confirm with fallback_accepted",
            );
        }
        let fb_is_dir = destinations::spec_of(&d).is_ok_and(|s| s.is_dir());
        if let Targets::Destinations(ids) = &self.targets {
            if ids.iter().any(|t| t == fb) {
                return bad("the fallback cannot also be one of the destinations");
            }
            for t in ids {
                let Some(td) = crate::disks::catalog::get(c, t)? else {
                    continue;
                };
                if td.is_online()
                    && !fb_is_dir
                    && !destinations::spec_of(&td).is_ok_and(|s| s.is_dir())
                {
                    return bad(&format!(
                        "restic cannot copy between two network storages ({} and {}); \
                         use a folder, NFS or SMB storage as the fallback",
                        d.display(),
                        td.display()
                    ));
                }
            }
        }
        Ok(())
    }
}

const SCHED_COLS: &str = "id, name, source_id, cron, window_hours, targets, eject_after, reminders, \
                          escalate_after_hours, enabled, last_due_at, created_at, updated_at, removed_at, \
                          check_data, fallback_id";

fn sched_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduleRow> {
    let t: String = r.get(5)?;
    Ok(ScheduleRow {
        id: r.get(0)?,
        name: r.get(1)?,
        source_id: r.get(2)?,
        cron: r.get(3)?,
        window_hours: r.get(4)?,
        targets: serde_json::from_str(&t).unwrap_or(Targets::Destinations(vec![])),
        eject_after: r.get::<_, i64>(6)? != 0,
        reminders: r.get(7)?,
        escalate_after_hours: r.get(8)?,
        enabled: r.get::<_, i64>(9)? != 0,
        last_due_at: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        removed_at: r.get(13)?,
        check_data: r.get::<_, i64>(14)? != 0,
        fallback_id: r.get(15)?,
    })
}

pub fn schedules(c: &Connection) -> rusqlite::Result<Vec<ScheduleRow>> {
    let mut st = c.prepare(&format!(
        "SELECT {SCHED_COLS} FROM schedules WHERE removed_at IS NULL ORDER BY name"
    ))?;
    let rows = st.query_map([], sched_row)?;
    rows.collect()
}

/// A schedule that can still be changed or removed.
fn live_schedule(c: &Connection, id: &str) -> HubResult<ScheduleRow> {
    schedule(c, id)?
        .filter(|s| s.removed_at.is_none())
        .ok_or(HubError::NotFound)
}

pub fn schedule(c: &Connection, id: &str) -> rusqlite::Result<Option<ScheduleRow>> {
    c.query_row(
        &format!("SELECT {SCHED_COLS} FROM schedules WHERE id = ?1"),
        [id],
        sched_row,
    )
    .optional()
}

fn unique(e: rusqlite::Error) -> HubError {
    match e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            HubError::Conflict("a schedule with this name already exists".into())
        }
        e => e.into(),
    }
}

/// Check and store a schedule (inside the caller's transaction).
pub(crate) fn insert_schedule(c: &Connection, input: &ScheduleInput) -> HubResult<ScheduleRow> {
    let (name, cron, reminders, targets) = input.validated(c)?;
    let id = util::new_id();
    let now = util::now_str();
    c.execute(
        &format!("INSERT INTO schedules ({SCHED_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,NULL,?11,?11,NULL,?12,?13)"),
        params![
            id, name, input.source_id, cron.as_str(), input.window_hours, targets,
            input.eject_after, reminders, input.escalate_after_hours,
            input.enabled.unwrap_or(true), now, input.check_data.unwrap_or(true),
            input.fallback_id
        ],
    )
    .map_err(unique)?;
    schedule(c, &id)?.ok_or(HubError::NotFound)
}

pub async fn create_schedule(
    state: &Arc<AppState>,
    caller: &Caller,
    input: ScheduleInput,
) -> HubResult<ScheduleRow> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let row = state
        .write(move |tx| {
            let s = insert_schedule(tx.conn, &input)?;
            tx.audit(
                &actor,
                "schedule.created",
                Some(&s.name),
                Some(&ip),
                serde_json::to_value(&s).unwrap_or_default(),
            )?;
            Ok(s)
        })
        .await?;
    state.scheduler.kick.notify_one();
    Ok(row)
}

pub async fn update_schedule(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    input: ScheduleInput,
) -> HubResult<ScheduleRow> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    let row = state
        .write(move |tx| {
            let old = live_schedule(tx.conn, &id)?;
            let (name, cron, reminders, targets) = input.validated(tx.conn)?;
            // A new rule starts counting from now, not from the old rule's
            // last run (no surprise burst of past occurrences).
            let last_due = if old.cron == cron.as_str() { old.last_due_at.clone() } else { Some(util::now_str()) };
            tx.conn
                .execute(
                    "UPDATE schedules SET name = ?2, source_id = ?3, cron = ?4, window_hours = ?5, targets = ?6,
                         eject_after = ?7, reminders = ?8, escalate_after_hours = ?9, enabled = ?10,
                         last_due_at = ?11, updated_at = ?12, check_data = ?13, fallback_id = ?14 WHERE id = ?1",
                    params![
                        id, name, input.source_id, cron.as_str(), input.window_hours, targets,
                        input.eject_after, reminders, input.escalate_after_hours,
                        input.enabled.unwrap_or(old.enabled), last_due, util::now_str(),
                        input.check_data.unwrap_or(old.check_data), input.fallback_id
                    ],
                )
                .map_err(unique)?;
            let s = schedule(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            tx.audit(&actor, "schedule.updated", Some(&s.name), Some(&ip), serde_json::to_value(&s).unwrap_or_default())?;
            Ok(s)
        })
        .await?;
    state.scheduler.kick.notify_one();
    Ok(row)
}

/// Schedules that never produced a job are deleted; others are disabled so
/// their history keeps its link.
pub async fn delete_schedule(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageSources)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let s = live_schedule(tx.conn, &id)?;
            cancel_pending(tx, &id, "the schedule was deleted")?;
            let jobs: i64 = tx.conn.query_row(
                "SELECT COUNT(*) FROM jobs WHERE schedule_id = ?1",
                [&id],
                |r| r.get(0),
            )?;
            if jobs == 0 {
                tx.conn
                    .execute("DELETE FROM schedules WHERE id = ?1", [&id])?;
            } else {
                let now = util::now_str();
                tx.conn.execute(
                    "UPDATE schedules SET enabled = 0, removed_at = ?2, updated_at = ?2,
                         name = name || ' (removed ' || id || ')' WHERE id = ?1",
                    params![id, now],
                )?;
            }
            tx.audit(
                &actor,
                "schedule.deleted",
                Some(&s.name),
                Some(&ip),
                serde_json::json!({ "id": id, "kept_for_history": jobs > 0 }),
            )?;
            Ok(())
        })
        .await
}

fn cancel_pending(tx: &crate::state::Tx<'_>, schedule_id: &str, why: &str) -> HubResult<()> {
    let mut st = tx.conn.prepare(
        "SELECT id FROM jobs WHERE schedule_id = ?1 AND state IN ('planned', 'waiting_for_disk')",
    )?;
    let ids: Vec<String> = st
        .query_map([schedule_id], |r| r.get(0))?
        .filter_map(Result::ok)
        .collect();
    for j in ids {
        store::apply_job(tx.conn, &j, JobEvent::Cancel)?;
        store::set_job_result(tx.conn, &j, None, Some(why), None, None, None)?;
    }
    Ok(())
}

/// The next runs of a cron line, in the site time zone (for the builder's
/// preview).
pub fn preview(state: &AppState, cron: &str, n: usize) -> HubResult<Vec<String>> {
    let c = Cron::parse(cron).map_err(|e| HubError::BadRequest(e.to_string()))?;
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;
    Ok(c.upcoming(now_ts(), &tz, n)
        .into_iter()
        .map(|t| {
            t.to_zoned(tz.clone())
                .strftime("%Y-%m-%d %H:%M %Z (%a)")
                .to_string()
        })
        .collect())
}

// --------------------------------------------------------------- calendar

/// One day of the calendar, in the site time zone: the backups that ran
/// (or were missed) and, from now on, the runs the schedules plan.
#[derive(Debug, Clone, Serialize)]
pub struct CalendarDay {
    pub date: String,
    pub runs: Vec<CalendarRun>,
    pub planned: Vec<CalendarPlan>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalendarRun {
    pub job_id: String,
    pub source_id: Option<String>,
    pub destination_id: Option<String>,
    pub schedule_id: Option<String>,
    pub state: JobState,
    /// Local `HH:MM` it started (or was due).
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CalendarPlan {
    pub schedule_id: String,
    pub source_id: String,
    /// Runs that day still to come.
    pub count: usize,
    /// The first few, local `HH:MM`.
    pub times: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Calendar {
    pub time_zone: String,
    pub today: String,
    pub days: Vec<CalendarDay>,
}

/// Longest stretch asked at once: six weeks, a month view.
pub const CALENDAR_MAX_DAYS: i64 = 42;

/// `days` days from `from` (`YYYY-MM-DD`, site time zone).
pub async fn calendar(state: &Arc<AppState>, from: &str, days: i64) -> HubResult<Calendar> {
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;
    let first: jiff::civil::Date = from
        .parse()
        .map_err(|_| HubError::BadRequest("from: a date such as 2026-12-01".into()))?;
    if !(1..=CALENDAR_MAX_DAYS).contains(&days) {
        return Err(HubError::BadRequest(format!(
            "days: 1 to {CALENDAR_MAX_DAYS}"
        )));
    }
    let bad = |e: jiff::Error| HubError::BadRequest(e.to_string());
    let dates: Vec<jiff::civil::Date> = (0..days)
        .map(|i| first.checked_add(jiff::Span::new().days(i)))
        .collect::<Result<_, _>>()
        .map_err(bad)?;
    let last = *dates.last().unwrap_or(&first);
    let start = first.to_zoned(tz.clone()).map_err(bad)?.timestamp();
    let end = last
        .tomorrow()
        .and_then(|d| d.to_zoned(tz.clone()))
        .map_err(bad)?
        .timestamp();
    let now = now_ts();
    let (from_s, to_s) = (start.to_string(), end.to_string());
    let (scheds, jobs) = state
        .db
        .call(move |c| Ok((schedules(c)?, store::backups_between(c, &from_s, &to_s)?)))
        .await?;
    let hm = |t: Timestamp| t.to_zoned(tz.clone()).strftime("%H:%M").to_string();
    let day_of = |t: Timestamp| t.to_zoned(tz.clone()).date();
    let mut out: Vec<CalendarDay> = dates
        .iter()
        .map(|d| CalendarDay {
            date: d.to_string(),
            runs: Vec::new(),
            planned: Vec::new(),
        })
        .collect();
    for j in jobs {
        let Some(t) = [&j.started_at, &j.due_at]
            .into_iter()
            .flatten()
            .chain(std::iter::once(&j.created_at))
            .find_map(|s| ts(s))
        else {
            continue;
        };
        let Some(i) = dates.iter().position(|d| *d == day_of(t)) else {
            continue;
        };
        out[i].runs.push(CalendarRun {
            job_id: j.id,
            source_id: j.source_id,
            destination_id: j.destination_id,
            schedule_id: j.schedule_id,
            state: j.state,
            at: hm(t),
        });
    }
    // Planned runs: what is still to come, of the schedules that are on.
    if end > now {
        for s in scheds
            .iter()
            .filter(|s| s.enabled && s.removed_at.is_none())
        {
            let Ok(cron) = Cron::parse(&s.cron) else {
                continue;
            };
            for (i, d) in dates.iter().enumerate() {
                let runs: Vec<Timestamp> = cron
                    .on_day(*d, &tz)
                    .into_iter()
                    .filter(|t| *t > now)
                    .collect();
                if runs.is_empty() {
                    continue;
                }
                out[i].planned.push(CalendarPlan {
                    schedule_id: s.id.clone(),
                    source_id: s.source_id.clone(),
                    count: runs.len(),
                    times: runs.iter().take(4).map(|t| hm(*t)).collect(),
                });
            }
        }
        for d in &mut out {
            d.planned
                .sort_by(|a, b| a.times.first().cmp(&b.times.first()));
        }
    }
    Ok(Calendar {
        time_zone: tz.iana_name().unwrap_or("UTC").to_string(),
        today: day_of(now).to_string(),
        days: out,
    })
}

// --------------------------------------------------------- plug requests

#[derive(Debug, Clone, Serialize)]
pub struct PlugRequest {
    pub id: String,
    pub destination_id: String,
    pub state: String,
    pub reason: String,
    pub created_at: String,
    pub window_end: String,
    pub reminders_sent: u32,
    pub next_reminder_at: Option<String>,
    pub escalated_at: Option<String>,
    pub closed_at: Option<String>,
}

const REQ_COLS: &str = "id, destination_id, state, reason, created_at, window_end, reminders_sent, \
                        next_reminder_at, escalated_at, closed_at";

fn req_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PlugRequest> {
    Ok(PlugRequest {
        id: r.get(0)?,
        destination_id: r.get(1)?,
        state: r.get(2)?,
        reason: r.get(3)?,
        created_at: r.get(4)?,
        window_end: r.get(5)?,
        reminders_sent: r.get(6)?,
        next_reminder_at: r.get(7)?,
        escalated_at: r.get(8)?,
        closed_at: r.get(9)?,
    })
}

pub fn plug_requests(c: &Connection, open_only: bool) -> rusqlite::Result<Vec<PlugRequest>> {
    let mut st = c.prepare(&format!(
        "SELECT {REQ_COLS} FROM plug_requests WHERE (?1 = 0 OR state = 'open') ORDER BY created_at DESC LIMIT 200"
    ))?;
    let rows = st.query_map([open_only], req_row)?;
    rows.collect()
}

fn open_request(c: &Connection, dest: &str) -> rusqlite::Result<Option<PlugRequest>> {
    c.query_row(
        &format!(
            "SELECT {REQ_COLS} FROM plug_requests WHERE destination_id = ?1 AND state = 'open'"
        ),
        [dest],
        req_row,
    )
    .optional()
}

fn pending_jobs(c: &Connection) -> rusqlite::Result<Vec<JobRow>> {
    let all = store::jobs(
        c,
        &store::JobFilter {
            limit: Some(1000),
            ..Default::default()
        },
    )?;
    Ok(all
        .into_iter()
        .filter(|j| matches!(j.state, JobState::Planned | JobState::WaitingForDisk))
        .collect())
}

// ------------------------------------------------------------------ loop

pub async fn run(state: Arc<AppState>) {
    if !state.cfg.scheduler.enabled {
        tracing::info!("scheduler disabled in the configuration");
        return;
    }
    let every = Duration::from_secs(state.cfg.scheduler.tick_seconds);
    loop {
        if let Err(e) = tick(&state, now_ts()).await {
            tracing::error!(error = ?e, "scheduler tick failed");
        }
        tokio::select! {
            _ = state.scheduler.kick.notified() => {}
            _ = tokio::time::sleep(every) => {}
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct TickReport {
    pub created: usize,
    pub missed: usize,
    pub started: usize,
    pub requested: usize,
    pub reminders: usize,
}

/// One scheduler pass at time `now` (tests drive this directly).
pub async fn tick(state: &Arc<AppState>, now: Timestamp) -> HubResult<TickReport> {
    let mut rep = TickReport::default();
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;

    // 1 + 2: occurrences and missed windows.
    let (created, missed) = state
        .write(move |tx| {
            let mut created = 0;
            for s in schedules(tx.conn)?.into_iter().filter(|s| s.enabled) {
                let Ok(cron) = Cron::parse(&s.cron) else { continue };
                let mut last = s.last_due_at.as_deref().or(Some(s.created_at.as_str())).and_then(ts).unwrap_or(now);
                let mut due = None;
                let mut skipped = 0;
                while let Some(n) = cron.next_after(last, &tz) {
                    if n > now {
                        break;
                    }
                    if due.is_some() {
                        skipped += 1;
                    }
                    due = Some(n);
                    last = n;
                }
                let Some(due) = due else { continue };
                let window_end = due + SignedDuration::from_hours(i64::from(s.window_hours));
                tx.conn.execute("UPDATE schedules SET last_due_at = ?2 WHERE id = ?1", params![s.id, due.to_string()])?;
                // One pending run per schedule: a newer one supersedes it.
                let mut st = tx.conn.prepare(
                    "SELECT id FROM jobs WHERE schedule_id = ?1 AND state IN ('planned', 'waiting_for_disk')",
                )?;
                let old: Vec<String> = st.query_map([&s.id], |r| r.get(0))?.filter_map(Result::ok).collect();
                drop(st);
                let src = store::source(tx.conn, &s.source_id)?;
                let src_name = src.as_ref().map(|x| x.name.clone()).unwrap_or_default();
                for j in &old {
                    store::apply_job(tx.conn, j, JobEvent::Miss)?;
                    store::set_job_result(tx.conn, j, None, Some("superseded by the next scheduled run"), None, None, None)?;
                    tx.emit(missed_event(&s.name, &src_name, "the next run is due before this one could start"))?;
                }
                if src.is_none_or(|x| !x.enabled) {
                    continue;
                }
                let id = util::new_id();
                tx.conn.execute(
                    "INSERT INTO jobs (id, kind, state, source_id, requested_by, created_at, schedule_id, due_at,
                                       window_end, eject_after)
                     VALUES (?1, 'backup', 'planned', ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![id, s.source_id, format!("schedule {}", s.name), util::now_str(), s.id,
                            due.to_string(), window_end.to_string(), s.eject_after],
                )?;
                if skipped > 0 {
                    store::log(tx.conn, &id, "warning", &format!("{skipped} earlier run(s) were skipped while the hub was not running"))?;
                }
                created += 1;
            }
            // Pending jobs past their window.
            let mut missed = 0;
            for j in pending_jobs(tx.conn)? {
                if j.window_end.as_deref().and_then(ts).is_some_and(|w| w <= now) {
                    store::apply_job(tx.conn, &j.id, JobEvent::Miss)?;
                    let (sname, src) = names(tx.conn, &j)?;
                    tx.emit(missed_event(&sname, &src, "its window ended before a destination was available"))?;
                    missed += 1;
                }
            }
            close_empty_requests(tx, now)?;
            Ok((created, missed))
        })
        .await?;
    rep.created = created;
    rep.missed = missed;

    // 3 + 4: plan.
    let views = destinations::list(state).await?;
    let attached = state.disks.attached().await;
    let views_c = views.clone();
    let sizes = state.scheduler.first_sizes(state).await?;
    let st = state.clone();
    let (started, requested, queue, not_requested) = state
        .write(move |tx| {
            // 3a. Snapshots waiting on a fallback move first.
            let mut queue = queue_moves(tx, &views_c, now)?;
            let pending = pending_jobs(tx.conn)?;
            if pending.is_empty() {
                return Ok((0, 0, queue, Vec::new()));
            }
            let (due, dests) = planner_input(tx.conn, &pending, &views_c, &sizes)?;
            let w = Weights::default();
            let mut started = 0;
            let fallbacks = fallbacks_of(tx.conn, &pending)?;
            // Jobs with a fallback do not start on an online destination
            // whose last attempt found it unreachable: they use the fallback.
            let mut staging: Vec<(String, String)> = Vec::new();

            // 3. Destinations available right now.
            let now_dests: Vec<choose::Destination> = dests.iter().filter(|d| d.available_now).cloned().collect();
            let mut p_now = choose::plan(&due, &now_dests, &w);
            for c in &mut p_now.choices {
                let unreachable = c.class == Class::Online
                    && dests.iter().any(|d| d.id == c.destination && d.health == Health::Warning);
                if unreachable {
                    c.jobs.retain(|j| {
                        let stage = fallbacks.contains_key(j);
                        if stage {
                            staging.push((j.clone(), c.destination.clone()));
                        }
                        !stage
                    });
                }
            }
            for c in &p_now.choices {
                for jid in &c.jobs {
                    let job = store::job(tx.conn, jid)?.ok_or(HubError::NotFound)?;
                    let requested = job.destination_id.clone();
                    tx.conn.execute(
                        "UPDATE jobs SET destination_id = ?2, plan_reason = ?3 WHERE id = ?1",
                        params![jid, c.destination, c.reason],
                    )?;
                    store::apply_job(tx.conn, jid, JobEvent::DiskReady)?;
                    store::log(tx.conn, jid, "info", &format!("starting on {}", c.reason))?;
                    if let Some(r) = requested.filter(|r| r != &c.destination && job.state == JobState::WaitingForDisk) {
                        let other = crate::disks::catalog::get(tx.conn, &r)?.map(|d| d.display()).unwrap_or_default();
                        store::log(tx.conn, jid, "info", &format!("{other} was requested; {} is used instead", c.destination_name))?;
                    }
                    queue.push(jid.clone());
                    started += 1;
                }
            }
            // Requests whose jobs all started are satisfied.
            for r in plug_requests(tx.conn, true)? {
                let left: i64 = tx.conn.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE plug_request_id = ?1 AND state IN ('planned','waiting_for_disk')",
                    [&r.id], |x| x.get(0))?;
                if left == 0 {
                    tx.conn.execute("UPDATE plug_requests SET state = 'satisfied', closed_at = ?2 WHERE id = ?1",
                                    params![r.id, util::now_str()])?;
                }
            }

            // 4. The rest: keep standing requests, plan the others.
            let placed: HashSet<&String> = p_now.choices.iter().flat_map(|c| &c.jobs).collect();
            let mut rest: Vec<DueJob> = Vec::new();
            for d in due.iter().filter(|d| !placed.contains(&d.id)) {
                let job = store::job(tx.conn, &d.id)?.ok_or(HubError::NotFound)?;
                let keep = job.state == JobState::WaitingForDisk
                    && job.destination_id.as_ref().is_some_and(|dest| {
                        dests.iter().any(|x| &x.id == dest && x.in_service && x.health != Health::Failing)
                    });
                if !keep {
                    rest.push(d.clone());
                } else if fallbacks.contains_key(&d.id)
                    && let Some(dest) = &job.destination_id
                {
                    // Waiting already (e.g. the fallback was away): try it again.
                    staging.push((d.id.clone(), dest.clone()));
                }
            }
            // Only USB disks can be asked for; an online destination that is
            // unreachable now is simply not a candidate.
            let later: Vec<choose::Destination> = dests
                .iter()
                .filter(|d| !d.available_now && d.class == Class::Removable)
                .cloned()
                .collect();
            let mut p_later = choose::plan(&rest, &later, &w);
            // 4a. Jobs whose disk is not there go to their fallback if it
            // fits; the others wait for the disk as usual.
            for c in &p_later.choices {
                for j in &c.jobs {
                    if fallbacks.contains_key(j) {
                        staging.push((j.clone(), c.destination.clone()));
                    }
                }
            }
            let staged = stage(tx, &st, &due, &dests, &fallbacks, &staging)?;
            for c in &mut p_later.choices {
                c.jobs.retain(|j| !staged.contains(j));
            }
            p_later.choices.retain(|c| !c.jobs.is_empty());
            started += staged.len();
            queue.extend(staged);
            let mut requested = 0;
            for c in &p_later.choices {
                // A disk tool runs on it: it is plugged in, so no request;
                // the jobs start once the tool has finished.
                if let Some(what) = views_c
                    .iter()
                    .find(|v| v.destination.id == c.destination)
                    .and_then(|v| v.checking)
                {
                    let why = format!("waiting for {}: a {what} is running on it", c.destination_name);
                    for jid in &c.jobs {
                        let job = store::job(tx.conn, jid)?.ok_or(HubError::NotFound)?;
                        if job.plan_reason.as_deref() != Some(why.as_str()) {
                            tx.conn.execute(
                                "UPDATE jobs SET destination_id = ?2, plan_reason = ?3 WHERE id = ?1",
                                params![jid, c.destination, why],
                            )?;
                            store::log(tx.conn, jid, "info", &why)?;
                        }
                    }
                    continue;
                }
                let window_end = c
                    .jobs
                    .iter()
                    .filter_map(|j| store::job(tx.conn, j).ok().flatten()?.window_end)
                    .max()
                    .unwrap_or_else(util::now_str);
                let req = match open_request(tx.conn, &c.destination)? {
                    Some(r) => {
                        if window_end > r.window_end {
                            tx.conn.execute("UPDATE plug_requests SET window_end = ?2 WHERE id = ?1", params![r.id, window_end])?;
                        }
                        r.id
                    }
                    None => {
                        let (rem, _) = request_policy(tx.conn, &c.jobs)?;
                        let id = util::new_id();
                        let next = rem.nth(0).map(|m| (now + SignedDuration::from_mins(i64::from(m))).to_string());
                        tx.conn.execute(
                            "INSERT INTO plug_requests (id, destination_id, state, reason, created_at, window_end, next_reminder_at)
                             VALUES (?1, ?2, 'open', ?3, ?4, ?5, ?6)",
                            params![id, c.destination, c.reason, now.to_string(), window_end, next],
                        )?;
                        let what = describe_jobs(tx.conn, &c.jobs)?;
                        tx.emit(
                            NewEvent::new(
                                EventType::DiskRequested,
                                format!("Please plug in {}", c.destination_name),
                                format!(
                                    "{} is needed for {what} (about {}). Why this disk: {}. Plug it in before {}.",
                                    c.destination_name, human_size(c.estimated_bytes), c.reason, window_end
                                ),
                            )
                            .with_payload(serde_json::json!({ "destination_id": c.destination, "request_id": id, "jobs": c.jobs })),
                        )?;
                        requested += 1;
                        id
                    }
                };
                for jid in &c.jobs {
                    let job = store::job(tx.conn, jid)?.ok_or(HubError::NotFound)?;
                    tx.conn.execute(
                        "UPDATE jobs SET destination_id = ?2, plug_request_id = ?3, plan_reason = ?4 WHERE id = ?1",
                        params![jid, c.destination, req, c.reason],
                    )?;
                    if job.state == JobState::Planned {
                        store::apply_job(tx.conn, jid, JobEvent::WaitForDisk)?;
                        store::log(tx.conn, jid, "info", &format!("waiting for {}", c.reason))?;
                    }
                }
            }
            for u in &p_later.unplaced {
                let job = store::job(tx.conn, &u.job)?.ok_or(HubError::NotFound)?;
                let why = u.reasons.join("; ");
                if job.plan_reason.as_deref() != Some(why.as_str()) {
                    tx.conn.execute("UPDATE jobs SET plan_reason = ?2 WHERE id = ?1", params![u.job, why])?;
                    let (sname, src) = names(tx.conn, &job)?;
                    tx.emit(NewEvent::new(
                        EventType::JobUnplaceable,
                        format!("No destination for {src}"),
                        format!("Schedule {sname}: no destination can take this backup now: {why}."),
                    ).with_payload(serde_json::json!({ "job_id": u.job })))?;
                }
            }

            // "Wrong" disk: plugged in, ready, but nothing for it while
            // another disk is requested.
            let mut not_requested = Vec::new();
            let open = plug_requests(tx.conn, true)?;
            for d in dests.iter().filter(|d| d.class == Class::Removable && d.available_now) {
                let got = p_now.choices.iter().any(|c| c.destination == d.id);
                let wanted: Vec<&PlugRequest> = open.iter().filter(|r| r.destination_id != d.id).collect();
                if !got && !wanted.is_empty() {
                    not_requested.push((d.id.clone(), d.name.clone(), wanted.iter().map(|r| r.reason.clone()).collect::<Vec<_>>()));
                }
            }
            Ok((started, requested, queue, not_requested))
        })
        .await?;
    rep.started = started;
    rep.requested = requested;
    for j in queue {
        state.backups.enqueue(j);
    }
    for (id, name, wanted) in not_requested {
        let since = attached
            .iter()
            .find(|a| a.status.disk_id() == Some(id.as_str()))
            .map(|a| a.since.clone())
            .unwrap_or_default();
        if state.scheduler.first_time(format!("{id}:{since}")) {
            let body = format!(
                "{name} was plugged in, but none of the waiting backups can use it. Requested: {}.",
                wanted.join(" / ")
            );
            let _ = state
                .write(move |tx| {
                    tx.emit(
                        NewEvent::new(
                            EventType::DiskNotRequested,
                            format!("{name} is not the requested disk"),
                            body,
                        )
                        .with_payload(serde_json::json!({ "destination_id": id })),
                    )?;
                    Ok(())
                })
                .await;
        }
    }

    // 5. Reminders and escalation.
    rep.reminders = state
        .write(move |tx| {
            let mut sent = 0;
            for r in plug_requests(tx.conn, true)? {
                let created = ts(&r.created_at).unwrap_or(now);
                let name = crate::disks::catalog::get(tx.conn, &r.destination_id)?.map(|d| d.display()).unwrap_or_default();
                let mut st = tx.conn.prepare("SELECT id FROM jobs WHERE plug_request_id = ?1 AND state = 'waiting_for_disk'")?;
                let jobs: Vec<String> = st.query_map([&r.id], |x| x.get(0))?.filter_map(Result::ok).collect();
                drop(st);
                let (rem, esc) = request_policy(tx.conn, &jobs)?;
                if r.next_reminder_at.as_deref().and_then(ts).is_some_and(|t| t <= now) {
                    let n = r.reminders_sent + 1;
                    let next = rem.nth(n).map(|m| (created + SignedDuration::from_mins(i64::from(m))).to_string());
                    tx.conn.execute(
                        "UPDATE plug_requests SET reminders_sent = ?2, next_reminder_at = ?3 WHERE id = ?1",
                        params![r.id, n, next],
                    )?;
                    tx.emit(
                        NewEvent::new(
                            EventType::DiskRequestReminder,
                            format!("Reminder: please plug in {name}"),
                            format!("{name} is still needed ({}). Plug it in before {}.", r.reason, r.window_end),
                        )
                        .with_payload(serde_json::json!({ "destination_id": r.destination_id, "request_id": r.id })),
                    )?;
                    sent += 1;
                }
                if r.escalated_at.is_none()
                    && let Some(h) = esc
                    && now >= created + SignedDuration::from_hours(i64::from(h))
                {
                    tx.conn.execute("UPDATE plug_requests SET escalated_at = ?2 WHERE id = ?1", params![r.id, now.to_string()])?;
                    tx.emit(
                        NewEvent::new(
                            EventType::DiskRequestEscalated,
                            format!("{name} has not been plugged in for {h} h"),
                            format!("{name} was requested at {} and is still missing ({}). The backup is missed at {}.",
                                    r.created_at, r.reason, r.window_end),
                        )
                        .with_payload(serde_json::json!({ "destination_id": r.destination_id, "request_id": r.id })),
                    )?;
                }
            }
            Ok(sent)
        })
        .await?;
    // 6. Restore drills that are due, on copies that can be read now
    //    (shelf disks: while plugged in). Off unless a job turns them on.
    let due = state.db.call(|c| Ok(crate::backup::drill::due(c)?)).await?;
    if !due.is_empty() {
        let ready: Vec<String> = crate::destinations::list(state)
            .await?
            .into_iter()
            .filter(|v| v.available)
            .map(|v| v.destination.id)
            .collect();
        for (sid, rid, did) in due.into_iter().filter(|(_, _, d)| ready.contains(d)) {
            let j = state
                .write(move |tx| {
                    Ok(store::insert_job(
                        tx.conn,
                        JobKind::Drill,
                        "schedule (restore drill)",
                        &store::NewJob {
                            source_id: Some(&sid),
                            destination_id: Some(&did),
                            repo_id: Some(&rid),
                            ..Default::default()
                        },
                    )?)
                })
                .await?;
            state.backups.enqueue(j.id);
        }
    }
    Ok(rep)
}

fn missed_event(schedule: &str, source: &str, why: &str) -> NewEvent {
    NewEvent::new(
        EventType::JobMissed,
        format!("Backup of {source} missed"),
        format!("Schedule {schedule}: the backup did not run because {why}."),
    )
}

fn names(c: &Connection, j: &JobRow) -> HubResult<(String, String)> {
    let s = match &j.schedule_id {
        Some(id) => schedule(c, id)?.map(|s| s.name).unwrap_or_default(),
        None => String::new(),
    };
    let src = match &j.source_id {
        Some(id) => store::source(c, id)?.map(|s| s.name).unwrap_or_default(),
        None => String::new(),
    };
    Ok((s, src))
}

fn describe_jobs(c: &Connection, ids: &[String]) -> HubResult<String> {
    let mut names = Vec::new();
    for id in ids {
        if let Some(j) = store::job(c, id)? {
            names.push(self::names(c, &j)?.1);
        }
    }
    Ok(format!("the backup of {}", names.join(", ")))
}

/// Reminders and escalation for a request: the tightest of its jobs'
/// schedules.
fn request_policy(c: &Connection, jobs: &[String]) -> HubResult<(Reminders, Option<u32>)> {
    let mut best: Option<Reminders> = None;
    let mut esc: Option<u32> = None;
    for id in jobs {
        let Some(sid) = store::job(c, id)?.and_then(|j| j.schedule_id) else {
            continue;
        };
        let Some(s) = schedule(c, &sid)? else {
            continue;
        };
        let r = Reminders::parse(&s.reminders).unwrap_or_else(|_| Reminders::none());
        if best
            .as_ref()
            .is_none_or(|b| r.nth(0).unwrap_or(u32::MAX) < b.nth(0).unwrap_or(u32::MAX))
        {
            best = Some(r);
        }
        if let Some(h) = s.escalate_after_hours {
            esc = Some(esc.map_or(h, |e| e.min(h)));
        }
    }
    Ok((best.unwrap_or_else(Reminders::none), esc))
}

/// Open requests without waiting jobs are closed (missed if their window
/// ended).
fn close_empty_requests(tx: &crate::state::Tx<'_>, now: Timestamp) -> HubResult<()> {
    for r in plug_requests(tx.conn, true)? {
        // A linked hub's request stays open until it is done or its window
        // ends ([`crate::peers::serve::plug_done`]).
        let for_peer: Option<String> = tx.conn.query_row(
            "SELECT origin_peer_id FROM plug_requests WHERE id = ?1",
            [&r.id],
            |x| x.get(0),
        )?;
        if for_peer.is_some() && ts(&r.window_end).is_none_or(|w| w > now) {
            continue;
        }
        let left: i64 = tx.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE plug_request_id = ?1 AND state IN ('planned','waiting_for_disk')",
            [&r.id],
            |x| x.get(0),
        )?;
        if left == 0 {
            let st = if ts(&r.window_end).is_some_and(|w| w <= now) {
                "missed"
            } else {
                "cancelled"
            };
            tx.conn.execute(
                "UPDATE plug_requests SET state = ?2, closed_at = ?3 WHERE id = ?1",
                params![r.id, st, util::now_str()],
            )?;
        }
    }
    Ok(())
}

/// Pending job id -> its schedule's fallback.
fn fallbacks_of(c: &Connection, pending: &[JobRow]) -> HubResult<HashMap<String, String>> {
    let mut out = HashMap::new();
    for j in pending {
        if let Some(fb) = j
            .schedule_id
            .as_deref()
            .map(|sid| schedule(c, sid))
            .transpose()?
            .flatten()
            .and_then(|s| s.fallback_id)
        {
            out.insert(j.id.clone(), fb);
        }
    }
    Ok(out)
}

/// Send `(job, meant-for destination)` pairs to their fallbacks when the
/// fallback is there and the backup fits (a full backup unless the
/// fallback already holds snapshots of the source). Returns the jobs that
/// are now ready.
fn stage(
    tx: &mut crate::state::Tx<'_>,
    state: &AppState,
    due: &[DueJob],
    dests: &[choose::Destination],
    fallbacks: &HashMap<String, String>,
    staging: &[(String, String)],
) -> HubResult<Vec<String>> {
    let mut ready = Vec::new();
    let mut planned: HashMap<&str, u64> = HashMap::new();
    for (jid, meant) in staging {
        let (Some(fb_id), Some(d)) = (fallbacks.get(jid), due.iter().find(|d| &d.id == jid)) else {
            continue;
        };
        let meant_name = dests
            .iter()
            .find(|x| &x.id == meant)
            .map_or_else(|| meant.clone(), |x| x.name.clone());
        let fb = dests.iter().find(|x| &x.id == fb_id);
        let fb_name = fb.map_or_else(|| fb_id.clone(), |x| x.name.clone());
        // Full unless the fallback still holds this source's last backups.
        let snaps = store::snapshots(
            tx.conn,
            &store::SnapshotFilter {
                source_id: Some(d.source_id.clone()),
                ..Default::default()
            },
        )?;
        let waiting = snaps
            .iter()
            .any(|s| s.move_to.is_some() && &s.destination_id == fb_id);
        let needed = if waiting {
            let history: Vec<u64> = snaps
                .iter()
                .rev()
                .filter_map(|s| s.data_added_packed)
                .collect();
            choose::estimate_needed(&history, None, false, MIN_ESTIMATE)
        } else {
            d.default_needed
        };
        let used = planned.get(fb_id.as_str()).copied().unwrap_or(0);
        let problem = match fb {
            None => Some("the fallback storage no longer exists".to_string()),
            Some(f) if !f.in_service || !f.available_now || f.health == Health::Failing => {
                Some(format!("{fb_name} is not available"))
            }
            Some(f) => match f.free_bytes {
                Some(free) if needed + used + state.cfg.backup.fallback_reserve() > free => {
                    Some(format!(
                        "the backup needs about {} ({}) and {fb_name} has {} free",
                        human_size(needed),
                        if waiting {
                            "changes since the last fallback backup"
                        } else {
                            "a full backup"
                        },
                        human_size(free.saturating_sub(used))
                    ))
                }
                _ => None,
            },
        };
        let job = store::job(tx.conn, jid)?.ok_or(HubError::NotFound)?;
        let (sname, src) = names(tx.conn, &job)?;
        if let Some(why) = problem {
            if state.scheduler.first_time(format!("fallback:{jid}")) {
                store::log(
                    tx.conn,
                    jid,
                    "warning",
                    &format!("fallback not used: {why}"),
                )?;
                tx.emit(
                    NewEvent::new(
                        EventType::FallbackSkipped,
                        format!("Backup of {src} waits for {meant_name}"),
                        format!(
                            "Schedule {sname}: {meant_name} is not connected and the fallback cannot take this backup: {why}. \
                             It runs when {meant_name} is connected."
                        ),
                    )
                    .with_payload(serde_json::json!({ "job_id": jid, "fallback_id": fb_id, "destination_id": meant })),
                )?;
            }
            continue;
        }
        *planned.entry(fb_id.as_str()).or_default() += needed;
        let reason =
            format!("fallback: {meant_name} is not connected; the backup moves there later");
        tx.conn.execute(
            "UPDATE jobs SET destination_id = ?2, move_to = ?3, plan_reason = ?4, plug_request_id = NULL WHERE id = ?1",
            params![jid, fb_id, meant, reason],
        )?;
        store::apply_job(tx.conn, jid, JobEvent::DiskReady)?;
        store::log(
            tx.conn,
            jid,
            "info",
            &format!(
                "{meant_name} is not connected: backing up to the fallback {fb_name} (about {}); it moves to {meant_name} when that is connected",
                human_size(needed)
            ),
        )?;
        tx.emit(
            NewEvent::new(
                EventType::FallbackUsed,
                format!("Backup of {src} goes to {fb_name}"),
                format!("Schedule {sname}: {meant_name} is not connected, so this backup goes to the fallback {fb_name}. \
                         It moves to {meant_name} the next time it is connected."),
            )
            .with_payload(serde_json::json!({ "job_id": jid, "fallback_id": fb_id, "destination_id": meant })),
        )?;
        ready.push(jid.clone());
    }
    Ok(ready)
}

/// A move job for every destination that is there now and has snapshots
/// waiting for it. A move that failed is not retried in the same plug-in
/// session (USB) or within an hour (online).
fn queue_moves(
    tx: &crate::state::Tx<'_>,
    views: &[DestinationView],
    now: Timestamp,
) -> HubResult<Vec<String>> {
    let mut out = Vec::new();
    for dest in store::move_targets(tx.conn)? {
        let Some(v) = views.iter().find(|v| v.destination.id == dest) else {
            continue;
        };
        let d = &v.destination;
        if !v.available || destinations::check_usable(d).is_err() || d.health == "failing" {
            continue;
        }
        let since = if d.is_online() {
            (now - SignedDuration::from_hours(1)).to_string()
        } else {
            d.last_plugged_at.clone().unwrap_or_default()
        };
        let blocked: i64 = tx.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind = 'move' AND destination_id = ?1
               AND (state NOT IN ('succeeded', 'failed', 'cancelled', 'missed', 'partial')
                    OR (state = 'failed' AND finished_at >= ?2))",
            params![dest, since],
            |r| r.get(0),
        )?;
        if blocked > 0 {
            continue;
        }
        let j = store::insert_job(
            tx.conn,
            JobKind::Move,
            "system",
            &store::NewJob {
                destination_id: Some(&dest),
                ..Default::default()
            },
        )?;
        store::log(
            tx.conn,
            &j.id,
            "info",
            &format!(
                "{} is connected: moving the snapshots waiting for it",
                d.display()
            ),
        )?;
        out.push(j.id);
    }
    Ok(out)
}

/// Turn pending jobs and destinations into planner input.
fn planner_input(
    c: &Connection,
    pending: &[JobRow],
    views: &[DestinationView],
    first_sizes: &HashMap<String, u64>,
) -> HubResult<(Vec<DueJob>, Vec<choose::Destination>)> {
    let now = util::now();
    let dests: Vec<choose::Destination> = views
        .iter()
        .map(|v| {
            let d = &v.destination;
            let idle_days = d
                .last_plugged_at
                .as_deref()
                .or(d.registered_at.as_deref())
                .and_then(util::parse_rfc3339)
                .map(|t| u32::try_from((now - t).whole_days().max(0)).unwrap_or(u32::MAX));
            let reclaimable = store::reclaimable_estimate(c, &d.id).unwrap_or(0);
            choose::Destination {
                id: d.id.clone(),
                name: d.display(),
                class: if d.is_online() {
                    Class::Online
                } else {
                    Class::Removable
                },
                in_service: d.enabled
                    && !matches!(
                        d.state,
                        mb_core::disk::DiskState::Quarantine
                            | mb_core::disk::DiskState::Retired
                            | mb_core::disk::DiskState::Lost
                    ),
                health: match d.health.as_str() {
                    "ok" => Health::Ok,
                    "warning" => Health::Warning,
                    "failing" => Health::Failing,
                    _ => Health::Unknown,
                },
                available_now: v.available,
                free_bytes: d.free_bytes_last,
                reclaimable_bytes: reclaimable,
                idle_days,
            }
        })
        .collect();
    let removable: Vec<String> = dests
        .iter()
        .filter(|d| d.class == Class::Removable)
        .map(|d| d.id.clone())
        .collect();

    let mut due = Vec::new();
    for j in pending {
        let (Some(sid), Some(src_id)) = (&j.schedule_id, &j.source_id) else {
            continue;
        };
        let Some(s) = schedule(c, sid)? else { continue };
        let Some(src) = store::source(c, src_id)? else {
            continue;
        };
        let targets = match &s.targets {
            Targets::Any(AnyClass::Removable) => removable.clone(),
            Targets::Destinations(ids) => ids.clone(),
        };
        let snaps = store::snapshots(
            c,
            &store::SnapshotFilter {
                source_id: Some(src.id.clone()),
                ..Default::default()
            },
        )?;
        let history: Vec<u64> = snaps
            .iter()
            .rev()
            .filter_map(|s| s.data_added_packed)
            .collect();
        let full = snaps
            .iter()
            .find_map(|s| s.total_bytes)
            .or_else(|| first_sizes.get(&src.id).copied());
        let repos = store::repos_of_source(c, &src.id)?;
        let mut needed = BTreeMap::new();
        for t in &targets {
            let first = !repos.iter().any(|r| &r.destination_id == t);
            needed.insert(
                t.clone(),
                choose::estimate_needed(&history, full, first, MIN_ESTIMATE),
            );
        }
        let newest = snaps.iter().find(|s| s.status == "present");
        due.push(DueJob {
            id: j.id.clone(),
            source_id: src.id.clone(),
            source_name: src.name.clone(),
            targets,
            default_needed: choose::estimate_needed(&history, full, true, MIN_ESTIMATE),
            needed,
            last_destination: newest.map(|s| s.destination_id.clone()),
            has_latest: newest
                .map(|s| vec![s.destination_id.clone()])
                .unwrap_or_default(),
        });
    }
    Ok((due, dests))
}

// ------------------------------------------------- dry run and forecast

#[derive(Debug, Clone, Serialize)]
pub struct DryRun {
    pub at: String,
    pub jobs: Vec<DryJob>,
    pub plan: Plan,
}

#[derive(Debug, Clone, Serialize)]
pub struct DryJob {
    pub id: String,
    pub schedule: String,
    pub source: String,
    pub due_at: String,
    pub pending: bool,
}

/// What the planner would do at `at` (default: now): waiting jobs plus
/// every schedule due by then. Changes nothing.
pub async fn dry_run(state: &Arc<AppState>, at: Option<Timestamp>) -> HubResult<DryRun> {
    let at = at.unwrap_or_else(now_ts);
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;
    let views = destinations::list(state).await?;
    let sizes = state.scheduler.first_sizes(state).await?;
    state
        .db
        .call(move |c| {
            let mut jobs = pending_jobs(c)?;
            let mut list: Vec<DryJob> = Vec::new();
            for j in &jobs {
                let (s, src) = names(c, j)?;
                list.push(DryJob {
                    id: j.id.clone(),
                    schedule: s,
                    source: src,
                    due_at: j.due_at.clone().unwrap_or_default(),
                    pending: true,
                });
            }
            for s in schedules(c)?.into_iter().filter(|s| s.enabled) {
                if jobs
                    .iter()
                    .any(|j| j.schedule_id.as_deref() == Some(s.id.as_str()))
                {
                    continue;
                }
                let Ok(cron) = Cron::parse(&s.cron) else {
                    continue;
                };
                let from = s
                    .last_due_at
                    .as_deref()
                    .and_then(ts)
                    .unwrap_or_else(now_ts)
                    .max(now_ts());
                let Some(next) = cron.next_after(from, &tz).filter(|n| *n <= at) else {
                    continue;
                };
                let id = format!("dry-{}", s.id);
                let src = store::source(c, &s.source_id)?
                    .map(|x| x.name)
                    .unwrap_or_default();
                list.push(DryJob {
                    id: id.clone(),
                    schedule: s.name.clone(),
                    source: src,
                    due_at: next.to_string(),
                    pending: false,
                });
                jobs.push(JobRow {
                    id,
                    kind: JobKind::Backup,
                    state: JobState::Planned,
                    source_id: Some(s.source_id.clone()),
                    destination_id: None,
                    repo_id: None,
                    snapshot_id: None,
                    target: None,
                    requested_by: String::new(),
                    created_at: String::new(),
                    started_at: None,
                    finished_at: None,
                    restic_version: None,
                    result: serde_json::Value::Null,
                    error: None,
                    schedule_id: Some(s.id.clone()),
                    due_at: Some(next.to_string()),
                    window_end: None,
                    plug_request_id: None,
                    eject_after: s.eject_after,
                    plan_reason: None,
                    move_to: None,
                    include: Vec::new(),
                    dismissed_at: None,
                    dismissed_by: None,
                    dismiss_note: None,
                });
            }
            let (due, dests) = planner_input(c, &jobs, &views, &sizes)?;
            Ok(DryRun {
                at: at.to_string(),
                jobs: list,
                plan: choose::plan(&due, &dests, &Weights::default()),
            })
        })
        .await
}

#[derive(Debug, Clone, Serialize)]
pub struct Forecast {
    pub destination_id: String,
    pub name: String,
    pub free_bytes: Option<u64>,
    pub reclaimable_bytes: u64,
    /// Expected growth from the schedules that can use it.
    pub bytes_per_day: u64,
    pub days_until_full: Option<u64>,
}

/// Capacity forecast v1: for each destination, the expected daily growth
/// from the schedules that can target it (runs in the next 30 days × the
/// estimated size per run, split evenly over a schedule's targets).
pub async fn forecast(state: &Arc<AppState>) -> HubResult<Vec<Forecast>> {
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;
    let views = destinations::list(state).await?;
    let sizes = state.scheduler.first_sizes(state).await?;
    state
        .db
        .call(move |c| {
            let now = now_ts();
            let removable: Vec<String> = views
                .iter()
                .filter(|v| !v.destination.is_online())
                .map(|v| v.destination.id.clone())
                .collect();
            let mut growth: BTreeMap<String, u64> = BTreeMap::new();
            for s in schedules(c)?.into_iter().filter(|s| s.enabled) {
                let Ok(cron) = Cron::parse(&s.cron) else {
                    continue;
                };
                let runs = cron
                    .upcoming(now, &tz, 10_000)
                    .into_iter()
                    .take_while(|t| *t <= now + SignedDuration::from_hours(24 * 30))
                    .count() as u64;
                let snaps = store::snapshots(
                    c,
                    &store::SnapshotFilter {
                        source_id: Some(s.source_id.clone()),
                        ..Default::default()
                    },
                )?;
                let history: Vec<u64> = snaps
                    .iter()
                    .rev()
                    .filter_map(|x| x.data_added_packed)
                    .collect();
                let per_run = choose::estimate_needed(
                    &history,
                    snaps
                        .iter()
                        .find_map(|x| x.total_bytes)
                        .or_else(|| sizes.get(&s.source_id).copied()),
                    false,
                    MIN_ESTIMATE,
                );
                let targets = match &s.targets {
                    Targets::Any(_) => removable.clone(),
                    Targets::Destinations(ids) => ids.clone(),
                };
                if targets.is_empty() {
                    continue;
                }
                let per_day = per_run * runs / 30 / targets.len() as u64;
                for t in targets {
                    *growth.entry(t).or_default() += per_day;
                }
            }
            Ok(views
                .iter()
                .map(|v| {
                    let d = &v.destination;
                    let g = growth.get(&d.id).copied().unwrap_or(0);
                    let recl = store::reclaimable_estimate(c, &d.id).unwrap_or(0);
                    Forecast {
                        destination_id: d.id.clone(),
                        name: d.display(),
                        free_bytes: d.free_bytes_last,
                        reclaimable_bytes: recl,
                        bytes_per_day: g,
                        days_until_full: d
                            .free_bytes_last
                            .and_then(|f| choose::days_until_full(f, recl, g)),
                    }
                })
                .collect())
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_size_counts_files_not_symlinks() {
        let d = std::env::temp_dir().join(format!("mb-tree-{}", util::new_id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a"), [0u8; 10]).unwrap();
        std::fs::write(d.join("sub/b"), [0u8; 5]).unwrap();
        std::os::unix::fs::symlink(d.join("a"), d.join("link")).unwrap();
        assert_eq!(tree_size(&[d.clone(), d.join("missing")], SIZE_BUDGET), 15);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
