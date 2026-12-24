//! `mbctl snmp-pass`: answers snmpd's `pass_persist` protocol with the
//! hub's figures (MAGPIEBOX-MIB), so any SNMP manager can poll MagpieBox
//! through the machine's own snmpd: net-snmp handles SNMPv1/v2c/v3,
//! access control and encryption; this only maps numbers to OIDs.
//!
//! snmpd.conf: `pass_persist .1.3.6.1.4.1.8072.9999.9999.7 /usr/local/bin/mbctl
//! --config /var/lib/snmp/magpiebox.json snmp-pass`

use std::{
    io::{BufRead, Write},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::Value;

pub const DEFAULT_BASE: &str = "1.3.6.1.4.1.8072.9999.9999.7";
/// snmpwalk asks for every OID in turn: one hub request per walk.
const CACHE: Duration = Duration::from_secs(15);

pub type Oid = Vec<u32>;

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Str(String),
    Int(i64),
    Gauge(u64),
    Counter64(u64),
    Ticks(u64),
}

impl Val {
    fn kind(&self) -> &'static str {
        match self {
            Val::Str(_) => "string",
            Val::Int(_) => "integer",
            Val::Gauge(_) => "gauge",
            Val::Counter64(_) => "counter64",
            Val::Ticks(_) => "timeticks",
        }
    }
    fn text(&self) -> String {
        match self {
            // One line: snmpd reads the value up to the newline.
            Val::Str(s) => s
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(255)
                .collect(),
            Val::Int(i) => i.to_string(),
            Val::Gauge(g) => (*g).min(u64::from(u32::MAX)).to_string(),
            Val::Counter64(c) | Val::Ticks(c) => c.to_string(),
        }
    }
}

pub fn parse_oid(s: &str) -> Option<Oid> {
    let s = s.trim().trim_start_matches('.');
    if s.is_empty() {
        return Some(Vec::new());
    }
    s.split('.').map(|p| p.parse().ok()).collect()
}

fn dotted(o: &[u32]) -> String {
    o.iter().map(|n| format!(".{n}")).collect()
}

fn truth(b: bool) -> Val {
    Val::Int(if b { 1 } else { 2 })
}

fn n(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or(0)
}

/// One table column: its value in a row.
type Col = fn(&Value) -> Val;

fn mib(r: &Value, k: &str) -> Val {
    Val::Gauge(r[k].as_u64().unwrap_or(0) / (1024 * 1024))
}

