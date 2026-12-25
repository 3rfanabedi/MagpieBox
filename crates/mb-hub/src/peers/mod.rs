//! Links to other hubs (ADR-010, Phase 7): pairing with a code both admins
//! compare, the two kinds of link (sites of one organisation, partners),
//! which destinations each peer may use, and the inventory each peer is
//! shown and keeps cached.
//!
//! Each hub stays complete on its own: a peer that cannot be reached is
//! shown with its last inventory, marked stale, and nothing local waits
//! for it.

pub mod act;
pub mod forward;
pub mod pin;
pub mod remote;
pub mod scan;
pub mod serve;

use std::{sync::Arc, time::Duration};

use mb_core::{auth::Permission, events::EventType};
use mb_proto::peer::{
    Claim, ClaimReply, Hello, HelloReply, Inventory, LINK_PROTOCOL, LinkKind, MIN_LINK_PROTOCOL,
    RemoteDestination, link_fits, pairing_code,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    backup::store,
    disks::catalog,
    error::{HubError, HubResult},
    events::{self, NewEvent},
    service::Caller,
    state::AppState,
    util,
    vault::Tier,
};

/// A pairing nobody finished is dropped after this long.
const PAIRING_HOURS: i64 = 1;
/// Peer calls give up after this long (`[peers] call_timeout_seconds`).
/// A site id as hubs make them (a UUID): it names folders here (linked
/// hubs' own backups), so nothing else is accepted from another hub.
pub fn valid_site_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn call_timeout(state: &AppState) -> Duration {
    Duration::from_secs(state.cfg.peers.call_timeout_seconds.max(1))
}

// ------------------------------------------------------------- storage

#[derive(Debug, Clone, Serialize)]
pub struct Share {
    pub destination_id: String,
    /// `share` (partner links) or `exclude` (organisation links).
    pub mode: String,
    pub quota_bytes: Option<u64>,
    pub hours: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Peer {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub url: String,
    pub pin: Option<String>,
    pub kind: String,
    pub level: String,
    pub allow_destructive: bool,
    pub state: String,
    /// Shown while pairing, for both admins to compare.
    pub code: Option<String>,
    pub clock_skew_ms: Option<i64>,
    pub created_at: String,
    pub created_by: String,
    pub paired_at: Option<String>,
    pub expires_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub last_error: Option<String>,
    pub last_event_seq: i64,
    pub inventory_at: Option<String>,
    #[serde(skip)]
    our_nonce: Option<String>,
    #[serde(skip)]
    their_nonce: Option<String>,
    #[serde(skip)]
    inventory: Option<String>,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Peer {
    pub fn kind(&self) -> LinkKind {
        LinkKind::parse(&self.kind).unwrap_or(LinkKind::Partner)
    }
}

const COLS: &str = "id, site_id, name, url, pin, kind, level, allow_destructive, state, code, \
                    clock_skew_ms, created_at, created_by, paired_at, expires_at, last_seen_at, \
                    last_error, last_event_seq, inventory_at, our_nonce, their_nonce, inventory";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Peer> {
    Ok(Peer {
        id: r.get(0)?,
        site_id: r.get(1)?,
        name: r.get(2)?,
        url: r.get(3)?,
        pin: r.get(4)?,
        kind: r.get(5)?,
        level: r.get(6)?,
        allow_destructive: r.get::<_, i64>(7)? != 0,
        state: r.get(8)?,
        code: r.get(9)?,
        clock_skew_ms: r.get(10)?,
        created_at: r.get(11)?,
        created_by: r.get(12)?,
        paired_at: r.get(13)?,
        expires_at: r.get(14)?,
        last_seen_at: r.get(15)?,
        last_error: r.get(16)?,
        last_event_seq: r.get(17)?,
        inventory_at: r.get(18)?,
        our_nonce: r.get(19)?,
        their_nonce: r.get(20)?,
        inventory: r.get(21)?,
    })
}

pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<Peer>> {
    c.query_row(
        &format!("SELECT {COLS} FROM peers WHERE id = ?1 AND state <> 'removed'"),
        [id],
        row,
    )
    .optional()
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<Peer>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS} FROM peers WHERE state <> 'removed' ORDER BY name"
    ))?;
    let rows = st.query_map([], row)?;
    rows.collect()
}

fn by_site(c: &Connection, site_id: &str) -> rusqlite::Result<Option<Peer>> {
    c.query_row(
        &format!("SELECT {COLS} FROM peers WHERE site_id = ?1 AND state <> 'removed'"),
        [site_id],
        row,
    )
    .optional()
}

/// The active peer whose secret this is.
pub fn by_token(c: &Connection, token: &str) -> rusqlite::Result<Option<Peer>> {
    c.query_row(
        &format!("SELECT {COLS} FROM peers WHERE token_hash = ?1 AND state = 'active'"),
        [util::sha256(token.as_bytes())],
        row,
    )
    .optional()
}

pub fn shares(c: &Connection, peer_id: &str) -> rusqlite::Result<Vec<Share>> {
    let mut st = c.prepare(
        "SELECT destination_id, mode, quota_bytes, hours FROM peer_shares WHERE peer_id = ?1",
    )?;
    let rows = st.query_map([peer_id], |r| {
        Ok(Share {
            destination_id: r.get(0)?,
            mode: r.get(1)?,
            quota_bytes: r
                .get::<_, Option<i64>>(2)?
                .and_then(|q| u64::try_from(q).ok()),
            hours: r.get(3)?,
        })
    })?;
    rows.collect()
}

fn token_name(peer_id: &str) -> String {
    format!("peer/{peer_id}/token")
}

/// A peer with what this hub shows about it.
#[derive(Debug, Serialize)]
pub struct PeerView {
    #[serde(flatten)]
    pub peer: Peer,
    pub shares: Vec<Share>,
    /// The cached inventory is older than three sync rounds, or the last
    /// round failed.
    pub stale: bool,
    /// The MagpieBox version the other hub last reported.
    pub version: Option<String>,
    /// Why nothing but the version check goes over this link now: the two
    /// hubs do not speak a common protocol (ADR-013 part D).
    pub paused: Option<String>,
}

/// The other hub's version and why the link is paused, as the last sync
/// recorded them. The pause is stored, not worked out again from the
/// cache: after this hub is upgraded, an inventory fetched by the old
/// build could look unfit by the new rules, and the first real pause
/// would then go unannounced (live test, 2026-11-16).
fn link_of(p: &Peer) -> (Option<String>, Option<String>) {
    link_of_blob(p.inventory.as_deref())
}

fn link_of_blob(blob: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(v) = blob.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()) else {
        return (None, None);
    };
    (
        v["inventory"]["version"].as_str().map(str::to_string),
        v["paused"].as_str().map(str::to_string),
    )
}

