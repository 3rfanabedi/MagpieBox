//! The owner side of backups between hubs (ADR-010): a linked hub's restic
//! requests for one of this hub's destinations, `/api/v1/peer/repo/<dest>/…`.
//! Each peer gets its own folder there (`magpiebox/peers/<its site id>/`),
//! served by `rclone serve restic` while it is in use; it may write and
//! prune its own repositories and nothing else. Its quota, allowed hours
//! and the link's rules are checked on every request.
//!
//! Also the plug requests a peer sends for this hub's USB disks: this hub's
//! people are asked, as for its own jobs.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Instant};

use axum::{
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use mb_core::events::EventType;
use mb_proto::peer::LinkKind;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Peer, shares};
use crate::{
    destinations::{self, Located},
    disks::catalog,
    error::{HubError, HubResult},
    events::NewEvent,
    state::AppState,
    util,
};

/// A served folder is closed after this long without requests.
const IDLE: std::time::Duration = std::time::Duration::from_secs(600);

/// One peer's folder on one destination, being served.
pub struct Served {
    socket: PathBuf,
    dir: PathBuf,
    child: tokio::process::Child,
    at: Option<Located>,
    removable: bool,
    last_used: Instant,
}

impl std::fmt::Debug for Served {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

/// The folders being served, by (peer, destination).
pub type ServedMap = tokio::sync::Mutex<HashMap<(String, String), Served>>;

/// What `peer` may do with `destination_id` here: its quota and hours.
struct Allowed {
    quota: Option<u64>,
    hours: Option<String>,
}

async fn allowed(state: &Arc<AppState>, p: &Peer, destination_id: &str) -> HubResult<Allowed> {
    let (pid, did, org) = (
        p.id.clone(),
        destination_id.to_string(),
        p.kind() == LinkKind::Organisation,
    );
    state
        .db
        .call(move |c| {
            let d = catalog::get(c, &did)?.ok_or(HubError::NotFound)?;
            if d.state == mb_core::disk::DiskState::Retired || !d.enabled {
                return Err(HubError::Conflict(format!(
                    "{} is not in service",
                    d.display()
                )));
            }
            let s = shares(c, &pid)?
                .into_iter()
                .find(|s| s.destination_id == did);
            let ok = if org { s.is_none() } else { s.is_some() };
            if !ok {
                return Err(HubError::Forbidden);
            }
            Ok(Allowed {
                quota: s.as_ref().and_then(|s| s.quota_bytes),
                hours: s.and_then(|s| s.hours),
            })
        })
        .await
}

/// Inside "HH:MM-HH:MM" (which may wrap past midnight), in the hub's zone.
fn within(hours: &str, tz: &jiff::tz::TimeZone) -> bool {
    let Some((a, b)) = hours.split_once('-') else {
        return true;
    };
    let min = |t: &str| {
        t.split_once(':')
            .and_then(|(h, m)| Some(h.parse::<u32>().ok()? * 60 + m.parse::<u32>().ok()?))
    };
    let (Some(a), Some(b)) = (min(a), min(b)) else {
        return true;
    };
    let now = jiff::Timestamp::now().to_zoned(tz.clone());
    let n = u32::try_from(now.hour()).unwrap_or(0) * 60 + u32::try_from(now.minute()).unwrap_or(0);
    if a <= b {
        n >= a && n < b
    } else {
        n >= a || n < b
    }
}

fn usage(c: &rusqlite::Connection, peer_id: &str, dest: &str) -> rusqlite::Result<u64> {
    Ok(c.query_row(
        "SELECT bytes FROM peer_usage WHERE peer_id = ?1 AND destination_id = ?2",
        params![peer_id, dest],
        |r| r.get::<_, i64>(0),
    )
    .optional()?
    .map_or(0, |b| u64::try_from(b).unwrap_or(0)))
}

fn add_usage(
    c: &rusqlite::Connection,
    peer_id: &str,
    dest: &str,
    delta: i64,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO peer_usage (peer_id, destination_id, bytes) VALUES (?1, ?2, MAX(?3, 0))
         ON CONFLICT (peer_id, destination_id) DO UPDATE SET bytes = MAX(bytes + ?3, 0)",
        params![peer_id, dest, delta],
    )?;
    Ok(())
}

/// Bytes counted against a partner's quota before its upload is stored;
/// given back when the upload fails or the request is dropped.
struct Reservation {
    state: Arc<AppState>,
    peer_id: String,
    dest: String,
    bytes: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        let back = -i64::try_from(self.bytes).unwrap_or(i64::MAX);
        let (state, pid, did) = (
            self.state.clone(),
            std::mem::take(&mut self.peer_id),
            std::mem::take(&mut self.dest),
        );
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = state
                    .db
                    .call(move |c| Ok(add_usage(c, &pid, &did, back)?))
                    .await;
            });
        }
    }
}

