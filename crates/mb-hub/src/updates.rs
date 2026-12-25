//! Is there a newer MagpieBox? (ADR-013 B)
//!
//! Once a day (and on "Check now") the hub reads GitHub's release list,
//! picks the newest published release that is newer than itself and not
//! withdrawn, and checks that release's `SHA256SUMS.sig` with the release
//! key: only a signed release is offered. It sends nothing about the site
//! (a plain GET with a generic user agent). The result is kept in the
//! settings table and shown as a banner; a new release raises
//! `update.available` (a warning when it fixes a security problem), a
//! withdrawn running version `update.withdrawn`.
//!
//! Off with one setting (Settings › Updates), for sites without internet
//! or that want no outside calls.

use std::{sync::Arc, time::Duration};

use mb_core::{auth::Permission, events::EventType, events::Severity};
use mb_proto::release::{self, Offer};
use serde::{Deserialize, Serialize};

use crate::{
    db,
    error::{HubError, HubResult},
    events::NewEvent,
    service::Caller,
    state::AppState,
    util,
};

const ENABLED_KEY: &str = "updates_check";
const LAST_KEY: &str = "updates_last";
const EVERY: Duration = Duration::from_secs(24 * 3600);
/// Not during start-up.
const FIRST_AFTER: Duration = Duration::from_secs(120);

/// "Check now" and setting changes wake the loop.
#[derive(Debug, Default)]
pub struct Kick(tokio::sync::Notify);

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Last {
    pub checked_at: String,
    /// Why the check did not work (no network, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
    /// The version this hub runs was withdrawn: why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ours_withdrawn: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub current: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<Last>,
    /// How to upgrade this hub (shown with the banner).
    pub command: &'static str,
}

const COMMAND: &str = "sudo mbctl upgrade";

async fn enabled(state: &AppState) -> bool {
    state
        .db
        .call(|c| Ok(db::get_setting(c, ENABLED_KEY)?))
        .await
        .ok()
        .flatten()
        .is_none_or(|v| v != "off")
}

async fn last(state: &AppState) -> Option<Last> {
    state
        .db
        .call(|c| Ok(db::get_setting(c, LAST_KEY)?))
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
}

pub async fn status(state: &Arc<AppState>, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::Read)?;
    let enabled = enabled(state).await && state.cfg.updates.allowed();
    let mut last = last(state).await;
    // A banner never outlives the upgrade that answers it.
    if let Some(l) = &mut last
        && l.offer
            .as_ref()
            .is_some_and(|o| release::version_cmp(&o.version, env!("CARGO_PKG_VERSION")).is_le())
    {
        l.offer = None;
        l.ours_withdrawn = None;
    }
    Ok(Status {
        enabled,
        current: env!("CARGO_PKG_VERSION").into(),
        last: if enabled { last } else { None },
        command: COMMAND,
    })
}

#[derive(Debug, Deserialize)]
pub struct SetReq {
    pub enabled: bool,
}

pub async fn set(state: &Arc<AppState>, caller: &Caller, r: SetReq) -> HubResult<Status> {
    caller.require(Permission::ManageNotifications)?;
    let (actor, ip, on) = (caller.actor.clone(), caller.ip.clone(), r.enabled);
    state
        .write(move |tx| {
            db::set_setting(tx.conn, ENABLED_KEY, if on { "on" } else { "off" })?;
            tx.audit(
                &actor,
                "updates.set",
                None,
                Some(&ip),
                serde_json::json!({ "enabled": on }),
            )?;
            Ok(())
        })
        .await?;
    state.updates.0.notify_one();
    status(state, caller).await
}

/// "Check now".
pub async fn check_now(state: &Arc<AppState>, caller: &Caller) -> HubResult<Status> {
    caller.require(Permission::Operate)?;
    if !enabled(state).await || !state.cfg.updates.allowed() {
        return Err(HubError::Conflict(
            "checking for updates is turned off (Settings › Updates, or [updates] check in hub.toml)"
                .into(),
        ));
    }
    check(state).await;
    status(state, caller).await
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        // Nothing about the site: no version, no host name.
        .user_agent("MagpieBox")
        .build()
        .map_err(|e| e.to_string())
}

