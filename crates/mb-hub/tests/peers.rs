//! Links between hubs (ADR-010, Phase 7), with three hubs in one process:
//! pairing with the code on both sides, a partner link that sees only the
//! destinations shared with it, an organisation link that sees everything
//! but the excluded ones, a peer going away (stale, then back) and a link
//! removed from one side.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use mb_hub::{
    app,
    config::{Config, TlsMode},
    crypto::KdfParams,
};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::sync::oneshot;

const PASSWORD: &str = "admin password 123";

fn tool(env: &str, default: &str) -> Option<std::path::PathBuf> {
    let p = std::env::var(env).map_or_else(|_| default.into(), std::path::PathBuf::from);
    p.exists().then_some(p)
}
const PASSPHRASE: &str = "vault passphrase 456";

struct Hub {
    base: String,
    token: String,
    root: std::path::PathBuf,
    fake: mb_disk::fake::FakeDisks,
    stop: Option<oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

/// The tests talk to hubs with self-signed certificates.
fn client() -> Client {
    Client::builder()
        .redirect(Policy::none())
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap()
}

impl Hub {
    async fn wait_job(&self, id: &str) -> Value {
        for _ in 0..300 {
            let j = self.get(&format!("/api/v1/jobs/{id}")).await;
            let st = j["job"]["state"].as_str().unwrap_or("").to_string();
            if ["succeeded", "failed", "partial", "cancelled"].contains(&st.as_str()) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "job {id} did not finish: {}",
            self.get(&format!("/api/v1/jobs/{id}")).await
        );
    }
    async fn send(&self, m: reqwest::Method, path: &str, body: Value) -> (StatusCode, Value) {
        let r = client()
            .request(m, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
    }
    async fn get(&self, path: &str) -> Value {
        self.send(reqwest::Method::GET, path, Value::Null).await.1
    }
    /// The quick scan a new disk needs before it can be formatted.
    async fn quick_scan(&self, disk: &str) {
        let (s, v) = self
            .post(
                &format!("/api/v1/disks/{disk}/checks"),
                json!({ "tool": "quick_scan" }),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "quick scan: {v}");
        for _ in 0..600 {
            if self.get(&format!("/api/v1/disks/{disk}/checks")).await["running"].is_null() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the quick scan of {disk} never ended");
    }
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.send(reqwest::Method::POST, path, body).await
    }
    async fn put(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.send(reqwest::Method::PUT, path, body).await
    }
    async fn peer(&self, site_name: &str) -> Value {
        self.get("/api/v1/peers")
            .await
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == site_name)
            .cloned()
            .unwrap_or(Value::Null)
    }
    /// A local folder as an online destination.
    async fn folder(&self, name: &str) -> String {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let (s, d) = self
            .post(
                "/api/v1/destinations",
                json!({ "kind": "local_path", "name": name, "path": dir }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{d}");
        d["id"].as_str().unwrap().to_string()
    }
    async fn stop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.await;
        }
    }
}

async fn start_on(
    name: &str,
    listener: tokio::net::TcpListener,
    dir: tempfile::TempDir,
    fresh: bool,
) -> Hub {
    start_tls(name, listener, dir, fresh, false).await
}

async fn start_tls(
    name: &str,
    listener: tokio::net::TcpListener,
    dir: tempfile::TempDir,
    fresh: bool,
    tls: bool,
) -> Hub {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(std::env::var("MB_TEST_LOG").unwrap_or_else(|_| "warn".into()))
        .try_init();
    let root = dir.path().to_path_buf();
    let mut cfg = Config::default();
    // Tests never call GitHub for releases (ADR-013 B).
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.site.name = name.into();
    cfg.storage.data_dir = root.join("data");
    cfg.agents.enabled = false;
    cfg.connections.run_dir = root.join("run");
    cfg.server.tls = if tls { TlsMode::Auto } else { TlsMode::Off };
    cfg.disks.mount_root = root.join("mnt");
    cfg.peers.allow_http = true;
    if let Some(r) = tool("MB_TEST_RESTIC", "/usr/bin/restic") {
        cfg.backup.restic = r;
    }
    if let Some(r) = tool("MB_TEST_RCLONE", "/usr/local/bin/rclone") {
        cfg.connections.rclone = r;
    }
    // The test syncs on demand (refresh); the loop stays out of the way.
    cfg.peers.sync_seconds = 3600;
    cfg.peers.call_timeout_seconds = 4;
    cfg.scheduler.tick_seconds = 1;
    let fake = mb_disk::fake::FakeDisks::with_data_root(root.join("disks"));
    let hub = app::build_with_backend(
        cfg,
        KdfParams::INSECURE_TEST,
        mb_disk::Backend::Fake(fake.clone()),
    )
    .unwrap();
    let base = format!(
        "{}://127.0.0.1:{}",
        if tls { "https" } else { "http" },
        listener.local_addr().unwrap().port()
    );
    let (stop, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        app::run_on(hub, listener, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    let c = client();
    if fresh {
        let setup = std::fs::read_to_string(root.join("data/setup-token")).unwrap();
        let r = c
            .post(format!("{base}/setup"))
            .form(&[
                ("token", setup.trim()),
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
    }
    let t: Value = client()
        .post(format!("{base}/api/v1/auth/token"))
        .json(&json!({ "username": "admin", "password": PASSWORD, "name": "t" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    Hub {
        base,
        token: t["token"].as_str().unwrap().to_string(),
        root,
        fake,
        stop: Some(stop),
        handle: Some(handle),
        _dir: dir,
    }
}

async fn start(name: &str) -> Hub {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    start_on(name, l, tempfile::tempdir().unwrap(), true).await
}

/// Pair `a` → `b`: both see the same code, both confirm, the link is
/// active on both sides. `b_settings` is what `b` lets `a` use.
async fn pair(a: &Hub, b: &Hub, a_name: &str, b_name: &str, kind: &str, b_settings: Value) {
    let (s, p) = a
        .post(
            "/api/v1/peers",
            json!({ "url": b.base, "kind": kind, "our_url": a.base }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    assert_eq!(p["state"], "outgoing");
    let code = p["code"].as_str().unwrap().to_string();
    let incoming = b.peer(a_name).await;
    assert_eq!(incoming["state"], "incoming");
    assert_eq!(incoming["code"], code, "both hubs show the same code");
    assert_eq!(incoming["kind"], kind);
    // a's admin confirms first: b has not approved, so a waits.
    let (s, p) = a
        .post(
            &format!("/api/v1/peers/{}/confirm", p["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["state"], "confirmed");
    // b's admin approves with its settings; a finishes on its next try.
    let (s, q) = b
        .post(
            &format!("/api/v1/peers/{}/confirm", incoming["id"].as_str().unwrap()),
            b_settings,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{q}");
    let (_, p) = a
        .post(
            &format!("/api/v1/peers/{}/refresh", p["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(p["state"], "active", "{p}");
    assert_eq!(b.peer(a_name).await["state"], "active");
    assert!(p["code"].is_null(), "the code is gone once linked");
    let _ = b_name;
}

#[tokio::test(flavor = "multi_thread")]
async fn partner_and_organisation_links() {
    let a = start("site-a").await;
    let mut b = start("site-b").await;
    let c = start("site-c").await;
    let _nas_a = a.folder("nas-a").await;
    let hdd1 = b.folder("hdd1").await;
    let _cloud = b.folder("nextcloud").await;
    let c1 = c.folder("c-disk").await;
    let c2 = c.folder("c-s3").await;
    let (_, pol) = c
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (s, job) = c
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "c-docs", "paths": [c.root.join("c-disk")], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");

    // A partner link: b shares only hdd1 with a, with a quota.
    let (s, e) = b
        .post(
            "/api/v1/peers",
            json!({ "url": a.base, "kind": "partner", "our_url": "ftp://x" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "partner",
        json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 10_000_000_000u64 }] }),
    )
    .await;
    let pb = a.peer("site-b").await;
    let inv = a
        .get(&format!(
            "/api/v1/peers/{}/inventory",
            pb["id"].as_str().unwrap()
        ))
        .await;
    let ds = inv["inventory"]["destinations"].as_array().unwrap();
    assert_eq!(ds.len(), 1, "a partner sees only what is shared: {inv}");
    assert_eq!(ds[0]["name"], "hdd1");
    assert_eq!(ds[0]["usable"], true);
    assert_eq!(ds[0]["quota_bytes"], 10_000_000_000u64);
    assert!(inv["inventory"]["jobs"].as_array().unwrap().is_empty());
    assert_eq!(inv["inventory"]["kind"], "partner");
    // A partner share needs a quota; hours are checked.
    let pa = b.peer("site-a").await;
    let (s, _) = b
        .put(
            &format!("/api/v1/peers/{}", pa["id"].as_str().unwrap()),
            json!({ "shares": [{ "destination_id": hdd1 }] }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = b
        .put(
            &format!("/api/v1/peers/{}", pa["id"].as_str().unwrap()),
            json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 1, "hours": "25:00-01:00" }] }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // a shares nothing with b: b sees no destination of a.
    let (_, p) = b
        .post(
            &format!("/api/v1/peers/{}/refresh", pa["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(p["state"], "active");
    let inv = b
        .get(&format!(
            "/api/v1/peers/{}/inventory",
            pa["id"].as_str().unwrap()
        ))
        .await;
    assert!(
        inv["inventory"]["destinations"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{inv}"
    );

    // The peer API needs the link's secret.
    let r = Client::new()
        .get(format!("{}/api/v1/peer/inventory", b.base))
        .header("authorization", "Peer not-the-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = Client::new()
        .get(format!("{}/api/v1/peer/inventory", b.base))
        .bearer_auth(&a.token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::UNAUTHORIZED,
        "a user token is not a peer secret"
    );
    // A claim with the wrong nonces is refused.
    let r = Client::new()
        .post(format!("{}/api/v1/peer/claim", c.base))
        .json(&json!({ "site_id": "x", "nonce": "a", "their_nonce": "b", "token": "t" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // An organisation link: c excludes c-s3 from a; a sees all of c.
    pair(
        &a,
        &c,
        "site-a",
        "site-c",
        "organisation",
        json!({ "level": "operate", "shares": [{ "destination_id": c2 }] }),
    )
    .await;
    let pc = a.peer("site-c").await;
    let inv = a
        .get(&format!(
            "/api/v1/peers/{}/inventory",
            pc["id"].as_str().unwrap()
        ))
        .await;
    let i = &inv["inventory"];
    assert_eq!(i["kind"], "organisation");
    assert_eq!(i["level"], "operate");
    let ds = i["destinations"].as_array().unwrap();
    assert_eq!(ds.len(), 2, "{inv}");
    assert!(
        !inv.to_string().contains("site-a ·"),
        "no second-hand sharing: {inv}"
    );
    let usable: Vec<_> = ds
        .iter()
        .filter(|d| d["usable"] == true)
        .map(|d| d["id"].clone())
        .collect();
    assert_eq!(usable, [json!(c1)], "c-s3 is excluded");
    assert_eq!(
        i["jobs"][0]["name"], "c-docs",
        "an organisation sees the jobs"
    );

    // Actions through the organisation link (level operate).
    let pcid = pc["id"].as_str().unwrap().to_string();
    let jid = job["id"].as_str().unwrap().to_string();
    let (s, ans) = a
        .post(
            &format!("/api/v1/peers/{pcid}/act"),
            json!({ "action": "backup_now", "job_id": jid, "destination_id": c1 }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{ans}");
    assert_eq!(ans["status"], "done");
    assert!(
        ans["run"]["requested_by"]
            .as_str()
            .unwrap()
            .contains("site-a (linked hub)"),
        "{ans}"
    );
    let (s, e) = a
        .post(
            &format!("/api/v1/peers/{pcid}/act"),
            json!({ "action": "set_job_enabled", "job_id": jid, "enabled": false }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "operate is not admin: {e}");
    assert!(e.to_string().contains("needs admin"), "{e}");
    // A partner link acts on nothing.
    let (s, e) = a
        .post(
            &format!("/api/v1/peers/{}/act", pb["id"].as_str().unwrap()),
            json!({ "action": "verify", "destination_id": hdd1 }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    // c raises the link to admin with destructive actions.
    let pac = c.peer("site-a").await["id"].as_str().unwrap().to_string();
    let (s, _) = c
        .put(
            &format!("/api/v1/peers/{pac}"),
            json!({ "level": "admin", "allow_destructive": true }),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, ans) = a
        .post(
            &format!("/api/v1/peers/{pcid}/act"),
            json!({ "action": "set_job_enabled", "job_id": jid, "enabled": false }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{ans}");
    assert_eq!(
        c.get(&format!("/api/v1/backup-jobs/{jid}")).await["source"]["enabled"],
        false
    );
    // Destructive: waits for an admin of c, who must type the summary.
    let (_, tmp) = c
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "scratch", "paths": [c.root.join("c-disk")], "policy_id": pol["id"] }),
        )
        .await;
    let (s, ans) = a
        .post(
            &format!("/api/v1/peers/{pcid}/act"),
            json!({ "action": "delete_job", "job_id": tmp["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{ans}");
    assert_eq!(ans["status"], "pending", "{ans}");
    let ap = c.get("/api/v1/peers/approvals").await;
    let ap = &ap[0];
    assert_eq!(ap["summary"], "delete backup job scratch");
    assert_eq!(ap["state"], "pending");
    let (s, _) = c
        .post(
            &format!("/api/v1/peers/approvals/{}", ap["id"].as_str().unwrap()),
            json!({ "approve": true, "confirm": "yes" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "the summary must be typed");
    let (s, done) = c
        .post(
            &format!("/api/v1/peers/approvals/{}", ap["id"].as_str().unwrap()),
            json!({ "approve": true, "confirm": "delete backup job scratch" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "approved");
    let (s, _) = c
        .send(
            reqwest::Method::GET,
            &format!("/api/v1/backup-jobs/{}", tmp["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "the job is gone");
    let ev = c.get("/api/v1/events?limit=80").await;
    assert!(ev.to_string().contains("peer.approval_requested"), "{ev}");
    assert!(i["last_event_seq"].as_i64().unwrap() > 0);
    assert!(
        !inv["events"].as_array().unwrap().is_empty(),
        "events caught up"
    );

    // b goes away: a keeps b's last inventory, marked stale, and says so.
    b.stop().await;
    let (_, p) = a
        .post(
            &format!("/api/v1/peers/{}/refresh", pb["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(p["stale"], true, "{p}");
    assert!(
        p["last_error"]
            .as_str()
            .unwrap()
            .contains("cannot reach the other hub: the connection was refused"),
        "{p}"
    );
    let inv = a
        .get(&format!(
            "/api/v1/peers/{}/inventory",
            pb["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(inv["inventory"]["destinations"][0]["name"], "hdd1");
    let ev = a.get("/api/v1/events?limit=50").await;
    assert!(ev.to_string().contains("peer.unreachable"), "{ev}");
    // a keeps working on its own.
    assert_eq!(a.get("/api/v1/status").await["site_name"], "site-a");

    // b comes back on the same address: the link works again.
    let dir = b._dir;
    let addr = b.base.trim_start_matches("http://").to_string();
    let l = tokio::net::TcpListener::bind(&addr).await.unwrap();
    let b = start_on("site-b", l, dir, false).await;
    let (_, p) = a
        .post(
            &format!("/api/v1/peers/{}/refresh", pb["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(p["stale"], false, "{p}");
    assert!(
        a.get("/api/v1/events?limit=50")
            .await
            .to_string()
            .contains("peer.reachable")
    );

    // a removes the link with c: c is told and can no longer be called.
    let from_c = |d: &Value| -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = d
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["kind"] == "peer" && x["name"].as_str().unwrap().starts_with("site-c"))
            .map(|x| (x["id"].as_str().unwrap().to_string(), x["enabled"] == true))
            .collect();
        v.sort();
        v
    };
    let before = from_c(&a.get("/api/v1/destinations").await);
    assert!(
        !before.is_empty() && before.iter().all(|(_, e)| *e),
        "{before:?}"
    );
    let (s, _) = a
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/peers/{}", pc["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(a.peer("site-c").await.is_null());
    for _ in 0..50 {
        if c.peer("site-a").await.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(c.peer("site-a").await.is_null(), "c removed its side too");
    assert!(
        from_c(&a.get("/api/v1/destinations").await)
            .iter()
            .all(|(_, e)| !*e),
        "not usable without the link"
    );
    // Paired again: the same destinations come back (their repositories
    // and schedules keep working), not new ones next to them.
    pair(
        &a,
        &c,
        "site-a",
        "site-c",
        "organisation",
        json!({ "level": "operate", "shares": [{ "destination_id": c2 }] }),
    )
    .await;
    let mut after = Vec::new();
    for _ in 0..100 {
        after = from_c(&a.get("/api/v1/destinations").await);
        if after.iter().all(|(_, e)| *e) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(after, before);
    let _ = b;
}

/// Over TLS: each hub pins the other's key at pairing; a hub that comes
/// back with another key is refused until the link is paired again.
#[tokio::test(flavor = "multi_thread")]
async fn tls_links_pin_the_other_hubs_key() {
    async fn tls(name: &str) -> Hub {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        start_tls(name, l, tempfile::tempdir().unwrap(), true, true).await
    }
    let a = tls("site-a").await;
    let mut b = tls("site-b").await;
    pair(&a, &b, "site-a", "site-b", "organisation", json!({})).await;
    let pb = a.peer("site-b").await;
    assert!(pb["pin"].as_str().unwrap().starts_with("sha256//"), "{pb}");
    let pa = b.peer("site-a").await;
    assert!(pa["pin"].as_str().unwrap().starts_with("sha256//"), "{pa}");
    let id = pb["id"].as_str().unwrap().to_string();
    let (_, p) = a
        .post(&format!("/api/v1/peers/{id}/refresh"), json!({}))
        .await;
    assert_eq!(p["stale"], false, "{p}");

    // b gets a new TLS key (its certificate directory is gone).
    b.stop().await;
    std::fs::remove_dir_all(b.root.join("data/tls")).unwrap();
    let dir = b._dir;
    let addr = b.base.trim_start_matches("https://").to_string();
    let l = tokio::net::TcpListener::bind(&addr).await.unwrap();
    let _b = start_tls("site-b", l, dir, false, true).await;
    let (_, p) = a
        .post(&format!("/api/v1/peers/{id}/refresh"), json!({}))
        .await;
    assert_eq!(p["stale"], true, "{p}");
    assert!(
        p["last_error"]
            .as_str()
            .unwrap()
            .contains("not the one pinned"),
        "{p}"
    );
}

/// A backup across sites: hub a backs up to the folder hub b shares with
/// it, through both hubs; b keeps a's repository in a's own folder and
/// counts its space; a restores from it; a full quota stops the next
/// backup with the reason; a withdrawn share can no longer be used.
#[tokio::test(flavor = "multi_thread")]
async fn backups_to_a_partners_destination() {
    let (Some(_), Some(_)) = (
        tool("MB_TEST_RESTIC", "/usr/bin/restic"),
        tool("MB_TEST_RCLONE", "/usr/local/bin/rclone"),
    ) else {
        assert!(
            std::env::var("MB_REQUIRE_CONNECTION_TOOLS").is_err(),
            "restic and rclone are required"
        );
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let a = start("site-a").await;
    let b = start("site-b").await;
    for h in [&a, &b] {
        for _ in 0..200 {
            if h.get("/api/v1/backup/status").await["available"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let hdd1 = b.folder("hdd1").await;
    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "partner",
        json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 50_000_000u64 }] }),
    )
    .await;
    // a now has b's folder as a destination of its own.
    let dests = a.get("/api/v1/destinations").await;
    let remote = dests
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "peer")
        .cloned()
        .unwrap_or_else(|| panic!("no peer destination: {dests}"));
    assert_eq!(remote["name"], "site-b · hdd1");
    assert_eq!(remote["available"], true, "{remote}");
    let rid = remote["id"].as_str().unwrap().to_string();

    let src = a.root.join("data");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("report.txt"), b"quarterly numbers").unwrap();
    let (_, pol) = a
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (s, job) = a
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");
    let jid = job["id"].as_str().unwrap().to_string();
    let (s, run) = a
        .post(
            &format!("/api/v1/backup-jobs/{jid}/backup"),
            json!({ "destination_id": rid }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{run}");
    let done = a.wait_job(run["id"].as_str().unwrap()).await;
    assert_eq!(done["job"]["state"], "succeeded", "{done}");

    // On b: inside a's own folder, counted against its quota.
    let a_site = a.get("/api/v1/status").await["site_id"]
        .as_str()
        .unwrap()
        .to_string();
    let repo_dir = b.root.join("hdd1/magpiebox/peers").join(&a_site).join(&jid);
    assert!(repo_dir.join("config").exists(), "{}", repo_dir.display());
    let pa = b.peer("site-a").await;
    assert_eq!(pa["state"], "active");

    // Restore on a from b.
    let snaps = a.get(&format!("/api/v1/snapshots?source_id={jid}")).await;
    let snap = &snaps[0];
    let out = a.root.join("restored");
    let (s, r) = a
        .post(
            &format!(
                "/api/v1/repositories/{}/snapshots/{}/restore",
                snap["repo_id"].as_str().unwrap(),
                snap["id"].as_str().unwrap()
            ),
            json!({ "target": out }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{r}");
    assert_eq!(
        a.wait_job(r["id"].as_str().unwrap()).await["job"]["state"],
        "succeeded"
    );
    assert_eq!(
        std::fs::read(out.join(src.strip_prefix("/").unwrap()).join("report.txt")).unwrap(),
        b"quarterly numbers"
    );

    // A quota smaller than what is stored: the next backup is refused.
    let (s, _) = b
        .put(
            &format!("/api/v1/peers/{}", pa["id"].as_str().unwrap()),
            json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 1000 }] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    std::fs::write(src.join("more.bin"), vec![7u8; 200_000]).unwrap();
    let (_, run) = a
        .post(
            &format!("/api/v1/backup-jobs/{jid}/backup"),
            json!({ "destination_id": rid }),
        )
        .await;
    let j = a.wait_job(run["id"].as_str().unwrap()).await;
    assert_ne!(j["job"]["state"], "succeeded", "{j}");
    assert!(
        j.to_string().contains("is full"),
        "the reason is given: {j}"
    );

    // The share withdrawn: a can no longer use it.
    let (s, _) = b
        .put(
            &format!("/api/v1/peers/{}", pa["id"].as_str().unwrap()),
            json!({ "shares": [] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let pb = a.peer("site-b").await;
    a.post(
        &format!("/api/v1/peers/{}/refresh", pb["id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    let d = a.get("/api/v1/destinations").await;
    let remote = d
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == rid.as_str())
        .unwrap();
    assert_eq!(remote["available"], false, "{remote}");
    assert_eq!(remote["enabled"], false, "{remote}");
}

/// Phase 8 copy rules: a job's copies on this hub and at a linked hub,
/// counted against its rule (sites, offsite), with an event when it falls
/// short and when it is met again.
#[tokio::test(flavor = "multi_thread")]
async fn copy_rules_count_sites_and_offsite() {
    let (Some(_), Some(_)) = (
        tool("MB_TEST_RESTIC", "/usr/bin/restic"),
        tool("MB_TEST_RCLONE", "/usr/local/bin/rclone"),
    ) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let a = start("site-a").await;
    let b = start("site-b").await;
    for h in [&a, &b] {
        for _ in 0..200 {
            if h.get("/api/v1/backup/status").await["available"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let hdd = b.folder("b-hdd").await;
    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "partner",
        json!({ "shares": [{ "destination_id": hdd, "quota_bytes": 100_000_000u64 }] }),
    )
    .await;
    let nas = a.folder("a-nas").await;
    let rid = a
        .get("/api/v1/destinations")
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "peer")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let src = a.root.join("books");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("ledger.txt"), b"2026").unwrap();
    let (_, pol) = a
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, job) = a
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "books", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let jid = job["id"].as_str().unwrap().to_string();
    let view = |all: Value| -> Value {
        all.as_array()
            .unwrap()
            .iter()
            .find(|j| j["job_id"] == jid.as_str())
            .cloned()
            .unwrap()
    };
    // No rule (the owner's default): only listed.
    assert_eq!(
        view(a.get("/api/v1/assurance/copies").await)["status"],
        "no_rule"
    );
    // Invalid rules are refused with the reason.
    let (s, e) = a
        .put(
            &format!("/api/v1/backup-jobs/{jid}/copy-rule"),
            json!({ "rule": { "copies": 1, "sites": 2 } }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    let (s, r) = a
        .put(
            &format!("/api/v1/backup-jobs/{jid}/copy-rule"),
            json!({ "rule": { "copies": 2, "sites": 2, "offsite": 1, "max_age_hours": 48 } }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["status"], "not_met");
    assert_eq!(
        r["rule_text"],
        "2 copies on 2 sites, 1 offsite, none older than 2 days"
    );

    // One copy here: short of copies, sites and offsite.
    let done = run_backup(&a, &jid, &nas).await;
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    let v = view(a.get("/api/v1/assurance/copies").await);
    assert_eq!(v["status"], "not_met", "{v}");
    assert_eq!(
        v["missing"],
        json!(["1 of 2 copies", "1 of 2 sites", "0 of 1 offsite copies"])
    );
    let mut warned = false;
    for _ in 0..100 {
        if a.get("/api/v1/events?limit=50")
            .await
            .to_string()
            .contains("copies.below_rule")
        {
            warned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(warned, "copies.below_rule raised");

    // A second copy at site b: met, offsite because it is at another site.
    let done = run_backup(&a, &jid, &rid).await;
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    let v = view(a.get("/api/v1/assurance/copies").await);
    assert_eq!(v["status"], "met", "{v}");
    let remote = v["copies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["destination_id"] == rid.as_str())
        .unwrap()
        .clone();
    assert_eq!(remote["site"], "site-b", "{remote}");
    assert_eq!(remote["offsite"], true);
    assert_eq!(remote["counts"], true);
    let mut met = false;
    for _ in 0..100 {
        if a.get("/api/v1/events?limit=50")
            .await
            .to_string()
            .contains("copies.rule_met")
        {
            met = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(met, "copies.rule_met raised");

    // The local NAS marked as kept offsite: 2 offsite copies now.
    let (s, _) = a
        .put(
            &format!("/api/v1/destinations/{nas}/offsite"),
            json!({ "offsite": true }),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let v = view(a.get("/api/v1/assurance/copies").await);
    assert!(
        v["copies"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["offsite"] == true),
        "{v}"
    );
    // Rule removed: listed only again.
    let (_, r) = a
        .put(
            &format!("/api/v1/backup-jobs/{jid}/copy-rule"),
            json!({ "rule": null }),
        )
        .await;
    assert_eq!(r["status"], "no_rule");
    let audit = a.get("/api/v1/audit?limit=20").await.to_string();
    assert!(audit.contains("source.copy_rule_set"), "{audit}");
    assert!(audit.contains("destination.offsite_set"), "{audit}");
}

/// Phase 8 search: the file-name index of a backup finds files by part of
/// their name, every version with its copies; a linked hub of the same
/// organisation finds them too.
#[tokio::test(flavor = "multi_thread")]
async fn search_finds_files_here_and_at_linked_hubs() {
    let Some(_) = tool("MB_TEST_RESTIC", "/usr/bin/restic") else {
        eprintln!("restic missing; skipping");
        return;
    };
    let a = start("site-a").await;
    let b = start("site-b").await;
    for _ in 0..200 {
        if a.get("/api/v1/backup/status").await["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    pair(
        &b,
        &a,
        "site-b",
        "site-a",
        "organisation",
        json!({ "level": "read" }),
    )
    .await;
    let nas = a.folder("nas").await;
    let src = a.root.join("office");
    std::fs::create_dir_all(src.join("2026")).unwrap();
    std::fs::write(src.join("2026/2026-Invoice-0042.pdf"), b"pdf one").unwrap();
    std::fs::write(src.join("notes.txt"), b"notes").unwrap();
    let (_, pol) = a
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 5, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, job) = a
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "office", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let jid = job["id"].as_str().unwrap().to_string();
    let done = run_backup(&a, &jid, &nas).await;
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert!(
        done["log"].to_string().contains("names indexed for search"),
        "{}",
        done["log"]
    );
    // The invoice changes; a second backup.
    std::fs::write(src.join("2026/2026-Invoice-0042.pdf"), b"pdf two, longer").unwrap();
    let done = run_backup(&a, &jid, &nas).await;
    assert_eq!(done["job"]["state"], "succeeded", "{done}");

    let (s, r) = a
        .send(
            reqwest::Method::GET,
            "/api/v1/search?q=invoice",
            Value::Null,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let here = &r[0];
    assert_eq!(here["site"], "site-a");
    let hits = here["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{r}");
    assert!(
        hits[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("/2026/2026-Invoice-0042.pdf")
    );
    assert_eq!(hits[0]["job"], "office");
    let versions = hits[0]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "two versions: {r}");
    assert_eq!(versions[0]["size"], 15, "newest first");
    let copy = &versions[1]["copies"][0];
    assert_eq!(copy["destination"], "nas");
    assert_eq!(copy["available"], true);
    assert!(
        copy["snapshot_id"].is_string(),
        "a snapshot to restore it from: {copy}"
    );
    // Wildcards, folders, and too short a query.
    let (_, r) = a
        .send(reqwest::Method::GET, "/api/v1/search?q=*.txt", Value::Null)
        .await;
    assert_eq!(r[0]["hits"].as_array().unwrap().len(), 1, "{r}");
    let (s, _) = a
        .send(reqwest::Method::GET, "/api/v1/search?q=no", Value::Null)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // b, linked as the same organisation, finds a's file under a's name.
    let (s, r) = b
        .send(
            reqwest::Method::GET,
            "/api/v1/search?q=Invoice-0042",
            Value::Null,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let at_a = r
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["site"] == "site-a")
        .unwrap_or_else(|| panic!("no answer from site-a: {r}"));
    assert_eq!(at_a["error"], Value::Null, "{at_a}");
    assert_eq!(at_a["hits"].as_array().unwrap().len(), 1, "{at_a}");
    assert_eq!(r[0]["site"], "site-b");
    assert!(r[0]["hits"].as_array().unwrap().is_empty());
}

async fn disk_state(b: &Hub, disk: &str, want: &str) {
    for _ in 0..300 {
        if b.get(&format!("/api/v1/disks/{disk}")).await["disk"]["state"] == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "disk never {want}: {}",
        b.get(&format!("/api/v1/disks/{disk}")).await
    );
}

/// A USB disk at the other site: hub a's scheduled job waits for it, a asks
/// b, b's people are asked (a plug request "for site-a"), the disk is
/// plugged in at b, a's job runs on it, and a tells b it is done.
#[tokio::test(flavor = "multi_thread")]
async fn a_usb_disk_at_the_other_site_is_requested() {
    let (Some(_), Some(_)) = (
        tool("MB_TEST_RESTIC", "/usr/bin/restic"),
        tool("MB_TEST_RCLONE", "/usr/local/bin/rclone"),
    ) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let a = start("site-a").await;
    let b = start("site-b").await;
    for h in [&a, &b] {
        for _ in 0..200 {
            if h.get("/api/v1/backup/status").await["available"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    // b: a registered USB disk, back on the shelf.
    b.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    b.fake.plug(
        mb_disk::fake::blank_usb_disk("sdb", "SHELF-1", 4_000_787_030_016),
        mb_disk::fake::healthy_smart("SHELF-1"),
    );
    let mut disk = String::new();
    for _ in 0..200 {
        let devs = b.get("/api/v1/devices").await;
        if let Some(d) = devs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["status"] == "new")
        {
            disk = d["disk_id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    b.quick_scan(&disk).await;
    let (s, e) = b
        .post(
            &format!("/api/v1/disks/{disk}/approve-format"),
            json!({ "serial": "SHELF-1", "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{e}");
    disk_state(&b, &disk, "mounted").await;
    let (s, _) = b
        .post(&format!("/api/v1/disks/{disk}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let unplugged = b.fake.unplug("sdb").unwrap();
    disk_state(&b, &disk, "on_shelf").await;

    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "partner",
        json!({ "shares": [{ "destination_id": disk, "quota_bytes": 1_000_000_000u64 }] }),
    )
    .await;
    let pb = a.peer("site-b").await["id"].as_str().unwrap().to_string();
    let rid = a
        .get("/api/v1/destinations")
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "peer")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, e) = a
        .post(
            &format!("/api/v1/backup-jobs/{}/backup", "x"),
            json!({ "destination_id": rid }),
        )
        .await;
    assert_ne!(s, StatusCode::ACCEPTED, "{e}");

    let src = a.root.join("data");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("ledger.txt"), b"entries").unwrap();
    let (_, pol) = a
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, job) = a
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "ledger", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let jid = job["id"].as_str().unwrap().to_string();
    // Backup now is refused with the reason: the disk is on b's shelf.
    let (s, e) = a
        .post(
            &format!("/api/v1/backup-jobs/{jid}/backup"),
            json!({ "destination_id": rid }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(e.to_string().contains("not plugged in at site-b"), "{e}");
    // A schedule: its job waits, and b is asked.
    let (s, sc) = a
        .post(
            "/api/v1/schedules",
            json!({ "name": "every minute", "source_id": jid, "cron": "* * * * *", "window_hours": 2,
                    "targets": { "destinations": [rid] }, "eject_after": false, "check_data": false, "enabled": true }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sc}");
    let mut asked = Value::Null;
    for _ in 0..90 {
        a.post(&format!("/api/v1/peers/{pb}/refresh"), json!({}))
            .await;
        let reqs = b.get("/api/v1/plug-requests").await;
        if let Some(r) = reqs
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["state"] == "open")
        {
            asked = r.clone();
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(
        asked["reason"]
            .as_str()
            .is_some_and(|r| r.contains("site-a needs it")),
        "b was asked: {asked}"
    );
    let ev = b.get("/api/v1/events?limit=50").await;
    assert!(ev.to_string().contains("Please plug in"), "{ev}");

    // Plugged in at b: a's job runs there.
    b.fake.replug(unplugged);
    disk_state(&b, &disk, "mounted").await;
    let mut ran = Value::Null;
    for _ in 0..120 {
        a.post(&format!("/api/v1/peers/{pb}/refresh"), json!({}))
            .await;
        let jobs = a.get(&format!("/api/v1/jobs?source_id={jid}")).await;
        if let Some(j) = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["state"] == "succeeded")
        {
            ran = j.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(
        ran["destination_id"],
        rid.as_str(),
        "{}",
        a.get(&format!("/api/v1/jobs?source_id={jid}")).await
    );
    // b's own job on the same disk while a's folder is still served, and
    // a's next backup after it: writers share the disk (acceptance run
    // 2026-11-03: b's job failed with "a disk in state writing cannot
    // handle StartWrite").
    let own = b.root.join("own");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("b.txt"), b"site b's own").unwrap();
    let (_, bpol) = b
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, bjob) = b
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "own", "paths": [own], "policy_id": bpol["id"] }),
        )
        .await;
    let r = run_backup(&a, &jid, &rid).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let r = run_backup(&b, bjob["id"].as_str().unwrap(), &disk).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let r = run_backup(&a, &jid, &rid).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    // Pulled out at b while a's folder is still served: a's next backup
    // stops at once with b's reason (acceptance run 2026-11-03: restic
    // retried for 10 minutes, and the folder stayed open on a vanished
    // disk).
    let pulled = b.fake.unplug("sdb").unwrap();
    disk_state(&b, &disk, "on_shelf").await;
    let t = std::time::Instant::now();
    let r = run_backup(&a, &jid, &rid).await;
    assert_eq!(r["job"]["state"], "failed", "{r}");
    let err = r["job"]["error"].as_str().unwrap_or_default();
    assert!(err.contains("not plugged in at site-b"), "{r}");
    assert!(t.elapsed() < Duration::from_secs(25), "{:?}", t.elapsed());
    b.fake.replug(pulled);
    disk_state(&b, &disk, "mounted").await;
    // Done: once nothing waits for it any more, b's request is closed.
    let (s, _) = a
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/schedules/{}", sc["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert!(s.is_success());
    let mut closed = false;
    for _ in 0..60 {
        a.post(&format!("/api/v1/peers/{pb}/refresh"), json!({}))
            .await;
        let reqs = b.get("/api/v1/plug-requests").await;
        if reqs
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == asked["id"] && r["state"] == "satisfied")
        {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(closed, "{}", b.get("/api/v1/plug-requests").await);
    assert!(
        b.get("/api/v1/events?limit=80")
            .await
            .to_string()
            .contains("site-a is done with")
    );
    // b's people eject it: a's folder is closed first (refused only while
    // a is sending requests), and the disk is no longer being written.
    let mut ejected = (StatusCode::IM_A_TEAPOT, Value::Null);
    for _ in 0..90 {
        ejected = b
            .post(&format!("/api/v1/disks/{disk}/eject"), json!({}))
            .await;
        if ejected.0 != StatusCode::CONFLICT {
            break;
        }
        // Refused while a linked hub writes, or while this hub's own
        // plug-in check of the disk still runs (slow runners).
        let why = ejected.1.to_string();
        assert!(
            why.contains("a linked hub is backing up") || why.contains("a job is using this disk"),
            "{why}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(ejected.0, StatusCode::NO_CONTENT, "{}", ejected.1);
    let st = b.get(&format!("/api/v1/disks/{disk}")).await["disk"]["state"].clone();
    assert_ne!(st, "writing", "{st}");
    // a keeps backups on it: b cannot retire it (a's copies would be lost,
    // and b cannot move what it cannot read).
    let (s, e) = b
        .post(&format!("/api/v1/disks/{disk}/retire"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(
        e.to_string()
            .contains("linked hubs keep backups on MBX-01: site-a"),
        "{e}"
    );
}

/// "Find hubs" lists the hubs that answer on a network, and only suggests:
/// nothing is linked until an admin pairs with the code.
#[tokio::test(flavor = "multi_thread")]
async fn find_hubs_suggests_and_does_not_pair() {
    let a = start("site-a").await;
    let b = start("site-b").await;
    let port: u16 = b.base.rsplit(':').next().unwrap().parse().unwrap();
    let (s, r) = a
        .post(
            "/api/v1/peers/scan",
            json!({ "network": "127.0.0.1/32", "port": port }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["tried"], 1);
    assert_eq!(r["found"][0]["name"], "site-b", "{r}");
    assert_eq!(r["found"][0]["known"], false);
    assert_eq!(r["found"][0]["url"], b.base.as_str());
    assert!(
        a.get("/api/v1/peers").await.as_array().unwrap().is_empty(),
        "nothing paired"
    );
    let (s, _) = a
        .post("/api/v1/peers/scan", json!({ "network": "10.0.0.0/16" }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "at most a /24");
    // Scanning needs the peers permission (admin).
    let r = Client::new()
        .post(format!("{}/api/v1/peers/scan", a.base))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

// ------------------------------------------------------------ bad links

/// How the simulated link between two hubs behaves.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Every chunk is held this long (latency).
    Pass(u64),
    /// Connections are refused (a cut cable, a router down).
    Partition,
    /// Connections are accepted and never answered (a firewall eating
    /// packets).
    Blackhole,
    /// Each connection is cut after this many bytes (a flaky tunnel).
    DropAfter(usize),
}

/// A TCP proxy in front of a hub; the other hub pairs with it.
struct Link {
    url: String,
    mode: std::sync::Arc<std::sync::Mutex<Mode>>,
}

impl Link {
    fn set(&self, m: Mode) {
        *self.mode.lock().unwrap() = m;
    }
}

async fn link_to(base: &str) -> Link {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let upstream = base.trim_start_matches("http://").to_string();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let mode = std::sync::Arc::new(std::sync::Mutex::new(Mode::Pass(0)));
    let m = mode.clone();
    tokio::spawn(async move {
        loop {
            let Ok((down, _)) = l.accept().await else {
                return;
            };
            let now = *m.lock().unwrap();
            let m2 = m.clone();
            let up_addr = upstream.clone();
            tokio::spawn(async move {
                match now {
                    Mode::Partition => {}
                    Mode::Blackhole => {
                        // Hold the connection, answer nothing.
                        while *m2.lock().unwrap() == Mode::Blackhole {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                    Mode::Pass(_) | Mode::DropAfter(_) => {
                        let Ok(up) = tokio::net::TcpStream::connect(&up_addr).await else {
                            return;
                        };
                        let (mut dr, mut dw) = down.into_split();
                        let (mut ur, mut uw) = up.into_split();
                        let limit = match now {
                            Mode::DropAfter(n) => n,
                            _ => usize::MAX,
                        };
                        let delay = match now {
                            Mode::Pass(d) => d,
                            _ => 0,
                        };
                        let a = async move {
                            let mut buf = vec![0u8; 16384];
                            let mut sent = 0usize;
                            loop {
                                let n = match dr.read(&mut buf).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => n,
                                };
                                if delay > 0 {
                                    tokio::time::sleep(Duration::from_millis(delay)).await;
                                }
                                sent += n;
                                if sent > limit || uw.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        };
                        let b = async move {
                            let mut buf = vec![0u8; 16384];
                            loop {
                                let n = match ur.read(&mut buf).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => n,
                                };
                                if delay > 0 {
                                    tokio::time::sleep(Duration::from_millis(delay)).await;
                                }
                                if dw.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        };
                        tokio::select! { () = a => {}, () = b => {} }
                    }
                }
            });
        }
    });
    Link { url, mode }
}

async fn run_backup(a: &Hub, jid: &str, rid: &str) -> Value {
    let (s, r) = a
        .post(
            &format!("/api/v1/backup-jobs/{jid}/backup"),
            json!({ "destination_id": rid }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{r}");
    a.wait_job(r["id"].as_str().unwrap()).await
}

/// Like [`pair`], but a reaches b through `via` (b still calls a directly).
async fn pair_via(a: &Hub, b: &Hub, via: &str, kind: &str, b_settings: Value) -> String {
    let (s, p) = a
        .post(
            "/api/v1/peers",
            json!({ "url": via, "kind": kind, "our_url": a.base }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    let pid = p["id"].as_str().unwrap().to_string();
    let incoming = b.get("/api/v1/peers").await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.post(&format!("/api/v1/peers/{incoming}/confirm"), b_settings)
        .await;
    a.post(&format!("/api/v1/peers/{pid}/confirm"), json!({}))
        .await;
    let (_, v) = a
        .post(&format!("/api/v1/peers/{pid}/refresh"), json!({}))
        .await;
    assert_eq!(v["state"], "active", "{v}");
    pid
}

/// The plan's acceptance for links: latency, a partition, a black hole and
/// a flaky tunnel. Each hub keeps working alone; the other is shown stale
/// with the reason; backups across the link either finish or fail with a
/// reason in bounded time, and work again once the link is back.
#[tokio::test(flavor = "multi_thread")]
async fn bad_links_degrade_cleanly() {
    let tools = (
        tool("MB_TEST_RESTIC", "/usr/bin/restic"),
        tool("MB_TEST_RCLONE", "/usr/local/bin/rclone"),
    );
    let a = start("site-a").await;
    let b = start("site-b").await;
    for h in [&a, &b] {
        for _ in 0..200 {
            if h.get("/api/v1/backup/status").await["available"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let hdd1 = b.folder("hdd1").await;
    let link = link_to(&b.base).await;
    link.set(Mode::Pass(150));
    let pid = pair_via(
        &a,
        &b,
        &link.url,
        "partner",
        json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 1_000_000_000u64 }] }),
    )
    .await;
    let path = format!("/api/v1/peers/{pid}/refresh");
    // Latency: still in sync.
    let (_, v) = a.post(&path, json!({})).await;
    assert_eq!(v["stale"], false, "{v}");

    // Partition: stale with the reason, quickly; a works alone.
    link.set(Mode::Partition);
    let t = std::time::Instant::now();
    let (_, v) = a.post(&path, json!({})).await;
    assert_eq!(v["stale"], true, "{v}");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(a.get("/api/v1/status").await["site_name"], "site-a");
    let rid = a
        .get("/api/v1/destinations")
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "peer")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let d = a.get("/api/v1/destinations").await;
    let remote = d
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == rid.as_str())
        .unwrap();
    assert_eq!(remote["available"], false, "unusable while stale: {remote}");
    // b does not notice anything: it never depended on a.
    assert_eq!(b.get("/api/v1/status").await["site_name"], "site-b");

    // Black hole: the call gives up after the timeout, not later.
    link.set(Mode::Blackhole);
    let t = std::time::Instant::now();
    let (_, v) = a.post(&path, json!({})).await;
    assert_eq!(v["stale"], true, "{v}");
    assert!(
        t.elapsed() < Duration::from_secs(15),
        "bounded: {:?}",
        t.elapsed()
    );
    assert!(
        v["last_error"]
            .as_str()
            .unwrap_or_default()
            .contains("did not answer in time"),
        "said in words: {v}"
    );

    // Healed: back in sync, usable again.
    link.set(Mode::Pass(0));
    let (_, v) = a.post(&path, json!({})).await;
    assert_eq!(v["stale"], false, "{v}");
    let d = a.get("/api/v1/destinations").await;
    let remote = d
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == rid.as_str())
        .unwrap();
    assert_eq!(remote["available"], true, "{remote}");

    let (Some(_), Some(_)) = tools else {
        eprintln!("restic or rclone missing; skipping the backups over the link");
        return;
    };
    let src = a.root.join("data");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("big.bin"),
        (0..3_000_000u32)
            .map(|i| (i.wrapping_mul(2654435761u32) >> 13) as u8)
            .collect::<Vec<u8>>(),
    )
    .unwrap();
    let (_, pol) = a
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, job) = a
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "big", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let jid = job["id"].as_str().unwrap().to_string();
    // Through latency: finishes.
    link.set(Mode::Pass(20));
    let j = run_backup(&a, &jid, &rid).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    // A partition in the middle of a backup: it fails with a reason (no
    // hang), and the next one, with the link back, succeeds.
    std::fs::write(src.join("more.bin"), vec![3u8; 2_000_000]).unwrap();
    link.set(Mode::DropAfter(200_000));
    let j = run_backup(&a, &jid, &rid).await;
    let state = j["job"]["state"].as_str().unwrap().to_string();
    eprintln!("cut link: {state}: {}", j["job"]["error"]);
    assert!(
        state == "succeeded" || j["job"]["error"].as_str().is_some_and(|e| !e.is_empty()),
        "either restic's retries got it through or the reason is given: {j}"
    );
    link.set(Mode::Pass(0));
    let j = run_backup(&a, &jid, &rid).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
}

/// A read-only link changes nothing: every action is refused, and the
/// other hub's jobs and destinations are as they were.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_link_changes_nothing() {
    let a = start("site-a").await;
    let b = start("site-b").await;
    let d = b.folder("hdd1").await;
    let (_, pol) = b
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (_, job) = b
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [b.root.join("hdd1")], "policy_id": pol["id"] }),
        )
        .await;
    let jid = job["id"].as_str().unwrap().to_string();
    // Organisation link at the default level: read.
    pair(&a, &b, "site-a", "site-b", "organisation", json!({})).await;
    let pid = a.peer("site-b").await["id"].as_str().unwrap().to_string();
    let before_jobs = b.get("/api/v1/backup-jobs").await;
    let before_runs = b.get("/api/v1/jobs?limit=50").await;
    for action in [
        json!({ "action": "backup_now", "job_id": jid, "destination_id": d }),
        json!({ "action": "verify", "destination_id": d }),
        json!({ "action": "eject", "destination_id": d }),
        json!({ "action": "cancel", "run_id": "x" }),
        json!({ "action": "set_job_enabled", "job_id": jid, "enabled": false }),
        json!({ "action": "delete_job", "job_id": jid }),
        json!({ "action": "retire_disk", "destination_id": d }),
    ] {
        let (s, e) = a
            .post(&format!("/api/v1/peers/{pid}/act"), action.clone())
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{action} must be refused: {e}");
        assert!(e.to_string().contains("only read"), "{e}");
    }
    assert_eq!(b.get("/api/v1/backup-jobs").await, before_jobs);
    assert_eq!(b.get("/api/v1/jobs?limit=50").await, before_runs);
    assert!(
        b.get("/api/v1/peers/approvals")
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    // (It may still store its own backups on b's destinations, in its own
    // folder there: that changes nothing of b's.)
    let inv = a.get(&format!("/api/v1/peers/{pid}/inventory")).await;
    assert_eq!(inv["inventory"]["level"], "read");
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_hubs_keep_each_others_hub_backup() {
    let a = start("site-a").await;
    let b = start("site-b").await;
    let c = start("site-c").await;
    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "organisation",
        json!({ "level": "read" }),
    )
    .await;
    pair(
        &a,
        &c,
        "site-a",
        "site-c",
        "partner",
        json!({ "level": "read" }),
    )
    .await;

    let (s, st) = a.post("/api/v1/hub-backup/run", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{st}");
    let places = st["places"].as_array().unwrap();
    let to_b = places
        .iter()
        .find(|p| p["kind"] == "peer")
        .unwrap_or_else(|| panic!("{st}"));
    assert_eq!(to_b["ok"], true, "{st}");
    assert_eq!(to_b["name"], "site-b");
    assert_eq!(
        places.iter().filter(|p| p["kind"] == "peer").count(),
        1,
        "never to a partner: {st}"
    );

    let kept = b.get("/api/v1/hub-backup").await;
    let r = &kept["received"][0];
    assert_eq!(r["site_name"], "site-a", "{kept}");
    assert!(
        c.get("/api/v1/hub-backup").await["received"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // b's admin can download it (to rebuild site A elsewhere); it is
    // encrypted with site A's recovery code.
    let resp = client()
        .get(format!(
            "{}/api/v1/hub-backup/received/{}",
            b.base,
            r["file"].as_str().unwrap()
        ))
        .bearer_auth(&b.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.bytes().await.unwrap();
    assert!(body.starts_with(b"MBHUB1\n"));
    assert!(
        !body.windows(5).any(|w| w == b"admin"),
        "the catalog is not readable in the file"
    );

    // A third run keeps at most three files per hub there.
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let (s, _) = a.post("/api/v1/hub-backup/run", json!({})).await;
        assert_eq!(s, StatusCode::OK);
    }
    let kept = b.get("/api/v1/hub-backup").await;
    assert_eq!(kept["received"].as_array().unwrap().len(), 3, "{kept}");
    let files = std::fs::read_dir(b.root.join("data/peer-hub-backups"))
        .unwrap()
        .flatten()
        .map(|d| std::fs::read_dir(d.path()).unwrap().count())
        .sum::<usize>();
    assert_eq!(files, 3);
}

/// Storage removed at one hub is no longer offered at a hub linked to it
/// (seen 2026-11-13 between two real hubs: removed storage stayed
/// selectable for new backups at the other site).
#[tokio::test(flavor = "multi_thread")]
async fn removed_storage_is_not_offered_to_a_linked_hub() {
    let a = start("site-a").await;
    let b = start("site-b").await;
    let keep = b.folder("b-keep").await;
    let spare = b.folder("b-spare").await;
    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "organisation",
        json!({ "level": "read" }),
    )
    .await;
    let pid = a.peer("site-b").await["id"].as_str().unwrap().to_string();
    let offered = |all: Value| -> Vec<(String, bool)> {
        let mut v: Vec<_> = all
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["kind"] == "peer")
            .map(|d| {
                (
                    d["name"].as_str().unwrap().to_string(),
                    d["enabled"] == true,
                )
            })
            .collect();
        v.sort();
        v
    };
    let before = offered(a.get("/api/v1/destinations").await);
    assert_eq!(before.len(), 2, "{before:?}");
    assert!(before.iter().all(|(_, on)| *on), "{before:?}");

    let (s, e) = b
        .send(
            reqwest::Method::DELETE,
            &format!("/api/v1/destinations/{spare}"),
            Value::Null,
        )
        .await;
    assert!(s.is_success(), "{e}");
    let (s, e) = a
        .post(&format!("/api/v1/peers/{pid}/refresh"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let after = offered(a.get("/api/v1/destinations").await);
    let on: Vec<_> = after.iter().filter(|(_, on)| *on).collect();
    assert_eq!(on.len(), 1, "only the storage b still has: {after:?}");
    assert!(on[0].0.contains("b-keep"), "{after:?}");
    let _ = keep;
}

/// DOS-04: a partner cannot fill this hub's storage past its quota. The
/// quota is checked against the upload's declared length, so an upload that
/// declares none (a chunked one) is refused instead of counting as 0 bytes.
#[tokio::test(flavor = "multi_thread")]
async fn a_partner_cannot_stream_past_its_quota() {
    let Some(_) = tool("MB_TEST_RCLONE", "/usr/local/bin/rclone") else {
        assert!(
            std::env::var("MB_REQUIRE_CONNECTION_TOOLS").is_err(),
            "rclone is required"
        );
        eprintln!("rclone missing; skipping");
        return;
    };
    let a = start("site-a").await;
    let b = start("site-b").await;
    let hdd1 = b.folder("hdd1").await;
    let quota = 1_000_000u64;
    pair(
        &a,
        &b,
        "site-a",
        "site-b",
        "partner",
        json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": quota }] }),
    )
    .await;
    // Act as site-a with its link secret: give b's record of a a known one.
    let secret = "dos04 test link secret, not a real one";
    let pa = b.peer("site-a").await;
    let db = rusqlite::Connection::open(b.root.join("data/hub.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let n = db
        .execute(
            "UPDATE peers SET token_hash = ?1 WHERE id = ?2",
            rusqlite::params![
                mb_hub::util::sha256(secret.as_bytes()),
                pa["id"].as_str().unwrap()
            ],
        )
        .unwrap();
    assert_eq!(n, 1);
    let repo = format!("{}/api/v1/peer/repo/{hdd1}/dos04/", b.base);
    let peer = |m: reqwest::Method, url: String| {
        client()
            .request(m, url)
            .header("authorization", format!("Peer {secret}"))
    };
    let r = peer(reqwest::Method::POST, format!("{repo}?create=true"))
        .body("")
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "create: {}", r.status());

    // An upload that declares its length, larger than the quota: refused.
    let big = vec![0x5au8; 3 * quota as usize];
    let r = peer(
        reqwest::Method::POST,
        format!("{repo}data/{}", "a".repeat(64)),
    )
    .body(big.clone())
    .send()
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::INSUFFICIENT_STORAGE);

    // The same bytes streamed with no declared length: refused too, and
    // nothing lands on the disk.
    let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
        big.chunks(64 * 1024).map(|c| Ok(c.to_vec())).collect();
    // The hub answers 411 without reading the upload; the client may still
    // be sending and see the connection closed instead.
    match peer(
        reqwest::Method::POST,
        format!("{repo}data/{}", "b".repeat(64)),
    )
    .body(reqwest::Body::wrap_stream(futures_util::stream::iter(
        chunks,
    )))
    .send()
    .await
    {
        Ok(r) => assert_eq!(
            r.status(),
            StatusCode::LENGTH_REQUIRED,
            "a streamed upload must not bypass the quota"
        ),
        Err(e) => assert!(e.is_request(), "{e}"),
    }
    let stored: u64 = walk(&b.root.join("hdd1"));
    assert!(
        stored < quota,
        "{stored} bytes stored past a {quota}-byte quota"
    );

    // Uploads at the same moment, each under the quota on its own: the
    // check and the count are one step, so at most one fits.
    let part = vec![0x5bu8; (quota as usize) * 4 / 5];
    let sends = (0..20).map(|i| {
        peer(
            reqwest::Method::POST,
            format!("{repo}data/{:064x}", 0x1000 + i),
        )
        .body(part.clone())
        .send()
    });
    let codes: Vec<StatusCode> = futures_util::future::join_all(sends)
        .await
        .into_iter()
        .map(|r| r.unwrap().status())
        .collect();
    let ok = codes.iter().filter(|c| c.is_success()).count();
    assert_eq!(ok, 1, "{codes:?}");
    let stored: u64 = walk(&b.root.join("hdd1"));
    assert!(
        stored <= quota,
        "{stored} bytes stored past a {quota}-byte quota by parallel uploads"
    );
}

fn walk(p: &std::path::Path) -> u64 {
    std::fs::read_dir(p).map_or(0, |rd| {
        rd.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                _ => e.metadata().map_or(0, |m| m.len()),
            })
            .sum()
    })
}

/// A hub in front of `b` that, when told to, claims to be a much newer
/// MagpieBox: its inventory says so, and its calls say so in the link
/// header (ADR-013 part D).
struct Newer {
    url: String,
    on: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

async fn newer_in_front_of(base: &str) -> Newer {
    use axum::{body::Bytes, extract::State, http::HeaderMap, routing::any};
    use std::sync::{Arc, atomic::AtomicBool, atomic::Ordering};
    #[derive(Clone)]
    struct S {
        up: String,
        on: Arc<AtomicBool>,
    }
    async fn fwd(
        State(s): State<S>,
        method: axum::http::Method,
        uri: axum::http::Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, Bytes) {
        let on = s.on.load(Ordering::SeqCst);
        let mut rq = client().request(
            reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap(),
            format!("{}{}", s.up, uri),
        );
        for (k, v) in &headers {
            if k != "host" && k != "content-length" {
                rq = rq.header(k.as_str(), v.as_bytes());
            }
        }
        if on {
            rq = rq.header("magpiebox-link", "99 99");
        }
        let r = rq.body(body).send().await.unwrap();
        let status = StatusCode::from_u16(r.status().as_u16()).unwrap();
        let bytes = r.bytes().await.unwrap();
        if on && uri.path().ends_with("/peer/inventory") {
            let mut v: Value = serde_json::from_slice(&bytes).unwrap();
            v["protocol"] = json!(99);
            v["min_protocol"] = json!(99);
            v["version"] = json!("9.0.0");
            // A newer hub may say things this build does not understand.
            v["destinations"] = json!("in a new shape");
            return (status, Bytes::from(v.to_string()));
        }
        (status, bytes)
    }
    let on = Arc::new(AtomicBool::new(false));
    let app = axum::Router::new().fallback(any(fwd)).with_state(S {
        up: base.to_string(),
        on: on.clone(),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await });
    Newer { url, on }
}

/// A hub in front of `b` whose inventory is rewritten as `mode` says:
/// another site's id, too many storages, or an answer far too large.
async fn tamper_in_front_of(base: &str) -> (String, std::sync::Arc<std::sync::Mutex<String>>) {
    use axum::{body::Bytes, extract::State, http::HeaderMap, routing::any};
    use std::sync::{Arc, Mutex};
    #[derive(Clone)]
    struct S {
        up: String,
        mode: Arc<Mutex<String>>,
    }
    async fn fwd(
        State(s): State<S>,
        method: axum::http::Method,
        uri: axum::http::Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, Bytes) {
        let mode = s.mode.lock().unwrap().clone();
        let mut rq = client().request(
            reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap(),
            format!("{}{}", s.up, uri),
        );
        for (k, v) in &headers {
            if k != "host" && k != "content-length" {
                rq = rq.header(k.as_str(), v.as_bytes());
            }
        }
        let r = rq.body(body).send().await.unwrap();
        let status = StatusCode::from_u16(r.status().as_u16()).unwrap();
        let bytes = r.bytes().await.unwrap();
        if !mode.is_empty() && uri.path().ends_with("/peer/inventory") {
            let mut v: Value = serde_json::from_slice(&bytes).unwrap();
            match mode.as_str() {
                "site" => v["site_id"] = json!("01a2acb9-0000-7000-8000-000000000000"),
                "many" => {
                    let one = v["destinations"][0].clone();
                    v["destinations"] = Value::Array(
                        (0..2000)
                            .map(|i| {
                                let mut d = one.clone();
                                d["id"] = json!(format!("{i:08x}-0000-7000-8000-000000000000"));
                                d
                            })
                            .collect(),
                    );
                }
                _ => v["name"] = json!("N".repeat(20 << 20)),
            }
            return (status, Bytes::from(v.to_string()));
        }
        (status, bytes)
    }
    let mode = Arc::new(Mutex::new(String::new()));
    let app = axum::Router::new().fallback(any(fwd)).with_state(S {
        up: base.to_string(),
        mode: mode.clone(),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await });
    (url, mode)
}

/// PEER-04 / F-019: a linked hub's inventory is used only when it names the
/// paired site and stays within what a hub sends; a hostile one is refused
/// at once and changes nothing here.
#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_inventory_is_refused_quickly() {
    let a = start("site-a").await;
    let b = start("site-b").await;
    let hdd1 = b.folder("hdd1").await;
    let (url, mode) = tamper_in_front_of(&b.base).await;
    let pid = pair_via(
        &a,
        &b,
        &url,
        "partner",
        json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 1_000_000_000u64 }] }),
    )
    .await;
    let path = format!("/api/v1/peers/{pid}/refresh");
    a.post(&path, json!({})).await;
    // Which storages exist here, where they point and what they are called.
    let shape = |v: Value| -> Vec<(Value, Value, Value)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|d| (d["id"].clone(), d["location"].clone(), d["name"].clone()))
            .collect()
    };
    let before = shape(a.get("/api/v1/destinations").await);
    for (m, says) in [
        ("site", "names another site"),
        ("many", "lists 2000 storages"),
        ("huge", "too large"),
    ] {
        *mode.lock().unwrap() = m.to_string();
        let t = std::time::Instant::now();
        a.post(&path, json!({})).await;
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "{m}: {:?}",
            t.elapsed()
        );
        let p = a.get(&format!("/api/v1/peers/{pid}/inventory")).await;
        let err = p["peer"]["last_error"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(err.contains(says), "{m}: {p}");
        assert_eq!(shape(a.get("/api/v1/destinations").await), before, "{m}");
    }
    *mode.lock().unwrap() = String::new();
    a.post(&path, json!({})).await;
    let p = a.get(&format!("/api/v1/peers/{pid}/inventory")).await;
    assert!(p["peer"]["last_error"].is_null(), "{p}");
}

async fn peer_destination(a: &Hub) -> Value {
    a.get("/api/v1/destinations")
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "peer")
        .cloned()
        .unwrap()
}

/// One hub is upgraded past what the other understands: the link pauses
/// on its own with one warning and the version shown, the other hub's
/// storage is not used, and everything resumes after the upgrade. Pairing
/// with a hub that does not fit is refused with the reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_pauses_while_versions_do_not_fit() {
    use std::sync::atomic::Ordering;
    let a = start("site-a").await;
    let b = start("site-b").await;
    let hdd1 = b.folder("hdd1").await;
    let newer = newer_in_front_of(&b.base).await;
    let pid = pair_via(
        &a,
        &b,
        &newer.url,
        "partner",
        json!({ "shares": [{ "destination_id": hdd1, "quota_bytes": 1_000_000_000u64 }] }),
    )
    .await;
    let path = format!("/api/v1/peers/{pid}/refresh");
    let (_, v) = a.post(&path, json!({})).await;
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"), "{v}");
    assert!(v["paused"].is_null(), "{v}");
    // b shows a's version too.
    let bp = b.peer("site-a").await["id"].as_str().unwrap().to_string();
    let (_, w) = b
        .post(&format!("/api/v1/peers/{bp}/refresh"), json!({}))
        .await;
    assert_eq!(w["version"], env!("CARGO_PKG_VERSION"), "{w}");
    assert_eq!(peer_destination(&a).await["available"], true);

    // b "is upgraded" past a: paused, with the reason, once.
    newer.on.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        let (_, v) = a.post(&path, json!({})).await;
        assert_eq!(v["version"], "9.0.0", "{v}");
        let why = v["paused"].as_str().unwrap_or_default();
        assert!(why.contains("upgrade this hub"), "{v}");
        assert_eq!(v["stale"], false, "it answers; it is not unreachable: {v}");
    }
    let d = peer_destination(&a).await;
    assert_eq!(d["available"], false, "{d}");
    assert!(
        d["health_detail"]
            .as_str()
            .unwrap_or_default()
            .starts_with("paused:"),
        "{d}"
    );
    let events = a.get("/api/v1/events?limit=100").await;
    let count = |t: &str| {
        events
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["type"] == t)
            .count()
    };
    assert_eq!(count("peer.paused"), 1, "{events}");
    // The cached view keeps what was known, with the new version.
    let c = a.get(&format!("/api/v1/peers/{pid}/inventory")).await;
    assert_eq!(c["inventory"]["version"], "9.0.0", "{c}");
    assert!(c["peer"]["paused"].is_string(), "{c}");

    // A hub that does not fit learns nothing before its secret is
    // checked: without one it is a plain 401 (with one, 409 and the
    // reason; see the unit test of the header).
    let r = client()
        .post(format!("{}/api/v1/peer/plug-request", a.base))
        .header("authorization", "Peer not-a-secret")
        .header("magpiebox-link", "99 99")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // After the upgrade: resumes by itself, one event, storage usable.
    newer.on.store(false, Ordering::SeqCst);
    let (_, v) = a.post(&path, json!({})).await;
    assert!(v["paused"].is_null(), "{v}");
    assert_eq!(peer_destination(&a).await["available"], true);
    let events = a.get("/api/v1/events?limit=100").await;
    let resumed = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "peer.resumed")
        .count();
    assert_eq!(resumed, 1, "{events}");

    // Pairing with a hub that does not fit is refused, with the reason.
    let r = client()
        .post(format!("{}/api/v1/peer/hello", b.base))
        .json(&json!({
            "site_id": "aaaaaaaa-0000-0000-0000-000000000001", "name": "future",
            "url": "http://127.0.0.1:9", "kind": "partner", "nonce": "n",
            "pin": null, "time": "2026-11-16T00:00:00Z", "version": "9.0.0",
            "protocol": 99, "min_protocol": 99
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let m: Value = r.json().await.unwrap();
    assert!(
        m["message"]
            .as_str()
            .unwrap_or_default()
            .contains("cannot be linked"),
        "{m}"
    );
}