/// The socket serving `p`'s folder on `dest`, started when needed.
async fn socket_for(state: &Arc<AppState>, p: &Peer, dest: &str) -> HubResult<PathBuf> {
    let key = (p.id.clone(), dest.to_string());
    let mut served = state.peers_served.lock().await;
    if let Some(s) = served.get_mut(&key) {
        if !s.removable || plugged_in(state, dest).await {
            s.last_used = Instant::now();
            return Ok(s.socket.clone());
        }
        // Unplugged while served: close it and answer as for a disk on the
        // shelf (acceptance run 2026-11-03: the folder stayed open on a
        // vanished disk and the linked hub's restic retried for 10 min).
        if let Some(s) = served.remove(&key) {
            close(state, dest, s).await;
        }
    }
    let did = dest.to_string();
    let d = state
        .db
        .call(move |c| catalog::get(c, &did)?.ok_or(HubError::NotFound))
        .await?;
    let removable = !d.is_online();
    let at = destinations::locate(state, &d.id, true)
        .await
        .map_err(|e| match e {
            HubError::Conflict(_) if removable => HubError::Conflict(format!(
                "{} is not plugged in at {}",
                d.display(),
                state.site_name()
            )),
            HubError::Conflict(m) => HubError::Conflict(format!("{}: {m}", d.display())),
            e => e,
        })?;
    if removable
        // Written from now on (not ejected meanwhile); shared with this
        // hub's own job on the same disk.
        && let Err(e) = destinations::begin_disk_write(state, &d.id, &at).await
    {
        at.close(state).await;
        tracing::info!(disk = %d.display(), error = %e, "disk not writable for a linked hub");
        return Err(HubError::Conflict(format!(
            "{} is not plugged in at {} (or not ready for writing there)",
            d.display(),
            state.site_name()
        )));
    }
    let opened = async {
        let (location, env, args) = at.access.join(&format!("magpiebox/peers/{}", p.site_id));
        if location.is_absolute() {
            std::fs::create_dir_all(&location).map_err(|e| HubError::Internal(e.into()))?;
        }
        let (remote, env) = crate::agents::relay::rclone_remote(&location, &env, &args)?;
        crate::agents::relay::serve_rclone(state, &remote, &env, false).await
    }
    .await;
    match opened {
        Ok((dir, socket, child)) => {
            served.insert(
                key,
                Served {
                    socket: socket.clone(),
                    dir,
                    child,
                    at: Some(at),
                    removable,
                    last_used: Instant::now(),
                },
            );
            Ok(socket)
        }
        Err(e) => {
            if removable {
                let _ = destinations::end_disk_write(state, &d.id, &at).await;
            }
            at.close(state).await;
            Err(e)
        }
    }
}

async fn close(state: &Arc<AppState>, dest: &str, mut s: Served) {
    let _ = s.child.start_kill();
    let _ = s.child.wait().await;
    let _ = std::fs::remove_dir_all(&s.dir);
    if let Some(at) = s.at.take() {
        if s.removable {
            let _ = destinations::end_disk_write(state, dest, &at).await;
        }
        at.close(state).await;
    }
}

/// A USB disk is still plugged in and mounted here.
async fn plugged_in(state: &AppState, dest: &str) -> bool {
    state.disks.find_by_disk(dest).await.is_some_and(|a| {
        a.mount_dir.is_some()
            || (a.folder.is_some() && matches!(a.status, crate::disks::AttachStatus::Ready { .. }))
    })
}

/// A linked hub that sent a request this recently is still backing up.
const IN_USE: std::time::Duration = std::time::Duration::from_secs(10);

/// Before this hub ejects `dest`: close the linked hubs' folders on it, or
/// refuse while one of them is backing up to it right now.
pub async fn release(state: &Arc<AppState>, dest: &str) -> HubResult<()> {
    let gone: Vec<Served> = {
        let mut served = state.peers_served.lock().await;
        if served
            .iter()
            .any(|((_, d), s)| d == dest && s.last_used.elapsed() < IN_USE)
        {
            return Err(HubError::Conflict(
                "a linked hub is backing up to this disk right now; wait for it to finish".into(),
            ));
        }
        let keys: Vec<_> = served.keys().filter(|(_, d)| d == dest).cloned().collect();
        keys.into_iter().filter_map(|k| served.remove(&k)).collect()
    };
    for s in gone {
        close(state, dest, s).await;
    }
    Ok(())
}

