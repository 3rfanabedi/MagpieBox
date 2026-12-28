//! Disk library end to end with the fake backend: allow rules, approval
//! with typed confirmation, formatting, signed identity, eject, recognition,
//! quarantine and foreign disks.

// Test helpers outside #[test] fns: panicking on setup failure is intended.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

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

struct Hub {
    base: String,
    token: String,
    fake: FakeDisks,
    stop: oneshot::Sender<()>,
    handle: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

async fn start() -> Hub {
    let _ = rustls::crypto::ring::default_provider().install_default();
    // Logs are shown only for failing tests.
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("info")
        .try_init();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    // Tests never call GitHub for releases (ADR-013 B).
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.storage.data_dir = dir.path().to_path_buf();
    cfg.agents.listen = "127.0.0.1:0".parse().unwrap();
    cfg.server.tls = TlsMode::Off;
    cfg.disks.mount_root = dir.path().join("mnt");
    let fake = FakeDisks::default();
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
    // Setup wizard, then an admin API token.
    let token_file = std::fs::read_to_string(dir.path().join("setup-token")).unwrap();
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
    let token = c
        .post(format!("{base}/api/v1/auth/token"))
        .json(&json!({ "username": "admin", "password": PASSWORD, "name": "t" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    Hub {
        base,
        token,
        fake,
        stop,
        handle,
        _dir: dir,
    }
}

impl Hub {
    fn c(&self) -> Client {
        Client::new()
    }
    async fn get(&self, path: &str) -> Value {
        self.c()
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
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
    async fn delete(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let r = self
            .c()
            .delete(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
    }
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let r = self
            .c()
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
    }
    /// Wait until the device list satisfies `pred`.
    async fn wait_device(&self, pred: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..100 {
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
        for _ in 0..100 {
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
    async fn events(&self) -> Vec<String> {
        self.get("/api/v1/events?limit=500")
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

fn approve(serial: &str, size: &str, erase: &str) -> Value {
    json!({ "serial": serial, "size": size, "erase": erase, "filesystem": "ext4" })
}

#[tokio::test]
async fn new_disk_lifecycle_from_plug_to_shelf_and_back() {
    let hub = start().await;

    // 1. Plugged in, but no allow rule: not eligible, nothing touched.
    hub.fake.plug(
        blank_usb_disk("sdb", "WD-TEST0001", SIZE),
        healthy_smart("WD-TEST0001"),
    );
    hub.wait_device(|d| d["status"] == "not_allowed").await;
    assert!(
        hub.events()
            .await
            .contains(&"disk.not_eligible".to_string())
    );
    assert!(
        hub.fake
            .log()
            .iter()
            .all(|l| !l.starts_with("format") && !l.starts_with("mount"))
    );

    // 2. Allow the enclosure model: it becomes a new disk candidate.
    let (s, _) = hub
        .post(
            "/api/v1/allow-rules",
            json!({ "kind": "usb_model", "vendor_id": "abcd", "product_id": "0001" }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let dev = hub.wait_device(|d| d["status"] == "new").await;
    let disk_id = dev["disk_id"].as_str().unwrap().to_string();
    assert!(
        hub.events()
            .await
            .contains(&"disk.detected_new".to_string())
    );

    // 3. Formatting needs a passed quick scan first (it only reads).
    let url = format!("/api/v1/disks/{disk_id}/approve-format");
    let (s, b) = hub.post(&url, approve("WD-TEST0001", "4.00 TB", "")).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(
        b["message"]
            .as_str()
            .unwrap_or_default()
            .contains("quick scan"),
        "{b}"
    );
    hub.fake.set_bad_sectors("sdb", &[7], &[]);
    hub.quick_scan(&disk_id).await;
    let (s, b) = hub.post(&url, approve("WD-TEST0001", "4.00 TB", "")).await;
    assert_eq!(s, StatusCode::CONFLICT, "a scan that found problems: {b}");
    assert!(
        b["message"]
            .as_str()
            .unwrap_or_default()
            .contains("did not pass"),
        "{b}"
    );
    hub.fake.set_bad_sectors("sdb", &[], &[]);
    hub.quick_scan(&disk_id).await;
    assert!(
        hub.fake
            .log()
            .iter()
            .all(|l| !l.starts_with("format") && !l.starts_with("mount")),
        "a quick scan neither mounts nor writes"
    );

    // Approval needs the right serial and size, and an unlocked vault.
    assert_eq!(
        hub.post(&url, approve("WRONG", "4.00 TB", "")).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        hub.post(&url, approve("WD-TEST0001", "3.00 TB", ""))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    hub.post("/api/v1/vault/lock", json!({})).await;
    assert_eq!(
        hub.post(&url, approve("WD-TEST0001", "4.00 TB", ""))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE,
        "vault locked"
    );
    hub.post("/api/v1/vault/unlock", json!({ "passphrase": PASSPHRASE }))
        .await;
    assert!(
        hub.fake.log().iter().all(|l| !l.starts_with("format")),
        "nothing formatted yet"
    );

    // 4. Correct confirmation: formatted, registered as MBX-01, signed.
    let (s, body) = hub.post(&url, approve("wd-test0001", "4.00 TB", "")).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    hub.wait_device(|d| d["status"] == "ready").await;
    let disk = hub.get(&format!("/api/v1/disks/{disk_id}")).await;
    assert_eq!(disk["disk"]["name"], "MBX-01");
    assert_eq!(disk["disk"]["state"], "mounted");
    assert_eq!(disk["disk"]["seq_number"], 1);
    let identity: Value =
        serde_json::from_slice(&hub.fake.file("sdb", "mb-disk.json").unwrap()).unwrap();
    assert_eq!(identity["format"], "magpiebox-disk/1");
    assert_eq!(identity["payload"]["name"], "MBX-01");
    assert!(hub.fake.file("sdb", "mb-catalog.json").is_some());
    let log = hub.fake.log();
    let formats = log.iter().filter(|l| l.starts_with("format")).count();
    assert_eq!(formats, 1, "{log:?}");
    assert!(
        log.contains(&"remount ro".to_string()),
        "left read-only: {log:?}"
    );
    assert!(hub.events().await.contains(&"disk.registered".to_string()));

    // A second approval is refused: the disk is registered now.
    assert_eq!(
        hub.post(&url, approve("WD-TEST0001", "4.00 TB", ""))
            .await
            .0,
        StatusCode::CONFLICT
    );

    // Label.
    let label = hub
        .c()
        .get(format!("{}/api/v1/disks/{disk_id}/label.svg", hub.base))
        .bearer_auth(&hub.token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(label.contains(">MBX-01<"));

    // 5. Eject → safe to unplug → on the shelf.
    let (s, _) = hub
        .post(&format!("/api/v1/disks/{disk_id}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(!hub.fake.is_mounted("sdb"));
    assert!(hub.events().await.contains(&"disk.eject_safe".to_string()));
    let detached = hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    assert_eq!(
        hub.get(&format!("/api/v1/disks/{disk_id}")).await["disk"]["state"],
        "on_shelf"
    );
    assert!(
        !hub.events().await.iter().any(|e| e == "disk.unplugged") || {
            // An ejected disk's unplug is informational, never a warning.
            let evs = hub.get("/api/v1/events?limit=500").await;
            evs.as_array()
                .unwrap()
                .iter()
                .filter(|e| e["type"] == "disk.unplugged")
                .all(|e| e["severity"] == "info")
        }
    );

    // 6. Plug it in again: recognised by its identity file, not formatted.
    hub.fake.replug(detached);
    hub.wait_device(|d| d["status"] == "ready").await;
    assert_eq!(
        hub.get(&format!("/api/v1/disks/{disk_id}")).await["disk"]["state"],
        "mounted"
    );
    assert_eq!(
        hub.fake
            .log()
            .iter()
            .filter(|l| l.starts_with("format"))
            .count(),
        1
    );
    assert!(hub.events().await.contains(&"disk.plugged_in".to_string()));

    // 7. Pull it without eject: warning event, back on the shelf.
    let detached = hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    let evs = hub.get("/api/v1/events?limit=500").await;
    assert!(
        evs.as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "disk.unplugged" && e["severity"] == "warning")
    );
    assert_eq!(
        hub.get(&format!("/api/v1/disks/{disk_id}")).await["disk"]["state"],
        "on_shelf"
    );

    // 8. The filesystem changed behind our back (clone / re-format): quarantine.
    let mut tampered = detached;
    tampered.set_fs_uuid("00000000-0000-0000-0000-000000000000");
    hub.fake.replug(tampered);
    hub.wait_device(|d| d["status"] == "quarantined").await;
    assert_eq!(
        hub.get(&format!("/api/v1/disks/{disk_id}")).await["disk"]["state"],
        "quarantine"
    );
    assert!(hub.events().await.contains(&"disk.quarantined".to_string()));

    hub.stop().await;
}

#[tokio::test]
async fn foreign_disk_needs_erase_and_system_disks_are_never_eligible() {
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;

    // A USB disk with an existing filesystem.
    let mut foreign = blank_usb_disk("sdc", "WD-FOREIGN1", SIZE);
    foreign.part_table = Some("gpt".into());
    foreign.partitions.push(mb_disk::Partition {
        name: "sdc1".into(),
        devnode: "/dev/sdc1".into(),
        majmin: "8:33".into(),
        size_bytes: SIZE - 2_097_152,
        fs_type: Some("ntfs".into()),
        fs_uuid: Some("ABCD".into()),
        fs_label: None,
        part_name: None,
        part_type: None,
    });
    hub.fake.plug(foreign, healthy_smart("WD-FOREIGN1"));
    // A USB disk that is in use (mounted) must never be eligible.
    let mut busy = blank_usb_disk("sdd", "WD-BUSY", SIZE);
    busy.in_use_by_system = true;
    busy.in_use_reason = Some("mounted".into());
    hub.fake.plug(busy, healthy_smart("WD-BUSY"));

    let dev = hub.wait_device(|d| d["status"] == "foreign").await;
    hub.wait_device(|d| d["device"]["name"] == "sdd" && d["status"] == "ignored")
        .await;
    assert!(
        hub.fake.log().iter().all(|l| !l.starts_with("mount")),
        "foreign data is never mounted"
    );
    let disk_id = dev["disk_id"].as_str().unwrap();
    hub.quick_scan(disk_id).await;
    let url = format!("/api/v1/disks/{disk_id}/approve-format");
    let (s, body) = hub.post(&url, approve("WD-FOREIGN1", "4.00 TB", "")).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("ERASE"));
    let (s, _) = hub
        .post(&url, approve("WD-FOREIGN1", "4000787030016", "ERASE"))
        .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    hub.wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "ready")
        .await;

    // The audit log records who approved erasing foreign data.
    let audit = hub.get("/api/v1/audit?limit=100").await;
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "disk.format_approved"
                && a["details"]["erased_foreign_data"] == true
                && a["actor"].as_str().unwrap().starts_with("admin"))
    );
    hub.stop().await;
}

/// A disk the system reported before it was ready (here: still held by
/// the system, then free) is looked at again without a re-plug; "check
/// for new disks" asks for a probe and is read-only.
#[tokio::test]
async fn a_disk_read_too_early_is_looked_at_again() {
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let mut early = blank_usb_disk("sde", "WD-LATE1", SIZE);
    early.in_use_by_system = true;
    early.in_use_reason = Some("mounted".into());
    hub.fake.plug(early, healthy_smart("WD-LATE1"));
    hub.wait_device(|d| d["device"]["name"] == "sde" && d["status"] == "ignored")
        .await;

    // Free now; same plug-in (no new diskseq).
    hub.fake.change("sde", |d| {
        d.in_use_by_system = false;
        d.in_use_reason = None;
    });
    hub.wait_device(|d| d["device"]["name"] == "sde" && d["status"] == "new")
        .await;

    // Nothing changed: a rescan neither re-records the disk nor touches it.
    let before = hub.events().await.len();
    let (s, body) = hub.post("/api/v1/devices/rescan", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body["probe_error"].is_null(), "{body}");
    assert!(
        body["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["device"]["name"] == "sde" && d["status"] == "new"),
        "{body}"
    );
    assert!(hub.fake.log().iter().any(|l| l == "reprobe"));
    assert!(
        hub.fake
            .log()
            .iter()
            .all(|l| !l.starts_with("mount") && !l.starts_with("format")),
        "{:?}",
        hub.fake.log()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        hub.events().await.len(),
        before,
        "no second 'new disk' event"
    );
    hub.stop().await;
}

/// Disks that are not plugged in can be taken out of the inventory: one
/// never formatted here is deleted (plugged in again it is new again), a
/// lost disk without backups is hidden with its history kept. Plugged-in
/// disks, and disks still in service, are refused.
#[tokio::test]
async fn unplugged_disks_can_be_removed_from_the_inventory() {
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let ids = |v: Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_string())
            .collect()
    };

    // A new disk, never formatted.
    hub.fake.plug(
        blank_usb_disk("sdb", "WD-ONCE", SIZE),
        healthy_smart("WD-ONCE"),
    );
    let dev = hub.wait_device(|d| d["status"] == "new").await;
    let once = dev["disk_id"].as_str().unwrap().to_string();
    let url = format!("/api/v1/disks/{once}");
    let name = hub.get(&url).await["disk"]["model"]
        .as_str()
        .map(str::to_string);
    let name = format!("{} WD-ONCE", name.unwrap_or_else(|| "disk".into()));
    let (s, b) = hub
        .delete(&url, json!({ "confirm": format!("remove {name}") }))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "still plugged in: {b}");
    hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    let (s, b) = hub.delete(&url, json!({ "confirm": "remove it" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "typed confirmation: {b}");
    let (s, b) = hub
        .delete(&url, json!({ "confirm": format!("remove {name}") }))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["removed"], "forgotten");
    assert!(!ids(hub.get("/api/v1/destinations").await).contains(&once));
    let (s, _) = hub
        .delete(&url, json!({ "confirm": format!("remove {name}") }))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "removed once");
    // Plugged in again: a new disk with a new record.
    hub.fake.plug(
        blank_usb_disk("sdb", "WD-ONCE", SIZE),
        healthy_smart("WD-ONCE"),
    );
    let dev = hub.wait_device(|d| d["status"] == "new").await;
    assert_ne!(dev["disk_id"].as_str().unwrap(), once);
    let again = dev["disk_id"].as_str().unwrap().to_string();

    // Registered, on the shelf: refused until it is lost (or retired).
    hub.quick_scan(&again).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{again}/approve-format"),
            approve("WD-ONCE", "4.00 TB", ""),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["status"] == "ready").await;
    let (s, _) = hub
        .post(&format!("/api/v1/disks/{again}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    let url = format!("/api/v1/disks/{again}");
    let (s, b) = hub
        .delete(&url, json!({ "confirm": "remove MBX-01" }))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "on the shelf: {b}");
    let (s, b) = hub
        .post(&format!("/api/v1/disks/{again}/mark-lost"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = hub
        .delete(&url, json!({ "confirm": "remove MBX-01" }))
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["removed"], "hidden");
    assert!(!ids(hub.get("/api/v1/destinations").await).contains(&again));
    let d = hub.get(&url).await;
    assert_eq!(d["error"], "not_found", "out of the inventory: {d}");
    let audit = hub.get("/api/v1/audit?limit=100").await;
    let n = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "disk.removed")
        .count();
    assert_eq!(n, 2, "{audit}");
    hub.stop().await;
}
