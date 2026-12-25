//! Heartbeat (Phase 8): a push URL of an outside monitor (Uptime Kuma,
//! healthchecks.io, Gatus, …) that the hub calls every few minutes while it
//! is healthy: running, vault unlocked, restic usable. When it is not, the
//! ping is skipped and the monitor raises the alarm by itself, which also
//! covers a hub that is down or cannot reach the network.
//!
//! The URL usually carries a token, so it is kept in the vault (ops tier);
//! the API shows only its host.

use std::{sync::Arc, time::Duration};

use mb_core::auth::Permission;
use serde::Serialize;

use crate::{
    db,
    error::{HubError, HubResult},
    service::Caller,
    state::AppState,
    util,
    vault::{Tier, VaultState},
};

const SECRET: &str = "heartbeat/url";
const EVERY_KEY: &str = "heartbeat_every_minutes";

#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub configured: bool,
    /// Only the host of the URL.
    pub host: Option<String>,
    pub every_minutes: u32,
    pub last_at: Option<String>,
    /// "sent", "skipped: <why>" or "failed: <why>".
    pub last_result: Option<String>,
}

/// The last ping, in memory (shown on the settings page), and the signal
/// that the settings changed (the loop then starts over at once instead
/// of sleeping out the old interval, which may be a day).
#[derive(Debug, Default)]
pub struct Last(
    std::sync::Mutex<Option<(String, String)>>,
    tokio::sync::Notify,
);

fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .host_str()
        .map(str::to_string)
}

async fn url(state: &Arc<AppState>) -> HubResult<Option<String>> {
    let v = state
        .blocking(|s| s.vault.get_secret(Tier::Ops, SECRET))
        .await?;
    Ok(v.map(|b| String::from_utf8_lossy(&b).into_owned()))
}

async fn every(state: &Arc<AppState>) -> u32 {
    state
        .db
        .call(|c| Ok(db::get_setting(c, EVERY_KEY)?))
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5)
}

pub async fn status(state: &Arc<AppState>, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::Read)?;
    let u = url(state).await?;
    let last = state.heartbeat.0.lock().ok().and_then(|l| l.clone());
    Ok(Status {
        configured: u.is_some(),
        host: u.as_deref().and_then(host_of),
        every_minutes: every(state).await,
        last_at: last.as_ref().map(|l| l.0.clone()),
        last_result: last.map(|l| l.1),
    })
}

/// Set (or with `None` remove) the push URL and the interval.
pub async fn set(
    state: &Arc<AppState>,
    caller: &Caller,
    push_url: Option<String>,
    every_minutes: u32,
) -> HubResult<Status> {
    caller.require(Permission::ManageNotifications)?;
    if !(1..=1440).contains(&every_minutes) {
        return Err(HubError::BadRequest("ping every 1 to 1440 minutes".into()));
    }
    let push_url = push_url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    if let Some(u) = &push_url {
        let ok = reqwest::Url::parse(u)
            .is_ok_and(|p| matches!(p.scheme(), "https" | "http") && p.host_str().is_some());
        if !ok || u.len() > 2048 {
            return Err(HubError::BadRequest(
                "the push URL must start with https:// or http://".into(),
            ));
        }
    }
    let (actor, ip, host, m) = (
        caller.actor.clone(),
        caller.ip.clone(),
        push_url.as_deref().and_then(host_of),
        every_minutes,
    );
    match push_url {
        Some(u) => {
            state
                .blocking(move |s| s.vault.put_secret(Tier::Ops, SECRET, u.as_bytes()))
                .await?
        }
        None => {
            state
                .blocking(|s| Ok(s.vault.delete_secret(SECRET)?))
                .await?
        }
    }
    state
        .write(move |tx| {
            db::set_setting(tx.conn, EVERY_KEY, &m.to_string())?;
            tx.audit(
                &actor,
                "heartbeat.set",
                host.as_deref(),
                Some(&ip),
                serde_json::json!({ "host": host, "every_minutes": m }),
            )?;
            Ok(())
        })
        .await?;
    state.heartbeat.1.notify_one();
    status(state, caller).await
}

/// Why the hub should not say it is fine now, if so.
async fn unhealthy(state: &Arc<AppState>) -> Option<String> {
    if !matches!(state.vault.state(), Ok(VaultState::Unlocked)) {
        return Some("the vault is locked".into());
    }
    if let Err(e) = state.backups.restic() {
        return Some(format!("restic is not usable: {e}"));
    }
    None
}

/// Ping once (or skip with the reason). Returns the result recorded.
pub async fn ping(state: &Arc<AppState>) -> HubResult<Option<String>> {
    let Some(u) = url(state).await? else {
        return Ok(None);
    };
    let result = match unhealthy(state).await {
        Some(why) => format!("skipped: {why}"),
        None => {
            let client = mb_notify::outbound::client_builder(Duration::from_secs(15))
                .build()
                .map_err(|e| HubError::Internal(e.into()))?;
            match mb_notify::outbound::check_url(&u) {
                Err(e) => format!("failed: {e}"),
                Ok(()) => match client.get(&u).send().await {
                    Ok(r) if r.status().is_success() => "sent".to_string(),
                    Ok(r) => format!("failed: the monitor answered {}", r.status()),
                    Err(e) => format!("failed: {}", e.without_url()),
                },
            }
        }
    };
    if let Ok(mut l) = state.heartbeat.0.lock() {
        *l = Some((util::now_str(), result.clone()));
    }
    if !result.starts_with("sent") {
        tracing::warn!(result = %result, "heartbeat not sent");
    }
    Ok(Some(result))
}

pub async fn test(state: &Arc<AppState>, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::Operate)?;
    ping(state).await?;
    status(state, caller).await
}

pub async fn run(state: Arc<AppState>) {
    loop {
        let m = every(&state).await;
        let _ = ping(&state).await;
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(u64::from(m.max(1)) * 60)) => {}
            () = state.heartbeat.1.notified() => {}
        }
    }
}