/// Close the folders nobody used for a while (called by the peer loop),
/// or all of them for one peer (link removed).
pub async fn close_idle(state: &Arc<AppState>, only_peer: Option<&str>) {
    let gone: Vec<((String, String), Served)> = {
        let mut served = state.peers_served.lock().await;
        let mut keys: Vec<_> = served
            .iter()
            .filter(|((p, _), s)| only_peer.map_or(s.last_used.elapsed() > IDLE, |o| o == p))
            .map(|(k, _)| k.clone())
            .collect();
        // Folders on USB disks that were pulled out (no rclone left
        // serving a vanished disk).
        for (k, s) in served.iter() {
            if s.removable && !keys.contains(k) && !plugged_in(state, &k.1).await {
                keys.push(k.clone());
            }
        }
        keys.into_iter()
            .filter_map(|k| served.remove(&k).map(|s| (k, s)))
            .collect()
    };
    for ((_, dest), s) in gone {
        close(state, &dest, s).await;
    }
}

/// One restic REST request of `p` for `dest`.
pub async fn handle(
    state: &Arc<AppState>,
    p: &Peer,
    dest: &str,
    rest: &str,
    req: Request,
) -> HubResult<Response> {
    if rest.split('/').any(|s| s == ".." || s == ".") {
        return Err(HubError::BadRequest("bad repository path".into()));
    }
    let a = allowed(state, p, dest).await?;
    if let Some(h) = &a.hours
        && let Ok(tz) = state.cfg.site.time_zone()
        && !within(h, &tz)
    {
        return Err(HubError::Conflict(format!(
            "{} accepts backups here only between {h} (its time)",
            state.site_name()
        )));
    }
    let method = req.method().clone();
    // `<repository>/<file>`; a POST to `<repository>/` creates it and
    // stores no data (restic sends an empty, unsized body).
    let create = method == Method::POST && rest.split_once('/').is_none_or(|(_, f)| f.is_empty());
    let counts = !create && !rest.starts_with("locks/") && !rest.is_empty() && rest != "config";
    // An upload is counted by its exact length, known before any byte is
    // read: the declared one, or 0 when no body follows. A streamed upload
    // whose length is not known would count as nothing and pass any quota,
    // so it is refused (finding F-005); restic always declares the length.
    let exact = axum::body::HttpBody::size_hint(req.body()).exact();
    if method == Method::POST && counts && exact.is_none() {
        return Ok((
            StatusCode::LENGTH_REQUIRED,
            axum::Json(serde_json::json!({
                "error": "length_required",
                "message": "an upload to a linked hub must declare its length",
            })),
        )
            .into_response());
    }
    let len = exact.unwrap_or(0);
    // A create carries no data: a few KiB at most get through.
    let req = if create {
        req.map(|b| axum::body::Body::new(http_body_util::Limited::new(b, 4096)))
    } else {
        req
    };
    // An upload is checked against the quota and counted in one write, so
    // parallel uploads cannot all pass the same check; a failed upload is
    // taken off again below.
    let reserved = method == Method::POST && counts && len > 0;
    if reserved {
        let (pid, did, quota) = (p.id.clone(), dest.to_string(), a.quota);
        let full = state
            .write(move |tx| {
                let used = usage(tx.conn, &pid, &did)?;
                if let Some(q) = quota
                    && used.saturating_add(len) > q
                {
                    return Ok(Some((used, q)));
                }
                add_usage(tx.conn, &pid, &did, i64::try_from(len).unwrap_or(i64::MAX))?;
                Ok(None)
            })
            .await?;
        if let Some((used, q)) = full {
            return Ok((
                StatusCode::INSUFFICIENT_STORAGE,
                axum::Json(serde_json::json!({
                    "error": "quota",
                    "message": format!(
                        "the space {} lets this hub use there is full ({} of {})",
                        state.site_name(),
                        crate::disks::label::human_size(used),
                        crate::disks::label::human_size(q)
                    ),
                })),
            )
                .into_response());
        }
    }
    let mut held = Reservation {
        state: state.clone(),
        peer_id: p.id.clone(),
        dest: dest.to_string(),
        bytes: if reserved { len } else { 0 },
    };
    let socket = socket_for(state, p, dest).await?;
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    // What a delete frees: the file's size, asked first.
    let freed = if method == Method::DELETE && counts {
        let head = Request::builder()
            .method(Method::HEAD)
            .uri("/")
            .body(axum::body::Body::empty())
            .map_err(|e| HubError::Internal(e.into()))?;
        crate::agents::http::forward_socket(&socket, rest, "", head)
            .await
            .ok()
            .and_then(|r| {
                r.headers()
                    .get(header::CONTENT_LENGTH)?
                    .to_str()
                    .ok()?
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0)
    } else {
        0
    };
    let resp = crate::agents::http::forward_socket(&socket, rest, &query, req).await?;
    if resp.status().is_success() {
        // Stored: the reservation stays counted.
        held.bytes = 0;
    }
    if resp.status().is_success() && counts {
        let delta = match method {
            Method::DELETE => -i64::try_from(freed).unwrap_or(0),
            _ => 0,
        };
        if delta != 0 {
            let (pid, did) = (p.id.clone(), dest.to_string());
            state
                .db
                .call(move |c| Ok(add_usage(c, &pid, &did, delta)?))
                .await?;
        }
    }
    Ok(resp)
}

// ------------------------------------------------------------- plug requests

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlugAsk {
    pub destination_id: String,
    /// What the other hub needs it for, in words.
    pub reason: String,
    pub window_end: String,
    /// Requests are not passed on further than this (ADR-010: at most 2).
    #[serde(default = "one")]
    pub hops: u8,
}

fn one() -> u8 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlugAnswer {
    pub request_id: String,
    pub state: String,
}

/// A linked hub needs one of this hub's USB disks: ask this hub's people.
pub async fn plug_request(state: &Arc<AppState>, p: &Peer, ask: PlugAsk) -> HubResult<PlugAnswer> {
    if ask.hops > 2 {
        return Err(HubError::BadRequest("too many hops".into()));
    }
    allowed(state, p, &ask.destination_id).await?;
    let end = util::parse_rfc3339(&ask.window_end)
        .ok_or_else(|| HubError::BadRequest("window_end must be RFC 3339".into()))?;
    let end = end.min(util::now() + time::Duration::days(7));
    let (pid, peer_name) = (p.id.clone(), p.name.clone());
    let reason: String = ask
        .reason
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    state
        .write(move |tx| {
            let d = catalog::get(tx.conn, &ask.destination_id)?.ok_or(HubError::NotFound)?;
            if d.is_online() {
                return Err(HubError::BadRequest("only USB disks are plugged in".into()));
            }
            if let Some((id, st)) = tx
                .conn
                .query_row(
                    "SELECT id, state FROM plug_requests WHERE destination_id = ?1 AND state = 'open'",
                    [&d.id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                return Ok(PlugAnswer { request_id: id, state: st });
            }
            let id = util::new_id();
            let why = format!("{peer_name} needs it: {reason}");
            tx.conn.execute(
                "INSERT INTO plug_requests (id, destination_id, state, reason, created_at, window_end, origin_peer_id)
                 VALUES (?1, ?2, 'open', ?3, ?4, ?5, ?6)",
                params![id, d.id, why, util::now_str(), util::rfc3339(end), pid],
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::DiskRequested,
                    format!("Please plug in {} (for {peer_name})", d.display()),
                    format!(
                        "{peer_name}, a linked hub, needs {} for its backups: {reason}. Plug it in here before {}.",
                        d.display(),
                        util::rfc3339(end)
                    ),
                )
                .with_payload(serde_json::json!({ "destination_id": d.id, "request_id": id, "peer_id": pid })),
            )?;
            Ok(PlugAnswer { request_id: id, state: "open".into() })
        })
        .await
}

/// The linked hub is done with the disk: close its request and say so.
pub async fn plug_done(state: &Arc<AppState>, p: &Peer, destination_id: &str) -> HubResult<()> {
    let (pid, did, name) = (p.id.clone(), destination_id.to_string(), p.name.clone());
    state
        .write(move |tx| {
            let n = tx.conn.execute(
                "UPDATE plug_requests SET state = 'satisfied', closed_at = ?3
                 WHERE destination_id = ?1 AND origin_peer_id = ?2 AND state = 'open'",
                params![did, pid, util::now_str()],
            )?;
            if n > 0
                && let Some(d) = catalog::get(tx.conn, &did)?
            {
                tx.emit(
                    NewEvent::new(
                        EventType::DiskEjectSafe,
                        format!("{name} is done with {}", d.display()),
                        format!("{name} finished its backups on {}. Eject it when this hub has nothing else for it.", d.display()),
                    )
                    .with_payload(serde_json::json!({ "destination_id": did, "peer_id": pid })),
                )?;
            }
            Ok(())
        })
        .await?;
    // Stop serving it so the disk can be ejected.
    let served = state
        .peers_served
        .lock()
        .await
        .remove(&(p.id.clone(), destination_id.to_string()));
    if let Some(s) = served {
        close(state, destination_id, s).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::within;

    #[test]
    fn hours_wrap_past_midnight() {
        let tz = jiff::tz::TimeZone::UTC;
        assert!(within("00:00-23:59", &tz) || within("23:59-00:00", &tz));
        assert!(!(within("10:00-10:00", &tz)));
    }
}
