//! What the hub's state is right now, in numbers: the one source for
//! `/metrics` (Prometheus and OpenMetrics), OTLP metrics and SNMP polls.
//! Read-only; a few small queries.

use std::{collections::BTreeMap, sync::Arc};

use rusqlite::Connection;
use serde::Serialize;

use crate::{error::HubResult, state::AppState, util};

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub version: String,
    pub site: String,
    pub uptime_seconds: u64,
    pub vault_unlocked: bool,
    pub restic_available: bool,
    /// 0 healthy, 1 degraded, 2 down: as the Overview shows it.
    pub health: u8,
    pub issues_error: u32,
    pub issues_warning: u32,
    pub jobs_running: u32,
    pub jobs_waiting_for_disk: u32,
    /// Backup runs that finished in the last 24 hours, by outcome.
    pub jobs_24h: BTreeMap<String, u32>,
    pub plug_requests_open: u32,
    pub deliveries: BTreeMap<String, i64>,
    pub events_total: i64,
    pub users: i64,
    pub agents_total: u32,
    pub agents_offline: u32,
    pub peers_active: u32,
    pub peers_stale: u32,
    /// Plugged-in USB disks waiting for a decision (new, not allowed,
    /// unreadable).
    pub disks_waiting: u32,
    pub sources: Vec<SourceStat>,
    pub destinations: Vec<DestinationStat>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceStat {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Unix seconds of the newest succeeded backup, any destination.
    pub last_success: Option<i64>,
    /// 1 when the newest finished run to every destination succeeded.
    pub last_ok: Option<bool>,
    pub snapshots: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DestinationStat {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub class: String,
    pub state: String,
    /// ok, warning, failing or unknown.
    pub health: String,
    /// Plugged in and ready, or online and enabled.
    pub available: bool,
    pub size_bytes: u64,
    pub free_bytes: Option<u64>,
    /// Unix seconds of the oldest last verification of its repositories.
    pub oldest_verify: Option<i64>,
}

impl SourceStat {
    pub fn health_value(&self) -> u8 {
        match self.last_ok {
            Some(true) => 0,
            Some(false) => 2,
            None => 1,
        }
    }
}

impl DestinationStat {
    pub fn health_value(&self) -> u8 {
        match self.health.as_str() {
            "ok" => 0,
            "failing" => 2,
            _ if self.state == "quarantine" => 2,
            "warning" => 1,
            _ => 1,
        }
    }
}

fn unix(t: &str) -> Option<i64> {
    util::parse_rfc3339(t).map(|t| t.unix_timestamp())
}

struct Db {
    sources: Vec<(String, String, bool)>,
    /// (source, destination, state, finished, dismissed)
    last: Vec<(String, String, String, Option<String>, bool)>,
    snaps: BTreeMap<String, i64>,
    verify: BTreeMap<String, String>,
    jobs_24h: BTreeMap<String, u32>,
    running: u32,
    waiting: u32,
    plugs: u32,
    deliveries: BTreeMap<String, i64>,
    events: i64,
    users: i64,
}

fn read_db(c: &Connection) -> rusqlite::Result<Db> {
    let mut st = c.prepare("SELECT id, name, enabled FROM sources ORDER BY name")?;
    let sources = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)))?
        .collect::<Result<_, _>>()?;
    // The newest finished backup per source and destination.
    let mut st = c.prepare(
        "SELECT source_id, destination_id, state, finished_at, dismissed_at IS NOT NULL FROM jobs j
         WHERE kind = 'backup' AND state IN ('succeeded', 'failed', 'partial', 'missed')
           AND finished_at = (SELECT MAX(finished_at) FROM jobs k WHERE k.kind = 'backup'
                AND k.source_id = j.source_id AND k.destination_id = j.destination_id
                AND k.state IN ('succeeded', 'failed', 'partial', 'missed'))",
    )?;
    let last = st
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut st = c.prepare(
        "SELECT source_id, COUNT(*) FROM snapshots WHERE status = 'present' GROUP BY source_id",
    )?;
    let snaps = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut st = c.prepare(
        "SELECT destination_id, MIN(COALESCE(last_verify_at, created_at)) FROM repositories
         GROUP BY destination_id",
    )?;
    let verify = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let since = util::rfc3339(util::now() - time::Duration::hours(24));
    let mut st = c.prepare(
        "SELECT state, COUNT(*) FROM jobs WHERE kind = 'backup' AND finished_at >= ?1
         AND state IN ('succeeded', 'failed', 'partial', 'missed') GROUP BY state",
    )?;
    let jobs_24h = st
        .query_map([since], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
    let running = count("SELECT COUNT(*) FROM jobs WHERE state IN ('running', 'verifying')")?;
    let waiting = count("SELECT COUNT(*) FROM jobs WHERE state = 'waiting_for_disk'")?;
    let plugs = count("SELECT COUNT(*) FROM plug_requests WHERE state = 'open'")?;
    let mut st = c.prepare("SELECT status, COUNT(*) FROM deliveries GROUP BY status")?;
    let deliveries = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let n = |v: i64| u32::try_from(v).unwrap_or(u32::MAX);
    Ok(Db {
        sources,
        last,
        snaps,
        verify,
        jobs_24h,
        running: n(running),
        waiting: n(waiting),
        plugs: n(plugs),
        deliveries,
        events: crate::events::max_seq(c)?,
        users: crate::users::count(c)?,
    })
}