fn link_from(inv: &serde_json::Value, name: &str) -> (Option<String>, Option<String>) {
    let Some(version) = inv["version"].as_str().map(str::to_string) else {
        return (None, None);
    };
    let n = |k: &str| u32::try_from(inv[k].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
    let paused = link_fits(n("protocol"), n("min_protocol"), name, &version).err();
    (Some(version), paused)
}

fn view(state: &AppState, c: &Connection, p: Peer) -> rusqlite::Result<PeerView> {
    let stale = p.state == "active"
        && (p.last_error.is_some()
            || p.inventory_at
                .as_deref()
                .and_then(util::parse_rfc3339)
                .is_none_or(|t| {
                    util::now() - t
                        > time::Duration::seconds(
                            i64::try_from(state.cfg.peers.sync_seconds * 3).unwrap_or(180),
                        )
                }));
    let (version, paused) = if p.state == "active" {
        link_of(&p)
    } else {
        (None, None)
    };
    Ok(PeerView {
        shares: shares(c, &p.id)?,
        stale,
        version,
        paused,
        peer: p,
    })
}

pub async fn views(state: &Arc<AppState>) -> HubResult<Vec<PeerView>> {
    let st = state.clone();
    state
        .db
        .call(move |c| {
            let mut out = Vec::new();
            for p in list(c)? {
                out.push(view(&st, c, p)?);
            }
            Ok(out)
        })
        .await
}

// ------------------------------------------------------------- pairing

/// How other hubs reach this one: the configured URL, else the address
/// the admin typed when pairing.
fn our_url(state: &AppState, typed: Option<&str>) -> HubResult<String> {
    let u = typed
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| state.cfg.peers.public_url.clone())
        .ok_or_else(|| {
            HubError::BadRequest(
                "enter this hub's address as the other hub reaches it (e.g. https://backup.site-a.lan:8443)"
                    .into(),
            )
        })?;
    check_url(state, &u)?;
    Ok(u.trim_end_matches('/').to_string())
}

fn check_url(state: &AppState, url: &str) -> HubResult<()> {
    let ok =
        url.starts_with("https://") || (state.cfg.peers.allow_http && url.starts_with("http://"));
    if !ok || url.contains(char::is_whitespace) || url.len() > 300 {
        return Err(HubError::BadRequest(format!(
            "{url:?} is not a hub address: use https://host:port"
        )));
    }
    Ok(())
}

fn require_enabled(state: &AppState) -> HubResult<()> {
    if state.cfg.peers.enabled {
        Ok(())
    } else {
        Err(HubError::Conflict(
            "links to other hubs are turned off ([peers] enabled = false)".into(),
        ))
    }
}

pub(crate) async fn post_json<T: Serialize, R: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    body: &T,
) -> Result<R, CallError> {
    let mut rq = client
        .post(url)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(body).map_err(|e| CallError::Other(e.to_string()))?);
    if let Some(t) = token {
        rq = rq.header("authorization", format!("Peer {t}"));
    }
    let r = rq.send().await.map_err(CallError::from)?;
    answer(r).await
}

async fn get_json<R: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    url: &str,
    token: &str,
) -> Result<R, CallError> {
    let r = client
        .get(url)
        .header("authorization", format!("Peer {token}"))
        .send()
        .await
        .map_err(CallError::from)?;
    answer(r).await
}

/// The most a linked hub's answer may hold; a real one is far smaller (its
/// inventory lists at most a few hundred items). Finding F-019.
const MAX_ANSWER: usize = 16 << 20;

/// A linked hub's inventory may list at most this many of each.
const MAX_DESTINATIONS: usize = 1000;
const MAX_LISTED: usize = 5000;
/// Events taken from one fetch (a hub sends at most 200).
const MAX_EVENTS: usize = 1000;

