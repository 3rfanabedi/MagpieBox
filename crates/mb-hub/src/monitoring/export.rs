//! The exporters' loop: hub events and log lines to syslog and OTLP logs,
//! finished jobs to OTLP traces, the hub's figures to OTLP metrics. Waits
//! on a notification while nothing is switched on; when something is,
//! sends in small batches, and a server that is down costs a bounded
//! buffer, never memory or the hub's time.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use serde::Serialize;
use tokio::sync::{Notify, broadcast::error::RecvError};

use super::{
    logs::{self, LogRecord},
    otlp::{self, Log, Span},
    settings::{self, Settings},
    syslog,
};
use crate::{events::StoredEvent, state::AppState, vault::Tier};

const FLUSH: Duration = Duration::from_secs(2);
const BUFFER: usize = 2000;
const BATCH: usize = 200;

fn kick_cell() -> &'static Notify {
    static K: OnceLock<Notify> = OnceLock::new();
    K.get_or_init(Notify::new)
}

/// Settings changed: load them again.
pub fn kick() {
    kick_cell().notify_one();
}

/// How each exporter is doing, for the Monitoring page.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Health {
    pub last_ok_at: Option<String>,
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
    pub sent: u64,
    pub dropped: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub syslog: Health,
    pub otlp: Health,
}

fn status_cell() -> &'static Mutex<Status> {
    static S: OnceLock<Mutex<Status>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Status::default()))
}

pub fn status() -> Status {
    status_cell().lock().map(|s| s.clone()).unwrap_or_default()
}

fn record(which: fn(&mut Status) -> &mut Health, r: &Result<usize, String>) {
    let Ok(mut s) = status_cell().lock() else {
        return;
    };
    let h = which(&mut s);
    let now = crate::util::now_str();
    match r {
        Ok(n) => {
            h.last_ok_at = Some(now);
            h.sent += *n as u64;
        }
        Err(e) => {
            // Tell the journal once per new error, not once per batch.
            if h.last_error.as_deref() != Some(e.as_str()) {
                tracing::warn!(target: "mb_hub::monitoring", error = %e, "monitoring export failed");
            }
            h.last_error = Some(e.clone());
            h.last_error_at = Some(now);
        }
    }
}

fn dropped(which: fn(&mut Status) -> &mut Health, n: usize) {
    if let Ok(mut s) = status_cell().lock() {
        which(&mut s).dropped += n as u64;
    }
}

fn syslog_h(s: &mut Status) -> &mut Health {
    &mut s.syslog
}
fn otlp_h(s: &mut Status) -> &mut Health {
    &mut s.otlp
}

pub fn load(state: &AppState) -> Settings {
    let raw = state
        .db
        .with_sync(|c| Ok(crate::db::get_setting(c, settings::SETTING)?))
        .ok()
        .flatten();
    raw.and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or_default()
}

/// The OTLP headers (vault); none while the vault is locked.
fn headers(state: &AppState) -> Result<Vec<(String, String)>, String> {
    match state
        .vault
        .get_secret(Tier::Ops, settings::OTLP_HEADERS_SECRET)
    {
        Ok(Some(b)) => settings::parse_headers(&String::from_utf8_lossy(&b)),
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(format!("the OTLP headers cannot be read: {e}")),
    }
}

/// Push with a bound: the oldest goes when full.
fn push<T>(q: &mut VecDeque<T>, v: T, which: fn(&mut Status) -> &mut Health) {
    if q.len() >= BUFFER {
        q.pop_front();
        dropped(which, 1);
    }
    q.push_back(v);
}

fn finished(event_type: &str) -> bool {
    matches!(
        event_type,
        "job.succeeded"
            | "job.partial"
            | "job.failed"
            | "job.cancelled"
            | "restore.done"
            | "verify.failed"
    )
}

