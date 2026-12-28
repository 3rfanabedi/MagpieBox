//! End-to-end tests: a real hub on a random port, driven over HTTP(S).

// Test helpers outside #[test] fns: panicking on setup failure is intended.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use mb_hub::{
    app,
    config::{Config, TlsMode},
    crypto::KdfParams,
};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::{sync::oneshot, task::JoinHandle};

const PASSWORD: &str = "admin password 123";
const PASSPHRASE: &str = "vault passphrase 456";

struct TestHub {
    base: String,
    data_dir: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl TestHub {
    async fn start(data_dir: &Path, tls: TlsMode) -> TestHub {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut cfg = Config::default();
        // Tests never call GitHub for releases (ADR-013 B).
        cfg.updates.check = false;
        cfg.tools.check = false;
        cfg.storage.data_dir = data_dir.to_path_buf();
        cfg.agents.listen = "127.0.0.1:0".parse().unwrap();
        cfg.server.tls = tls;
        cfg.site.name = "test".into();
        // Never touch the real disks of the machine running the tests.
        cfg.disks.enabled = false;
        // The test receivers listen on 127.0.0.1.
        cfg.security.allow_internal_targets = true;
        // CI installs restic elsewhere (the heartbeat test needs a usable one).
        if let Ok(r) = std::env::var("MB_TEST_RESTIC") {
            cfg.backup.restic = r.into();
        }
        let hub = app::build(cfg, KdfParams::INSECURE_TEST).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            app::run_on(hub, listener, async {
                let _ = rx.await;
            })
            .await
            .unwrap();
        });
        let scheme = if tls == TlsMode::Off { "http" } else { "https" };
        TestHub {
            base: format!("{scheme}://localhost:{port}"),
            data_dir: data_dir.to_path_buf(),
            stop: Some(stop),
            handle,
        }
    }

    async fn stop(mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        let _ = self.handle.await;
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn setup_token(&self) -> String {
        std::fs::read_to_string(self.data_dir.join("setup-token"))
            .unwrap()
            .trim()
            .to_string()
    }

    /// Complete the setup wizard; returns a logged-in browser-like client.
    async fn setup(&self, mode: &str) -> Client {
        let c = browser();
        let r = c
            .post(self.url("/setup"))
            .form(&[
                ("token", self.setup_token().as_str()),
                ("username", "admin"),
                ("password", PASSWORD),
                ("password2", PASSWORD),
                ("passphrase", PASSPHRASE),
                ("passphrase2", PASSPHRASE),
                ("mode", mode),
            ])
            .send()
            .await
            .unwrap_or_else(|e| panic!("setup request: {e:?}"));
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&r), "/#notifications");
        c
    }

    async fn token(&self, username: &str, password: &str) -> String {
        let r = api()
            .post(self.url("/api/v1/auth/token"))
            .json(&json!({ "username": username, "password": password, "name": "test" }))
            .send()
            .await
            .unwrap();
        if r.status() != StatusCode::CREATED {
            panic!("{} {}", r.status(), r.text().await.unwrap_or_default());
        }
        r.json::<Value>().await.unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn health(&self) -> Value {
        api()
            .get(self.url("/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

fn browser() -> Client {
    Client::builder()
        .cookie_store(true)
        .redirect(Policy::none())
        .build()
        .unwrap()
}

fn api() -> Client {
    Client::builder().redirect(Policy::none()).build().unwrap()
}

fn location(r: &reqwest::Response) -> String {
    r.headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default()
}

#[tokio::test]
async fn setup_login_vault_and_logout_through_the_ui() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    assert_eq!(hub.health().await["vault"], "uninitialized");

    let c = browser();
    let r = c.get(hub.url("/")).send().await.unwrap();
    assert_eq!(location(&r), "/setup");

    // Wrong token.
    let r = c
        .post(hub.url("/setup"))
        .form(&[
            ("token", "mbs_wrong"),
            ("username", "admin"),
            ("password", PASSWORD),
            ("password2", PASSWORD),
            ("passphrase", PASSPHRASE),
            ("passphrase2", PASSPHRASE),
            ("mode", "auto_unlock"),
        ])
        .send()
        .await
        .unwrap();
    assert!(location(&r).starts_with("/setup?err="));

    // Cross-site post with the right token is refused.
    let r = c
        .post(hub.url("/setup"))
        .header("Origin", "https://evil.example")
        .form(&[
            ("token", hub.setup_token().as_str()),
            ("username", "admin"),
            ("password", PASSWORD),
            ("password2", PASSWORD),
            ("passphrase", PASSPHRASE),
            ("passphrase2", PASSPHRASE),
            ("mode", "auto_unlock"),
        ])
        .send()
        .await
        .unwrap();
    assert!(location(&r).starts_with("/setup?err="));
    assert_eq!(hub.health().await["vault"], "uninitialized");

    let c = hub.setup("auto_unlock").await;
    assert!(!dir.path().join("setup-token").exists());
    assert_eq!(hub.health().await["vault"], "unlocked");

    // The web app is served at `/`; its scripts and fonts come from the hub.
    let page = c.get(hub.url("/")).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.contains("default-src 'self'"), "{csp}");
    let app = page.text().await.unwrap();
    assert!(
        app.contains("/ui/app/main.js") && !app.contains("https://"),
        "{app}"
    );
    for asset in [
        "/ui/app/main.js",
        "/ui/ds/bundle.js",
        "/ui/vendor/react.production.min.js",
        "/ui/fonts/Geist-Variable.woff2",
    ] {
        let r = c.get(hub.url(asset)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{asset}");
    }
    let css = c
        .get(hub.url("/ui/ds/bundle.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !css.contains("googleapis"),
        "fonts must be served by the hub"
    );
    // The app reads its CSRF token from /me.
    let me: serde_json::Value = c
        .get(hub.url("/api/v1/me"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(me["csrf"].as_str().is_some_and(|t| !t.is_empty()), "{me}");

    let csrf = me["csrf"].as_str().unwrap().to_string();
    // There are no classic pages any more: old addresses lead to the app.
    for old in ["/classic", "/disks", "/backup-jobs", "/vault", "/account"] {
        let r = c.get(hub.url(old)).send().await.unwrap();
        assert_eq!(location(&r), "/", "{old}");
    }

    // Setup is closed now.
    let r = browser().get(hub.url("/setup")).send().await.unwrap();
    assert_eq!(location(&r), "/login");

    // Lock without the CSRF token is refused; with it, works.
    let r = c
        .post(hub.url("/api/v1/vault/lock"))
        .header("X-CSRF-Token", "nope")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_eq!(hub.health().await["vault"], "unlocked");
    let r = c
        .post(hub.url("/api/v1/vault/lock"))
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(hub.health().await["vault"], "locked");
    let r = c
        .post(hub.url("/api/v1/vault/unlock"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "passphrase": PASSPHRASE }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(hub.health().await["vault"], "unlocked");

    // My account: an API token is shown once, listed without its secret,
    // and can be revoked.
    let r = c
        .post(hub.url("/api/v1/account/tokens"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "name": "monitoring", "role": "viewer", "expires_days": 30 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let created: serde_json::Value = r.json().await.unwrap();
    let secret = created["secret"].as_str().unwrap().to_string();
    let listed = c
        .get(hub.url("/api/v1/account/tokens"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(listed.contains("monitoring") && !listed.contains(&secret));
    let r = c
        .post(hub.url(&format!(
            "/api/v1/account/tokens/{}/revoke",
            created["token"]["id"].as_str().unwrap()
        )))
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    // Two-factor enrolment starts with a secret for the authenticator app.
    let r = c
        .post(hub.url("/api/v1/account/totp/start"))
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    let t: serde_json::Value = r.json().await.unwrap();
    assert!(
        t["uri"].as_str().unwrap().starts_with("otpauth://totp/"),
        "{t}"
    );
    // Vault mode through the API.
    let r = c
        .post(hub.url("/api/v1/vault/mode"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "mode": "nonsense" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Log out, then log in again.
    c.post(hub.url("/logout"))
        .form(&[("csrf", csrf.as_str())])
        .send()
        .await
        .unwrap();
    let r = c.get(hub.url("/")).send().await.unwrap();
    assert_eq!(location(&r), "/login");
    let r = c
        .post(hub.url("/login"))
        .form(&[("username", "admin"), ("password", "wrong password!!")])
        .send()
        .await
        .unwrap();
    assert!(location(&r).starts_with("/login?err="));
    let r = c
        .post(hub.url("/login"))
        .form(&[("username", "admin"), ("password", PASSWORD)])
        .send()
        .await
        .unwrap();
    assert_eq!(location(&r), "/");
    hub.stop().await;
}

#[tokio::test]
async fn api_roles_csrf_and_user_management() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    let browser_session = hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();

    let me: Value = a
        .get(hub.url("/api/v1/me"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["effective_role"], "admin");
    assert!(
        me["user"].get("password_hash").is_none(),
        "hash must not leak"
    );

    assert_eq!(
        a.get(hub.url("/api/v1/status"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Create a viewer; viewers can read but not change anything.
    let r = a
        .post(hub.url("/api/v1/users"))
        .bearer_auth(&admin)
        .json(&json!({ "username": "watcher", "password": "viewer password 1", "role": "viewer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let viewer_id = r.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let viewer = hub.token("watcher", "viewer password 1").await;
    assert_eq!(
        a.get(hub.url("/api/v1/notifications/channels"))
            .bearer_auth(&viewer)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let forbidden = [
        a.post(hub.url("/api/v1/events/test"))
            .bearer_auth(&viewer)
            .json(&json!({})),
        a.post(hub.url("/api/v1/notifications/channels"))
            .bearer_auth(&viewer)
            .json(&json!({ "kind": "webhook", "name": "x", "url": "https://x" })),
        a.get(hub.url("/api/v1/audit")).bearer_auth(&viewer),
        a.post(hub.url("/api/v1/vault/lock")).bearer_auth(&viewer),
        a.get(hub.url("/api/v1/users")).bearer_auth(&viewer),
    ];
    for req in forbidden {
        assert_eq!(req.send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }

    // Cookie-authenticated API writes need the CSRF header.
    let r = browser_session
        .post(hub.url("/api/v1/events/test"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let me: serde_json::Value = browser_session
        .get(hub.url("/api/v1/me"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let r = browser_session
        .post(hub.url("/api/v1/events/test"))
        .header("X-CSRF-Token", me["csrf"].as_str().unwrap())
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);

    // Admin cannot disable themselves; disabling the viewer kills its token.
    let admin_id = me["user"]["id"].as_str().unwrap();
    let r = a
        .post(hub.url(&format!("/api/v1/users/{admin_id}/disable")))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = a
        .post(hub.url(&format!("/api/v1/users/{viewer_id}/disable")))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        a.get(hub.url("/api/v1/me"))
            .bearer_auth(&viewer)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Every one of these changes is in the audit log.
    let audit: Vec<Value> = a
        .get(hub.url("/api/v1/audit?limit=100"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let actions: Vec<&str> = audit
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    for want in [
        "setup.completed",
        "user.created",
        "api_token.created",
        "event.test_sent",
        "user.disabled",
    ] {
        assert!(actions.contains(&want), "missing {want} in {actions:?}");
    }
    hub.stop().await;
}

#[tokio::test]
async fn webhook_notifications_are_signed_and_logged() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();

    // A local receiver that verifies signatures with the library's verify().
    const SECRET: &str = "webhook-secret-for-tests";
    let received: Arc<Mutex<Vec<(bool, Value)>>> = Arc::default();
    let rec = received.clone();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let rec = rec.clone();
                async move {
                    let sig = headers
                        .get(mb_notify::webhook::SIGNATURE_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default();
                    let now = time::OffsetDateTime::now_utc().unix_timestamp();
                    let ok = mb_notify::webhook::verify(
                        SECRET.as_bytes(),
                        sig,
                        &body,
                        now,
                        Duration::from_secs(300),
                    );
                    rec.lock()
                        .unwrap()
                        .push((ok, serde_json::from_slice(&body).unwrap()));
                    axum::http::StatusCode::OK
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let ch: Value = a
        .post(hub.url("/api/v1/notifications/channels"))
        .bearer_auth(&admin)
        .json(&json!({ "kind": "webhook", "name": "hook", "url": format!("http://127.0.0.1:{port}/hook"), "secret": SECRET }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ch["generated_secret"].is_null(), "own secret is not echoed");
    let channel_id = ch["channel"]["id"].as_str().unwrap();
    let r = a
        .post(hub.url("/api/v1/notifications/routes"))
        .bearer_auth(&admin)
        .json(&json!({ "event_pattern": "system.*", "channel_id": channel_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);

    let seq = a
        .post(hub.url("/api/v1/events/test"))
        .bearer_auth(&admin)
        .json(&json!({ "message": "hello" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["seq"]
        .as_i64()
        .unwrap();

    let mut delivered = None;
    for _ in 0..50 {
        if let Some(hit) = received
            .lock()
            .unwrap()
            .iter()
            .find(|(_, v)| v["seq"].as_i64() == Some(seq))
            .cloned()
        {
            delivered = Some(hit);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (sig_ok, body) = delivered.expect("webhook delivered");
    assert!(sig_ok, "signature must verify");
    assert_eq!(body["event_type"], "system.test");
    assert_eq!(body["body"], "hello");
    assert_eq!(body["site"], "test");

    tokio::time::sleep(Duration::from_millis(200)).await;
    let deliveries: Vec<Value> = a
        .get(hub.url("/api/v1/notifications/deliveries"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        deliveries
            .iter()
            .any(|d| d["event_seq"].as_i64() == Some(seq) && d["status"] == "sent")
    );
    hub.stop().await;
}

#[tokio::test]
async fn vault_modes_survive_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("passphrase_only").await;
    assert!(!dir.path().join("keys/vault.key").exists());
    hub.stop().await;

    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    assert_eq!(
        hub.health().await["vault"],
        "locked",
        "passphrase-only stays locked"
    );
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();
    let r = a
        .post(hub.url("/api/v1/vault/unlock"))
        .bearer_auth(&admin)
        .json(&json!({ "passphrase": "not the passphrase" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = a
        .post(hub.url("/api/v1/vault/unlock"))
        .bearer_auth(&admin)
        .json(&json!({ "passphrase": PASSPHRASE }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    // The event log recorded the locked start.
    let evs: Vec<Value> = a
        .get(hub.url("/api/v1/events?limit=50"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(evs.iter().any(|e| e["type"] == "vault.locked"));
    hub.stop().await;
}

#[tokio::test]
async fn event_stream_resumes_from_last_event_id() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();
    let mut seqs = Vec::new();
    for _ in 0..3 {
        let v: Value = a
            .post(hub.url("/api/v1/events/test"))
            .bearer_auth(&admin)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        seqs.push(v["seq"].as_i64().unwrap());
    }
    let mut resp = a
        .get(hub.url("/api/v1/events/stream"))
        .bearer_auth(&admin)
        .header("Last-Event-ID", seqs[0].to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut text = String::new();
    let want = format!("id: {}", seqs[2]);
    while !text.contains(&want) {
        let chunk = tokio::time::timeout(Duration::from_secs(5), resp.chunk())
            .await
            .expect("stream produced data")
            .unwrap()
            .expect("stream open");
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(
        !text.contains(&format!("id: {}\n", seqs[0])),
        "must start after Last-Event-ID"
    );
    assert!(text.contains(&format!("id: {}", seqs[1])));
    hub.stop().await;
}

#[tokio::test]
async fn auto_tls_serves_https_signed_by_local_ca() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Auto).await;
    let ca = std::fs::read(dir.path().join("tls/ca.crt")).unwrap();
    let client = Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
        .build()
        .unwrap();
    let r = client.get(hub.url("/healthz")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers().contains_key("strict-transport-security"));
    // A browser-style login: HTTP/2 over TLS (no Host header) with Origin.
    let c = Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
        .cookie_store(true)
        .redirect(Policy::none())
        .build()
        .unwrap();
    let r = c
        .post(hub.url("/setup"))
        .header("Origin", hub.base.clone())
        .form(&[
            ("token", hub.setup_token().as_str()),
            ("username", "admin"),
            ("password", PASSWORD),
            ("password2", PASSWORD),
            ("passphrase", PASSPHRASE),
            ("passphrase2", PASSPHRASE),
            ("mode", "auto_unlock"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.version(), reqwest::Version::HTTP_2);
    assert_eq!(location(&r), "/#notifications", "setup over h2");
    let r = c
        .post(hub.url("/login"))
        .header("Origin", hub.base.clone())
        .form(&[("username", "admin"), ("password", PASSWORD)])
        .send()
        .await
        .unwrap();
    assert_eq!(location(&r), "/", "login over h2");
    // What a browser sends under a strict referrer policy.
    let r = c
        .post(hub.url("/login"))
        .header("Origin", "null")
        .header("Sec-Fetch-Site", "same-origin")
        .form(&[("username", "admin"), ("password", PASSWORD)])
        .send()
        .await
        .unwrap();
    assert_eq!(
        location(&r),
        "/",
        "Origin: null + Sec-Fetch-Site: same-origin"
    );
    let r = c
        .post(hub.url("/login"))
        .header("Sec-Fetch-Site", "cross-site")
        .form(&[("username", "admin"), ("password", PASSWORD)])
        .send()
        .await
        .unwrap();
    assert!(
        location(&r).starts_with("/login?err="),
        "cross-site refused"
    );
    // Without the CA the certificate is rejected.
    assert!(api().get(hub.url("/healthz")).send().await.is_err());
    hub.stop().await;
}

/// Phase 8 channels: ntfy, Gotify, Telegram and WhatsApp (Cloud API) each
/// get the event as their service expects it, with the token where it
/// belongs; a refused delivery says why without the token.
#[tokio::test]
async fn push_channels_ntfy_gotify_telegram_whatsapp() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();

    // One stand-in server for all four services; records every request.
    type Seen = Arc<Mutex<Vec<(String, axum::http::HeaderMap, String)>>>;
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    let app = axum::Router::new().fallback(
        move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| {
            let s2 = s2.clone();
            async move {
                let path = uri.path().to_string();
                let refuse = path.contains("REFUSED");
                s2.lock().unwrap().push((path, headers, body));
                if refuse {
                    (
                        axum::http::StatusCode::BAD_REQUEST,
                        "{\"error\":\"chat not found\"}",
                    )
                } else {
                    (axum::http::StatusCode::OK, "{\"ok\":true}")
                }
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let create = |body: Value| {
        let (a, admin, url) = (
            a.clone(),
            admin.clone(),
            hub.url("/api/v1/notifications/channels"),
        );
        async move {
            let r = a
                .post(url)
                .bearer_auth(&admin)
                .json(&body)
                .send()
                .await
                .unwrap();
            let s = r.status();
            (s, r.json::<Value>().await.unwrap_or(Value::Null))
        }
    };
    // Refused with the reason.
    let (s, e) = create(json!({ "kind": "gotify", "name": "g", "server": base })).await;
    assert_eq!(s.as_u16(), 422, "a Gotify token is required: {e}");
    let (s, e) = create(
        json!({ "kind": "whatsapp", "name": "w", "phone_number_id": "1", "to": "abc",
                                "template": "alert", "token": "t" }),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");

    let mut ids = Vec::new();
    for body in [
        json!({ "kind": "ntfy", "name": "phone", "server": base, "topic": "magpie-alerts" }),
        json!({ "kind": "gotify", "name": "gotify", "server": base, "token": "GOTIFY-APP-TOKEN" }),
        json!({ "kind": "telegram", "name": "tg", "chat_id": "-100123", "token": "123:TG-BOT-TOKEN", "api_url": base }),
        json!({ "kind": "whatsapp", "name": "wa", "phone_number_id": "555000", "to": "+447700900123",
                "template": "magpiebox_alert", "language": "en", "token": "WA-ACCESS-TOKEN", "api_url": base }),
        json!({ "kind": "telegram", "name": "tg-bad", "chat_id": "-1", "token": "999:REFUSED-SECRET", "api_url": base }),
    ] {
        let (s, ch) = create(body).await;
        assert_eq!(s, StatusCode::CREATED, "{ch}");
        ids.push(ch["channel"]["id"].as_str().unwrap().to_string());
    }
    for id in &ids {
        let r = a
            .post(hub.url("/api/v1/notifications/routes"))
            .bearer_auth(&admin)
            .json(&json!({ "event_pattern": "system.*", "channel_id": id }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
    }
    a.post(hub.url("/api/v1/events/test"))
        .bearer_auth(&admin)
        .json(&json!({ "message": "disk check" }))
        .send()
        .await
        .unwrap();
    for _ in 0..100 {
        if seen.lock().unwrap().len() >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let got = seen.lock().unwrap().clone();
    let find = |p: &str| {
        got.iter()
            .find(|(path, _, _)| path == p)
            .cloned()
            .unwrap_or_else(|| {
                panic!(
                    "no request to {p}: {:?}",
                    got.iter().map(|g| &g.0).collect::<Vec<_>>()
                )
            })
    };
    let (_, h, body) = find("/magpie-alerts");
    assert_eq!(h["title"], "Test event");
    assert_eq!(h["priority"], "3");
    assert!(body.contains("disk check"), "{body}");
    let (_, h, body) = find("/message");
    assert_eq!(h["x-gotify-key"], "GOTIFY-APP-TOKEN");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["title"], "Test event");
    let (_, _, body) = find("/bot123:TG-BOT-TOKEN/sendMessage");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["chat_id"], "-100123");
    assert!(
        v["text"]
            .as_str()
            .unwrap()
            .starts_with("Test event\n\ndisk check")
    );
    let (_, h, body) = find("/555000/messages");
    assert_eq!(h["authorization"], "Bearer WA-ACCESS-TOKEN");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["to"], "447700900123");
    assert_eq!(v["template"]["name"], "magpiebox_alert");
    assert_eq!(
        v["template"]["components"][0]["parameters"][0]["text"],
        "Test event"
    );

    // The refused one: failed with the service's reason, no token in it.
    let mut failed = Value::Null;
    for _ in 0..50 {
        let d: Vec<Value> = a
            .get(hub.url("/api/v1/notifications/deliveries"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(x) = d
            .iter()
            .find(|d| d["channel_name"] == "tg-bad" && d["status"] == "failed")
        {
            failed = x.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let err = failed["last_error"].as_str().unwrap_or_default();
    assert!(err.contains("chat not found"), "{failed}");
    assert!(!err.contains("REFUSED-SECRET"), "no token in errors: {err}");
    // Tokens are never shown back.
    let list = a
        .get(hub.url("/api/v1/notifications/channels"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for t in ["GOTIFY-APP-TOKEN", "TG-BOT-TOKEN", "WA-ACCESS-TOKEN"] {
        assert!(!list.contains(t), "{t} leaked in the channel list");
    }
    hub.stop().await;
}

/// Phase 8 heartbeat: the hub pings an outside monitor's push URL while it
/// is healthy, and skips it (so the monitor raises the alarm) while not;
/// the URL's token is never shown back.
#[tokio::test]
async fn heartbeat_pings_only_while_healthy() {
    // Healthy includes a usable restic.
    if std::env::var("MB_TEST_RESTIC").is_err() && !Path::new("/usr/bin/restic").exists() {
        eprintln!("restic not found; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();
    let hits: Arc<Mutex<Vec<String>>> = Arc::default();
    let h2 = hits.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let h2 = h2.clone();
        async move {
            h2.lock().unwrap().push(uri.to_string());
            "OK"
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let r = a
        .put(hub.url("/api/v1/settings/heartbeat"))
        .bearer_auth(&admin)
        .json(&json!({ "url": "ftp://x", "every_minutes": 5 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let st: Value = a
        .put(hub.url("/api/v1/settings/heartbeat"))
        .bearer_auth(&admin)
        .json(&json!({ "url": format!("http://127.0.0.1:{port}/api/push/SECRET-TOKEN?status=up"), "every_minutes": 5 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["configured"], true);
    assert_eq!(st["host"], "127.0.0.1");
    assert!(!st.to_string().contains("SECRET-TOKEN"), "{st}");
    // The running hub pings at once: it does not first sleep out the
    // interval it had before (seen 2026-11-13: no ping for minutes).
    let mut pinged = false;
    for _ in 0..100 {
        if !hits.lock().unwrap().is_empty() {
            pinged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(pinged, "a ping follows the new settings by itself");
    let st: Value = a
        .post(hub.url("/api/v1/settings/heartbeat/test"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["last_result"], "sent", "{st}");
    assert!(
        hits.lock()
            .unwrap()
            .iter()
            .any(|h| h == "/api/push/SECRET-TOKEN?status=up")
    );
    let before = hits.lock().unwrap().len();

    // Locked vault: not healthy, so no ping.
    a.post(hub.url("/api/v1/vault/lock"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    let st: Value = a
        .post(hub.url("/api/v1/settings/heartbeat/test"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["last_result"], "skipped: the vault is locked", "{st}");
    assert_eq!(
        hits.lock().unwrap().len(),
        before,
        "the monitor got nothing"
    );
    hub.stop().await;
}

/// ADR-013 B: the update status; only an admin turns the check on or off
/// (audited); "Check now" is refused while checking is off. (The check
/// itself, against a fake release server, is a unit test in `updates`.)
#[tokio::test]
async fn update_check_settings() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();
    let r = a
        .post(hub.url("/api/v1/users"))
        .bearer_auth(&admin)
        .json(&json!({ "username": "watcher", "password": "viewer password 1", "role": "viewer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let viewer = hub.token("watcher", "viewer password 1").await;

    let st: Value = a
        .get(hub.url("/api/v1/updates"))
        .bearer_auth(&viewer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["current"], env!("CARGO_PKG_VERSION"), "{st}");
    // The test hub has no release URL: checking is off.
    assert_eq!(st["enabled"], false, "{st}");
    assert_eq!(st["command"], "sudo mbctl upgrade");
    let r = a
        .put(hub.url("/api/v1/updates"))
        .bearer_auth(&viewer)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = a
        .put(hub.url("/api/v1/updates"))
        .bearer_auth(&admin)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = a
        .post(hub.url("/api/v1/updates/check"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let audit: Value = a
        .get(hub.url("/api/v1/audit"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit.to_string().contains("updates.set"), "{audit}");
    hub.stop().await;
}

fn session_cookie(r: &reqwest::Response) -> Option<String> {
    r.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("mb_session="))
        .and_then(|v| v.split(';').next())
        .map(str::to_string)
}

/// F-007, F-009, F-016: the code step issues a new session id, one code
/// works once even when sent to two sign-ins at the same moment, and
/// turning two-factor off needs a current code as well as the password.
#[tokio::test]
async fn two_factor_renews_session_and_codes_work_once() {
    use mb_hub::totp;
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    let c = hub.setup("auto_unlock").await;
    // Stay clear of a 30-second boundary so "now" means one step throughout.
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    if now() % 30 > 20 {
        tokio::time::sleep(Duration::from_secs(31 - now() % 30)).await;
    }
    let t0 = now();
    let me: Value = c
        .get(hub.url("/api/v1/me"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = me["csrf"].as_str().unwrap().to_string();
    let t: Value = c
        .post(hub.url("/api/v1/account/totp/start"))
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret = data_encoding::BASE32_NOPAD
        .decode(t["secret"].as_str().unwrap().as_bytes())
        .unwrap();
    let code = |at: u64| totp::code_at(&secret, at);
    let r = c
        .post(hub.url("/api/v1/account/totp/confirm"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "sealed": t["sealed"], "code": code(t0 - 30) }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());

    // Two sign-ins wait for their code.
    let a = api();
    let mut pending = Vec::new();
    for _ in 0..2 {
        let r = a
            .post(hub.url("/login"))
            .form(&[("username", "admin"), ("password", PASSWORD)])
            .send()
            .await
            .unwrap();
        assert_eq!(location(&r), "/login/totp");
        let cookie = session_cookie(&r).unwrap();
        let page = a
            .get(hub.url("/login/totp"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let form_csrf = page
            .split("name=\"csrf\" value=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap()
            .to_string();
        pending.push((cookie, form_csrf));
    }
    // The same code at the same moment, to both.
    let same = code(t0);
    let sends = pending.iter().map(|(cookie, form_csrf)| {
        a.post(hub.url("/login/totp"))
            .header("cookie", cookie)
            .header("origin", hub.url(""))
            .form(&[("csrf", form_csrf.as_str()), ("code", same.as_str())])
            .send()
    });
    let answers = futures_util::future::join_all(sends).await;
    let mut signed_in = Vec::new();
    for (r, (old, _)) in answers.into_iter().zip(&pending) {
        let r = r.unwrap();
        if location(&r) == "/" {
            let new = session_cookie(&r).expect("a new session cookie");
            assert_ne!(&new, old, "the session id changes at the code step");
            signed_in.push((old.clone(), new));
        }
    }
    assert_eq!(signed_in.len(), 1, "one code signs in once");
    let (old, new) = &signed_in[0];
    let status = |cookie: String| {
        let a = a.clone();
        let url = hub.url("/api/v1/me");
        async move {
            a.get(url)
                .header("cookie", cookie)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(status(new.clone()).await, StatusCode::OK);
    assert_eq!(
        status(old.clone()).await,
        StatusCode::UNAUTHORIZED,
        "the pre-code id is gone"
    );

    // Turning it off needs a code too, and a used code does not count.
    let me: Value = a
        .get(hub.url("/api/v1/me"))
        .header("cookie", new)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = me["csrf"].as_str().unwrap().to_string();
    let off = |body: Value| {
        a.post(hub.url("/api/v1/account/totp/disable"))
            .header("cookie", new)
            .header("X-CSRF-Token", &csrf)
            .json(&body)
            .send()
    };
    assert_eq!(
        off(json!({ "password": PASSWORD })).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        off(json!({ "password": PASSWORD, "code": same }))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST,
        "a code already used is refused"
    );
    assert_eq!(
        off(json!({ "password": PASSWORD, "code": code(t0 + 30) }))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    hub.stop().await;
}

/// F-015: sign-ins sent at the same moment from one address are counted
/// before the password check, so no more than the limit get checked.
#[tokio::test]
async fn parallel_sign_ins_are_counted_before_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let a = api();
    let sends = (0..40).map(|_| {
        a.post(hub.url("/login"))
            .form(&[("username", "admin"), ("password", "wrong password!!")])
            .send()
    });
    let answers = futures_util::future::join_all(sends).await;
    let refused = answers
        .into_iter()
        .map(|r| location(&r.unwrap()))
        .filter(|l| l.contains("Too") || l.contains("too") || l.contains("rate"))
        .count();
    // The default limit is 10 per address.
    assert_eq!(refused, 30, "only the first 10 are checked");
    hub.stop().await;
}

/// DOS-04 / O-1: setup-token guesses are limited per address, do not lock
/// sign-ins out, and write one audit row per address and window.
#[tokio::test]
async fn setup_token_guesses_are_limited_and_audited_once() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    let c = browser();
    let mut last = String::new();
    for _ in 0..12 {
        let r = c
            .post(hub.url("/setup"))
            .form(&[
                ("token", "mbs_wrong"),
                ("username", "admin"),
                ("password", PASSWORD),
                ("password2", PASSWORD),
                ("passphrase", PASSPHRASE),
                ("passphrase2", PASSPHRASE),
                ("mode", "auto_unlock"),
            ])
            .send()
            .await
            .unwrap();
        last = location(&r);
    }
    assert!(last.contains("too%20many"), "{last}");
    let db = rusqlite::Connection::open(dir.path().join("hub.db")).unwrap();
    let rows: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'setup.failed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    hub.stop().await;
}

/// The site is named at setup and can be renamed by an admin only; the
/// name survives a restart and wins over hub.toml's.
#[tokio::test]
async fn the_site_is_named_at_setup_and_renamed_in_settings() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    let c = browser();
    let r = c
        .post(hub.url("/setup"))
        .form(&[
            ("token", hub.setup_token().as_str()),
            ("username", "admin"),
            ("password", PASSWORD),
            ("password2", PASSWORD),
            ("passphrase", PASSPHRASE),
            ("passphrase2", PASSPHRASE),
            ("mode", "auto_unlock"),
            ("site_name", "  Head   office "),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();
    let name = |t: String| {
        let (a, u) = (a.clone(), hub.url("/api/v1/status"));
        async move {
            a.get(u)
                .bearer_auth(t)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["site_name"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };
    assert_eq!(name(admin.clone()).await, "Head office");

    let r = a
        .post(hub.url("/api/v1/users"))
        .bearer_auth(&admin)
        .json(&json!({ "username": "watcher", "password": "viewer password 1", "role": "viewer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let viewer = hub.token("watcher", "viewer password 1").await;
    let rename = |t: &str, n: &str| {
        a.put(hub.url("/api/v1/settings/site"))
            .bearer_auth(t)
            .json(&json!({ "name": n }))
            .send()
    };
    assert_eq!(
        rename(&viewer, "Mine").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        rename(&admin, "   ").await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        rename(&admin, &"x".repeat(65)).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let r = rename(&admin, "Branch two").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["site_name"], "Branch two");
    assert_eq!(name(admin.clone()).await, "Branch two");

    let audit: Vec<Value> = a
        .get(hub.url("/api/v1/audit?limit=100"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let renames: Vec<&Value> = audit
        .iter()
        .filter(|e| e["action"] == "site.renamed")
        .collect();
    assert_eq!(renames.len(), 2, "{audit:?}");

    // hub.toml still says "test": the stored name wins after a restart.
    hub.stop().await;
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    let admin = hub.token("admin", PASSWORD).await;
    let st: Value = api()
        .get(hub.url("/api/v1/status"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["site_name"], "Branch two");
    hub.stop().await;
}

/// A failed, partial or missed run can be dismissed (operator and up,
/// audited, undoable); other runs cannot, and viewers cannot dismiss.
#[tokio::test]
async fn a_failed_or_missed_run_can_be_dismissed() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    hub.setup("auto_unlock").await;
    let admin = hub.token("admin", PASSWORD).await;
    let a = api();
    {
        let db = rusqlite::Connection::open(hub.data_dir.join("hub.db")).unwrap();
        for (id, state) in [
            ("run-failed", "failed"),
            ("run-missed", "missed"),
            ("run-ok", "succeeded"),
        ] {
            db.execute(
                "INSERT INTO jobs (id, kind, state, requested_by, created_at, finished_at, error)
                 VALUES (?1, 'backup', ?2, 'scheduler', '2026-12-24T10:00:00Z', '2026-12-24T10:00:00Z', 'disk not plugged in')",
                rusqlite::params![id, state],
            )
            .unwrap();
        }
    }
    let r = a
        .post(hub.url("/api/v1/users"))
        .bearer_auth(&admin)
        .json(&json!({ "username": "watcher", "password": "viewer password 1", "role": "viewer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let viewer = hub.token("watcher", "viewer password 1").await;
    let dismiss = |t: &str, id: &str, body: Value| {
        a.post(hub.url(&format!("/api/v1/jobs/{id}/dismiss")))
            .bearer_auth(t)
            .json(&body)
            .send()
    };
    assert_eq!(
        dismiss(&viewer, "run-failed", json!({}))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        dismiss(&admin, "run-ok", json!({})).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        dismiss(&admin, "no-such-run", json!({}))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let r = dismiss(&admin, "run-failed", json!({ "note": "disk replaced" }))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let j: Value = r.json().await.unwrap();
    assert_eq!(j["state"], "failed", "the run itself is unchanged");
    assert!(j["dismissed_at"].is_string());
    assert_eq!(j["dismissed_by"], "admin (token test)");
    assert_eq!(j["dismiss_note"], "disk replaced");
    // Without a body too.
    let r = a
        .post(hub.url("/api/v1/jobs/run-missed/dismiss"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // The job list carries it, and the log says who.
    let v: Value = a
        .get(hub.url("/api/v1/jobs/run-failed"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["job"]["dismissed_at"].is_string(), "{v}");
    assert!(
        v["log"].as_array().unwrap().iter().any(|l| l["message"]
            .as_str()
            .unwrap()
            .contains("dismissed by admin (token test): disk replaced")),
        "{v}"
    );
    // Undo.
    let r = dismiss(&admin, "run-failed", json!({ "undo": true }))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.json::<Value>().await.unwrap()["dismissed_at"].is_null());

    let audit: Vec<Value> = a
        .get(hub.url("/api/v1/audit?limit=100"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let actions: Vec<&str> = audit
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions.iter().filter(|a| **a == "job.dismissed").count(),
        2,
        "{actions:?}"
    );
    assert!(actions.contains(&"job.undismissed"), "{actions:?}");
    hub.stop().await;
}

// Not in monitoring.rs: a second hub in that process disturbs its exporter
// test (the exporters are process-wide).
#[tokio::test]
async fn the_hub_lists_its_tools_and_snmp_polling_waits_for_the_installer() {
    let dir = tempfile::tempdir().unwrap();
    let hub = TestHub::start(dir.path(), TlsMode::Off).await;
    let r = browser()
        .post(hub.url("/setup"))
        .form(&[
            ("token", hub.setup_token().as_str()),
            ("username", "admin"),
            ("password", PASSWORD),
            ("password2", PASSWORD),
            ("passphrase", PASSPHRASE),
            ("passphrase2", PASSPHRASE),
            ("mode", "auto_unlock"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let token = hub.token("admin", PASSWORD).await;
    let get = |p: &str| {
        api()
            .get(hub.url(&format!("/api/v1{p}")))
            .bearer_auth(&token)
            .send()
    };

    // Every program of packaging/hub-tools.txt the hub runs, with where it
    // comes from; none counted missing on this test hub ([tools] check off).
    let t: Value = get("/system/tools").await.unwrap().json().await.unwrap();
    let tools = t["tools"].as_array().unwrap();
    let pg = tools.iter().find(|x| x["program"] == "pg_dump").unwrap();
    assert!(
        pg["source"]
            .as_str()
            .unwrap()
            .contains("apt.postgresql.org"),
        "{pg}"
    );
    assert!(tools.iter().any(|x| x["program"] == "mongodump"));
    assert!(
        !tools.iter().any(|x| x["program"] == "sqlcmd"),
        "runs on the server"
    );
    assert_eq!(t["missing"], 0);
    assert!(t["on_source_machines"].as_u64().unwrap() > 10);
    assert!(t["repair"].as_str().unwrap().contains("--tools-only"));

    // SNMP polling needs the installed hub (snmpd, its root service and
    // /var/lib/magpiebox): this one says why not, and refuses to turn it on.
    let s: Value = get("/monitoring/snmp-polling")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["available"], false, "{s}");
    assert!(!s["why_not"].as_str().unwrap().is_empty());
    assert_eq!(s["state"], "off");
    let r = api()
        .put(hub.url("/api/v1/monitoring/snmp-polling"))
        .bearer_auth(&token)
        .json(&json!({ "on": true, "listen": "local", "user": "monitor",
                       "auth_password": "Authpass-1", "priv_password": "Privpass-2" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert!(!dir.path().join("snmp/request").exists());
}