async fn answer<R: for<'de> Deserialize<'de>>(mut r: reqwest::Response) -> Result<R, CallError> {
    let status = r.status();
    if r.content_length().is_some_and(|n| n > MAX_ANSWER as u64) {
        return Err(CallError::Other(
            "the other hub's answer is too large".into(),
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(CallError::from)? {
        if body.len() + chunk.len() > MAX_ANSWER {
            return Err(CallError::Other(
                "the other hub's answer is too large".into(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    if status.is_success() {
        let body: &[u8] = if body.is_empty() { b"null" } else { &body };
        return serde_json::from_slice(body).map_err(|e| {
            CallError::Other(format!("the other hub sent an unexpected answer: {e}"))
        });
    }
    let msg = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| status.to_string());
    Err(CallError::Refused(status.as_u16(), msg))
}

/// An inventory must come from the site that was paired and stay within
/// what a real hub sends (finding F-019).
fn check_inventory(p: &Peer, inv: &Inventory) -> Result<(), CallError> {
    if inv.site_id != p.site_id {
        return Err(CallError::Other(format!(
            "the other hub's inventory names another site ({}); it is not used",
            inv.site_id.chars().take(40).collect::<String>()
        )));
    }
    let lists = [
        ("storages", inv.destinations.len(), MAX_DESTINATIONS),
        ("jobs", inv.jobs.len(), MAX_LISTED),
        ("schedules", inv.schedules.len(), MAX_LISTED),
        ("runs", inv.runs.len(), MAX_LISTED),
        ("snapshots", inv.snapshots.len(), MAX_LISTED),
    ];
    for (what, n, max) in lists {
        if n > max {
            return Err(CallError::Other(format!(
                "the other hub's inventory lists {n} {what} (at most {max} are accepted); it is not used"
            )));
        }
    }
    Ok(())
}

/// A failed call to a peer, in words for the admin.
#[derive(Debug)]
pub enum CallError {
    Unreachable(String),
    Refused(u16, String),
    Other(String),
}

impl From<reqwest::Error> for CallError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            return CallError::Unreachable(
                "it did not answer in time (the link or that hub may be down)".into(),
            );
        }
        // The pin mismatch is in the error chain; keep the useful part.
        let mut msg = e.to_string();
        let mut src: Option<&dyn std::error::Error> = std::error::Error::source(&e);
        while let Some(s) = src {
            msg = s.to_string();
            src = s.source();
        }
        if e.is_connect() && msg.to_ascii_lowercase().contains("connection refused") {
            return CallError::Unreachable(
                "the connection was refused (is its hub running?)".into(),
            );
        }
        CallError::Unreachable(msg)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unreachable(m) => write!(f, "cannot reach the other hub: {m}"),
            CallError::Refused(_, m) => write!(f, "the other hub refused: {m}"),
            CallError::Other(m) => f.write_str(m),
        }
    }
}

impl From<CallError> for HubError {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Unreachable(_) => HubError::Unreachable(e.to_string()),
            _ => HubError::Conflict(e.to_string()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct PairInput {
    /// The other hub, `https://host:port`.
    pub url: String,
    pub kind: LinkKind,
    /// This hub's address as the other one reaches it (default: the
    /// configured `[peers] public_url`).
    #[serde(default)]
    pub our_url: Option<String>,
}

/// Step 1 on the hub that pairs: introduce ourselves and show the code.
pub async fn start(
    state: &Arc<AppState>,
    caller: &Caller,
    input: PairInput,
) -> HubResult<PeerView> {
    caller.require(Permission::ManagePeers)?;
    require_enabled(state)?;
    let url = input.url.trim().trim_end_matches('/').to_string();
    check_url(state, &url)?;
    let our = our_url(state, input.our_url.as_deref())?;
    let nonce = util::random_token::<16>();
    let hello = Hello {
        site_id: state.site_id.clone(),
        name: state.site_name(),
        url: our,
        kind: input.kind,
        nonce: nonce.clone(),
        pin: state.tls_pin.clone(),
        time: util::now_str(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: LINK_PROTOCOL,
        min_protocol: MIN_LINK_PROTOCOL,
    };
    let (client, seen) = pin::client(None, call_timeout(state)).map_err(HubError::Internal)?;
    let sent = std::time::Instant::now();
    let before = util::now();
    let reply: HelloReply =
        post_json(&client, &format!("{url}/api/v1/peer/hello"), None, &hello).await?;
    let rtt = sent.elapsed();
    let their_pin = seen.lock().ok().and_then(|s| s.clone());
    if url.starts_with("https://") && their_pin.is_none() {
        return Err(HubError::Conflict(
            "the other hub's TLS key could not be read".into(),
        ));
    }
    if reply.site_id == state.site_id {
        return Err(HubError::BadRequest("that address is this hub".into()));
    }
    link_fits(
        reply.protocol,
        reply.min_protocol,
        &reply.name,
        &reply.version,
    )
    .map_err(|e| HubError::Conflict(format!("these hubs cannot be linked: {e}")))?;
    if !valid_site_id(&reply.site_id) {
        return Err(HubError::BadRequest(
            "the other hub sent a malformed site id".into(),
        ));
    }
    let skew = util::parse_rfc3339(&reply.time).map(|t| {
        let mid = before + time::Duration::try_from(rtt / 2).unwrap_or_default();
        i64::try_from((t - mid).whole_milliseconds()).unwrap_or(i64::MAX)
    });
    let code = pairing_code(
        &state.site_id,
        &reply.site_id,
        &nonce,
        &reply.nonce,
        state.tls_pin.as_deref(),
        their_pin.as_deref(),
    );
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let who = caller.user.username.clone();
    let kind = input.kind;
    let id = state
        .write(move |tx| {
            if let Some(p) = by_site(tx.conn, &reply.site_id)? {
                if p.state == "active" {
                    return Err(HubError::Conflict(format!(
                        "this hub is already linked with {}",
                        p.name
                    )));
                }
                tx.conn
                    .execute("UPDATE peers SET state = 'removed' WHERE id = ?1", [&p.id])?;
            }
            let id = util::new_id();
            let now = util::now();
            tx.conn.execute(
                "INSERT INTO peers (id, site_id, name, url, pin, kind, level, state, code, our_nonce, \
                 their_nonce, clock_skew_ms, created_at, created_by, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'read', 'outgoing', ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    id,
                    reply.site_id,
                    reply.name,
                    url,
                    their_pin,
                    kind.as_str(),
                    code,
                    nonce,
                    reply.nonce,
                    skew,
                    util::rfc3339(now),
                    who,
                    util::rfc3339(now + time::Duration::hours(PAIRING_HOURS)),
                ],
            )?;
            tx.audit(
                &actor,
                "peer.pairing_started",
                Some(&reply.name),
                Some(&ip),
                serde_json::json!({ "url": url, "kind": kind.as_str(), "site_id": reply.site_id }),
            )?;
            Ok(id)
        })
        .await?;
    one_view(state, &id).await
}

async fn one_view(state: &Arc<AppState>, id: &str) -> HubResult<PeerView> {
    let (st, id) = (state.clone(), id.to_string());
    state
        .db
        .call(move |c| {
            let p = get(c, &id)?.ok_or(HubError::NotFound)?;
            Ok(view(&st, c, p)?)
        })
        .await
}

/// Step 1 on the hub being asked: remember the request and show the code
/// to its admin. Nothing is trusted until that admin approves it.
pub async fn hello(state: &Arc<AppState>, h: Hello, ip: &str) -> HubResult<HelloReply> {
    require_enabled(state)?;
    let key = format!("peer-hello:{ip}");
    if !state.unlock_limiter.allowed(&key) {
        return Err(HubError::RateLimited);
    }
    state.unlock_limiter.record_failure(&key);
    if h.site_id == state.site_id {
        return Err(HubError::BadRequest("that is this hub".into()));
    }
    check_url(state, &h.url)?;
    if h.name.len() > 100 || !valid_site_id(&h.site_id) || h.nonce.len() > 64 {
        return Err(HubError::BadRequest("malformed hello".into()));
    }
    // Said to the hub that asks; its admin upgrades and pairs again.
    link_fits(
        h.protocol,
        h.min_protocol,
        &format!("this hub ({})", state.site_name()),
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|_| {
        HubError::Conflict(format!(
            "these hubs cannot be linked: {} runs MagpieBox {} and yours runs {}; upgrade the older one",
            state.site_name(),
            env!("CARGO_PKG_VERSION"),
            h.version
        ))
    })?;
    let nonce = util::random_token::<16>();
    let code = pairing_code(
        &h.site_id,
        &state.site_id,
        &h.nonce,
        &nonce,
        h.pin.as_deref(),
        state.tls_pin.as_deref(),
    );
    let reply = HelloReply {
        site_id: state.site_id.clone(),
        name: state.site_name(),
        nonce: nonce.clone(),
        time: util::now_str(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: LINK_PROTOCOL,
        min_protocol: MIN_LINK_PROTOCOL,
    };
    let ip = ip.to_string();
    state
        .write(move |tx| {
            if let Some(p) = by_site(tx.conn, &h.site_id)? {
                if p.state == "active" {
                    return Err(HubError::Conflict(
                        "this hub is already linked with yours; remove the link on both sides first"
                            .into(),
                    ));
                }
                tx.conn
                    .execute("UPDATE peers SET state = 'removed' WHERE id = ?1", [&p.id])?;
            }
            let now = util::now();
            tx.conn.execute(
                "INSERT INTO peers (id, site_id, name, url, pin, kind, level, state, code, our_nonce, \
                 their_nonce, created_at, created_by, expires_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'read', 'incoming', ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    util::new_id(),
                    h.site_id,
                    h.name,
                    h.url.trim_end_matches('/'),
                    h.pin,
                    h.kind.as_str(),
                    code,
                    nonce,
                    h.nonce,
                    util::rfc3339(now),
                    format!("pairing request from {ip}"),
                    util::rfc3339(now + time::Duration::hours(PAIRING_HOURS)),
                ],
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::PeerPairingRequested,
                    format!("{} asks to link with this hub", h.name),
                    format!(
                        "A hub at {} ({ip}) asks for a {} link. Approve it under Sites only if the code shown there matches the one on that hub.",
                        h.url,
                        if h.kind == LinkKind::Organisation { "same-organisation" } else { "partner" }
                    ),
                )
                .with_payload(serde_json::json!({ "site_id": h.site_id, "url": h.url, "ip": ip })),
            )?;
            Ok(())
        })
        .await?;
    Ok(reply)
}

#[derive(Debug, Deserialize)]
pub struct SettingsInput {
    pub level: Option<String>,
    pub allow_destructive: Option<bool>,
    /// Replaces the list when given.
    pub shares: Option<Vec<ShareInput>>,
}

#[derive(Debug, Deserialize)]
pub struct ShareInput {
    pub destination_id: String,
    pub quota_bytes: Option<u64>,
    #[serde(default)]
    pub hours: Option<String>,
}

fn check_hours(h: &str) -> HubResult<()> {
    let ok = h.split_once('-').is_some_and(|(a, b)| {
        [a, b].iter().all(|t| {
            t.split_once(':').is_some_and(|(hh, mm)| {
                hh.len() == 2
                    && mm.len() == 2
                    && hh.parse::<u8>().is_ok_and(|x| x < 24)
                    && mm.parse::<u8>().is_ok_and(|x| x < 60)
            })
        })
    });
    if ok {
        Ok(())
    } else {
        Err(HubError::BadRequest(format!(
            "hours {h:?}: use HH:MM-HH:MM, e.g. 22:00-06:00"
        )))
    }
}

fn apply_settings(tx: &crate::state::Tx<'_>, p: &Peer, s: &SettingsInput) -> HubResult<()> {
    if let Some(l) = &s.level {
        if !["read", "operate", "admin"].contains(&l.as_str()) {
            return Err(HubError::BadRequest(
                "level is read, operate or admin".into(),
            ));
        }
        tx.conn.execute(
            "UPDATE peers SET level = ?2 WHERE id = ?1",
            params![p.id, l],
        )?;
    }
    if let Some(d) = s.allow_destructive {
        tx.conn.execute(
            "UPDATE peers SET allow_destructive = ?2 WHERE id = ?1",
            params![p.id, i64::from(d)],
        )?;
    }
    if let Some(list) = &s.shares {
        let mode = match p.kind() {
            LinkKind::Partner => "share",
            LinkKind::Organisation => "exclude",
        };
        tx.conn
            .execute("DELETE FROM peer_shares WHERE peer_id = ?1", [&p.id])?;
        for sh in list {
            let d = catalog::get(tx.conn, &sh.destination_id)?.ok_or_else(|| {
                HubError::BadRequest(format!("unknown destination {}", sh.destination_id))
            })?;
            if d.kind == "peer" {
                return Err(HubError::BadRequest(format!(
                    "{} belongs to another hub and cannot be shared on",
                    d.display()
                )));
            }
            if let Some(h) = &sh.hours {
                check_hours(h)?;
            }
            if mode == "share" && sh.quota_bytes.is_none() {
                return Err(HubError::BadRequest(
                    "a destination shared with a partner needs a space quota".into(),
                ));
            }
            tx.conn.execute(
                "INSERT INTO peer_shares (peer_id, destination_id, mode, quota_bytes, hours) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    p.id,
                    sh.destination_id,
                    mode,
                    sh.quota_bytes.and_then(|q| i64::try_from(q).ok()),
                    sh.hours
                ],
            )?;
        }
    }
    Ok(())
}

/// Step 2: this hub's admin compared the code. For a request we sent, try
/// to finish now (the other admin may not have approved yet; the sync loop
/// keeps trying until the pairing expires). For one we received, mark it
/// approved: the other hub finishes it.
pub async fn confirm(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    settings: SettingsInput,
) -> HubResult<PeerView> {
    caller.require(Permission::ManagePeers)?;
    require_enabled(state)?;
    let (pid, actor, ip) = (id.to_string(), caller.actor.clone(), caller.ip.clone());
    let p = state
        .write(move |tx| {
            let p = get(tx.conn, &pid)?.ok_or(HubError::NotFound)?;
            let next = match p.state.as_str() {
                "outgoing" | "confirmed" => "confirmed",
                "incoming" | "approved" => "approved",
                _ => {
                    return Err(HubError::Conflict(
                        "this link is not waiting for a code".into(),
                    ));
                }
            };
            apply_settings(tx, &p, &settings)?;
            tx.conn.execute(
                "UPDATE peers SET state = ?2 WHERE id = ?1",
                params![p.id, next],
            )?;
            tx.audit(
                &actor,
                "peer.code_confirmed",
                Some(&p.name),
                Some(&ip),
                serde_json::json!({ "site_id": p.site_id, "code": p.code }),
            )?;
            Ok(p)
        })
        .await?;
    if matches!(p.state.as_str(), "outgoing" | "confirmed") {
        // Best effort now; the sync loop retries.
        let _ = try_claim(state, &p.id).await;
    }
    one_view(state, id).await
}

/// The hub that started the pairing asks the other to finish it.
async fn try_claim(state: &Arc<AppState>, id: &str) -> HubResult<bool> {
    let pid = id.to_string();
    let p = state
        .db
        .call(move |c| get(c, &pid)?.ok_or(HubError::NotFound))
        .await?;
    if p.state != "confirmed" {
        return Ok(false);
    }
    let ours = util::random_token::<32>();
    let claim = Claim {
        site_id: state.site_id.clone(),
        nonce: p.our_nonce.clone().unwrap_or_default(),
        their_nonce: p.their_nonce.clone().unwrap_or_default(),
        token: ours.clone(),
    };
    let (client, _) =
        pin::client(p.pin.as_deref(), call_timeout(state)).map_err(HubError::Internal)?;
    let r: Result<ClaimReply, CallError> = post_json(
        &client,
        &format!("{}/api/v1/peer/claim", p.url),
        None,
        &claim,
    )
    .await;
    match r {
        Ok(reply) => {
            activate(state, &p, &ours, reply.token).await?;
            Ok(true)
        }
        // 409: the other admin has not approved yet.
        Err(CallError::Refused(409, _)) => Ok(false),
        Err(e) => {
            let (pid, msg) = (p.id.clone(), e.to_string());
            state
                .db
                .call(move |c| {
                    c.execute(
                        "UPDATE peers SET last_error = ?2 WHERE id = ?1",
                        params![pid, msg],
                    )?;
                    Ok(())
                })
                .await?;
            Err(e.into())
        }
    }
}

/// Both secrets known: the link is active.
async fn activate(
    state: &Arc<AppState>,
    p: &Peer,
    incoming: &str,
    outgoing: String,
) -> HubResult<()> {
    let (st, name) = (state.clone(), token_name(&p.id));
    let out = Zeroizing::new(outgoing);
    state
        .blocking(move |s| {
            let _ = &st;
            s.vault.put_secret(Tier::Ops, &name, out.as_bytes())
        })
        .await?;
    let (pid, peer_name, hash) = (
        p.id.clone(),
        p.name.clone(),
        util::sha256(incoming.as_bytes()),
    );
    let kind = p.kind.clone();
    state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE peers SET state = 'active', token_hash = ?2, paired_at = ?3, code = NULL, \
                 our_nonce = NULL, their_nonce = NULL, expires_at = NULL, last_error = NULL WHERE id = ?1",
                params![pid, hash, util::now_str()],
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::PeerLinked,
                    format!("Linked with {peer_name}"),
                    format!("This hub and {peer_name} are now linked ({kind})."),
                )
                .with_payload(serde_json::json!({ "peer_id": pid })),
            )?;
            Ok(())
        })
        .await?;
    state.peers_kick.notify_one();
    Ok(())
}