async fn span_of(state: &AppState, ev: &StoredEvent) -> Option<Span> {
    let job_id = ev.payload["job_id"].as_str()?.to_string();
    let id = job_id.clone();
    let row = state
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT j.kind, j.created_at, j.started_at, j.finished_at, s.name, d.name, j.error
                   FROM jobs j LEFT JOIN sources s ON s.id = j.source_id
                   LEFT JOIN destinations d ON d.id = j.destination_id WHERE j.id = ?1",
                [&id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                },
            )
            .ok())
        })
        .await
        .ok()
        .flatten()?;
    let (kind, created, started, finished_at, source, dest, error) = row;
    let p = |s: &str| crate::util::parse_rfc3339(s);
    let end = finished_at
        .as_deref()
        .and_then(p)
        .unwrap_or_else(crate::util::now);
    let start = started
        .as_deref()
        .or(Some(created.as_str()))
        .and_then(p)
        .unwrap_or(end);
    let mut attributes = vec![
        ("magpiebox.job.id".to_string(), job_id.clone()),
        ("magpiebox.job.kind".to_string(), kind.clone()),
        ("magpiebox.job.outcome".to_string(), ev.event_type.clone()),
    ];
    if let Some(s) = &source {
        attributes.push(("magpiebox.source".into(), s.clone()));
    }
    if let Some(d) = &dest {
        attributes.push(("magpiebox.destination".into(), d.clone()));
    }
    let name = match &source {
        Some(s) => format!("{kind} {s}"),
        None => kind,
    };
    Some(Span {
        job_id,
        name,
        start,
        end,
        ok: matches!(ev.event_type.as_str(), "job.succeeded" | "restore.done"),
        message: error.or_else(|| (ev.event_type == "job.partial").then(|| ev.body.clone())),
        attributes,
    })
}

pub async fn run(state: Arc<AppState>) {
    loop {
        let cfg = load(&state);
        let on = (cfg.syslog.enabled && !cfg.syslog.host.is_empty())
            || (cfg.otlp.enabled && !cfg.otlp.endpoint.is_empty());
        if !on {
            kick_cell().notified().await;
            continue;
        }
        // Runs until the settings change.
        tokio::select! {
            _ = kick_cell().notified() => {}
            _ = session(&state, cfg) => {}
        }
    }
}