/// Every OID under the base, sorted (relative to the base).
pub fn tree(s: &Value) -> Vec<(Oid, Val)> {
    let mut t: Vec<(Oid, Val)> = Vec::new();
    let runs = |k: &str| s["jobs_24h"][k].as_u64().unwrap_or(0);
    let scalars: Vec<Val> = vec![
        Val::Str(s["version"].as_str().unwrap_or("").into()),
        Val::Str(s["site"].as_str().unwrap_or("").into()),
        Val::Ticks(n(s, "uptime_seconds").saturating_mul(100)),
        truth(s["vault_unlocked"].as_bool().unwrap_or(false)),
        truth(s["restic_available"].as_bool().unwrap_or(false)),
        Val::Int(n(s, "health") as i64),
        Val::Gauge(n(s, "issues_error")),
        Val::Gauge(n(s, "issues_warning")),
        Val::Gauge(n(s, "jobs_running")),
        Val::Gauge(n(s, "jobs_waiting_for_disk")),
        Val::Gauge(runs("succeeded")),
        Val::Gauge(runs("partial")),
        Val::Gauge(runs("failed")),
        Val::Gauge(runs("missed")),
        Val::Gauge(n(s, "plug_requests_open")),
        Val::Gauge(n(s, "disks_waiting")),
        Val::Gauge(s["deliveries"]["failed"].as_u64().unwrap_or(0)),
        Val::Counter64(n(s, "events_total")),
        Val::Gauge(n(s, "agents_total")),
        Val::Gauge(n(s, "agents_offline")),
        Val::Gauge(n(s, "peers_active")),
        Val::Gauge(n(s, "peers_stale")),
    ];
    for (i, v) in scalars.into_iter().enumerate() {
        t.push((vec![1, i as u32 + 1, 0], v));
    }
    let empty = Vec::new();
    // Tables are column by column (that is SNMP's order), rows numbered
    // from 1 in the hub's order.
    let sources = s["sources"].as_array().unwrap_or(&empty);
    // Column 1 is the index: not-accessible, so not served.
    let src_cols: [Col; 5] = [
        |r| Val::Str(r["name"].as_str().unwrap_or("").into()),
        |r| truth(r["enabled"].as_bool().unwrap_or(false)),
        |r| Val::Gauge(r["last_success"].as_u64().unwrap_or(0)),
        |r| {
            Val::Int(match r["last_ok"].as_bool() {
                Some(true) => 0,
                Some(false) => 2,
                None => 1,
            })
        },
        |r| Val::Gauge(r["snapshots"].as_u64().unwrap_or(0)),
    ];
    for (c, f) in src_cols.iter().enumerate() {
        for (i, r) in sources.iter().enumerate() {
            t.push((vec![3, 1, c as u32 + 2, i as u32 + 1], f(r)));
        }
    }
    let dests = s["destinations"].as_array().unwrap_or(&empty);
    let dst_cols: [Col; 9] = [
        |r| Val::Str(r["name"].as_str().unwrap_or("").into()),
        |r| Val::Str(r["kind"].as_str().unwrap_or("").into()),
        |r| Val::Str(r["class"].as_str().unwrap_or("").into()),
        |r| truth(r["available"].as_bool().unwrap_or(false)),
        |r| {
            Val::Int(match (r["health"].as_str(), r["state"].as_str()) {
                (Some("ok"), _) => 0,
                (Some("failing"), _) | (_, Some("quarantine")) => 2,
                _ => 1,
            })
        },
        |r| mib(r, "size_bytes"),
        |r| mib(r, "free_bytes"),
        |r| Val::Gauge(r["oldest_verify"].as_u64().unwrap_or(0)),
        |r| Val::Str(r["state"].as_str().unwrap_or("").into()),
    ];
    for (c, f) in dst_cols.iter().enumerate() {
        for (i, r) in dests.iter().enumerate() {
            t.push((vec![4, 1, c as u32 + 2, i as u32 + 1], f(r)));
        }
    }
    t.sort_by(|a, b| a.0.cmp(&b.0));
    t
}

/// GET and GETNEXT on the tree; `oid` is absolute.
pub fn answer(base: &[u32], t: &[(Oid, Val)], cmd: &str, oid: &[u32]) -> Option<(Oid, Val)> {
    let full = |rel: &Oid| -> Oid { base.iter().chain(rel.iter()).copied().collect() };
    match cmd {
        "get" => {
            let rel = oid.strip_prefix(base)?;
            t.iter()
                .find(|(o, _)| o.as_slice() == rel)
                .map(|(o, v)| (full(o), v.clone()))
        }
        "getnext" => t
            .iter()
            .map(|(o, v)| (full(o), v))
            .find(|(o, _)| o.as_slice() > oid)
            .map(|(o, v)| (o, v.clone())),
        _ => None,
    }
}

pub async fn run(client: reqwest::Client, url: String, token: String, base: &str) -> Result<()> {
    let base = parse_oid(base)
        .filter(|b| !b.is_empty())
        .context("--base must be a dotted OID")?;
    let mut cached: Option<(Instant, Vec<(Oid, Val)>)> = None;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    let mut lines = stdin.lock().lines();
    while let Some(line) = lines.next() {
        let cmd = line?.trim().to_ascii_lowercase();
        match cmd.as_str() {
            "" => continue,
            "ping" => {
                writeln!(out, "PONG")?;
                out.flush()?;
                continue;
            }
            "get" | "getnext" | "set" => {}
            _ => {
                writeln!(out, "NONE")?;
                out.flush()?;
                continue;
            }
        }
        let oid_line = lines.next().transpose()?.unwrap_or_default();
        if cmd == "set" {
            // set: OID line, then the value line; nothing is writable.
            let _ = lines.next();
            writeln!(out, "not-writable")?;
            out.flush()?;
            continue;
        }
        let Some(oid) = parse_oid(&oid_line) else {
            writeln!(out, "NONE")?;
            out.flush()?;
            continue;
        };
        if cached.as_ref().is_none_or(|(at, _)| at.elapsed() > CACHE) {
            match fetch(&client, &url, &token).await {
                Ok(v) => cached = Some((Instant::now(), tree(&v))),
                Err(e) => {
                    // snmpd logs our stderr; the manager sees noSuchObject.
                    eprintln!("mbctl snmp-pass: {e:#}");
                    cached = None;
                }
            }
        }
        let reply = cached
            .as_ref()
            .and_then(|(_, t)| answer(&base, t, &cmd, &oid));
        match reply {
            Some((o, v)) => writeln!(out, "{}\n{}\n{}", dotted(&o), v.kind(), v.text())?,
            None => writeln!(out, "NONE")?,
        }
        out.flush()?;
    }
    Ok(())
}