/// The other side of [`try_claim`]: only after our admin approved, and
/// only for the hub that holds both nonces of the hello exchange.
pub async fn claim(state: &Arc<AppState>, c: Claim, ip: &str) -> HubResult<ClaimReply> {
    require_enabled(state)?;
    let key = format!("peer-claim:{ip}");
    if !state.unlock_limiter.allowed(&key) {
        return Err(HubError::RateLimited);
    }
    let site = c.site_id.clone();
    let p = state.db.call(move |db| Ok(by_site(db, &site)?)).await?;
    let ok = p.as_ref().is_some_and(|p| {
        matches!(p.state.as_str(), "incoming" | "approved")
            && util::constant_time_eq(
                p.their_nonce.as_deref().unwrap_or("").as_bytes(),
                c.nonce.as_bytes(),
            )
            && util::constant_time_eq(
                p.our_nonce.as_deref().unwrap_or("").as_bytes(),
                c.their_nonce.as_bytes(),
            )
    });
    let Some(p) = p.filter(|_| ok) else {
        state.unlock_limiter.record_failure(&key);
        return Err(HubError::NotFound);
    };
    if p.expires_at
        .as_deref()
        .and_then(util::parse_rfc3339)
        .is_some_and(|t| t < util::now())
    {
        return Err(HubError::NotFound);
    }
    if p.state == "incoming" {
        return Err(HubError::Conflict(
            "waiting for an admin of this hub to approve the link".into(),
        ));
    }
    let ours = util::random_token::<32>();
    activate(state, &p, &ours, c.token).await?;
    Ok(ClaimReply { token: ours })
}