async fn session(state: &Arc<AppState>, cfg: Settings) {
    let site = state.site_id.clone();
    let host = syslog::hostname();
    let syslog_on = cfg.syslog.enabled && !cfg.syslog.host.is_empty();
    let otlp_on = cfg.otlp.enabled && !cfg.otlp.endpoint.is_empty();
    let want_logs =
        (syslog_on && cfg.syslog.hub_logs) || (otlp_on && cfg.otlp.logs && cfg.otlp.hub_logs);
    let mut events = state.bus.subscribe();
    let mut hub_logs = want_logs.then(logs::subscribe);
    let mut sys = syslog_on.then(|| syslog::Sender::new(cfg.syslog.clone()));
    let facility = cfg.syslog.facility_code();
    let resource = otlp::resource(&site, &host);
    let mut client: Option<otlp::Client> = None;
    let mut sys_q: VecDeque<String> = VecDeque::new();
    let mut log_q: VecDeque<Log> = VecDeque::new();
    let mut span_q: VecDeque<Span> = VecDeque::new();
    let mut flush = tokio::time::interval(FLUSH);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let every = Duration::from_secs(u64::from(cfg.otlp.interval_seconds.max(10)));
    let mut metrics = tokio::time::interval(every);
    metrics.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let started =
        time::OffsetDateTime::from(std::time::SystemTime::now() - state.started.elapsed());

    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(ev) => {
                    if sys.is_some() && cfg.syslog.min_level.passes_event(&ev.severity) {
                        let t = crate::util::parse_rfc3339(&ev.created_at).unwrap_or_else(crate::util::now);
                        let text = if ev.body.is_empty() { ev.title.clone() } else { format!("{}: {}", ev.title, ev.body) };
                        push(&mut sys_q, syslog::format(facility, syslog::severity_of_event(&ev.severity), t, &host, &ev.event_type, &text), syslog_h);
                    }
                    if otlp_on && cfg.otlp.logs && cfg.otlp.min_level.passes_event(&ev.severity) {
                        let (n, txt) = otlp::event_severity(&ev.severity);
                        push(&mut log_q, Log {
                            time: crate::util::parse_rfc3339(&ev.created_at).unwrap_or_else(crate::util::now),
                            severity: n,
                            severity_text: txt,
                            body: if ev.body.is_empty() { ev.title.clone() } else { format!("{}: {}", ev.title, ev.body) },
                            attributes: vec![
                                ("event.name".into(), ev.event_type.clone()),
                                ("magpiebox.event.seq".into(), ev.seq.to_string()),
                                ("magpiebox.event.site".into(), ev.site_id.clone()),
                            ],
                        }, otlp_h);
                    }
                    if otlp_on && cfg.otlp.traces && finished(&ev.event_type)
                        && let Some(s) = span_of(state, &ev).await {
                        push(&mut span_q, s, otlp_h);
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    if sys.is_some() { dropped(syslog_h, n as usize) }
                    if otlp_on { dropped(otlp_h, n as usize) }
                }
                Err(RecvError::Closed) => return,
            },
            r = async {
                match hub_logs.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            }, if hub_logs.is_some() => match r {
                Ok(r) => take_log(&cfg, &r, facility, &host, sys.is_some(), otlp_on, &mut sys_q, &mut log_q),
                Err(RecvError::Lagged(n)) => {
                    if sys.is_some() { dropped(syslog_h, n as usize) }
                    if otlp_on { dropped(otlp_h, n as usize) }
                }
                Err(RecvError::Closed) => hub_logs = None,
            },
            _ = flush.tick() => {
                if let Some(s) = sys.as_mut() && !sys_q.is_empty() {
                    let batch: Vec<String> = sys_q.iter().take(BATCH).cloned().collect();
                    let r = s.send(&batch).await.map(|_| batch.len());
                    if r.is_ok() { sys_q.drain(..batch.len()); }
                    record(syslog_h, &r);
                }
                if otlp_on && (!log_q.is_empty() || !span_q.is_empty()) {
                    let Some(c) = otlp_client(state, &cfg, &mut client) else { continue };
                    if !log_q.is_empty() {
                        let batch: Vec<Log> = log_q.iter().take(BATCH).cloned().collect();
                        let r = c.post("logs", &otlp::logs_body(&resource, &batch)).await.map(|_| batch.len());
                        if r.is_ok() { log_q.drain(..batch.len()); }
                        record(otlp_h, &r);
                    }
                    if !span_q.is_empty() {
                        let batch: Vec<Span> = span_q.iter().take(BATCH).cloned().collect();
                        let r = c.post("traces", &otlp::traces_body(&resource, &batch)).await.map(|_| batch.len());
                        if r.is_ok() { span_q.drain(..batch.len()); }
                        record(otlp_h, &r);
                    }
                }
            }
            _ = metrics.tick(), if otlp_on && cfg.otlp.metrics => {
                let Some(c) = otlp_client(state, &cfg, &mut client) else { continue };
                match super::snapshot::take(state).await {
                    Ok(snap) => {
                        let mut out = super::metrics::Out::new(false);
                        super::metrics::render(&snap, &mut out);
                        let body = otlp::metrics_body(&resource, &out.families, crate::util::now(), started);
                        let r = c.post("metrics", &body).await.map(|_| 1);
                        record(otlp_h, &r);
                    }
                    Err(e) => record(otlp_h, &Err(format!("hub figures: {e}"))),
                }
            }
        }
    }
}

fn otlp_client<'a>(
    state: &AppState,
    cfg: &Settings,
    client: &'a mut Option<otlp::Client>,
) -> Option<&'a otlp::Client> {
    if client.is_none() {
        match headers(state).and_then(|h| otlp::Client::new(&cfg.otlp.endpoint, h)) {
            Ok(c) => *client = Some(c),
            Err(e) => {
                record(otlp_h, &Err(e));
                return None;
            }
        }
    }
    client.as_ref()
}

#[allow(clippy::too_many_arguments)]
fn take_log(
    cfg: &Settings,
    r: &LogRecord,
    facility: u8,
    host: &str,
    sys_on: bool,
    otlp_on: bool,
    sys_q: &mut VecDeque<String>,
    log_q: &mut VecDeque<Log>,
) {
    if sys_on && cfg.syslog.hub_logs && cfg.syslog.min_level.passes_log(r.level) {
        push(
            sys_q,
            syslog::format(
                facility,
                syslog::severity_of_log(r.level),
                r.time,
                host,
                "log",
                &logs::line(r),
            ),
            syslog_h,
        );
    }
    if otlp_on && cfg.otlp.logs && cfg.otlp.hub_logs && cfg.otlp.min_level.passes_log(r.level) {
        let (n, t) = otlp::log_severity(r.level);
        let mut attributes: Vec<(String, String)> =
            vec![("code.namespace".into(), r.target.clone())];
        attributes.extend(r.fields.iter().cloned());
        push(
            log_q,
            Log {
                time: r.time,
                severity: n,
                severity_text: t,
                body: r.message.clone(),
                attributes,
            },
            otlp_h,
        );
    }
}
