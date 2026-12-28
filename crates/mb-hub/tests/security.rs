//! Security review checks (Phase 9).
//!
//! Every route of the web server is called without signing in, and with a
//! viewer's token for routes that change something. The routes are read
//! from the router's source, so a route added later is covered without
//! touching this test. Only the routes listed in `PUBLIC` may answer
//! without a sign-in.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use mb_hub::{
    app,
    config::{Config, TlsMode},
    crypto::KdfParams,
};
use reqwest::{Client, Method, StatusCode, redirect::Policy};
use serde_json::{Value, json};

const ROUTER: &str = include_str!("../src/http/mod.rs");
const PASSWORD: &str = "admin password 123";

/// Answer without a sign-in by design: health and the pages that sign in;
/// pairing and the other hub's calls carry their own secret (checked by
/// `PeerAuth` or the pairing code); `/metrics` checks its own token.
const PUBLIC: &[&str] = &[
    "/healthz",
    "/metrics",
    "/setup",
    "/login",
    "/login/totp",
    "/logout",
    "/",
    "/ui/{*path}",
    "/api/v1/auth/token",
    "/api/v1/peer/whoami",
    "/api/v1/peer/hello",
    "/api/v1/peer/claim",
];

/// (path, methods) of every `.route(...)` in the router, with the API's
/// prefix put back.
fn routes() -> Vec<(String, Vec<Method>)> {
    let api_end = ROUTER
        .find(".nest(\"/api/v1\", api)")
        .expect("the API is nested");
    let api_start = ROUTER
        .find("let api = Router::new()")
        .expect("the API router");
    let mut out = Vec::new();
    for (i, _) in ROUTER.match_indices(".route(") {
        let rest = &ROUTER[i + 7..];
        let Some(q) = rest.find('"') else { continue };
        let path_end = rest[q + 1..].find('"').unwrap() + q + 1;
        let path = &rest[q + 1..path_end];
        let seg_end = rest[path_end..]
            .find(".route(")
            .map_or(rest.len(), |e| e + path_end);
        let seg = &rest[path_end..seg_end];
        let mut methods = Vec::new();
        for (name, m) in [
            ("get(", Method::GET),
            ("post(", Method::POST),
            ("put(", Method::PUT),
            ("delete(", Method::DELETE),
            ("patch(", Method::PATCH),
            ("any(", Method::GET),
        ] {
            if seg.contains(name) {
                methods.push(m);
            }
        }
        let in_api = i > api_start && i < api_end;
        let full = if in_api {
            format!("/api/v1{path}")
        } else {
            path.to_string()
        };
        out.push((full, methods));
    }
    out
}

fn concrete(path: &str) -> String {
    let mut out = String::new();
    let mut in_param = false;
    for c in path.chars() {
        match c {
            '{' => {
                in_param = true;
                out.push_str("01a00000-0000-7000-8000-000000000000");
            }
            '}' => in_param = false,
            _ if in_param => {}
            _ => out.push(c),
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_needs_a_sign_in_or_is_public_on_purpose() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    // Tests never call GitHub for releases (ADR-013 B).
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.storage.data_dir = dir.path().join("data");
    cfg.agents.enabled = false;
    cfg.connections.run_dir = dir.path().join("run");
    cfg.server.tls = TlsMode::Off;
    cfg.disks.mount_root = dir.path().join("mnt");
    cfg.backup.enabled = false;
    let fake = mb_disk::fake::FakeDisks::default();
    let hub = app::build_with_backend(cfg, KdfParams::INSECURE_TEST, mb_disk::Backend::Fake(fake))
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        app::run_on(hub, listener, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    let c = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let token = std::fs::read_to_string(dir.path().join("data/setup-token")).unwrap();
    let r = c
        .post(format!("{base}/setup"))
        .form(&[
            ("token", token.trim()),
            ("username", "admin"),
            ("password", PASSWORD),
            ("password2", PASSWORD),
            ("passphrase", "vault passphrase 456"),
            ("passphrase2", "vault passphrase 456"),
            ("mode", "auto_unlock"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let tok = |user: &str, pw: &str| {
        let (c, base, user, pw) = (c.clone(), base.clone(), user.to_string(), pw.to_string());
        async move {
            c.post(format!("{base}/api/v1/auth/token"))
                .json(&json!({ "username": user, "password": pw, "name": "t" }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["token"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        }
    };
    let admin = tok("admin", PASSWORD).await;
    let r = c
        .post(format!("{base}/api/v1/users"))
        .bearer_auth(&admin)
        .json(&json!({ "username": "viewer", "password": "viewer password 1", "role": "viewer" }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let viewer = tok("viewer", "viewer password 1").await;
    assert!(!viewer.is_empty());

    let all = routes();
    assert!(all.len() > 120, "the router was read: {} routes", all.len());
    let mut problems = Vec::new();
    for (path, methods) in &all {
        let public = PUBLIC.contains(&path.as_str());
        for m in methods {
            let url = format!("{base}{}", concrete(path));
            // Not signed in.
            let r = c
                .request(m.clone(), &url)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            let s = r.status();
            if s.is_server_error() || (!public && s.is_success()) {
                problems.push(format!("{m} {path}: {s} without a sign-in"));
            }
            // A viewer may read, never change.
            if !public
                && *m != Method::GET
                && path.starts_with("/api/v1/")
                && !path.starts_with("/api/v1/peer/")
            {
                let r = c
                    .request(m.clone(), &url)
                    .bearer_auth(&viewer)
                    .json(&json!({}))
                    .send()
                    .await
                    .unwrap();
                let s = r.status();
                let allowed_for_viewer = path.ends_with("/auth/token")
                    || path.starts_with("/api/v1/account/")
                    || path.starts_with("/api/v1/tokens");
                if s.is_success() && !allowed_for_viewer {
                    problems.push(format!("{m} {path}: {s} for a viewer"));
                }
                if s.is_server_error() {
                    problems.push(format!("{m} {path}: {s} for a viewer"));
                }
            }
        }
    }
    // UI files are revalidated every load, so an upgrade is never hidden by
    // a browser or proxy cache; an unchanged file comes back as a bare 304.
    let r = c
        .get(format!("{base}/ui/app/main.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["cache-control"], "no-cache");
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    let r = c
        .get(format!("{base}/ui/app/main.js"))
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
    assert!(r.bytes().await.unwrap().is_empty());
    let r = c
        .get(format!("{base}/ui/app/main.js"))
        .header("if-none-match", "\"stale\"")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let _ = stop.send(());
    let _ = handle.await;
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