/// Change what a peer may see and do (the hub that owns the destinations
/// decides; a peer never changes this).
pub async fn update(
    state: &Arc<AppState>,
    caller: &Caller,
    id: &str,
    input: SettingsInput,
) -> HubResult<PeerView> {
    caller.require(Permission::ManagePeers)?;
    let (pid, actor, ip) = (id.to_string(), caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            let p = get(tx.conn, &pid)?.ok_or(HubError::NotFound)?;
            apply_settings(tx, &p, &input)?;
            tx.audit(
                &actor,
                "peer.settings_changed",
                Some(&p.name),
                Some(&ip),
                serde_json::json!({ "level": input.level, "allow_destructive": input.allow_destructive,
                    "shares": input.shares.as_ref().map(|s| s.iter().map(|x| &x.destination_id).collect::<Vec<_>>()) }),
            )?;
            Ok(())
        })
        .await?;
    one_view(state, id).await
}

/// Remove a link (or a pending pairing). The other hub is told when it
/// can be reached; either way it can no longer call us.
pub async fn remove(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManagePeers)?;
    let (pid, actor, ip) = (id.to_string(), caller.actor.clone(), caller.ip.clone());
    let p = state
        .write(move |tx| {
            let p = get(tx.conn, &pid)?.ok_or(HubError::NotFound)?;
            tx.conn.execute(
                "UPDATE peers SET state = 'removed', token_hash = NULL, inventory = NULL WHERE id = ?1",
                [&p.id],
            )?;
            tx.conn
                .execute("DELETE FROM peer_shares WHERE peer_id = ?1", [&p.id])?;
            remote::removed(tx.conn, &p)?;
            tx.audit(
                &actor,
                "peer.removed",
                Some(&p.name),
                Some(&ip),
                serde_json::json!({ "site_id": p.site_id }),
            )?;
            tx.emit(
                NewEvent::new(
                    EventType::PeerRemoved,
                    format!("Link with {} removed", p.name),
                    format!("{} can no longer reach this hub.", p.name),
                )
                .with_payload(serde_json::json!({ "peer_id": p.id })),
            )?;
            Ok(p)
        })
        .await?;
    if p.state == "active"
        && let Ok(Some(token)) = outgoing_token(state, &p.id).await
        && let Ok((client, _)) = pin::client(p.pin.as_deref(), Duration::from_secs(10))
    {
        let _: Result<serde_json::Value, _> = post_json(
            &client,
            &format!("{}/api/v1/peer/unlink", p.url),
            Some(&token),
            &serde_json::json!({}),
        )
        .await;
    }
    serve::close_idle(state, Some(&p.id)).await;
    let name = token_name(&p.id);
    let _ = state
        .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
        .await;
    Ok(())
}

/// The peer removed the link on its side.
pub async fn unlinked_by(state: &Arc<AppState>, p: &Peer) -> HubResult<()> {
    let p = p.clone();
    let pid_of_removed = p.id.clone();
    let name = token_name(&p.id);
    state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE peers SET state = 'removed', token_hash = NULL WHERE id = ?1",
                [&p.id],
            )?;
            tx.conn
                .execute("DELETE FROM peer_shares WHERE peer_id = ?1", [&p.id])?;
            remote::removed(tx.conn, &p)?;
            tx.emit(NewEvent::new(
                EventType::PeerRemoved,
                format!("{} removed the link", p.name),
                format!("{} removed its link with this hub.", p.name),
            ))?;
            Ok(())
        })
        .await?;
    serve::close_idle(state, Some(&pid_of_removed)).await;
    let _ = state
        .blocking(move |s| Ok(s.vault.delete_secret(&name)?))
        .await;
    Ok(())
}

