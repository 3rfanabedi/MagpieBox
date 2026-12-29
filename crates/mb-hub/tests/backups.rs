//! Backup engine end to end: real restic, fake disks backed by real
//! directories. Covers the plan's Phase 3 acceptance on CI: back up, re-plug,
//! back up again (only changes), retention + prune with space reclaimed,
//! verification at plug-in, a corrupted pack → verify fails → quarantine,
//! the catalog matching `restic snapshots`, restore, and permissions.
//!
//! Needs restic (see `crates/mb-restic/tests/real.rs`): `MB_TEST_RESTIC`,
//! else `/usr/bin/restic`; skipped without one unless `MB_REQUIRE_RESTIC=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_disk::fake::{FakeDisks, blank_usb_disk, healthy_smart};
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
const SIZE: u64 = 4_000_787_030_016;

fn restic_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MB_TEST_RESTIC") {
        return Some(p.into());
    }
    let sys = PathBuf::from("/usr/bin/restic");
    if sys.exists() {
        return Some(sys);
    }
    assert!(
        std::env::var("MB_REQUIRE_RESTIC").is_err(),
        "MB_REQUIRE_RESTIC is set but no restic binary was found"
    );
    None
}

struct Hub {
    base: String,
    token: String,
    fake: FakeDisks,
    root: PathBuf,
    stop: oneshot::Sender<()>,
    handle: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

async fn start(restic: PathBuf) -> Hub {
    start_with(restic, |_| {}).await
}

async fn start_with(restic: PathBuf, tune: impl FnOnce(&mut Config)) -> Hub {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("info")
        .try_init();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let mut cfg = Config::default();
    // Tests never call GitHub for releases (ADR-013 B).
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.storage.data_dir = root.join("data");
    cfg.agents.listen = "127.0.0.1:0".parse().unwrap();
    cfg.connections.run_dir = root.join("run");
    cfg.server.tls = TlsMode::Off;
    cfg.disks.mount_root = root.join("mnt");
    cfg.backup.restic = restic;
    tune(&mut cfg);
    let fake = FakeDisks::with_data_root(root.join("disks"));
    let hub = app::build_with_backend(
        cfg,
        KdfParams::INSECURE_TEST,
        mb_disk::Backend::Fake(fake.clone()),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (stop, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        app::run_on(hub, listener, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    let token_file = std::fs::read_to_string(root.join("data/setup-token")).unwrap();
    let c = Client::builder().redirect(Policy::none()).build().unwrap();
    let r = c
        .post(format!("{base}/setup"))
        .form(&[
            ("token", token_file.trim()),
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
    let token = login(&base, "admin", PASSWORD).await;
    let hub = Hub {
        base,
        token,
        fake,
        root,
        stop,
        handle,
        _dir: dir,
    };
    // restic is detected in the background; under load that takes a while.
    for _ in 0..200 {
        if hub.get("/api/v1/backup/status").await["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let status = hub.get("/api/v1/backup/status").await;
    assert_eq!(status["available"], true, "{status}");
    hub
}

async fn login(base: &str, user: &str, pw: &str) -> String {
    Client::new()
        .post(format!("{base}/api/v1/auth/token"))
        .json(&json!({ "username": user, "password": pw, "name": "t" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

impl Hub {
    async fn get(&self, path: &str) -> Value {
        Client::new()
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn send(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let r = Client::new()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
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
        self.send(&self.token, reqwest::Method::POST, path, body)
            .await
    }
    async fn wait_device(&self, pred: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let devs = self.get("/api/v1/devices").await;
            if let Some(d) = devs.as_array().unwrap().iter().find(|d| pred(d)) {
                return d.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "device never matched; devices = {}",
            self.get("/api/v1/devices").await
        );
    }
    async fn wait_gone(&self, name: &str) {
        for _ in 0..200 {
            let devs = self.get("/api/v1/devices").await;
            if !devs
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["device"]["name"] == name)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("device {name} never disappeared");
    }
    /// Wait for a job to reach a final state.
    async fn wait_job(&self, id: &str) -> Value {
        for _ in 0..1200 {
            let j = self.get(&format!("/api/v1/jobs/{id}")).await;
            let st = j["job"]["state"].as_str().unwrap_or_default().to_string();
            if ["succeeded", "partial", "failed", "cancelled"].contains(&st.as_str()) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "job {id} never finished: {}",
            self.get(&format!("/api/v1/jobs/{id}")).await
        );
    }
    /// The newest job of a kind on a disk (maintenance starts by itself).
    async fn wait_job_of(&self, kind: &str, destination_id: &str, after: usize) -> Value {
        for _ in 0..400 {
            let jobs = self
                .get(&format!("/api/v1/jobs?destination_id={destination_id}"))
                .await;
            let of: Vec<&Value> = jobs
                .as_array()
                .unwrap()
                .iter()
                .filter(|j| j["kind"] == kind)
                .collect();
            if of.len() > after {
                return self.wait_job(of[0]["id"].as_str().unwrap()).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no new {kind} job on {destination_id}");
    }
    async fn events(&self) -> Vec<String> {
        self.get("/api/v1/events?limit=1000")
            .await
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["type"].as_str().unwrap().to_string())
            .collect()
    }
    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.handle.await;
    }
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Register a blank fake disk as MBX-0n; returns its id.
async fn register(hub: &Hub, dev: &str, serial: &str) -> String {
    hub.fake
        .plug(blank_usb_disk(dev, serial, SIZE), healthy_smart(serial));
    let d = hub
        .wait_device(|d| d["device"]["name"] == dev && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.quick_scan(&id).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{id}/approve-format"),
            json!({ "serial": serial, "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == dev && d["status"] == "ready")
        .await;
    id
}

async fn eject_and_replug(hub: &Hub, dev: &str, destination_id: &str) {
    let (s, b) = hub
        .post(&format!("/api/v1/disks/{destination_id}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
    let detached = hub.fake.unplug(dev).unwrap();
    hub.wait_gone(dev).await;
    hub.fake.replug(detached);
}

/// Replug a disk after changing what SMART reports; returns the disk row.
async fn replug_with(
    hub: &Hub,
    dev: &str,
    id: &str,
    f: impl FnOnce(&mut mb_disk::smart::SmartReport),
) -> Value {
    let (s, b) = hub
        .post(&format!("/api/v1/disks/{id}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
    let mut detached = hub.fake.unplug(dev).unwrap();
    hub.wait_gone(dev).await;
    detached.set_smart(f);
    hub.fake.replug(detached);
    hub.wait_device(|d| d["device"]["name"] == dev && d["status"] == "ready")
        .await;
    hub.get(&format!("/api/v1/disks/{id}")).await["disk"].clone()
}

#[tokio::test]
async fn accepted_smart_counts_warn_only_when_they_grow() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let id = register(&hub, "sdb", "WD-SMART01").await;
    let accept = format!("/api/v1/disks/{id}/smart-accept");

    // A healthy disk has nothing to accept.
    let (s, _) = hub.post(&accept, json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // One pending sector: a warning, then accepted.
    let d = replug_with(&hub, "sdb", &id, |r| r.pending_sectors = Some(1)).await;
    assert_eq!(d["health"], "warning", "{d}");
    assert_eq!(d["health_detail"], "1 sectors pending reallocation");
    let (s, b) = hub.post(&accept, json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["health"], "ok", "{b}");
    assert_eq!(b["smart_accepted"]["pending_sectors"], 1, "{b}");

    // The same count at the next plug-in: still fine.
    let d = replug_with(&hub, "sdb", &id, |_| {}).await;
    assert_eq!(d["health"], "ok", "{d}");

    // The drive remapped it: pending back to 0 (what is accepted follows
    // it down), one reallocated sector is new and warns.
    let d = replug_with(&hub, "sdb", &id, |r| {
        r.pending_sectors = Some(0);
        r.reallocated_sectors = Some(1);
    })
    .await;
    assert_eq!(d["health"], "warning", "{d}");
    assert_eq!(d["health_detail"], "1 reallocated sectors");
    assert!(d["smart_accepted"].is_null(), "{d}");
    let (s, b) = hub.post(&accept, json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");

    // Growth warns again, naming what was accepted.
    let d = replug_with(&hub, "sdb", &id, |r| r.reallocated_sectors = Some(4)).await;
    assert_eq!(d["health"], "warning", "{d}");
    assert_eq!(d["health_detail"], "4 reallocated sectors (1 accepted)");

    // Stop accepting: back to warning on every count; audited.
    let (s, b) = hub
        .send(&hub.token, reqwest::Method::DELETE, &accept, json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["smart_accepted"].is_null(), "{b}");
    assert_eq!(b["health_detail"], "4 reallocated sectors");
    let audit = hub.get("/api/v1/audit?limit=50").await.to_string();
    assert!(audit.contains("disk.smart_accepted"), "{audit}");
    assert!(audit.contains("disk.smart_accept_cleared"), "{audit}");
}

/// Wait until no disk tool runs on `disk`; the disk's newest check result.
async fn wait_check(hub: &Hub, disk: &str) -> Value {
    for _ in 0..600 {
        let v = hub.get(&format!("/api/v1/disks/{disk}/checks")).await;
        if v["running"].is_null() {
            return v["history"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["kind"] == "check_finished")
                .cloned()
                .unwrap_or(Value::Null);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the check on {disk} never ended");
}

async fn wait_ready(hub: &Hub, dev: &str) {
    hub.wait_device(|d| d["device"]["name"] == dev && d["status"] == "ready")
        .await;
}

#[tokio::test]
async fn disk_tools_scan_check_repair_self_test_and_erase() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "WD-TOOLS01").await;
    let other = register(&hub, "sdc", "WD-TOOLS02").await;
    let checks = format!("/api/v1/disks/{disk}/checks");

    // Surface scan: the disk is not available meanwhile and cannot be
    // ejected; it finds the unreadable sectors; SMART is read again.
    hub.fake.set_bad_sectors("sdb", &[7, 8], &[]);
    let (s, v) = hub.post(&checks, json!({ "tool": "surface_scan" })).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["running"]["name"], "surface scan", "{v}");
    let dests = hub.get("/api/v1/destinations").await;
    let d = dests
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == disk.as_str())
        .unwrap()
        .clone();
    assert_eq!(d["available"], false, "{d}");
    assert_eq!(d["checking"], "surface scan", "{d}");
    let (s, _) = hub
        .post(&format!("/api/v1/disks/{disk}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "no eject while a check runs");
    let (s, _) = hub.post(&checks, json!({ "tool": "surface_scan" })).await;
    assert_eq!(s, StatusCode::CONFLICT, "one check at a time");
    let r = wait_check(&hub, &disk).await;
    assert_eq!(r["json"]["state"], "found_problems", "{r}");
    assert_eq!(r["json"]["bad_count"], 2, "{r}");
    let d = hub.get(&format!("/api/v1/disks/{disk}")).await;
    assert_eq!(d["disk"]["health"], "warning", "{d}");

    // Filesystem check, then repair (typed confirmation); the disk is
    // unmounted meanwhile and identified again afterwards.
    hub.fake.set_fs_errors("sdb", true);
    let (s, v) = hub
        .post(&checks, json!({ "tool": "filesystem_check" }))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(!hub.fake.is_mounted("sdb"), "unmounted for the check");
    let r = wait_check(&hub, &disk).await;
    assert_eq!(r["json"]["state"], "found_problems", "{r}");
    wait_ready(&hub, "sdb").await;
    let (s, _) = hub
        .post(
            &checks,
            json!({ "tool": "filesystem_check", "repair": true }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "repair needs its confirmation");
    let (s, v) = hub
        .post(
            &checks,
            json!({ "tool": "filesystem_check", "repair": true, "confirm": "repair" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = wait_check(&hub, &disk).await;
    assert_eq!(r["json"]["state"], "repaired", "{r}");
    wait_ready(&hub, "sdb").await;

    // The drive's own self-test.
    let (s, v) = hub
        .post(&checks, json!({ "tool": "self_test", "long": true }))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let v = hub.get(&format!("{checks}?smart=true")).await;
    assert_eq!(v["self_test"]["last"]["kind"], "Extended offline", "{v}");
    assert_eq!(v["self_test"]["last"]["passed"], false, "{v}");

    // A backup on the disk only: the erase test is refused.
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"tools").unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_last": 3 }))
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "toolsjob", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap().to_string();
    let backup = async |dest: &str| {
        let (s, j) = hub
            .post(
                &format!("/api/v1/backup-jobs/{sid}/backup"),
                json!({ "destination_id": dest }),
            )
            .await;
        assert!(s.is_success(), "{j}");
        let done = hub.wait_job(j["id"].as_str().unwrap()).await;
        assert_eq!(done["job"]["state"], "succeeded", "{done}");
    };
    backup(&disk).await;
    let erase = json!({ "tool": "erase_test", "confirm": "erase MBX-01" });
    let (s, b) = hub.post(&checks, erase.clone()).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(b.to_string().contains("toolsjob"), "{b}");
    let v = hub.get(&checks).await;
    assert_eq!(v["only_copy"][0], "toolsjob", "{v}");

    // A newer copy elsewhere: allowed, with the right words only.
    backup(&other).await;
    let (s, _) = hub
        .post(&checks, json!({ "tool": "erase_test", "confirm": "erase" }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = hub.post(&checks, erase).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = wait_check(&hub, &disk).await;
    assert_eq!(r["json"]["state"], "passed", "{r}");
    assert!(r["json"]["reformat_error"].is_null(), "{r}");
    wait_ready(&hub, "sdb").await;
    // Same name, empty, its old backups gone from the catalog; the pending
    // sectors were rewritten (the drive reallocated them).
    let d = hub.get(&format!("/api/v1/disks/{disk}")).await;
    assert_eq!(d["disk"]["name"], "MBX-01", "{d}");
    assert_eq!(d["disk"]["health_detail"], "2 reallocated sectors", "{d}");
    let snaps = hub
        .get(&format!("/api/v1/snapshots?destination_id={disk}"))
        .await;
    assert!(
        snaps
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["destination_id"] != disk.as_str()),
        "{snaps}"
    );
    // And it takes backups again (a new repository).
    backup(&disk).await;
    let audit = hub.get("/api/v1/audit?limit=100").await.to_string();
    for a in [
        "disk.check_started",
        "disk.check_finished",
        "disk.self_test_started",
    ] {
        assert!(audit.contains(a), "{a}: {audit}");
    }
}

/// restic behind a script that, for `backup`, first prints progress lines
/// slowly (counting, then reading with a dip), so a test can watch a
/// running backup and stop it.
fn slow_restic(dir: &std::path::Path, restic: &std::path::Path) -> PathBuf {
    let path = dir.join("slow-restic");
    let line = |pct: f64, eta: Option<u64>, done: u64, total: u64| {
        let eta = eta
            .map(|e| format!(r#","seconds_remaining":{e}"#))
            .unwrap_or_default();
        format!(
            r#"{{"message_type":"status","seconds_elapsed":{done}{eta},"percent_done":{pct},"total_files":{total},"files_done":{done},"total_bytes":{tb},"bytes_done":{bd},"current_files":["/data/photos/file-{done}.jpg"]}}"#,
            tb = total * 1_000_000,
            bd = done * 1_000_000,
        )
    };
    let mut lines = vec![
        line(0.9, None, 9, 10), // counting: restic's total is still growing
        line(0.95, None, 10, 11),
    ];
    for (i, pct) in [0.2, 0.4, 0.3, 0.5, 0.6, 0.7].iter().enumerate() {
        let done = 20 + i as u64 * 4;
        lines.push(line(*pct, Some(60), done, 100));
    }
    let mut body = String::from("#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = backup ]; then\n");
    for _ in 0..8 {
        for l in &lines {
            body.push_str(&format!("echo '{l}'\nsleep 0.4\n"));
        }
    }
    body.push_str(&format!("fi; done\nexec '{}' \"$@\"\n", restic.display()));
    std::fs::write(&path, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn a_running_backup_shows_what_it_does_and_stops_when_asked() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let tools = tempfile::tempdir().unwrap();
    let hub = start(slow_restic(tools.path(), &restic)).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "WD-LIVE01").await;
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"live").unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_last": 3 }))
        .await;
    let (s, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "live", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{source}");
    let (s, job) = hub
        .post(
            &format!(
                "/api/v1/backup-jobs/{}/backup",
                source["id"].as_str().unwrap()
            ),
            json!({ "destination_id": disk }),
        )
        .await;
    assert!(s.is_success(), "{job}");
    let id = job["id"].as_str().unwrap().to_string();

    // Watch it: while counting there is no percentage; then the bar only
    // goes up, with a speed, a time left and the file being read.
    let (mut saw_counting, mut saw_reading, mut shown) = (false, false, 0.0_f64);
    for _ in 0..400 {
        let v = hub.get(&format!("/api/v1/jobs/{id}")).await;
        let l = &v["live"];
        if l["reading"] == true {
            assert_eq!(l["phase"], "Backing up", "{l}");
            assert!(
                l["current_files"][0]
                    .as_str()
                    .unwrap()
                    .starts_with("/data/photos/"),
                "{l}"
            );
            if l["counting"] == true {
                saw_counting = true;
                assert!(l["percent"].is_null(), "no percentage while counting: {l}");
            } else {
                saw_reading = true;
                let p = l["percent"].as_f64().unwrap();
                assert!(p >= shown, "the bar went back from {shown} to {p}: {l}");
                shown = p;
                assert!(l["bytes_per_second"].as_u64().unwrap() > 0, "{l}");
                assert!(l["seconds_remaining"].is_u64(), "{l}");
                if shown >= 0.5 {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_counting && saw_reading && shown >= 0.5,
        "counting {saw_counting}, reading {saw_reading}, shown {shown}"
    );

    // Stop: the job says it is stopping (not stopped) until restic is gone.
    let (s, b) = hub
        .post(&format!("/api/v1/jobs/{id}/cancel"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let v = hub.get(&format!("/api/v1/jobs/{id}")).await;
    if v["job"]["state"] == "running" {
        assert_eq!(v["live"]["stopping"], true, "{v}");
    }
    let done = hub.wait_job(&id).await;
    assert_eq!(done["job"]["state"], "cancelled", "{done}");
    assert!(done["live"].is_null(), "{done}");
    assert!(
        done["log"].to_string().contains("stop asked for by admin"),
        "{done}"
    );
}

#[tokio::test]
async fn backup_verify_prune_restore_and_quarantine() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;

    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "WD-BACKUP01").await;

    // Test data: one big file, one small one, one excluded.
    let src = hub.root.join("src");
    std::fs::create_dir_all(src.join("docs")).unwrap();
    std::fs::write(src.join("docs/big.bin"), noise(3_000_000, 1)).unwrap();
    std::fs::write(src.join("docs/note.txt"), b"version 1").unwrap();
    std::fs::write(src.join("cache.tmp"), b"skip me").unwrap();

    // A source needs a policy; guards low enough to expire in a test.
    let (s, _) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": "nope" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "unknown policy");
    let (s, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "test", "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{pol}");
    let (s, b) = hub
        .post("/api/v1/policies", json!({ "name": "nothing" }))
        .await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "a policy must keep something: {b}"
    );
    let (s, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src, hub.root.join("missing")], "excludes": ["*.tmp"], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{source}");
    let sid = source["id"].as_str().unwrap().to_string();

    // Permissions: an operator may back up, not change sources or restore.
    let (s, _) = hub
        .post(
            "/api/v1/users",
            json!({ "username": "operator", "password": "operator password 1", "role": "operator" }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let op = login(&hub.base, "operator", "operator password 1").await;
    let (s, _) = hub
        .send(
            &op,
            reqwest::Method::POST,
            "/api/v1/policies",
            json!({ "name": "x", "keep_last": 1 }),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // 1. First backup (by the operator): partial, because one path is missing.
    let (s, job) = hub
        .send(
            &op,
            reqwest::Method::POST,
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let j1 = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j1["job"]["state"], "partial", "{j1}");
    assert_eq!(
        j1["job"]["result"]["missing_paths"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let first_added = j1["job"]["result"]["summary"]["data_added"]
        .as_u64()
        .unwrap();
    assert!(first_added > 2_000_000, "big file stored: {first_added}");
    assert!(j1["job"]["restic_version"].as_str().is_some());
    assert!(
        !hub.fake.log().last().unwrap().contains("rw"),
        "left read-only: {:?}",
        hub.fake.log()
    );

    // Fix the source; the catalog file on the disk lists the repository.
    let (s, b) = hub
        .send(
            &hub.token,
            reqwest::Method::PUT,
            &format!("/api/v1/backup-jobs/{sid}"),
            json!({ "name": "docs", "paths": [src], "excludes": ["*.tmp"], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let cat: Value =
        serde_json::from_slice(&hub.fake.file("sdb", "mb-catalog.json").unwrap()).unwrap();
    assert_eq!(cat["repositories"][0]["source_id"], sid.as_str());
    assert_eq!(
        cat["repositories"][0]["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // The backup indexed the file names; forget that, as for a copy made
    // before the index existed (Phase 8): the plug-in indexes it again.
    let (_, found) = hub
        .send(
            &hub.token,
            reqwest::Method::GET,
            "/api/v1/search?q=note.txt",
            Value::Null,
        )
        .await;
    assert_eq!(found[0]["hits"].as_array().unwrap().len(), 1, "{found}");
    {
        let db = rusqlite::Connection::open(hub.root.join("data/hub.db")).unwrap();
        db.execute_batch(
            "DELETE FROM file_versions; DELETE FROM file_names; DELETE FROM file_index_runs;",
        )
        .unwrap();
    }

    // 2. Unplug, re-plug: recognised, verified (subset 1/12) automatically.
    eject_and_replug(&hub, "sdb", &disk).await;
    let m1 = hub.wait_job_of("maintenance", &disk, 0).await;
    assert_eq!(m1["job"]["state"], "succeeded", "{m1}");
    assert_eq!(m1["job"]["result"]["subsets"][0], "1/12");
    assert!(
        m1["log"].to_string().contains("names indexed for search"),
        "{m1}"
    );
    // Searchable again, and it says the disk can be read now.
    let (_, found) = hub
        .send(
            &hub.token,
            reqwest::Method::GET,
            "/api/v1/search?q=note.txt",
            Value::Null,
        )
        .await;
    let copy = &found[0]["hits"][0]["versions"][0]["copies"][0];
    assert_eq!(copy["destination_id"], disk.as_str(), "{found}");
    assert_eq!(copy["available"], true, "{found}");

    // 3. Back up again: only the change is uploaded; keep_last 1 expires and
    //    prunes the first snapshot in the same job, freeing space.
    std::fs::write(src.join("docs/note.txt"), b"version 2").unwrap();
    let (_, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    let j2 = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j2["job"]["state"], "succeeded", "{j2}");
    let r2 = &j2["job"]["result"];
    assert!(
        r2["summary"]["data_added"].as_u64().unwrap() < first_added / 10,
        "{r2}"
    );
    assert_eq!(r2["summary"]["files_changed"], 1);
    assert_eq!(r2["pruned"], 1, "{r2}");
    assert!(hub.events().await.contains(&"retention.pruned".to_string()));

    // Catalog matches restic: one present snapshot, the other forgotten.
    let snaps = hub
        .get(&format!("/api/v1/snapshots?source_id={sid}&all=true"))
        .await;
    let snaps = snaps.as_array().unwrap();
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps.iter().filter(|s| s["status"] == "present").count(), 1);
    assert_eq!(
        snaps.iter().filter(|s| s["status"] == "forgotten").count(),
        1
    );
    let latest = snaps
        .iter()
        .find(|s| s["status"] == "present")
        .unwrap()
        .clone();

    // 4. Restore into a new directory; existing files are never overwritten.
    let repo_id = latest["repo_id"].as_str().unwrap();
    let snap_id = latest["id"].as_str().unwrap();
    let url = format!("/api/v1/repositories/{repo_id}/snapshots/{snap_id}/restore");
    let (s, _) = hub
        .send(
            &op,
            reqwest::Method::POST,
            &url,
            json!({ "target": hub.root.join("r") }),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "operators cannot restore");
    let (s, b) = hub.post(&url, json!({ "target": src })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "non-empty target refused: {b}");
    let (s, b) = hub
        .post(&url, json!({ "target": hub.root.join("mnt/x") }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "never into the disks: {b}");
    let target = hub.root.join("restored");
    let (s, job) = hub.post(&url, json!({ "target": target })).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let jr = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(jr["job"]["state"], "succeeded", "{jr}");
    let inner = target.join(src.strip_prefix("/").unwrap());
    assert_eq!(
        std::fs::read(inner.join("docs/note.txt")).unwrap(),
        b"version 2"
    );
    assert_eq!(
        std::fs::read(inner.join("docs/big.bin")).unwrap(),
        noise(3_000_000, 1)
    );
    assert!(!inner.join("cache.tmp").exists(), "excluded");

    // 5. Damage a data pack, then re-plug: the rotating verification reaches
    //    the damaged pack's subset → verify.failed → disk quarantined.
    let content = hub.fake.content_dir("sdb").unwrap();
    let repo_dir = content.join(format!("magpiebox/repos/{sid}"));
    let mut packs = walk(&repo_dir.join("data"));
    packs.sort_by_key(|p| std::fs::metadata(p).unwrap().len());
    let pack = packs.last().unwrap().clone();
    let mut bytes = std::fs::read(&pack).unwrap();
    let mid = bytes.len() / 2;
    for b in &mut bytes[mid..mid + 32] {
        *b ^= 0xff;
    }
    // restic writes packs read-only; CI does not run as root.
    std::fs::set_permissions(&pack, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    std::fs::write(&pack, &bytes).unwrap();
    // restic assigns a pack to subset (first ID byte % 12) + 1. Make that
    // the next subset, so the test does not depend on the pack's ID.
    let first = u8::from_str_radix(&pack.file_name().unwrap().to_str().unwrap()[..2], 16).unwrap();
    let bucket = u32::from(first) % 12 + 1;
    let last = if bucket == 1 { 12 } else { bucket - 1 };
    let (s, _) = hub
        .post(&format!("/api/v1/disks/{disk}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let detached = hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    {
        // While the disk is unplugged, so the plug-in job sees it.
        let db = rusqlite::Connection::open(hub.root.join("data/hub.db")).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db.execute("UPDATE repositories SET last_verify_subset = ?1", [last])
            .unwrap();
    }
    hub.fake.replug(detached);
    let m2 = hub.wait_job_of("maintenance", &disk, 1).await;
    assert_eq!(
        m2["job"]["state"], "failed",
        "subset {bucket}/12 must find the damage: {m2}"
    );
    assert!(hub.events().await.contains(&"verify.failed".to_string()));
    let d = hub.get(&format!("/api/v1/disks/{disk}")).await;
    assert_eq!(d["disk"]["state"], "quarantine", "{d}");
    let (s, _) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "no backups to a quarantined disk");

    hub.stop().await;
}

#[tokio::test]
async fn backups_need_an_unlocked_vault_and_a_ready_disk() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let src = hub.root.join("s");
    std::fs::create_dir_all(&src).unwrap();
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "s", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap();

    // Unknown destination.
    let (s, _) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": "nope" }),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let disk = register(&hub, "sdc", "WD-BACKUP02").await;
    // Registered but not plugged in.
    let (s, _) = hub
        .post(&format!("/api/v1/disks/{disk}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let detached = hub.fake.unplug("sdc").unwrap();
    hub.wait_gone("sdc").await;
    let (s, _) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "not plugged in");
    hub.fake.replug(detached);
    hub.wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "ready")
        .await;
    hub.post("/api/v1/vault/lock", json!({})).await;
    let (s, _) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "vault locked");
    let (s, _) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "t", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::SERVICE_UNAVAILABLE,
        "new sources need the vault for their password"
    );
    hub.post("/api/v1/vault/unlock", json!({ "passphrase": PASSPHRASE }))
        .await;

    // Sources with backups cannot be deleted, policies in use neither.
    let (_, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    let (s, _) = hub
        .send(
            &hub.token,
            reqwest::Method::DELETE,
            &format!("/api/v1/backup-jobs/{sid}"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = hub
        .send(
            &hub.token,
            reqwest::Method::DELETE,
            &format!("/api/v1/policies/{}", pol["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    hub.stop().await;
}

#[tokio::test]
async fn online_local_path_destination() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    let target = hub.root.join("nas");
    // Refusals: missing directory, overlapping the hub's own directories.
    let (s, _) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": target }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "directory must exist");
    std::fs::create_dir_all(&target).unwrap();
    let (s, _) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "x", "path": hub.root.join("data/sub") }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "never inside the hub's data");
    let (s, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": target }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{dest}");
    let did = dest["id"].as_str().unwrap().to_string();
    let list = hub.get("/api/v1/destinations").await;
    assert_eq!(list[0]["class"], "online");
    assert_eq!(list[0]["available"], true);

    let src = hub.root.join("s");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.bin"), noise(500_000, 7)).unwrap();
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "s", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap();

    let (s, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": did }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    assert!(
        target
            .join(format!("magpiebox/repos/{sid}/config"))
            .exists()
    );
    let cat: Value =
        serde_json::from_slice(&std::fs::read(target.join("mb-catalog.json")).unwrap()).unwrap();
    assert_eq!(cat["repositories"].as_array().unwrap().len(), 1);

    // Second run prunes the first (keep last 1); then "Verify now".
    std::fs::write(src.join("g.txt"), b"more").unwrap();
    let (_, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": did }),
        )
        .await;
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["result"]["pruned"], 1, "{j}");
    let (s, job) = hub
        .post(&format!("/api/v1/destinations/{did}/verify"), json!({}))
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let v = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(v["job"]["state"], "succeeded", "{v}");
    // Each backup to an online destination already read subsets 1 and 2
    // back (decision 2026-10-25), so "Verify now" continues with 3.
    assert_eq!(j["job"]["result"]["verified_subset"], "2/12", "{j}");
    assert_eq!(v["job"]["result"]["subsets"][0], "3/12");

    // Restore from the online destination.
    let snaps = hub.get(&format!("/api/v1/snapshots?source_id={sid}")).await;
    let snap = &snaps[0];
    let out = hub.root.join("restored");
    let (s, job) = hub
        .post(
            &format!(
                "/api/v1/repositories/{}/snapshots/{}/restore",
                snap["repo_id"].as_str().unwrap(),
                snap["id"].as_str().unwrap()
            ),
            json!({ "target": out }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(
        hub.wait_job(job["id"].as_str().unwrap()).await["job"]["state"],
        "succeeded"
    );
    assert_eq!(
        std::fs::read(out.join(src.strip_prefix("/").unwrap()).join("g.txt")).unwrap(),
        b"more"
    );

    // Inside the snapshot: one folder, a search by name, and a restore of
    // one file only.
    let (repo_id, snap_id) = (
        snap["repo_id"].as_str().unwrap(),
        snap["id"].as_str().unwrap(),
    );
    let l = hub
        .get(&format!(
            "/api/v1/repositories/{repo_id}/snapshots/{snap_id}/files?path={}",
            src.display()
        ))
        .await;
    let names: Vec<_> = l["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["f.bin", "g.txt"], "{l}");
    assert_eq!(l["entries"][0]["size"], 500_000);
    let (s, _) = hub
        .send(
            &hub.token,
            reqwest::Method::GET,
            &format!("/api/v1/repositories/{repo_id}/snapshots/{snap_id}/files?path=/x/../etc"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let f = hub
        .get(&format!("/api/v1/repositories/{repo_id}/find?q=G.TX"))
        .await;
    assert_eq!(f["matches"].as_array().unwrap().len(), 1, "{f}");
    assert_eq!(
        f["matches"][0]["path"],
        src.join("g.txt").display().to_string()
    );
    assert_eq!(f["matches"][0]["snapshot_id"], snap_id);
    let one = hub.root.join("restored-one");
    let (s, job) = hub
        .post(
            &format!("/api/v1/repositories/{repo_id}/snapshots/{snap_id}/restore"),
            json!({ "target": one, "include": [src.join("g.txt")] }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    assert_eq!(job["include"][0], src.join("g.txt").display().to_string());
    assert_eq!(
        hub.wait_job(job["id"].as_str().unwrap()).await["job"]["state"],
        "succeeded"
    );
    let inner = one.join(src.strip_prefix("/").unwrap());
    assert_eq!(std::fs::read(inner.join("g.txt")).unwrap(), b"more");
    assert!(!inner.join("f.bin").exists(), "only the chosen file");

    // The Recovery Kit: refused without two-factor and with a wrong code;
    // with the right one it holds a password that opens the repository.
    let (s, e) = hub
        .post(
            "/api/v1/recovery-kit",
            json!({ "password": PASSWORD, "code": "000000" }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "needs two-factor first: {e}");
    let (_, t) = hub.post("/api/v1/account/totp/start", json!({})).await;
    let secret = data_encoding::BASE32_NOPAD
        .decode(t["secret"].as_str().unwrap().as_bytes())
        .unwrap();
    let now = u64::try_from(mb_hub::util::now().unix_timestamp()).unwrap();
    let (s, e) = hub
        .post(
            "/api/v1/account/totp/confirm",
            json!({ "sealed": t["sealed"], "code": mb_hub::totp::code_at(&secret, now) }),
        )
        .await;
    assert!(s.is_success(), "{e}");
    let next = mb_hub::totp::code_at(&secret, now + 30);
    let (s, _) = hub
        .post(
            "/api/v1/recovery-kit",
            json!({ "password": "wrong password!!", "code": next }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, kit) = hub
        .post(
            "/api/v1/recovery-kit",
            json!({ "password": PASSWORD, "code": next }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{kit}");
    // The kit says where the hub's own backup is: online storage too.
    let places = kit["hub_backup"]["places"].to_string();
    assert!(
        places.contains(&target.display().to_string()),
        "the storage is among the hub backup's places: {places}"
    );
    let job = &kit["jobs"][0];
    assert_eq!(job["name"], "s");
    let r = &job["repositories"][0];
    assert_eq!(r["location"], target.display().to_string());
    let out = std::process::Command::new(restic_binary().unwrap())
        .args(["snapshots", "--json", "-r"])
        .arg(target.join(r["path"].as_str().unwrap()))
        .env("RESTIC_PASSWORD", job["password"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (s, _) = hub
        .post(
            "/api/v1/recovery-kit",
            json!({ "password": PASSWORD, "code": next }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a code works once");
    let ev = hub.get("/api/v1/events?limit=50").await;
    assert!(
        ev.to_string().contains("vault.recovery_kit_exported"),
        "{ev}"
    );

    // Holds backups: cannot be removed; disabled → no backups.
    let (s, _) = hub
        .send(
            &hub.token,
            reqwest::Method::DELETE,
            &format!("/api/v1/destinations/{did}"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    hub.post(&format!("/api/v1/destinations/{did}/disable"), json!({}))
        .await;
    let (s, _) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": did }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    hub.stop().await;
}

/// Sources (the combined list, a test, browsing) and a backup job set up
/// in one step with its own retention and schedule.
/// The backup type: full reads every file again (tagged mb-full); "full
/// every N days" is full the first time, then incremental until N days.
#[tokio::test]
async fn backup_type_full_and_full_every() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": target }),
        )
        .await;
    let did = dest["id"].as_str().unwrap().to_string();
    let src = hub.root.join("s");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.bin"), noise(100_000, 3)).unwrap();
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 10, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (s, bad) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "x", "paths": [src], "policy_id": pol["id"], "backup_type": { "kind": "full_every", "days": 0 } }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    let (s, job) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "s", "paths": [src], "policy_id": pol["id"], "backup_type": { "kind": "full_every", "days": 7 } }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");
    assert_eq!(
        job["backup_type"],
        json!({ "kind": "full_every", "days": 7 })
    );
    let sid = job["id"].as_str().unwrap().to_string();
    let run = async || {
        let (s, j) = hub
            .post(
                &format!("/api/v1/backup-jobs/{sid}/backup"),
                json!({ "destination_id": did }),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        let j = hub.wait_job(j["id"].as_str().unwrap()).await;
        assert_eq!(j["job"]["state"], "succeeded", "{j}");
    };
    let fulls = async || {
        let snaps = hub.get(&format!("/api/v1/snapshots?source_id={sid}")).await;
        snaps
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["tags"].to_string().contains("mb-full"))
            .collect::<Vec<_>>()
    };
    run().await;
    run().await;
    let f = fulls().await;
    assert_eq!(
        f.iter().filter(|x| **x).count(),
        1,
        "first full, then incremental: {f:?}"
    );
    // Always full: every run is tagged.
    let (s, _) = hub
        .send(
            &hub.token,
            reqwest::Method::PUT,
            &format!("/api/v1/backup-jobs/{sid}"),
            json!({ "name": "s", "paths": [src], "policy_id": pol["id"], "backup_type": { "kind": "full" } }),
        )
        .await;
    assert!(s.is_success(), "{s}");
    run().await;
    let f = fulls().await;
    assert_eq!(f.iter().filter(|x| **x).count(), 2, "{f:?}");
    hub.stop().await;
}

#[tokio::test]
async fn sources_and_one_step_job_setup() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    let nas = hub.root.join("nas");
    std::fs::create_dir_all(nas.join("photos/2026")).unwrap();
    std::fs::write(nas.join("photos/a.jpg"), noise(1000, 3)).unwrap();
    let (s, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": nas }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{dest}");
    let did = dest["id"].as_str().unwrap().to_string();
    // Storage stores backups until it is picked as a source.
    let list = hub.get("/api/v1/sources").await;
    assert!(!list.to_string().contains(&did), "{list}");
    let (s, r) = hub
        .post(
            &format!("/api/v1/destinations/{did}/use-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["reminder"], Value::Null, "it stores nothing: {r}");

    let list = hub.get("/api/v1/sources").await;
    let kinds: Vec<(String, String)> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["kind"].as_str().unwrap().into(),
                v["id"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(kinds.contains(&("files".into(), "hub".into())), "{list}");
    assert!(kinds.contains(&("storage".into(), did.clone())), "{list}");

    // The hub's own files, and a storage connection mounted read-only.
    let here = hub
        .get(&format!(
            "/api/v1/sources/files/hub/list?path={}",
            nas.display()
        ))
        .await;
    assert_eq!(here["entries"][0]["name"], "photos", "{here}");
    let photos = hub
        .get(&format!("/api/v1/sources/storage/{did}/list?path=photos"))
        .await;
    assert_eq!(photos["path"], "/photos", "{photos}");
    assert_eq!(photos["entries"][0]["name"], "2026");
    assert_eq!(photos["entries"][1]["size"], 1000);
    let (s, _) = hub
        .post(&format!("/api/v1/sources/storage/{did}/test"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, t) = hub
        .post(&format!("/api/v1/sources/storage/{did}/test"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(t["ok"], true, "{t}");
    let bad = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap()
        .get(format!(
            "{}/api/v1/sources/storage/{did}/list?path=../etc",
            hub.base
        ))
        .bearer_auth(&hub.token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad.status(),
        StatusCode::BAD_REQUEST,
        "never above the source's root"
    );

    // One step: the job, its own retention and its schedule.
    let (s, made) = hub
        .post(
            "/api/v1/backup-jobs/setup",
            json!({
                "job": { "name": "photos", "storage_id": did, "paths": ["photos"], "policy_id": "" },
                "retention": { "name": "photos: keep", "keep_daily": 7, "keep_weekly": 4 },
                "schedule": { "name": "photos daily", "builder": { "every": "day", "hour": 2, "minute": 0 },
                              "window_hours": 6, "targets": { "destinations": [did] } }
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    assert_eq!(made["job"]["policy_id"], made["policy"]["id"]);
    assert_eq!(made["schedule"]["source_id"], made["job"]["id"]);
    // A bad schedule leaves nothing behind.
    let (s, b) = hub
        .post(
            "/api/v1/backup-jobs/setup",
            json!({
                "job": { "name": "half", "paths": [nas], "policy_id": "" },
                "retention": { "name": "half: keep", "keep_last": 3 },
                "schedule": { "name": "x", "cron": "61 * * * *", "window_hours": 6,
                              "targets": { "destinations": [did] } }
            }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    let jobs = hub.get("/api/v1/backup-jobs").await;
    assert!(!jobs.to_string().contains("\"half\""), "{jobs}");
    let pols = hub.get("/api/v1/policies").await;
    assert!(!pols.to_string().contains("half: keep"), "{pols}");
    hub.stop().await;
}

/// Phase 8 restore drills (off by default, on per job): the scheduler
/// queues one when the copy can be read, it reads a sample back and
/// compares it with the unchanged source; a source that changed without
/// its size or time changing, and a damaged repository, fail loudly
/// (drill.failed, critical).
#[tokio::test]
async fn restore_drills_read_back_compare_and_fail_loudly() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": target }),
        )
        .await;
    let did = dest["id"].as_str().unwrap().to_string();
    let src = hub.root.join("ledger");
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..6u64 {
        std::fs::write(src.join(format!("book-{i}.bin")), noise(40_000, i + 1)).unwrap();
    }
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "ledger", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap().to_string();
    let (_, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": did }),
        )
        .await;
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");

    // Off by default: no drill.
    let copies = hub.get("/api/v1/assurance/copies").await;
    assert_eq!(copies[0]["drill"], Value::Null, "{copies}");
    let (s, e) = hub
        .send(
            &hub.token,
            reqwest::Method::PUT,
            &format!("/api/v1/backup-jobs/{sid}/drill"),
            json!({ "drill": { "every_days": 0 } }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    let (s, e) = hub
        .send(
            &hub.token,
            reqwest::Method::PUT,
            &format!("/api/v1/backup-jobs/{sid}/drill"),
            json!({ "drill": { "every_days": 30, "files": 6, "max_bytes": 10_000_000 } }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{e}");
    // Turned on: the scheduler queues a drill of the copy by itself.
    let mut drill = Value::Null;
    for _ in 0..200 {
        let jobs = hub.get(&format!("/api/v1/jobs?source_id={sid}")).await;
        if let Some(d) = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["kind"] == "drill")
        {
            drill = d.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(drill.is_object(), "a drill was queued");
    let d = hub.wait_job(drill["id"].as_str().unwrap()).await;
    assert_eq!(d["job"]["state"], "succeeded", "{d}");
    assert_eq!(d["job"]["result"]["files"], 6, "{d}");
    assert_eq!(
        d["job"]["result"]["compared"], 6,
        "compared with the source: {d}"
    );
    let copies = hub.get("/api/v1/assurance/copies").await;
    assert_eq!(copies[0]["copies"][0]["last_drill"]["ok"], true, "{copies}");
    // Not again within its period.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let n = hub
        .get(&format!("/api/v1/jobs?source_id={sid}"))
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "drill")
        .count();
    assert_eq!(n, 1);

    // The source changes behind the backup's back: same size, same time.
    let f = src.join("book-3.bin");
    let mtime = std::fs::metadata(&f).unwrap().modified().unwrap();
    std::fs::write(&f, noise(40_000, 99)).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let (s, run) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/drill-now"),
            json!({ "destination_id": did }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{run}");
    let d = hub.wait_job(run["id"].as_str().unwrap()).await;
    assert_eq!(d["job"]["state"], "failed", "{d}");
    assert!(
        d["job"]["error"]
            .as_str()
            .unwrap()
            .contains("book-3.bin: the copy differs from the source"),
        "{d}"
    );
    let ev = hub.get("/api/v1/events?limit=50").await;
    let failed = ev
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "drill.failed")
        .unwrap_or_else(|| panic!("drill.failed: {ev}"));
    assert_eq!(failed["severity"], "critical");

    // Damage in the repository: every data pack overwritten in the middle.
    std::fs::write(&f, noise(40_000, 4)).unwrap(); // the source is right again
    for e in walk(&target.join(format!("magpiebox/repos/{sid}/data"))) {
        // restic writes packs read-only (CI does not run as root).
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&e, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut b = std::fs::read(&e).unwrap();
        let (mid, len) = (b.len() / 2, b.len());
        for x in &mut b[mid..mid + 64.min(len - mid)] {
            *x ^= 0xff;
        }
        std::fs::write(&e, b).unwrap();
    }
    let (_, run) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/drill-now"),
            json!({ "destination_id": did }),
        )
        .await;
    let d = hub.wait_job(run["id"].as_str().unwrap()).await;
    assert_eq!(d["job"]["state"], "failed", "damage is found: {d}");
    let err = d["job"]["error"].as_str().unwrap_or_default();
    assert!(err.contains("could not be read back"), "{err}");
    assert!(
        !err.contains("message_type"),
        "in words, not restic's JSON: {err}"
    );
    let ev = hub.get("/api/v1/events?limit=80").await.to_string();
    assert!(ev.matches("drill.failed").count() >= 2, "{ev}");
}

/// Phase 8 consolidation (plan acceptance: "retiring a disk produces a
/// verified copy before the old disk is marked retired"): every backup on
/// a USB disk is copied to another destination, confirmed and read back
/// in full, and only then is the disk retired and ejected. A failure
/// retires nothing.
#[tokio::test]
async fn retiring_a_disk_moves_and_verifies_its_backups_first() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "WD-OLD01").await;
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.bin"), noise(300_000, 3)).unwrap();
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 5, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "old-docs", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap().to_string();
    for i in 0..2 {
        std::fs::write(src.join("b.txt"), format!("version {i}")).unwrap();
        let (_, job) = hub
            .post(
                &format!("/api/v1/backup-jobs/{sid}/backup"),
                json!({ "destination_id": disk }),
            )
            .await;
        let j = hub.wait_job(job["id"].as_str().unwrap()).await;
        assert_eq!(j["job"]["state"], "succeeded", "{j}");
    }
    let new = hub.root.join("new-nas");
    std::fs::create_dir_all(&new).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "New NAS", "path": new }),
        )
        .await;
    let to = dest["id"].as_str().unwrap().to_string();

    // A typed confirmation is needed.
    let (s, e) = hub
        .post(
            &format!("/api/v1/disks/{disk}/consolidate"),
            json!({ "to": to, "confirm": "yes" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(e.to_string().contains("retire MBX-01"), "{e}");

    // The target is not there: the job fails and nothing is retired.
    std::fs::rename(&new, hub.root.join("away")).unwrap();
    let (s, job) = hub
        .post(
            &format!("/api/v1/disks/{disk}/consolidate"),
            json!({ "to": to, "confirm": "retire MBX-01" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "failed", "{j}");
    let d = hub.get(&format!("/api/v1/disks/{disk}")).await;
    assert_ne!(d["disk"]["state"], "retired", "{d}");
    assert_eq!(
        d["disk"]["state"], "mounted",
        "still plugged in for another try: {d}"
    );

    // Back: copied, every snapshot confirmed, read back in full, retired.
    std::fs::rename(hub.root.join("away"), &new).unwrap();
    let (_, job) = hub
        .post(
            &format!("/api/v1/disks/{disk}/consolidate"),
            json!({ "to": to, "confirm": "retire MBX-01" }),
        )
        .await;
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    assert_eq!(j["job"]["result"]["snapshots"], 2, "{j}");
    let log = j["log"].to_string();
    assert!(log.contains("reading all copied data back"), "{log}");
    let d = hub.get(&format!("/api/v1/disks/{disk}")).await;
    assert_eq!(d["disk"]["state"], "retired", "{d}");
    let repos = hub.get("/api/v1/repositories").await;
    let on_new = repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["destination_id"] == to.as_str())
        .unwrap_or_else(|| panic!("{repos}"));
    assert_eq!(on_new["snapshots"], 2, "{on_new}");
    // The retired disk is ejected, safe to unplug.
    hub.wait_device(|x| x["device"]["name"] == "sdb" && x["status"] == "ejected")
        .await;
    let audit = hub.get("/api/v1/audit?limit=30").await.to_string();
    assert!(audit.contains("disk.consolidate_requested"), "{audit}");
    assert!(audit.contains("disk.retire"), "{audit}");
    // And it can be restored from the new place.
    let (_, r) = hub
        .post(
            &format!(
                "/api/v1/repositories/{}/snapshots/{}/restore",
                on_new["id"].as_str().unwrap(),
                hub.get("/api/v1/snapshots")
                    .await
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|s| s["repo_id"] == on_new["id"])
                    .unwrap()["id"]
                    .as_str()
                    .unwrap()
            ),
            json!({ "target": hub.root.join("restored") }),
        )
        .await;
    let rj = hub.wait_job(r["id"].as_str().unwrap()).await;
    assert_eq!(rj["job"]["state"], "succeeded", "{rj}");
}

/// Phase 8 reports: capacity from space history, recovery point against
/// the schedule, disk ageing from SMART history.
#[tokio::test]
async fn reports_capacity_recovery_and_disk_ageing() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "WD-AGE01").await;
    let nas = hub.root.join("nas");
    std::fs::create_dir_all(&nas).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": nas }),
        )
        .await;
    let did = dest["id"].as_str().unwrap().to_string();
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.bin"), noise(100_000, 5)).unwrap();
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 3, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "books", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap().to_string();
    let (s, sc) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "daily", "source_id": sid, "cron": "0 2 * * *", "window_hours": 4,
                    "targets": { "destinations": [did] }, "eject_after": false, "check_data": true, "enabled": true }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sc}");
    let (_, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": did }),
        )
        .await;
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");

    // Ten days of history: 1 GB used more each day, 50 GB free now.
    {
        let db = rusqlite::Connection::open(hub.root.join("data/hub.db")).unwrap();
        db.execute(
            "DELETE FROM destination_space WHERE destination_id = ?1",
            [&did],
        )
        .unwrap();
        for d in 0..10i64 {
            let at = (time::OffsetDateTime::now_utc() - time::Duration::days(9 - d))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap();
            let used = 10_000_000_000i64 + d * 1_000_000_000;
            db.execute(
                "INSERT INTO destination_space (destination_id, at, free_bytes, total_bytes) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![did, at, 100_000_000_000i64 - used, 100_000_000_000i64],
            )
            .unwrap();
        }
        db.execute(
            "UPDATE destinations SET free_bytes_last = 50000000000 WHERE id = ?1",
            [&did],
        )
        .unwrap();
    }
    let r = hub.get("/api/v1/reports").await;
    let cap = r["capacity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["destination_id"] == did.as_str())
        .unwrap_or_else(|| panic!("{r}"))
        .clone();
    assert_eq!(cap["basis"], "history", "{cap}");
    let per = cap["bytes_per_day"].as_u64().unwrap();
    assert!((per as i64 - 1_000_000_000).abs() < 1_000_000, "{cap}");
    assert_eq!(cap["days_left"], 50, "{cap}");

    // Recovery point: a daily schedule, a backup just now: ok.
    let rec = r["recovery"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["job_id"] == sid.as_str())
        .unwrap()
        .clone();
    assert_eq!(rec["point"], "ok", "{rec}");
    assert_eq!(
        rec["promised_hours"], 28,
        "24 h between runs + 4 h window: {rec}"
    );
    assert_eq!(rec["copy"], "NAS");
    assert_eq!(rec["needs_plug_in"], false);
    // Its newest snapshot two days old: late.
    {
        let db = rusqlite::Connection::open(hub.root.join("data/hub.db")).unwrap();
        let old = (time::OffsetDateTime::now_utc() - time::Duration::days(2))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        db.execute(
            "UPDATE snapshots SET time = ?1 WHERE source_id = ?2",
            rusqlite::params![old, sid],
        )
        .unwrap();
    }
    let r = hub.get("/api/v1/reports").await;
    let rec = r["recovery"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["job_id"] == sid.as_str())
        .unwrap()
        .clone();
    assert_eq!(rec["point"], "late", "{rec}");

    // Disk ageing: the fake disk's SMART is healthy...
    let age = |r: &Value| {
        r["disks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["destination_id"] == disk.as_str())
            .unwrap()
            .clone()
    };
    let a = age(&r);
    assert_eq!(a["advice"], "fine", "{a}");
    assert_eq!(a["power_on_hours"], 100);
    // ...until a later reading shows the surface wearing.
    {
        let db = rusqlite::Connection::open(hub.root.join("data/hub.db")).unwrap();
        db.execute(
            "INSERT INTO disk_events (disk_id, at, kind, json) VALUES (?1, ?2, 'smart', ?3)",
            rusqlite::params![
                disk,
                "2030-01-01T00:00:00Z",
                r#"{"power_on_hours": 9000, "reallocated_sectors": 12, "pending_sectors": 0}"#
            ],
        )
        .unwrap();
    }
    let a = age(&hub.get("/api/v1/reports").await);
    assert_eq!(a["advice"], "replace_now", "{a}");
    assert!(
        a["why"]
            .as_str()
            .unwrap()
            .starts_with("12 more reallocated"),
        "{a}"
    );

    // The same in /metrics, for dashboards and alerting rules.
    let m = Client::new()
        .get(format!("{}/metrics", hub.base))
        .bearer_auth(&hub.token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for line in [
        "mb_job_copies{job=\"books\"} 1",
        "mb_job_recovery_point_ok{job=\"books\"} 0",
        "mb_destination_days_left{destination=\"NAS\"} 50",
        "mb_disk_replace{disk=\"MBX-01\"} 2",
    ] {
        assert!(m.lines().any(|l| l == line), "{line} in:\n{m}");
    }
    assert!(m.contains("# TYPE mb_job_newest_copy_age_seconds gauge"));
}

/// The recovery code of a running test hub, read from its vault the way
/// the Recovery Kit does (the kit itself needs two-factor sign-in).
fn recovery_code_of(data: &Path) -> String {
    let db = mb_hub::db::Db::open(&data.join("hub.db")).unwrap();
    let v = mb_hub::vault::Vault::open(db, &data.join("keys"), KdfParams::INSECURE_TEST).unwrap();
    assert!(v.try_auto_unlock().unwrap());
    let c = v
        .get_secret(mb_hub::vault::Tier::Data, "hub-backup/code")
        .unwrap()
        .expect("the recovery code exists after the first hub backup");
    String::from_utf8(c.to_vec()).unwrap()
}

/// Start a hub on an existing data folder (no setup).
async fn start_on(
    restic: PathBuf,
    root: &Path,
    data: PathBuf,
) -> (String, oneshot::Sender<()>, JoinHandle<()>) {
    let mut cfg = Config::default();
    // Tests never call GitHub for releases (ADR-013 B).
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.storage.data_dir = data;
    cfg.agents.listen = "127.0.0.1:0".parse().unwrap();
    cfg.connections.run_dir = root.join("run2");
    cfg.server.tls = TlsMode::Off;
    cfg.disks.mount_root = root.join("mnt2");
    cfg.backup.restic = restic;
    let fake = FakeDisks::with_data_root(root.join("disks2"));
    let hub = app::build_with_backend(cfg, KdfParams::INSECURE_TEST, mb_disk::Backend::Fake(fake))
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (stop, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        app::run_on(hub, listener, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    (base, stop, handle)
}

#[tokio::test]
async fn the_hub_is_rebuilt_from_its_own_backup() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic.clone()).await;
    let nas = hub.root.join("nas");
    std::fs::create_dir_all(&nas).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": nas }),
        )
        .await;
    let did = dest["id"].as_str().unwrap().to_string();
    let src = hub.root.join("s");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.bin"), noise(200_000, 3)).unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_last": 3 }))
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap().to_string();
    let (_, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": did }),
        )
        .await;
    let first_job = job["id"].as_str().unwrap().to_string();
    let j = hub.wait_job(&first_job).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");

    // The job left the hub's own backup next to its repository.
    let status = hub.get("/api/v1/hub-backup").await;
    let place = status["places"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "destination")
        .cloned()
        .unwrap_or_else(|| panic!("{status}"));
    assert_eq!(place["ok"], true, "{status}");
    assert_eq!(status["kit_has_code"], false);
    let site = hub.get("/api/v1/status").await["site_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(nas.join(format!("magpiebox-hub/{site}/config")).exists());

    // "Back up the hub now": a local encrypted file.
    let (s, st) = hub.post("/api/v1/hub-backup/run", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{st}");
    let file = st["local_files"][0]["file"].as_str().unwrap().to_string();
    let r = Client::new()
        .get(format!("{}/api/v1/hub-backup/local/{file}", hub.base))
        .bearer_auth(&hub.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let bytes = r.bytes().await.unwrap();
    assert!(bytes.starts_with(b"MBHUB1\n"));
    let r = Client::new()
        .get(format!("{}/api/v1/hub-backup/local/..%2Fhub.db", hub.base))
        .bearer_auth(&hub.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND, "only .mbhub files");

    let code = recovery_code_of(&hub.root.join("data"));
    let root = hub.root.clone();
    // Stop it but keep its folder (the Hub owns the temporary directory).
    let Hub {
        stop,
        handle,
        _dir: keep,
        ..
    } = hub;
    let _ = stop.send(());
    let _ = handle.await;

    // A wrong code is refused before anything is installed.
    let cfg_for = |data: PathBuf| {
        let mut c = Config::default();
        // Tests never call GitHub for releases (ADR-013 B).
        c.updates.check = false;
        c.storage.data_dir = data;
        c.server.listen = "127.0.0.1:0".parse().unwrap();
        c.backup.restic = restic.clone();
        c
    };
    let opts = |from: &Path, code: &str| mb_hub::selfbackup::restore::Options {
        code: Some(zeroize::Zeroizing::new(code.to_string())),
        from: from.display().to_string(),
        ..Default::default()
    };
    let wrong = mb_hub::selfbackup::code::generate();
    let e = mb_hub::selfbackup::restore::run(
        cfg_for(root.join("new")),
        &root.join("new.toml"),
        KdfParams::INSECURE_TEST,
        opts(&nas, &wrong),
    )
    .await
    .unwrap_err();
    assert!(format!("{e:#}").contains("wrong"), "{e:#}");
    assert!(!root.join("new/hub.db").exists());

    // Rebuild from the destination (the folder holding magpiebox-hub/).
    mb_hub::selfbackup::restore::run(
        cfg_for(root.join("new")),
        &root.join("new.toml"),
        KdfParams::INSECURE_TEST,
        opts(&nas, &code),
    )
    .await
    .unwrap();
    // A second restore over a hub that is set up needs --replace.
    let e = mb_hub::selfbackup::restore::run(
        cfg_for(root.join("new")),
        &root.join("new.toml"),
        KdfParams::INSECURE_TEST,
        opts(&nas, &code),
    )
    .await
    .unwrap_err();
    assert!(format!("{e:#}").contains("--replace"), "{e:#}");

    let (base, stop, handle) = start_on(restic.clone(), &root, root.join("new")).await;
    let token = login(&base, "admin", PASSWORD).await;
    let get = |p: &str| {
        let (base, token, p) = (base.clone(), token.clone(), p.to_string());
        async move {
            Client::new()
                .get(format!("{base}{p}"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    assert_eq!(
        get("/api/v1/status").await["site_id"],
        site.as_str(),
        "same identity"
    );
    // The copy was made at the end of that job: it is not "interrupted".
    let fj = get(&format!("/api/v1/jobs/{first_job}")).await;
    assert_eq!(fj["job"]["state"], "succeeded", "{fj}");
    let jobs = get("/api/v1/backup-jobs").await;
    assert_eq!(jobs[0]["name"], "docs", "{jobs}");
    let types: Vec<String> = get("/api/v1/events?limit=1000")
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();
    assert!(types.contains(&"hub.restored".to_string()), "{types:?}");
    // The vault came back unlocked with the repository password: another
    // backup into the same repository works.
    let (_, job) = {
        let r = Client::new()
            .post(format!("{base}/api/v1/backup-jobs/{sid}/backup"))
            .bearer_auth(&token)
            .json(&json!({ "destination_id": did }))
            .send()
            .await
            .unwrap();
        (r.status(), r.json::<Value>().await.unwrap())
    };
    let id = job["id"].as_str().unwrap().to_string();
    let mut last = Value::Null;
    for _ in 0..1200 {
        last = get(&format!("/api/v1/jobs/{id}")).await;
        if ["succeeded", "failed", "partial"].contains(&last["job"]["state"].as_str().unwrap_or(""))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(last["job"]["state"], "succeeded", "{last}");
    let snaps = get(&format!("/api/v1/snapshots?source_id={sid}")).await;
    assert_eq!(snaps.as_array().unwrap().len(), 2, "{snaps}");
    let _ = stop.send(());
    let _ = handle.await;

    // Also from the encrypted file.
    let f = root.join("copy.mbhub");
    std::fs::write(&f, &bytes).unwrap();
    mb_hub::selfbackup::restore::run(
        cfg_for(root.join("third")),
        &root.join("third.toml"),
        KdfParams::INSECURE_TEST,
        opts(&f, &code),
    )
    .await
    .unwrap();
    assert!(root.join("third/hub.db").exists());
    assert!(
        root.join("third/keys/vault.key").exists(),
        "a new auto-unlock key"
    );
    drop(keep);
}

/// A user's own NTFS disk keeps its files: MagpieBox uses one folder on it,
/// mounts it only while a job runs, and never formats or repairs it.
#[tokio::test]
async fn a_folder_on_the_users_own_disk() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start_with(restic, |cfg| cfg.disks.user_disk_idle_secs = 1).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;

    // The user's disk, with their photos on it.
    let dev = mb_disk::fake::user_usb_disk("sdc", "WD-MINE01", SIZE, "ntfs", "0A1B2C3D4E5F6071");
    hub.fake.plug(dev, healthy_smart("WD-MINE01"));
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "foreign")
        .await;
    let disk = d["disk_id"].as_str().unwrap().to_string();
    let content = hub.fake.content_dir("sdc").unwrap();
    std::fs::create_dir_all(content.join("Photos/2026")).unwrap();
    std::fs::write(content.join("Photos/2026/cat.jpg"), b"meow").unwrap();
    std::fs::create_dir_all(content.join("Backups")).unwrap();
    std::fs::create_dir_all(content.join("$RECYCLE.BIN")).unwrap();

    // Choose a partition and a folder: listed read-only, then unmounted.
    let parts = hub.get(&format!("/api/v1/disks/{disk}/partitions")).await;
    assert_eq!(parts[0]["title"], "NTFS (Windows)", "{parts}");
    assert!(parts[0]["unusable"].is_null(), "{parts}");
    let uuid = parts[0]["fs_uuid"].as_str().unwrap();
    let (s, l) = hub
        .post(
            &format!("/api/v1/disks/{disk}/folders"),
            json!({ "fs_uuid": uuid }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{l}");
    assert_eq!(l["folders"], json!(["Backups", "Photos"]), "{l}");
    let (s, l) = hub
        .post(
            &format!("/api/v1/disks/{disk}/folders"),
            json!({ "fs_uuid": uuid, "path": "Photos" }),
        )
        .await;
    assert_eq!(
        (s, &l["folders"]),
        (StatusCode::OK, &json!(["2026"])),
        "{l}"
    );
    let (s, l) = hub
        .post(
            &format!("/api/v1/disks/{disk}/folders"),
            json!({ "fs_uuid": uuid, "path": "Backups/New" }),
        )
        .await;
    assert_eq!((s, &l["exists"]), (StatusCode::OK, &json!(false)), "{l}");
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{disk}/folders"),
            json!({ "fs_uuid": uuid, "path": "../etc" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    assert!(!hub.fake.is_mounted("sdc"));
    for bad in ["", "/", "a/../b", "C:\\Backups"] {
        let (s, b) = hub
            .post(
                &format!("/api/v1/disks/{disk}/use-folder"),
                json!({ "fs_uuid": uuid, "folder": bad }),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad:?}: {b}");
    }
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{disk}/use-folder"),
            json!({ "fs_uuid": uuid, "folder": "Backups/MagpieBox" }),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
    let a = hub
        .wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "ready")
        .await;
    assert_eq!(a["mounted"], false, "{a}");
    assert_eq!(a["folder"]["path"], "Backups/MagpieBox", "{a}");
    let row = hub.get(&format!("/api/v1/disks/{disk}")).await;
    assert_eq!(row["disk"]["folder"], "Backups/MagpieBox", "{row}");
    assert_eq!(row["disk"]["filesystem"], "ntfs", "{row}");
    assert_eq!(
        row["disk"]["fs_label"], "MyFiles",
        "the user's label stays: {row}"
    );
    assert!(content.join("Backups/MagpieBox/mb-disk.json").exists());
    assert!(
        !content.join("mb-disk.json").exists(),
        "nothing outside the folder"
    );
    assert!(
        hub.fake.log().iter().all(|l| !l.starts_with("format")),
        "never formatted: {:?}",
        hub.fake.log()
    );
    let audit = hub.get("/api/v1/audit?limit=50").await;
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "disk.folder_registered")
    );

    // Never erased, never repaired.
    for tool in [
        json!({ "tool": "erase_test", "confirm": "erase x" }),
        json!({ "tool": "filesystem_check", "repair": true, "confirm": "repair" }),
    ] {
        let (s, b) = hub
            .post(&format!("/api/v1/disks/{disk}/checks"), tool)
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        assert!(
            b["message"]
                .as_str()
                .unwrap()
                .contains("never erases or repairs"),
            "{b}"
        );
    }

    // A backup: mounted for the job, then unmounted when idle.
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("note.txt"), b"hello").unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_last": 3 }))
        .await;
    let (s, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "notes", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{source}");
    let sid = source["id"].as_str().unwrap();
    let (s, job) = hub
        .post(
            &format!("/api/v1/backup-jobs/{sid}/backup"),
            json!({ "destination_id": disk }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let j = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    assert!(
        content
            .join(format!("Backups/MagpieBox/magpiebox/repos/{sid}/config"))
            .exists()
    );
    let cat: Value = serde_json::from_slice(
        &std::fs::read(content.join("Backups/MagpieBox/mb-catalog.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cat["repositories"][0]["source_id"], sid, "{cat}");
    assert_eq!(
        std::fs::read(content.join("Photos/2026/cat.jpg")).unwrap(),
        b"meow"
    );
    let mut unmounted = false;
    for _ in 0..200 {
        if !hub.fake.is_mounted("sdc") {
            unmounted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(unmounted, "unmounted after the job: {:?}", hub.fake.log());

    // Unplugged between jobs: no "removed without eject" warning.
    let detached = hub.fake.unplug("sdc").unwrap();
    hub.wait_gone("sdc").await;
    let ev = hub.get("/api/v1/events?limit=50").await;
    assert!(
        !ev.as_array()
            .unwrap()
            .iter()
            .any(|e| e["title"].as_str().unwrap_or("").contains("without eject")),
        "{ev}"
    );
    assert_eq!(
        hub.get(&format!("/api/v1/disks/{disk}")).await["disk"]["state"],
        "on_shelf"
    );

    // Plugged in again: recognised by the identity in its folder, not mounted.
    hub.fake.replug(detached);
    let a = hub
        .wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "ready")
        .await;
    assert_eq!(a["disk_id"], disk.as_str());
    // The plug-in maintenance job mounts it and lets go again.
    let m = hub.wait_job_of("maintenance", &disk, 0).await;
    assert_eq!(m["job"]["state"], "succeeded", "{m}");
    let snaps = hub.get(&format!("/api/v1/snapshots?source_id={sid}")).await;
    assert_eq!(snaps.as_array().unwrap().len(), 1, "{snaps}");

    // The folder removed by the user: quarantined, nothing written.
    let mut detached = hub.fake.unplug("sdc").unwrap();
    hub.wait_gone("sdc").await;
    std::fs::remove_file(content.join("Backups/MagpieBox/mb-disk.json")).unwrap();
    detached.set_smart(|_| {});
    hub.fake.replug(detached);
    let a = hub
        .wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "quarantined")
        .await;
    assert!(
        a["reason"].as_str().unwrap().contains("Backups/MagpieBox"),
        "{a}"
    );
    assert_eq!(
        std::fs::read(content.join("Photos/2026/cat.jpg")).unwrap(),
        b"meow"
    );
    hub.stop().await;
}