async fn get(c: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let r = c
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("could not reach {}: {}", host(url), e.without_url()))?;
    if !r.status().is_success() {
        return Err(format!("{} answered {}", host(url), r.status()));
    }
    let b = r.bytes().await.map_err(|e| e.without_url().to_string())?;
    if b.len() > limit {
        return Err(format!("{} sent more than {limit} bytes", host(url)));
    }
    Ok(b.to_vec())
}

fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "GitHub".into())
}

/// One check: GitHub's release list, then the signature of the newest
/// offer, read from that release on GitHub.
pub async fn fetch(ours: &str) -> Last {
    fetch_with_key(
        &release::list_url(20),
        ours,
        release::release_key(),
        &release::download_prefix(),
    )
    .await
}

/// `downloads`: the start every file link must have (GitHub's release
/// downloads of this repository; tests use a local server).
async fn fetch_with_key(url: &str, ours: &str, key: &str, downloads: &str) -> Last {
    let mut last = Last {
        checked_at: util::now_str(),
        ..Last::default()
    };
    let result = async {
        let c = client()?;
        let list: Vec<release::GhRelease> =
            serde_json::from_slice(&get(&c, url, 4 << 20).await?)
                .map_err(|e| format!("the release list is not readable: {e}"))?;
        let a = release::assess(&list, ours);
        last.ours_withdrawn = a.ours_withdrawn;
        let mut why = None;
        for o in a.offers.into_iter().take(3) {
            if !o.sums_url.starts_with(downloads) || !o.sig_url.starts_with(downloads) {
                why = Some(format!(
                    "release {} points outside GitHub's release downloads: not used",
                    o.version
                ));
                continue;
            }
            let checked = async {
                let sums = get(&c, &o.sums_url, 1 << 20).await?;
                let sig = get(&c, &o.sig_url, 64 << 10).await?;
                release::verify(
                    key,
                    release::NAMESPACE,
                    &sums,
                    &String::from_utf8_lossy(&sig),
                )
            }
            .await;
            match checked {
                Ok(()) => return Ok(Some(o)),
                Err(e) => {
                    why = Some(format!(
                        "release {} is not signed by the release key: {e}",
                        o.version
                    ))
                }
            }
        }
        match why {
            Some(e) => Err(e),
            None => Ok(None),
        }
    }
    .await;
    match result {
        Ok(o) => last.offer = o,
        Err(e) => last.error = Some(e),
    }
    last
}

async fn check(state: &Arc<AppState>) {
    let ours = env!("CARGO_PKG_VERSION");
    let now = fetch(ours).await;
    if let Some(e) = &now.error {
        tracing::info!(error = %e, "update check did not work");
    }
    let before = last(state).await.unwrap_or_default();
    let new_offer = now
        .offer
        .clone()
        .filter(|o| before.offer.as_ref().map(|b| &b.version) != Some(&o.version));
    let new_withdrawn = now
        .ours_withdrawn
        .clone()
        .filter(|_| before.ours_withdrawn.is_none());
    // A failed check keeps what the last good one found.
    let keep = if now.error.is_some() {
        Last {
            checked_at: now.checked_at.clone(),
            error: now.error.clone(),
            ..before.clone()
        }
    } else {
        now.clone()
    };
    let json = serde_json::to_string(&keep).unwrap_or_default();
    let _ = state
        .write(move |tx| {
            db::set_setting(tx.conn, LAST_KEY, &json)?;
            if let Some(o) = &new_offer {
                let mut ev = NewEvent::new(
                    EventType::UpdateAvailable,
                    format!("MagpieBox {} is available", o.version),
                    match &o.security {
                        Some(s) => format!("It fixes a security problem: {s}. Upgrade with: {COMMAND}"),
                        None => format!("This hub runs {ours}. Upgrade with: {COMMAND}"),
                    },
                )
                .with_payload(serde_json::json!({ "version": o.version, "url": o.url }));
                if o.security.is_some() {
                    ev = ev.with_severity(Severity::Warning);
                }
                tx.emit(ev)?;
            }
            if let Some(why) = &new_withdrawn {
                tx.emit(NewEvent::new(
                    EventType::UpdateWithdrawn,
                    format!("MagpieBox {ours}, which this hub runs, was withdrawn"),
                    format!("{why}. Upgrade to a newer release, or go back with: sudo mbctl upgrade --rollback"),
                ))?;
            }
            Ok(())
        })
        .await;
}