/// Linked hubs that keep backups on destination `dest` (their folders
/// there, by the usage counted while serving them): retiring it would lose
/// their copies, which this hub cannot move (it cannot read them).
pub fn keeping_backups(c: &Connection, dest: &str) -> rusqlite::Result<Option<String>> {
    let mut st = c.prepare(
        "SELECT p.name, u.bytes FROM peer_usage u JOIN peers p ON p.id = u.peer_id
         WHERE u.destination_id = ?1 AND u.bytes > 0 AND p.state = 'active' ORDER BY p.name",
    )?;
    let who: Vec<String> = st
        .query_map([dest], |r| {
            Ok(format!(
                "{} ({})",
                r.get::<_, String>(0)?,
                crate::disks::label::human_size(u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0))
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok((!who.is_empty()).then(|| who.join(", ")))
}

/// Ask every linked same-organisation hub to search its file-name index
/// (Phase 8). A hub that cannot be asked says why; the others still answer.
pub async fn search_linked(state: &Arc<AppState>, q: &str) -> Vec<crate::index::SiteHits> {
    let peers: Vec<Peer> = state
        .db
        .call(|c| Ok(list(c)?))
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.state == "active" && p.kind == "organisation")
        .collect();
    let asks = peers.into_iter().map(|p| {
        let (state, q) = (state.clone(), q.to_string());
        async move {
            let failed = |e: String| crate::index::SiteHits {
                site: p.name.clone(),
                hits: Vec::new(),
                more: false,
                error: Some(e),
            };
            let token = match outgoing_token(&state, &p.id).await {
                Ok(Some(t)) => t,
                _ => return failed("the secret for this link is missing".into()),
            };
            let Ok((client, _)) = pin::client(p.pin.as_deref(), call_timeout(&state)) else {
                return failed("could not prepare the connection".into());
            };
            let Ok(url) = reqwest::Url::parse_with_params(
                &format!("{}/api/v1/peer/search", p.url),
                &[("q", q.as_str())],
            ) else {
                return failed("bad address".into());
            };
            match get_json::<crate::index::SiteHits>(&client, url.as_str(), &token).await {
                Ok(mut h) => {
                    h.site = p.name.clone();
                    h
                }
                Err(e) => failed(e.to_string()),
            }
        }
    });
    futures_util::future::join_all(asks).await
}

pub(crate) async fn outgoing_token(
    state: &Arc<AppState>,
    id: &str,
) -> HubResult<Option<Zeroizing<String>>> {
    let name = token_name(id);
    let t = state
        .blocking(move |s| s.vault.get_secret(Tier::Ops, &name))
        .await?;
    Ok(t.and_then(|b| String::from_utf8(b.to_vec()).ok().map(Zeroizing::new)))
}

// ------------------------------------------------------------- inventory

/// What `p` may see of this hub (ADR-010): an organisation link sees
/// everything read-only and may use every destination it is not excluded
/// from; a partner sees only what is shared with it.
pub async fn inventory_for(state: &Arc<AppState>, p: &Peer) -> HubResult<Inventory> {
    let (p, st) = (p.clone(), state.clone());
    let vault = state.vault.state()?.as_str().to_string();
    let backups_available = state.backups.status().available;
    state
        .db
        .call(move |c| {
            let sh = shares(c, &p.id)?;
            let org = p.kind() == LinkKind::Organisation;
            let mut all = catalog::list(c)?;
            all.extend(catalog::list_online(c)?);
            let destinations = all
                .into_iter()
                // Registered USB disks and online storage; never one that
                // was retired or removed (a linked hub would keep offering it
                // for new backups).
                .filter(|d| d.retired_at.is_none() && (d.seq_number.is_some() || d.is_online()))
                // Never another hub's destinations: no second-hand sharing.
                .filter(|d| d.kind != "peer")
                .filter_map(|d| {
                    let s = sh.iter().find(|s| s.destination_id == d.id);
                    let usable = if org { s.is_none() } else { s.is_some() };
                    if !org && !usable {
                        return None;
                    }
                    Some(RemoteDestination {
                        name: d.display(),
                        class: d.class.clone(),
                        kind: d.kind.clone(),
                        state: d.state.as_str().to_string(),
                        health: d.health.clone(),
                        size_bytes: (d.size_bytes > 0).then_some(d.size_bytes),
                        free_bytes: d.free_bytes_last,
                        last_plugged_at: d.last_plugged_at.clone(),
                        usable,
                        quota_bytes: s.and_then(|s| if org { None } else { s.quota_bytes }),
                        hours: s.and_then(|s| s.hours.clone()),
                        id: d.id,
                    })
                })
                .collect();
            let as_values = |v: Vec<serde_json::Value>| v;
            let (jobs, schedules, runs, snapshots) = if org {
                (
                    as_values(
                        store::sources(c)?
                            .iter()
                            .filter_map(|x| serde_json::to_value(x).ok())
                            .collect(),
                    ),
                    crate::scheduler::schedules(c)?
                        .iter()
                        .filter(|s| s.removed_at.is_none())
                        .filter_map(|x| serde_json::to_value(x).ok())
                        .collect(),
                    store::jobs(
                        c,
                        &store::JobFilter {
                            limit: Some(100),
                            ..Default::default()
                        },
                    )?
                    .iter()
                    .filter_map(|x| serde_json::to_value(x).ok())
                    .collect(),
                    store::snapshots(c, &store::SnapshotFilter::default())?
                        .iter()
                        .take(500)
                        .filter_map(|x| serde_json::to_value(x).ok())
                        .collect(),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };
            Ok(Inventory {
                site_id: st.site_id.clone(),
                name: st.site_name(),
                version: env!("CARGO_PKG_VERSION").into(),
                protocol: LINK_PROTOCOL,
                min_protocol: MIN_LINK_PROTOCOL,
                time: util::now_str(),
                kind: p.kind.clone(),
                level: p.level.clone(),
                allow_destructive: p.allow_destructive,
                vault,
                backups_available,
                destinations,
                jobs,
                schedules,
                runs,
                snapshots,
                last_event_seq: events::max_seq(c)?,
            })
        })
        .await
}

/// Events after `after` for an organisation peer (partners get none).
pub async fn events_for(
    state: &Arc<AppState>,
    p: &Peer,
    after: i64,
) -> HubResult<Vec<events::StoredEvent>> {
    if p.kind() != LinkKind::Organisation {
        return Ok(Vec::new());
    }
    state
        .db
        .call(move |c| Ok(events::list_since(c, after, 200)?))
        .await
}

/// The cached inventory of a peer, as this hub last fetched it.
#[derive(Debug, Serialize)]
pub struct Cached {
    pub peer: PeerView,
    pub inventory: Option<Inventory>,
    /// The peer's events this hub fetched (newest last, at most 100).
    pub events: Vec<serde_json::Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheBlob {
    inventory: Option<Inventory>,
    #[serde(default)]
    events: Vec<serde_json::Value>,
    /// Why the link is paused (the two hubs do not fit), if it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paused: Option<String>,
}

pub async fn cached(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<Cached> {
    caller.require(Permission::Read)?;
    let (st, id) = (state.clone(), id.to_string());
    state
        .db
        .call(move |c| {
            let p = get(c, &id)?.ok_or(HubError::NotFound)?;
            let blob: CacheBlob = p
                .inventory
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            Ok(Cached {
                peer: view(&st, c, p)?,
                inventory: blob.inventory,
                events: blob.events,
            })
        })
        .await
}

// ------------------------------------------------------------- sync

/// One round for one active peer: its inventory and new events.
async fn sync_one(state: &Arc<AppState>, p: &Peer) -> Result<(), CallError> {
    let token = outgoing_token(state, &p.id)
        .await
        .map_err(|e| CallError::Other(e.to_string()))?
        .ok_or_else(|| {
            CallError::Other("the secret for this link is missing from the vault".into())
        })?;
    let (client, _) = pin::client(p.pin.as_deref(), call_timeout(state))
        .map_err(|e| CallError::Other(e.to_string()))?;
    let raw: serde_json::Value =
        get_json(&client, &format!("{}/api/v1/peer/inventory", p.url), &token).await?;
    let (_, was_paused) = link_of(p);
    if let (Some(version), Some(why)) = link_from(&raw, &p.name) {
        return pause(state, p, &raw, version, why, was_paused.is_none()).await;
    }
    let inv: Inventory = serde_json::from_value(raw)
        .map_err(|e| CallError::Other(format!("the other hub sent an unexpected answer: {e}")))?;
    check_inventory(p, &inv)?;
    let mut evs: Vec<serde_json::Value> = get_json(
        &client,
        &format!("{}/api/v1/peer/events?after={}", p.url, p.last_event_seq),
        &token,
    )
    .await?;
    evs.truncate(MAX_EVENTS);
    let last = evs
        .iter()
        .filter_map(|e| e["seq"].as_i64())
        .max()
        .unwrap_or(p.last_event_seq)
        // The peer's database was rebuilt: start again from its newest.
        .min(inv.last_event_seq.max(0));
    let mut blob: CacheBlob = p
        .inventory
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    blob.events.extend(evs);
    let n = blob.events.len();
    if n > 100 {
        blob.events.drain(..n - 100);
    }
    blob.inventory = Some(inv);
    blob.paused = None;
    let (pid, json, name) = (
        p.id.clone(),
        serde_json::to_string(&blob).unwrap_or_default(),
        p.name.clone(),
    );
    let was_failing = p.last_error.is_some();
    let (pc, site, inv_c) = (
        p.clone(),
        state.site_id.clone(),
        blob.inventory.clone().unwrap_or_default(),
    );
    // The other site was renamed: show its new name (bounded like a name
    // typed here, see crate::site).
    let renamed = crate::site::clean(&inv_c.name)
        .ok()
        .filter(|n| *n != p.name);
    let saved = state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE peers SET inventory = ?2, inventory_at = ?3, last_seen_at = ?3, last_error = NULL, \
                 last_event_seq = ?4 WHERE id = ?1 AND state = 'active'",
                params![pid, json, util::now_str(), last],
            )?;
            if let Some(n) = &renamed {
                tx.conn.execute(
                    "UPDATE peers SET name = ?2 WHERE id = ?1 AND state = 'active'",
                    params![pid, n],
                )?;
            }
            remote::mirror(tx.conn, &site, &pc, &inv_c)?;
            if let Some(why) = &was_paused {
                tx.emit(
                    NewEvent::new(
                        EventType::PeerResumed,
                        format!("The link with {name} works again"),
                        format!("{} No longer: {why}.", resumed_text(&name)),
                    )
                    .with_payload(serde_json::json!({ "peer_id": pid })),
                )?;
            }
            if was_failing {
                tx.emit(
                    NewEvent::new(
                        EventType::PeerReachable,
                        format!("{name} is reachable again"),
                        format!("The link with {name} works again."),
                    )
                    .with_payload(serde_json::json!({ "peer_id": pid })),
                )?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = saved {
        // Not the link's fault: say so in the log, keep the link fresh.
        tracing::error!(peer = %p.name, error = %e, "could not store what the linked hub sent");
    }
    remote::send_asks(state, p, &client, &token).await;
    Ok(())
}

fn resumed_text(name: &str) -> String {
    format!("{name} and this hub fit together again; backups to its storage resume.")
}

/// The other hub answered, but the two do not speak a common protocol
/// (one was upgraded past what the other knows). Keep what was known of
/// it with the new version, stop using its storage, say so once.
async fn pause(
    state: &Arc<AppState>,
    p: &Peer,
    raw: &serde_json::Value,
    version: String,
    why: String,
    first: bool,
) -> Result<(), CallError> {
    let mut blob: serde_json::Value = p
        .inventory
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| serde_json::json!({ "events": [] }));
    let inv = &mut blob["inventory"];
    if !inv.is_object() {
        *inv = serde_json::to_value(Inventory {
            site_id: p.site_id.clone(),
            name: p.name.clone(),
            ..Default::default()
        })
        .unwrap_or_default();
    }
    for k in ["version", "protocol", "min_protocol", "time"] {
        inv[k] = raw[k].clone();
    }
    inv["version"] = serde_json::Value::String(version);
    blob["paused"] = serde_json::Value::String(why.clone());
    let (pid, name, pc) = (p.id.clone(), p.name.clone(), p.clone());
    let json = blob.to_string();
    let saved = state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE peers SET inventory = ?2, inventory_at = ?3, last_seen_at = ?3, last_error = NULL \
                 WHERE id = ?1 AND state = 'active'",
                params![pid, json, util::now_str()],
            )?;
            remote::unreachable(tx.conn, &pc, &format!("paused: {why}"))?;
            if first {
                tx.emit(
                    NewEvent::new(
                        EventType::PeerPaused,
                        format!("The link with {name} is paused"),
                        format!(
                            "{why}. Backups to its storage and requests between the two hubs wait until both fit again; \
                             nothing is lost, and the link resumes by itself after the upgrade."
                        ),
                    )
                    .with_payload(serde_json::json!({ "peer_id": pid })),
                )?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = saved {
        tracing::error!(peer = %p.name, error = %e, "could not store the paused link");
    }
    Ok(())
}

async fn record_failure(state: &Arc<AppState>, p: &Peer, e: &CallError) {
    let (pid, msg, name, first) = (
        p.id.clone(),
        e.to_string(),
        p.name.clone(),
        p.last_error.is_none(),
    );
    let pc = p.clone();
    let _ = state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE peers SET last_error = ?2 WHERE id = ?1",
                params![pid, msg],
            )?;
            remote::unreachable(tx.conn, &pc, &msg)?;
            if first {
                tx.emit(
                    NewEvent::new(
                        EventType::PeerUnreachable,
                        format!("{name} cannot be reached"),
                        format!("{msg}. Its last known state stays visible, marked stale; this hub keeps working on its own."),
                    )
                    .with_payload(serde_json::json!({ "peer_id": pid })),
                )?;
            }
            Ok(())
        })
        .await;
}

/// The background loop: sync active peers, finish confirmed pairings,
/// drop expired ones. Wakes early when a link becomes active.
/// Right after pairing, the hub that answered the claim syncs at once,
/// possibly before the other hub has stored its secret: a 401 then is not
/// an outage (seen in the Phase 7 acceptance run as a false
/// "cannot be reached" warning).
const SETTLE: Duration = Duration::from_secs(60);
const SETTLE_RETRY: Duration = Duration::from_secs(2);

fn settling(p: &Peer, e: &CallError, now: time::OffsetDateTime) -> bool {
    just_paired(p.paired_at.as_deref(), e, now)
}

fn just_paired(paired_at: Option<&str>, e: &CallError, now: time::OffsetDateTime) -> bool {
    matches!(e, CallError::Refused(401, _))
        && paired_at
            .and_then(util::parse_rfc3339)
            .is_some_and(|t| now - t < SETTLE)
}

pub async fn run(state: Arc<AppState>) {
    if !state.cfg.peers.enabled {
        return;
    }
    let every = Duration::from_secs(state.cfg.peers.sync_seconds.max(5));
    loop {
        let peers = state.db.call(|c| Ok(list(c)?)).await.unwrap_or_default();
        let now = util::now();
        let mut soon = false;
        for p in peers {
            match p.state.as_str() {
                "active" => {
                    if let Err(e) = sync_one(&state, &p).await {
                        if settling(&p, &e, now) {
                            // We answered the claim; the other hub is still
                            // storing our secret. Not an outage: try again
                            // in a moment.
                            tracing::debug!(peer = %p.name, "link not settled yet");
                            soon = true;
                            continue;
                        }
                        // The other side removed the link: 401 for our secret.
                        tracing::warn!(peer = %p.name, error = %e, "peer sync failed");
                        record_failure(&state, &p, &e).await;
                    }
                }
                "outgoing" | "confirmed" | "incoming" | "approved" => {
                    if p.expires_at
                        .as_deref()
                        .and_then(util::parse_rfc3339)
                        .is_some_and(|t| t < now)
                    {
                        let id = p.id.clone();
                        let _ = state
                            .db
                            .call(move |c| {
                                c.execute(
                                    "UPDATE peers SET state = 'removed' WHERE id = ?1",
                                    [&id],
                                )?;
                                Ok(())
                            })
                            .await;
                    } else if p.state == "confirmed" {
                        let _ = try_claim(&state, &p.id).await;
                    }
                }
                _ => {}
            }
        }
        serve::close_idle(&state, None).await;
        let wait = if soon { SETTLE_RETRY } else { every };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = state.peers_kick.notified() => {}
        }
    }
}

