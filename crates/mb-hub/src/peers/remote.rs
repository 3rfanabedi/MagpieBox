//! The requesting side's view of a linked hub's destinations (ADR-010):
//! each one this hub may use becomes a destination here (class `online`,
//! kind `peer`, named "site · disk"), so schedules, the planner, checks,
//! retention and restores treat it like any other storage. Its health says
//! whether it can be used now: `ok`, `unknown` (a USB disk there is not
//! plugged in) or `warning` (the link is stale or the share was withdrawn).
//!
//! When planned jobs need a USB disk at the other site, this hub asks that
//! hub to request it from its people, and says when it is done.

use std::sync::Arc;

use mb_proto::peer::{Inventory, RemoteDestination};
use rusqlite::{Connection, OptionalExtension, params};

use super::Peer;
use crate::{error::HubResult, state::AppState, storage::Spec, util};

fn key(peer_id: &str, destination_id: &str) -> String {
    format!("peer:{peer_id}/{destination_id}")
}

const ON_DISK: [&str; 4] = ["mounted", "writing", "verifying", "eject_pending"];

/// Usable now: an online destination there, or a USB disk plugged in.
fn ready(d: &RemoteDestination) -> bool {
    d.usable && (d.class == "online" || ON_DISK.contains(&d.state.as_str()))
}

/// Create or update the local rows for `p`'s destinations after a sync.
pub fn mirror(c: &Connection, site_id: &str, p: &Peer, inv: &Inventory) -> HubResult<()> {
    let _ = site_id;
    let now = util::now_str();
    let mut seen = Vec::new();
    for d in inv.destinations.iter().filter(|d| d.usable) {
        let k = key(&p.id, &d.id);
        seen.push(k.clone());
        let spec = Spec::Peer {
            peer_id: p.id.clone(),
            destination_id: d.id.clone(),
            site: inv.name.clone(),
            removable: d.class != "online",
        };
        let settings = serde_json::to_string(&spec).unwrap_or_default();
        let health = if ready(d) { "ok" } else { "unknown" };
        let detail = if ready(d) {
            None
        } else {
            Some(format!("not plugged in at {}", inv.name))
        };
        let size = d
            .size_bytes
            .and_then(|s| i64::try_from(s).ok())
            .unwrap_or(0);
        let free = d.free_bytes.and_then(|s| i64::try_from(s).ok());
        let mut existing: Option<String> = c
            .query_row(
                "SELECT id FROM destinations WHERE class = 'online' AND kind = 'peer' AND location = ?1",
                [&k],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_none() {
            // Paired again with the same site (e.g. after its key changed):
            // the destination of the old link is this one, with its
            // repositories and the schedules that target it (acceptance
            // run 2026-11-03: a second, suffixed destination appeared and
            // the old one stayed disabled).
            existing = c
                .query_row(
                    "SELECT d.id FROM destinations d
                     WHERE d.class = 'online' AND d.kind = 'peer' AND d.site_id = ?1
                       AND d.location LIKE 'peer:%/' || ?2
                       AND NOT EXISTS (SELECT 1 FROM peers p
                                       WHERE p.state = 'active' AND d.location = 'peer:' || p.id || '/' || ?2)
                     ORDER BY d.last_seen_at DESC LIMIT 1",
                    params![inv.site_id, d.id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = &existing {
                c.execute(
                    "UPDATE destinations SET location = ?2 WHERE id = ?1",
                    params![id, k],
                )?;
            }
        }
        match existing {
            Some(id) => {
                // Its name follows the other site's, unless another
                // destination here already has that name (names are unique).
                c.execute(
                    "UPDATE destinations SET
                     name = CASE WHEN EXISTS (SELECT 1 FROM destinations o WHERE o.name = ?2 AND o.id <> ?1)
                                 THEN name ELSE ?2 END,
                     size_bytes = ?3, health = ?4, health_detail = ?5,
                     free_bytes_last = ?6, last_plugged_at = ?7, last_seen_at = ?8, settings = ?9, enabled = 1,
                     state = CASE WHEN state = 'retired' THEN 'mounted' ELSE state END
                     WHERE id = ?1",
                    params![
                        id,
                        format!("{} · {}", inv.name, d.name),
                        size,
                        health,
                        detail,
                        free,
                        d.last_plugged_at,
                        now,
                        settings
                    ],
                )?;
            }
            None => {
                let id = util::new_id();
                let mut name = format!("{} · {}", inv.name, d.name);
                let taken: i64 = c.query_row(
                    "SELECT COUNT(*) FROM destinations WHERE name = ?1",
                    [&name],
                    |r| r.get(0),
                )?;
                if taken > 0 {
                    name = format!("{name} ({})", &d.id[..8.min(d.id.len())]);
                }
                c.execute(
                    "INSERT INTO destinations (id, name, size_bytes, state, health, health_detail, site_id,
                     first_seen_at, registered_at, last_seen_at, last_plugged_at, free_bytes_last, class, kind,
                     location, enabled, settings, use_from)
                     VALUES (?1, ?2, ?3, 'mounted', ?4, ?5, ?6, ?7, ?7, ?7, ?8, ?9, 'online', 'peer', ?10, 1, ?11, 0)",
                    params![
                        id,
                        name,
                        size,
                        health,
                        detail,
                        inv.site_id,
                        now,
                        d.last_plugged_at,
                        free,
                        k,
                        settings
                    ],
                )?;
                crate::disks::catalog::record(
                    c,
                    &id,
                    "created",
                    serde_json::json!({ "kind": "peer", "peer": p.name, "destination": d.name }),
                )?;
            }
        }
    }
    // No longer usable here: kept (its repositories and history), not used.
    let mut st = c.prepare(
        "SELECT id, location FROM destinations WHERE class = 'online' AND kind = 'peer' AND location LIKE ?1",
    )?;
    let rows: Vec<(String, String)> = st
        .query_map([format!("peer:{}/%", p.id)], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, loc) in rows {
        if !seen.contains(&loc) {
            c.execute(
                "UPDATE destinations SET enabled = 0, health = 'warning', health_detail = ?2 WHERE id = ?1",
                params![id, format!("{} no longer lets this hub use it", p.name)],
            )?;
        }
    }
    Ok(())
}

/// The link is stale or gone: its destinations cannot be used now.
pub fn unreachable(c: &Connection, p: &Peer, why: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET health = 'warning', health_detail = ?2
         WHERE class = 'online' AND kind = 'peer' AND location LIKE ?1 AND enabled = 1",
        params![format!("peer:{}/%", p.id), why],
    )?;
    Ok(())
}

pub fn removed(c: &Connection, p: &Peer) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET enabled = 0, health = 'warning', health_detail = ?2
         WHERE class = 'online' AND kind = 'peer' AND location LIKE ?1",
        params![
            format!("peer:{}/%", p.id),
            format!("the link with {} was removed", p.name)
        ],
    )?;
    Ok(())
}

