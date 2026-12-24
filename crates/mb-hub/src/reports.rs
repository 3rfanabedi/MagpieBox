//! Phase 8 reports (`GET /api/v1/reports`): capacity per destination
//! (growth from its space history, else from the schedules' estimate),
//! recovery point and time per backup job, and disk ageing. The decisions
//! are in `mb_planner::reports` (pure); this gathers the facts.

use std::{collections::HashMap, sync::Arc};

use jiff::{SignedDuration, Timestamp};
use mb_core::auth::Permission;
use mb_planner::{
    cron::Cron,
    reports::{self, Ageing, PointState, Reading},
};
use rusqlite::{Connection, params};
use serde::Serialize;
use time::{Duration, OffsetDateTime};

use crate::{
    destinations,
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    util,
};

#[derive(Debug, Clone, Serialize)]
pub struct Capacity {
    pub destination_id: String,
    pub name: String,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub bytes_per_day: Option<u64>,
    pub days_left: Option<u64>,
    /// `history` (measured) or `schedules` (estimated from what is planned).
    pub basis: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Recovery {
    pub job_id: String,
    pub job: String,
    /// The newest snapshot on a copy that can be used.
    pub newest: Option<String>,
    pub point: PointState,
    /// What the schedules promise: the longest gap between runs plus the
    /// window, in hours.
    pub promised_hours: Option<i64>,
    pub size_bytes: Option<u64>,
    /// Estimated seconds to read it back, from measured restores here.
    pub restore_seconds: Option<u64>,
    /// Where that copy is, and whether it must be plugged in first.
    pub copy: Option<String>,
    pub needs_plug_in: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskAge {
    pub destination_id: String,
    pub name: String,
    pub serial: Option<String>,
    pub in_use_since: Option<String>,
    pub power_on_hours: Option<u64>,
    pub reallocated: Option<u64>,
    pub pending: Option<u64>,
    #[serde(flatten)]
    pub advice: Ageing,
}

#[derive(Debug, Clone, Serialize)]
pub struct Reports {
    pub capacity: Vec<Capacity>,
    pub recovery: Vec<Recovery>,
    pub disks: Vec<DiskAge>,
}

fn parse(t: &str) -> Option<OffsetDateTime> {
    util::parse_rfc3339(t)
}

fn samples(c: &Connection, id: &str) -> rusqlite::Result<Vec<(OffsetDateTime, u64)>> {
    let mut st = c.prepare(
        "SELECT at, total_bytes - free_bytes FROM destination_space WHERE destination_id = ?1 ORDER BY at",
    )?;
    let rows = st.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut out = Vec::new();
    for r in rows {
        let (t, used) = r?;
        if let Some(t) = parse(&t) {
            out.push((t, u64::try_from(used).unwrap_or(0)));
        }
    }
    Ok(out)
}

/// Bytes per second read back from each destination, from the last
/// restores and drills there that moved at least 10 MB.
fn rates(c: &Connection) -> rusqlite::Result<HashMap<String, f64>> {
    let mut st = c.prepare(
        "SELECT destination_id, started_at, finished_at, result FROM jobs
         WHERE kind IN ('restore', 'drill') AND state = 'succeeded' AND destination_id IS NOT NULL
         ORDER BY finished_at DESC LIMIT 200",
    )?;
    let mut by: HashMap<String, Vec<f64>> = HashMap::new();
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    for r in rows {
        let (d, s, f, res) = r?;
        let (Some(s), Some(f)) = (s.as_deref().and_then(parse), f.as_deref().and_then(parse))
        else {
            continue;
        };
        let v: serde_json::Value = res
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default();
        let bytes = v["bytes_restored"]
            .as_u64()
            .or_else(|| v["bytes"].as_u64())
            .unwrap_or(0);
        let secs = (f - s).as_seconds_f64();
        if bytes >= 10_000_000 && secs >= 1.0 {
            let e = by.entry(d).or_default();
            if e.len() < 10 {
                e.push(bytes as f64 / secs);
            }
        }
    }
    Ok(by
        .into_iter()
        .map(|(d, v)| (d.clone(), v.iter().sum::<f64>() / v.len() as f64))
        .collect())
}

/// The longest gap between runs of `cron` in the next 14 days.
fn interval(cron: &str, tz: &jiff::tz::TimeZone) -> Option<Duration> {
    let c = Cron::parse(cron).ok()?;
    let mut t = Timestamp::now();
    let end = t + SignedDuration::from_hours(24 * 14);
    let mut prev: Option<Timestamp> = None;
    let mut longest = SignedDuration::ZERO;
    for _ in 0..2000 {
        let n = c.next_after(t, tz)?;
        if n > end {
            break;
        }
        if let Some(p) = prev {
            longest = longest.max(n.duration_since(p));
        }
        prev = Some(n);
        t = n;
    }
    (longest > SignedDuration::ZERO).then(|| Duration::seconds(longest.as_secs()))
}

fn smart_readings(
    c: &Connection,
    id: &str,
) -> rusqlite::Result<(Option<Reading>, Option<Reading>)> {
    let mut st = c.prepare(
        "SELECT json FROM disk_events WHERE disk_id = ?1 AND kind = 'smart' ORDER BY id",
    )?;
    let all: Vec<Reading> = st
        .query_map([id], |r| r.get::<_, String>(0))?
        .filter_map(Result::ok)
        .filter_map(|j| serde_json::from_str::<serde_json::Value>(&j).ok())
        .map(|v| Reading {
            power_on_hours: v["power_on_hours"].as_u64(),
            reallocated: v["reallocated_sectors"].as_u64(),
            pending: v["pending_sectors"].as_u64(),
        })
        .collect();
    Ok((all.first().copied(), all.last().copied()))
}

pub async fn get(state: &Arc<AppState>, caller: &Caller) -> HubResult<Reports> {
    caller.require(Permission::Read)?;
    build(state).await
}

/// The reports without a permission check (`/metrics` has its own).
pub async fn build(state: &Arc<AppState>) -> HubResult<Reports> {
    let views = destinations::list(state).await?;
    let v1: HashMap<String, u64> = crate::scheduler::forecast(state)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.destination_id, f.bytes_per_day))
        .collect();
    let attached: Vec<String> = state
        .disks
        .attached()
        .await
        .iter()
        .filter_map(|a| a.status.disk_id().map(str::to_string))
        .collect();
    let tz = state.cfg.site.time_zone().map_err(HubError::Internal)?;
    state
        .db
        .call(move |c| {
            let now = util::now();
            let mut capacity = Vec::new();
            for v in &views {
                let d = &v.destination;
                if d.state == mb_core::disk::DiskState::Retired || !d.enabled {
                    continue;
                }
                let hist = reports::growth_per_day(&samples(c, &d.id)?, now, Duration::days(90));
                let (per_day, basis) = match hist {
                    Some(g) => (Some(g.max(0.0)), "history"),
                    None => (v1.get(&d.id).map(|b| *b as f64), "schedules"),
                };
                capacity.push(Capacity {
                    destination_id: d.id.clone(),
                    name: d.display(),
                    free_bytes: d.free_bytes_last,
                    total_bytes: d.total_bytes_last,
                    bytes_per_day: per_day.map(|g| g.round() as u64),
                    days_left: match (d.free_bytes_last, per_day) {
                        (Some(f), Some(g)) => reports::days_left(f, g),
                        _ => None,
                    },
                    basis,
                });
            }
            let rate = rates(c)?;
            let scheds = crate::scheduler::schedules(c)?;
            let mut recovery = Vec::new();
            for s in crate::backup::store::sources(c)? {
                // The newest present snapshot on a usable destination.
                let newest: Option<(String, String, String, String, Option<i64>)> = c
                    .query_row(
                        "SELECT s.time, d.id, d.name, d.class, s.total_bytes FROM snapshots s
                           JOIN repositories r ON r.id = s.repo_id JOIN destinations d ON d.id = r.destination_id
                         WHERE s.source_id = ?1 AND s.status = 'present' AND d.enabled = 1
                           AND d.state NOT IN ('retired', 'lost', 'quarantine')
                         ORDER BY s.time DESC LIMIT 1",
                        params![s.id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .ok();
                let mine: Vec<_> = scheds.iter().filter(|x| x.source_id == s.id && x.enabled).collect();
                let promised = mine
                    .iter()
                    .filter_map(|x| interval(&x.cron, &tz).map(|i| (i, x.window_hours)))
                    .min_by_key(|(i, _)| *i);
                let point = reports::recovery_point(
                    newest.as_ref().and_then(|n| parse(&n.0)),
                    promised.map(|p| p.0),
                    Duration::hours(i64::from(promised.map_or(0, |p| p.1))),
                    now,
                );
                let size = newest.as_ref().and_then(|n| n.4).and_then(|b| u64::try_from(b).ok());
                let restore_seconds = newest
                    .as_ref()
                    .and_then(|n| size.and_then(|b| reports::recovery_seconds(b, rate.get(&n.1).copied())));
                recovery.push(Recovery {
                    job_id: s.id.clone(),
                    job: s.name.clone(),
                    newest: newest.as_ref().map(|n| n.0.clone()),
                    point,
                    promised_hours: promised.map(|(i, w)| i.whole_hours() + i64::from(w)),
                    size_bytes: size,
                    restore_seconds,
                    copy: newest.as_ref().map(|n| n.2.clone()),
                    needs_plug_in: newest
                        .as_ref()
                        .is_some_and(|n| n.3 == "removable" && !attached.contains(&n.1)),
                });
            }
            let mut disks = Vec::new();
            for d in crate::disks::catalog::list(c)? {
                if d.registered_at.is_none() || d.state == mb_core::disk::DiskState::Retired {
                    continue;
                }
                let (first, last) = smart_readings(c, &d.id)?;
                let since = d.registered_at.as_deref().and_then(parse);
                disks.push(DiskAge {
                    destination_id: d.id.clone(),
                    name: d.display(),
                    serial: d.serial.clone(),
                    in_use_since: d.registered_at.clone(),
                    power_on_hours: last.and_then(|r| r.power_on_hours),
                    reallocated: last.and_then(|r| r.reallocated),
                    pending: last.and_then(|r| r.pending),
                    advice: reports::ageing(since, first, last, now),
                });
            }
            Ok(Reports {
                capacity,
                recovery,
                disks,
            })
        })
        .await
}
