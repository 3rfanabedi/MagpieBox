//! HTTP server: routing, accept loop (TLS or plain), security headers.

pub mod agents;
pub mod api;
pub mod assurance;
pub mod auth;
pub mod backups;
pub mod databases;
pub mod destinations;
pub mod disks;
pub mod hypervisors;
pub mod monitoring;
pub mod ops;
pub mod peers;
pub mod schedules;
pub mod selfbackup;
pub mod sources;
pub mod sse;
pub mod ui;
pub mod updates;

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    extract::{Path, Request},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post, put},
};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

use crate::state::AppState;

/// Peer address of the connection, inserted by the accept loop.
#[derive(Debug, Clone, Copy)]
pub struct ClientAddr(pub SocketAddr);

/// The web app (MagpieBox design system + React), see `ui/README.md`.
#[derive(rust_embed::RustEmbed)]
#[folder = "ui/"]
struct UiAssets;

pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/me", get(api::me))
        .route("/status", get(api::status))
        .route("/auth/token", post(api::create_token_with_password))
        .route("/events", get(api::list_events))
        .route("/events/stream", get(sse::stream))
        .route("/events/test", post(api::test_event))
        .route("/audit", get(api::audit))
        .route("/vault/unlock", post(api::vault_unlock))
        .route("/vault/lock", post(api::vault_lock))
        .route("/vault/mode", post(api::vault_mode))
        .route("/vault/passphrase", post(api::vault_passphrase))
        .route("/account/password", post(api::account_password))
        .route("/account/totp/start", post(api::totp_start))
        .route("/account/totp/confirm", post(api::totp_confirm))
        .route("/account/totp/disable", post(api::totp_disable))
        .route("/recovery-kit", post(api::recovery_kit))
        .route("/assurance/copies", get(assurance::api_copies))
        .route("/reports", get(assurance::api_reports))
        .route("/settings/site", put(api::set_site_name))
        .route("/system/tools", get(api::system_tools))
        .route(
            "/monitoring/snmp-polling",
            get(api::snmp_polling).put(api::set_snmp_polling),
        )
        .route(
            "/settings/heartbeat",
            get(assurance::api_heartbeat).put(assurance::api_set_heartbeat),
        )
        .route(
            "/settings/heartbeat/test",
            post(assurance::api_test_heartbeat),
        )
        .route("/search", get(assurance::api_search))
        .route("/peer/search", get(assurance::peer_search))
        .route("/backup-jobs/{id}/copy-rule", put(assurance::api_set_rule))
        .route("/backup-jobs/{id}/drill", put(assurance::api_set_drill))
        .route(
            "/backup-jobs/{id}/drill-now",
            post(assurance::api_drill_now),
        )
        .route(
            "/destinations/{id}/offsite",
            put(assurance::api_set_offsite),
        )
        .route(
            "/account/tokens",
            get(api::list_tokens).post(api::create_token),
        )
        .route("/account/tokens/{id}/revoke", post(api::revoke_token))
        .route(
            "/notifications/channels",
            get(api::list_channels).post(api::create_channel),
        )
        .route("/notifications/channels/{id}", delete(api::delete_channel))
        .route(
            "/notifications/recipients",
            get(api::list_recipients).post(api::create_recipient),
        )
        .route(
            "/notifications/recipients/{id}",
            delete(api::delete_recipient),
        )
        .route(
            "/notifications/routes",
            get(api::list_routes).post(api::create_route),
        )
        .route("/notifications/routes/{id}", delete(api::delete_route))
        .route("/notifications/deliveries", get(api::list_deliveries))
        .route(
            "/destinations",
            get(destinations::api_list).post(destinations::api_create),
        )
        .route("/destinations/test", post(destinations::api_test_new))
        .route("/destinations/browse", post(destinations::api_browse_new))
        .route(
            "/destinations/{id}/folders",
            post(destinations::api_browse_saved),
        )
        .route(
            "/destinations/{id}",
            get(destinations::api_get)
                .put(destinations::api_update)
                .delete(destinations::api_delete),
        )
        .route(
            "/destinations/{id}/host-key",
            post(destinations::api_confirm_host_key),
        )
        .route(
            "/destinations/{id}/secret",
            put(destinations::api_set_secret),
        )
        .route(
            "/destinations/{id}/{action}",
            post(destinations::api_action),
        )
        .route(
            "/schedules",
            get(schedules::api_list).post(schedules::api_create),
        )
        .route(
            "/schedules/{id}",
            put(schedules::api_update).delete(schedules::api_delete),
        )
        .route("/schedules/preview", get(schedules::api_preview))
        .route("/schedules/calendar", get(schedules::api_calendar))
        .route("/plug-requests", get(schedules::api_plug_requests))
        .route("/plan/dry-run", get(schedules::api_dry_run))
        .route("/plan/forecast", get(schedules::api_forecast))
        .route("/disks", get(disks::api_list))
        .route("/disks/{id}", get(disks::api_get).delete(disks::api_remove))
        .route("/disks/{id}/approve-format", post(disks::api_approve))
        .route("/disks/{id}/partitions", get(disks::api_partitions))
        .route("/disks/{id}/folders", post(disks::api_folders))
        .route("/disks/{id}/use-folder", post(disks::api_use_folder))
        .route("/disks/{id}/eject", post(disks::api_eject))
        .route("/disks/{id}/consolidate", post(assurance::api_consolidate))
        .route(
            "/disks/{id}/confirm-hardware",
            post(disks::api_confirm_hardware),
        )
        .route(
            "/disks/{id}/checks",
            get(disks::api_checks).post(disks::api_check_start),
        )
        .route("/disks/{id}/checks/stop", post(disks::api_check_stop))
        .route(
            "/disks/{id}/smart-accept",
            post(disks::api_smart_accept).delete(disks::api_smart_accept_clear),
        )
        .route("/disks/{id}/label.svg", get(disks::label_svg))
        .route("/disks/label-sizes", get(disks::api_label_sizes))
        .route("/disks/{id}/{action}", post(disks::api_admin_action))
        .route("/devices", get(disks::api_devices))
        .route("/devices/rescan", post(disks::api_rescan_devices))
        .route(
            "/allow-rules",
            get(disks::api_rules).post(disks::api_add_rule),
        )
        .route("/allow-rules/{id}", delete(disks::api_delete_rule))
        .route("/backup/status", get(backups::api_status))
        .route(
            "/policies",
            get(backups::api_policies).post(backups::api_create_policy),
        )
        .route(
            "/policies/{id}",
            put(backups::api_update_policy).delete(backups::api_delete_policy),
        )
        .route(
            "/backup-jobs",
            get(backups::api_sources).post(backups::api_create_source),
        )
        .route(
            "/backup-jobs/{id}",
            get(backups::api_source)
                .put(backups::api_update_source)
                .delete(backups::api_delete_source),
        )
        .route("/backup-jobs/setup", post(backups::api_setup_job))
        .route("/backup-jobs/{id}/backup", post(backups::api_backup_now))
        .route(
            "/backup-jobs/{id}/restore-point-in-time",
            post(backups::api_restore_point_in_time),
        )
        .route("/peers", get(peers::api_list).post(peers::api_pair))
        .route(
            "/peers/{id}",
            put(peers::api_update).delete(peers::api_remove),
        )
        .route("/peers/{id}/confirm", post(peers::api_confirm))
        .route("/peers/{id}/inventory", get(peers::api_inventory))
        .route("/peers/{id}/refresh", post(peers::api_refresh))
        .route("/peers/{id}/act", post(peers::api_act))
        .route("/peers/approvals", get(peers::api_approvals))
        .route("/peers/scan", post(peers::api_scan))
        .route("/peer/whoami", get(peers::peer_whoami))
        .route("/peers/approvals/{id}", post(peers::api_decide))
        .route("/peer/act", post(peers::peer_act))
        .route("/peer/hello", post(peers::peer_hello))
        .route("/peer/claim", post(peers::peer_claim))
        .route("/peer/inventory", get(peers::peer_inventory))
        .route("/peer/events", get(peers::peer_events))
        .route("/peer/unlink", post(peers::peer_unlink))
        .route("/peer/repo/{dest}/", any(peers::peer_repo_root))
        .route("/peer/repo/{dest}/{*rest}", any(peers::peer_repo))
        .route("/peer/plug-request", post(peers::peer_plug_request))
        .route("/peer/plug-request/done", post(peers::peer_plug_done))
        .route("/peer/hub-backup", put(selfbackup::peer_put))
        .route("/hub-backup", get(selfbackup::api_status))
        .route("/hub-backup/run", post(selfbackup::api_run))
        .route("/hub-backup/{which}/{file}", get(selfbackup::api_download))
        .route("/repositories", get(backups::api_repositories))
        .route("/repositories/{repo}/find", get(backups::api_find))
        .route(
            "/repositories/{repo}/snapshots/{id}/files",
            get(backups::api_snapshot_files),
        )
        .route(
            "/repositories/{repo}/snapshots/{id}/restore",
            post(backups::api_restore),
        )
        .route(
            "/repositories/{repo}/snapshots/{id}/restore-guest",
            post(backups::api_restore_guest),
        )
        .route(
            "/repositories/{repo}/snapshots/{id}/restore-database",
            post(backups::api_restore_database),
        )
        .route("/snapshots", get(backups::api_snapshots))
        .route("/jobs", get(backups::api_jobs))
        .route("/jobs/{id}", get(backups::api_job))
        .route("/jobs/{id}/cancel", post(backups::api_cancel_job))
        .route("/jobs/{id}/dismiss", post(backups::api_dismiss_job))
        .route("/agents", get(agents::api_list))
        .route("/agents/tokens", post(agents::api_create_token))
        .route("/agents/install", get(agents::api_install))
        .route("/agents/{id}/revoke", post(agents::api_revoke))
        .route("/agents/{id}/upgrade", post(agents::api_upgrade))
        .route("/updates", get(updates::api_status).put(updates::api_set))
        .route(
            "/monitoring",
            get(monitoring::api_get).put(monitoring::api_set),
        )
        .route("/monitoring/snapshot", get(monitoring::api_snapshot))
        .route("/updates/check", post(updates::api_check))
        .route("/agents/{id}/probe", post(agents::api_probe))
        .route("/agents/{id}/inventory", get(agents::api_inventory))
        .route(
            "/databases",
            get(databases::api_list).post(databases::api_create),
        )
        .route("/databases/engines", get(databases::api_engines))
        .route("/databases/test", post(databases::api_test))
        .route(
            "/databases/{id}",
            put(databases::api_update).delete(databases::api_delete),
        )
        .route("/databases/{id}/inventory", get(databases::api_inventory))
        .route(
            "/hypervisors",
            get(hypervisors::api_list).post(hypervisors::api_create),
        )
        .route(
            "/hypervisors/fingerprint",
            post(hypervisors::api_fingerprint),
        )
        .route("/hypervisors/keys", post(hypervisors::api_new_key))
        .route("/hypervisors/test", post(hypervisors::api_test))
        .route(
            "/hypervisors/{id}/setup-script",
            get(hypervisors::api_setup_script),
        )
        .route(
            "/hypervisors/{id}",
            put(hypervisors::api_update).delete(hypervisors::api_delete),
        )
        .route(
            "/hypervisors/{id}/inventory",
            get(hypervisors::api_inventory),
        )
        .route("/backup-jobs/{id}/estimate", get(agents::api_estimate))
        .route("/sources", get(sources::api_list))
        .route("/sources/{kind}/{id}/list", get(sources::api_browse))
        .route("/sources/{kind}/{id}/test", post(sources::api_test))
        .route("/users", get(api::list_users).post(api::create_user))
        .route("/users/{id}/disable", post(api::disable_user))
        .route("/users/{id}/enable", post(api::enable_user))
        .fallback(|| async { crate::error::HubError::NotFound });

    Router::new()
        .route("/healthz", get(ops::healthz))
        .route("/metrics", get(ops::metrics))
        .nest("/api/v1", api)
        .route("/ui/{*path}", get(ui_file))
        .route("/setup", get(ui::setup_page).post(ui::setup_submit))
        .route("/login", get(ui::login_page).post(ui::login_submit))
        .route("/login/totp", get(ui::totp_page).post(ui::totp_submit))
        .route("/logout", post(ui::logout))
        .route("/", get(app_page))
        // Printable label (opened from the disk page).
        .route("/disks/{id}/label", get(disks::page_label))
        .route("/disks/labels", get(disks::page_labels))
        .fallback(ui::not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers,
        ))
        .with_state(state)
}