/// What to tell `p` about its USB disks: requests for the ones planned
/// jobs wait for, "done" for the ones asked for before and no longer needed.
#[derive(Debug)]
pub struct Asks {
    pub request: Vec<(String, String, String)>,
    pub done: Vec<String>,
}

pub fn asks(c: &Connection, p: &Peer, asked: &[String]) -> HubResult<Asks> {
    let mut st = c.prepare(
        "SELECT id, settings, health FROM destinations WHERE class = 'online' AND kind = 'peer'
         AND location LIKE ?1 AND enabled = 1",
    )?;
    let rows: Vec<(String, String, String)> = st
        .query_map([format!("peer:{}/%", p.id)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut out = Asks {
        request: Vec::new(),
        done: Vec::new(),
    };
    for (id, settings, health) in rows {
        let Ok(Spec::Peer {
            destination_id,
            removable: true,
            ..
        }) = serde_json::from_str(&settings)
        else {
            continue;
        };
        // Pending jobs whose schedule names this destination, or that the
        // planner already assigned to it.
        let mut q = c.prepare(
            "SELECT j.window_end, s.name FROM jobs j LEFT JOIN schedules s ON s.id = j.schedule_id
             JOIN sources src ON src.id = j.source_id
             WHERE j.state IN ('planned', 'waiting_for_disk', 'ready', 'running', 'verifying')
               AND (j.destination_id = ?1 OR s.targets LIKE '%' || ?1 || '%')",
        )?;
        let pending: Vec<(Option<String>, Option<String>)> = q
            .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if !pending.is_empty() && health != "ok" {
            let end = pending
                .iter()
                .filter_map(|(w, _)| w.clone())
                .max()
                .unwrap_or_else(|| util::rfc3339(util::now() + time::Duration::hours(24)));
            let names: Vec<String> = pending.iter().filter_map(|(_, n)| n.clone()).collect();
            let why = if names.is_empty() {
                "a backup".to_string()
            } else {
                format!("backups of {}", names.join(", "))
            };
            out.request.push((destination_id, why, end));
        } else if pending.is_empty() && asked.contains(&destination_id) {
            out.done.push(destination_id);
        }
    }
    Ok(out)
}

/// Send the asks for `p` (best effort; repeated each sync round while
/// needed — the other hub keeps one open request per disk).
pub async fn send_asks(state: &Arc<AppState>, p: &Peer, client: &reqwest::Client, token: &str) {
    let asked: Vec<String> = state
        .peers_asked
        .lock()
        .map(|a| {
            a.iter()
                .filter(|(pid, _)| pid == &p.id)
                .map(|(_, d)| d.clone())
                .collect()
        })
        .unwrap_or_default();
    let pc = p.clone();
    let Ok(a) = state.db.call(move |c| asks(c, &pc, &asked)).await else {
        return;
    };
    for (dest, why, end) in a.request {
        let ask = super::serve::PlugAsk {
            destination_id: dest.clone(),
            reason: why,
            window_end: end,
            hops: 1,
        };
        let r: Result<super::serve::PlugAnswer, _> = super::post_json(
            client,
            &format!("{}/api/v1/peer/plug-request", p.url),
            Some(token),
            &ask,
        )
        .await;
        if r.is_ok()
            && let Ok(mut s) = state.peers_asked.lock()
        {
            s.insert((p.id.clone(), dest));
        }
    }
    for dest in a.done {
        let r: Result<serde_json::Value, _> = super::post_json(
            client,
            &format!("{}/api/v1/peer/plug-request/done", p.url),
            Some(token),
            &serde_json::json!({ "destination_id": dest }),
        )
        .await;
        if matches!(r, Ok(_) | Err(super::CallError::Other(_)))
            && let Ok(mut s) = state.peers_asked.lock()
        {
            s.remove(&(p.id.clone(), dest));
        }
    }
}