/// Sync one peer now (the UI's "Refresh").
pub async fn refresh(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<PeerView> {
    caller.require(Permission::Read)?;
    let pid = id.to_string();
    let p = state
        .db
        .call(move |c| get(c, &pid)?.ok_or(HubError::NotFound))
        .await?;
    match p.state.as_str() {
        "active" => {
            if let Err(e) = sync_one(state, &p).await {
                record_failure(state, &p, &e).await;
            }
        }
        "confirmed" => {
            // Linked now: fetch its inventory right away.
            if let Ok(true) = try_claim(state, &p.id).await {
                let pid = p.id.clone();
                if let Some(p) = state.db.call(move |c| Ok(get(c, &pid)?)).await?
                    && let Err(e) = sync_one(state, &p).await
                {
                    record_failure(state, &p, &e).await;
                }
            }
        }
        _ => {}
    }
    one_view(state, id).await
}

#[cfg(test)]
mod tests {
    use super::{CallError, check_hours, just_paired, link_of_blob};

    #[test]
    fn a_pause_is_what_the_last_sync_recorded() {
        // Fetched by an older build: no protocol, no pause recorded. Even
        // if this build would not accept protocol 1, the link is not yet
        // paused, so the first sync that finds it unfit announces it.
        let old = r#"{"inventory":{"version":"0.9.0"},"events":[]}"#;
        assert_eq!(link_of_blob(Some(old)), (Some("0.9.0".into()), None));
        let paused =
            r#"{"inventory":{"version":"2.0.0","protocol":9},"events":[],"paused":"too new"}"#;
        assert_eq!(
            link_of_blob(Some(paused)),
            (Some("2.0.0".into()), Some("too new".into()))
        );
        assert_eq!(link_of_blob(None), (None, None));
    }

    #[test]
    fn a_401_right_after_pairing_is_not_an_outage() {
        let now = crate::util::now();
        let fmt = |t: time::OffsetDateTime| {
            t.format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        };
        let fresh = fmt(now - time::Duration::seconds(5));
        let old = fmt(now - time::Duration::minutes(5));
        let denied = CallError::Refused(401, "authentication required".into());
        assert!(just_paired(Some(&fresh), &denied, now));
        // Later, a 401 means the other side removed the link.
        assert!(!just_paired(Some(&old), &denied, now));
        // Other failures always count.
        let down = CallError::Unreachable("connection refused".into());
        assert!(!just_paired(Some(&fresh), &down, now));
        assert!(!just_paired(None, &denied, now));
    }

    #[test]
    fn hours() {
        assert!(check_hours("22:00-06:00").is_ok());
        assert!(check_hours("9:00-17:00").is_err());
        assert!(check_hours("22:00").is_err());
        assert!(check_hours("24:00-01:00").is_err());
    }
}