pub async fn take(state: &Arc<AppState>) -> HubResult<Snapshot> {
    let db = state.db.call(|c| Ok(read_db(c)?)).await?;
    let dests = crate::destinations::list(state).await?;
    let agents = state
        .db
        .call(|c| Ok(crate::agents::list(c)?))
        .await?
        .into_iter()
        .filter(|a| a.revoked_at.is_none())
        .collect::<Vec<_>>();
    let peers = crate::peers::views(state).await?;
    let devices = state.disks.attached().await;
    let engine = state.backups.status();
    let vault_unlocked = matches!(state.vault.state()?, crate::vault::VaultState::Unlocked);

    let sources: Vec<SourceStat> = db
        .sources
        .iter()
        .map(|(id, name, enabled)| {
            let runs: Vec<_> = db.last.iter().filter(|l| &l.0 == id).collect();
            let last_ok = (!runs.is_empty()).then(|| runs.iter().all(|l| l.2 == "succeeded"));
            let last_success = runs
                .iter()
                .filter(|l| l.2 == "succeeded")
                .filter_map(|l| l.3.as_deref().and_then(unix))
                .max();
            SourceStat {
                id: id.clone(),
                name: name.clone(),
                enabled: *enabled,
                last_success,
                last_ok,
                snapshots: db.snaps.get(id).copied().unwrap_or(0),
            }
        })
        .collect();
    let destinations: Vec<DestinationStat> = dests
        .iter()
        .filter(|d| d.destination.state.as_str() != "retired")
        .map(|d| {
            let x = &d.destination;
            DestinationStat {
                id: x.id.clone(),
                name: x.display(),
                kind: x.kind.clone(),
                class: x.class.clone(),
                state: x.state.as_str().to_string(),
                health: x.health.clone(),
                available: d.available,
                size_bytes: x.total_bytes_last.unwrap_or(x.size_bytes),
                free_bytes: x.free_bytes_last,
                oldest_verify: db.verify.get(&x.id).and_then(|t| unix(t)),
            }
        })
        .collect();

    // The same checks as the Overview, from what the hub knows.
    let week = util::now() - time::Duration::days(7);
    let mut err = 0u32;
    let mut warn = 0u32;
    // A run someone dismissed no longer needs attention (the per-source
    // figures above still say how its last run went).
    for l in db.last.iter().filter(|l| !l.4) {
        let recent =
            l.3.as_deref()
                .and_then(util::parse_rfc3339)
                .is_some_and(|t| t > week);
        match l.2.as_str() {
            "failed" if recent => err += 1,
            "partial" | "missed" if recent => warn += 1,
            _ => {}
        }
    }
    for d in &destinations {
        if d.state == "quarantine" || d.health == "failing" {
            err += 1;
        } else if d.health == "warning" {
            warn += 1;
        }
    }
    let disks_waiting = devices
        .iter()
        .filter(|a| {
            matches!(
                a.status.name(),
                "new" | "not_allowed" | "error" | "hardware_changed"
            )
        })
        .count();
    let disks_waiting = u32::try_from(disks_waiting).unwrap_or(u32::MAX);
    warn += disks_waiting;
    let failed_deliveries = db.deliveries.get("failed").copied().unwrap_or(0)
        + db.deliveries.get("gave_up").copied().unwrap_or(0);
    if failed_deliveries > 0 {
        warn += 1;
    }
    let peers_active = peers.iter().filter(|p| p.peer.state == "active").count();
    let peers_stale = peers.iter().filter(|p| p.stale).count();
    warn += u32::try_from(peers_stale).unwrap_or(0);
    let health = if !vault_unlocked || !engine.available {
        2
    } else if err + warn > 0 {
        1
    } else {
        0
    };
    Ok(Snapshot {
        version: env!("CARGO_PKG_VERSION").to_string(),
        site: state.site_name(),
        uptime_seconds: state.started.elapsed().as_secs(),
        vault_unlocked,
        restic_available: engine.available,
        health,
        issues_error: err + u32::from(!vault_unlocked) + u32::from(!engine.available),
        issues_warning: warn,
        jobs_running: db.running,
        jobs_waiting_for_disk: db.waiting,
        jobs_24h: db.jobs_24h,
        plug_requests_open: db.plugs,
        deliveries: db.deliveries,
        events_total: db.events,
        users: db.users,
        agents_total: u32::try_from(agents.len()).unwrap_or(u32::MAX),
        agents_offline: u32::try_from(agents.iter().filter(|a| a.offline).count()).unwrap_or(0),
        peers_active: u32::try_from(peers_active).unwrap_or(0),
        peers_stale: u32::try_from(peers_stale).unwrap_or(0),
        disks_waiting,
        sources,
        destinations,
    })
}