async fn security_headers(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data:; frame-ancestors 'none'; \
             base-uri 'none'; form-action 'self'; object-src 'none'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    if state.cfg.secure_cookies() {
        h.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

/// UI files are revalidated on every load (`no-cache` plus an ETag of the
/// file's hash), so a browser or a proxy such as Cloudflare never keeps
/// running an older UI after the hub is upgraded; unchanged files cost a
/// bodiless 304.
async fn ui_file(Path(path): Path<String>, headers: axum::http::HeaderMap) -> Response {
    let Some(file) = UiAssets::get(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = asset_etag(&file.metadata.sha256_hash());
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if matches {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, UI_CACHE.to_string()),
            ],
        )
            .into_response();
    }
    let mut resp = embedded(&path, file.data.into_owned());
    if let Ok(v) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    resp
}

const UI_CACHE: &str = "no-cache";

fn asset_etag(hash: &[u8; 32]) -> String {
    let hex: String = hash[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// The app's shell page; signed-out visitors go to the login (or setup) page.
async fn app_page(_auth: auth::UiAuth) -> Response {
    static PAGE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    match PAGE.get_or_init(|| {
        UiAssets::get("index.html").map(|f| versioned_page(&String::from_utf8_lossy(&f.data)))
    }) {
        Some(page) => (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            page.clone(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Give each `/ui/…` script and stylesheet link a `?v=<hash>` tag, so an
/// upgraded hub's files have new addresses: no browser or proxy cache can
/// hand out the previous version's copy under them.
fn versioned_page(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 512);
    let mut rest = html;
    while let Some(i) = rest.find("\"/ui/") {
        out.push_str(&rest[..=i]);
        rest = &rest[i + 1..];
        let end = rest.find('"').unwrap_or(rest.len());
        let url = &rest[..end];
        out.push_str(url);
        if let Some(file) = UiAssets::get(&url[4..])
            && !url.contains('?')
        {
            out.push_str("?v=");
            out.push_str(asset_etag(&file.metadata.sha256_hash()).trim_matches('"'));
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn embedded(path: &str, data: Vec<u8>) -> Response {
    let mime = match path.rsplit('.').next() {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        Some("json") => "application/json",
        Some("txt") | Some("md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, UI_CACHE),
        ],
        data,
    )
        .into_response()
}

/// Who a request is from: the connection's peer, or, when that peer is a
/// trusted reverse proxy, the last address in `X-Forwarded-For` that is not
/// one of the proxies (what the nearest proxy saw; anything further left
/// was written by the visitor and is not believed).
fn visitor(
    peer: SocketAddr,
    headers: &axum::http::HeaderMap,
    proxies: &[std::net::IpAddr],
) -> SocketAddr {
    if !proxies.contains(&peer.ip()) {
        return peer;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|a| a.trim().parse::<std::net::IpAddr>().ok())
        .rfind(|a| !proxies.contains(a))
        .map_or(peer, |a| SocketAddr::new(a, 0))
}

#[cfg(test)]
mod visitor_tests {
    use super::*;

    fn h(v: &[&str]) -> axum::http::HeaderMap {
        let mut m = axum::http::HeaderMap::new();
        for x in v {
            m.append("x-forwarded-for", x.parse().unwrap());
        }
        m
    }

    #[test]
    fn forwarded_address_only_from_a_trusted_proxy() {
        let proxy: SocketAddr = "10.0.0.2:4000".parse().unwrap();
        let other: SocketAddr = "203.0.113.9:4000".parse().unwrap();
        let trusted = ["10.0.0.2".parse().unwrap(), "10.0.0.3".parse().unwrap()];
        let ip = |a: SocketAddr| a.ip().to_string();
        // Not a proxy: the header is ignored.
        assert_eq!(
            ip(visitor(other, &h(&["198.51.100.7"]), &trusted)),
            "203.0.113.9"
        );
        assert_eq!(ip(visitor(proxy, &h(&["198.51.100.7"]), &[])), "10.0.0.2");
        // The nearest untrusted address; a forged left part is not believed.
        assert_eq!(
            ip(visitor(
                proxy,
                &h(&["1.2.3.4, 198.51.100.7, 10.0.0.3"]),
                &trusted
            )),
            "198.51.100.7"
        );
        assert_eq!(
            ip(visitor(proxy, &h(&["1.2.3.4", "2001:db8::1"]), &trusted)),
            "2001:db8::1"
        );
        // Nothing usable: the proxy itself.
        assert_eq!(ip(visitor(proxy, &h(&["nonsense"]), &trusted)), "10.0.0.2");
        assert_eq!(ip(visitor(proxy, &h(&[]), &trusted)), "10.0.0.2");
    }
}

/// Accept connections until `shutdown` resolves.
pub async fn serve(
    state: Arc<AppState>,
    listener: TcpListener,
    tls: Option<Arc<rustls::ServerConfig>>,
    shutdown: impl std::future::Future<Output = ()>,
) -> anyhow::Result<()> {
    let proxies: Arc<[std::net::IpAddr]> = state.cfg.server.trusted_proxies.clone().into();
    let app = router(state);
    let acceptor = tls.map(TlsAcceptor::from);
    let limits = crate::netguard::ConnLimits::new(
        crate::netguard::MAX_TOTAL,
        crate::netguard::MAX_PER_ADDRESS,
    );
    let mut errors = crate::netguard::AcceptErrors::default();
    tokio::pin!(shutdown);
    loop {
        let (tcp, peer) = tokio::select! {
            r = listener.accept() => match r {
                Ok(v) => v,
                Err(e) => {
                    errors.failed("web", &e).await;
                    continue;
                }
            },
            _ = &mut shutdown => return Ok(()),
        };
        // Over the limit: close at once, so the file is free again (F-014).
        let exempt = proxies.contains(&peer.ip().to_canonical());
        let Some(ticket) = limits.admit(peer.ip(), exempt) else {
            tracing::debug!(%peer, "connection refused: too many open");
            continue;
        };
        let app = app.clone();
        let acceptor = acceptor.clone();
        let proxies = proxies.clone();
        tokio::spawn(async move {
            let _ticket = ticket;
            let first = Arc::new(tokio::sync::Notify::new());
            let seen = first.clone();
            let svc = hyper::service::service_fn(move |mut req: hyper::Request<_>| {
                seen.notify_one();
                let from = visitor(peer, req.headers(), &proxies);
                req.extensions_mut().insert(ClientAddr(from));
                app.clone().oneshot(req)
            });
            let builder = crate::netguard::builder();
            let work = async {
                match acceptor {
                    Some(acc) => match acc.accept(tcp).await {
                        Ok(tls) => builder.serve_connection(TokioIo::new(tls), svc).await,
                        Err(e) => {
                            tracing::debug!(%peer, error = %e, "TLS handshake failed");
                            Ok(())
                        }
                    },
                    None => builder.serve_connection(TokioIo::new(tcp), svc).await,
                }
            };
            match crate::netguard::until_first_request(first, work).await {
                None => tracing::debug!(%peer, "connection closed: no request in time"),
                Some(Err(e)) => tracing::debug!(%peer, error = %e, "connection ended with error"),
                Some(Ok(())) => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_page_links_carry_a_version_tag() {
        let page = versioned_page(
            r#"<link href="/ui/app/app.css"><script src="/ui/app/main.js" defer></script><a href="/ui/missing.js">"#,
        );
        let css = UiAssets::get("app/app.css").unwrap();
        let tag = asset_etag(&css.metadata.sha256_hash());
        assert!(page.contains(&format!(
            r#"href="/ui/app/app.css?v={}""#,
            tag.trim_matches('"')
        )));
        assert!(page.contains(r#"src="/ui/app/main.js?v="#));
        assert!(page.contains(r#"href="/ui/missing.js">"#), "{page}");
        assert!(page.ends_with(r#"">"#));
    }
}