pub async fn run(state: Arc<AppState>) {
    // `[updates] check = false`: never check (tests; sites that want no
    // outside calls can also turn it off in Settings).
    if !state.cfg.updates.allowed() {
        return;
    }
    tokio::select! {
        () = tokio::time::sleep(FIRST_AFTER) => {}
        () = state.updates.0.notified() => {}
    }
    loop {
        if enabled(&state).await {
            check(&state).await;
        }
        tokio::select! {
            () = tokio::time::sleep(EVERY) => {}
            () = state.updates.0.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get as route};

    // The throwaway key and signature of mb_proto::release's tests.
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIwJE5qeD6Wn8YLJK1xQ/xGfIdb+ZZUkSaY79SJV489o test";
    const SUMS: &str = "abc123  linux-x86_64/mb-agent\n";
    const SIG: &str = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgjAkTmp4PpafxgskrXFD/EZ8h1v
5llSRJpjv1IlXjz2gAAAARbWFncGllYm94LXJlbGVhc2UAAAAAAAAABnNoYTUxMgAAAFMA
AAALc3NoLWVkMjU1MTkAAABA6Ga8TZnrcAe3HWLEhe696BjGxFXBMvShtFhpXJf5kEMb60
IxIBrff07b8AdbvsdYCvsjtXbP4r1aQwqjQYaZDQ==
-----END SSH SIGNATURE-----
";

    async fn serve(list: serde_json::Value) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let app = Router::new()
            .route("/releases", route(move || async move { axum::Json(list) }))
            .route("/good/SHA256SUMS", route(|| async { SUMS }))
            .route("/good/SHA256SUMS.sig", route(|| async { SIG }))
            .route("/bad/SHA256SUMS", route(|| async { "something else\n" }))
            .route("/bad/SHA256SUMS.sig", route(|| async { SIG }));
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        base
    }

    fn release(base: &str, tag: &str, dir: &str, body: &str) -> serde_json::Value {
        serde_json::json!({
            "tag_name": tag, "body": body, "html_url": format!("{base}/{tag}"),
            "draft": false, "prerelease": false,
            "assets": [
                { "name": "SHA256SUMS", "browser_download_url": format!("{base}/{dir}/SHA256SUMS") },
                { "name": "SHA256SUMS.sig", "browser_download_url": format!("{base}/{dir}/SHA256SUMS.sig") }
            ]
        })
    }

    #[tokio::test]
    async fn a_signed_newer_release_is_offered_and_a_forged_one_is_not() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let base = serve(serde_json::Value::Null).await;
        // Signed and newer, with a security mark.
        let base2 = {
            let l = serde_json::json!([
                release(&base, "v1.2.0", "good", "Security: fixes F-009"),
                release(&base, "v1.0.0", "good", "Withdrawn: broke restores"),
            ]);
            serve(l).await
        };
        // The list comes from base2; the files from base.
        let list_url = format!("{base2}/releases");
        let files = format!("{base}/");
        let last = fetch_with_key(&list_url, "1.0.0", KEY, &files).await;
        assert_eq!(last.error, None, "{last:?}");
        let o = last.offer.unwrap();
        assert_eq!(o.version, "1.2.0");
        assert_eq!(o.security.as_deref(), Some("fixes F-009"));
        assert_eq!(last.ours_withdrawn.as_deref(), Some("broke restores"));
        // Up to date: nothing offered.
        assert!(
            fetch_with_key(&list_url, "1.2.0", KEY, &files)
                .await
                .offer
                .is_none()
        );
        // Checksums that do not match their signature: refused.
        let base3 = serve(serde_json::json!([release(&base, "v2.0.0", "bad", "")])).await;
        let last = fetch_with_key(&format!("{base3}/releases"), "1.0.0", KEY, &files).await;
        assert!(last.offer.is_none());
        assert!(last.error.unwrap().contains("not signed"));
        // No network: an error, no offer.
        let last = fetch_with_key("http://127.0.0.1:9/releases", "1.0.0", KEY, &files).await;
        assert!(last.offer.is_none() && last.error.is_some());
        // Signed, but its files are somewhere other than the release
        // downloads: never fetched, never offered.
        let last = fetch_with_key(
            &list_url,
            "1.0.0",
            KEY,
            "https://github.com/x/y/releases/download/",
        )
        .await;
        assert!(last.offer.is_none());
        let e = last.error.clone().unwrap_or_default();
        assert!(e.contains("outside GitHub"), "{last:?}");
    }
}