async fn fetch(c: &reqwest::Client, url: &str, token: &str) -> Result<Value> {
    let r = c
        .get(url)
        .bearer_auth(token)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .context("the hub is not answering")?;
    if !r.status().is_success() {
        anyhow::bail!("the hub answered {}", r.status());
    }
    Ok(r.json().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap() -> Value {
        serde_json::json!({
            "version": "1.2.0", "site": "home", "uptime_seconds": 61, "vault_unlocked": true,
            "restic_available": true, "health": 1, "issues_error": 0, "issues_warning": 2,
            "jobs_running": 1, "jobs_waiting_for_disk": 0, "jobs_24h": {"succeeded": 5, "failed": 1},
            "plug_requests_open": 0, "disks_waiting": 1, "deliveries": {"failed": 3}, "events_total": 900,
            "agents_total": 2, "agents_offline": 1, "peers_active": 0, "peers_stale": 0,
            "sources": [{"name": "documents", "enabled": true, "last_success": 1800000000, "last_ok": true, "snapshots": 12},
                        {"name": "mail\nserver", "enabled": false, "last_success": null, "last_ok": null, "snapshots": 0}],
            "destinations": [{"name": "nas", "kind": "local_path", "class": "online", "available": true,
                              "health": "ok", "state": "active", "size_bytes": 2147483648u64, "free_bytes": 1073741824u64, "oldest_verify": null}]
        })
    }

    #[test]
    fn walks_in_order_and_answers_gets() {
        let base = parse_oid(DEFAULT_BASE).unwrap();
        let t = tree(&snap());
        // A walk from the base visits everything once, in order.
        let mut at = base.clone();
        let mut seen = Vec::new();
        while let Some((o, v)) = answer(&base, &t, "getnext", &at) {
            seen.push((o.clone(), v));
            at = o;
        }
        assert_eq!(seen.len(), t.len());
        assert_eq!(seen[0].0, [base.clone(), vec![1, 1, 0]].concat());
        assert_eq!(seen[0].1, Val::Str("1.2.0".into()));
        let get = |rel: &[u32]| {
            answer(&base, &t, "get", &[base.clone(), rel.to_vec()].concat()).map(|x| x.1)
        };
        assert_eq!(get(&[1, 3, 0]), Some(Val::Ticks(6100)));
        assert_eq!(get(&[1, 13, 0]), Some(Val::Gauge(1)));
        assert_eq!(get(&[1, 17, 0]), Some(Val::Gauge(3)));
        assert_eq!(get(&[3, 1, 2, 2]).unwrap().text(), "mail server");
        assert_eq!(get(&[3, 1, 5, 2]), Some(Val::Int(1)));
        assert_eq!(get(&[4, 1, 7, 1]), Some(Val::Gauge(2048)));
        assert_eq!(get(&[1, 99, 0]), None);
        assert_eq!(get(&[3, 1, 1, 1]), None, "the index is not-accessible");
        // Past the end: NONE.
        assert!(answer(&base, &t, "getnext", &[base.clone(), vec![9]].concat()).is_none());
        // Before the base: the first object.
        assert_eq!(answer(&base, &t, "getnext", &[1, 3]).unwrap().0, seen[0].0);
    }
}
