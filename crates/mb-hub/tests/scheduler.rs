//! Scheduler end to end with a simulated clock: real restic, fake USB disks
//! backed by real directories. The test calls `scheduler::tick(now)`
//! itself (the background loop is off), so hours pass instantly.
//!
//! Needs restic like `backups.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{path::PathBuf, sync::Arc, time::Duration};

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use mb_disk::fake::{FakeDisks, blank_usb_disk, healthy_smart};
use mb_hub::{
    app,
    config::{Config, TlsMode},
    crypto::KdfParams,
    scheduler,
    state::AppState,
};
use mb_planner::cron::Cron;
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::{sync::oneshot, task::JoinHandle};

const PASSWORD: &str = "admin password 123";
const PASSPHRASE: &str = "vault passphrase 456";
const SIZE: u64 = 2_000_398_934_016;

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
        "restic required"
    );
    None
}

struct Hub {
    base: String,
    token: String,
    fake: FakeDisks,
    state: Arc<AppState>,
    root: PathBuf,
    stop: oneshot::Sender<()>,
    handle: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

async fn start(restic: PathBuf) -> Hub {
    start_with(restic, |_| {}).await
}

async fn start_with(restic: PathBuf, tweak: impl FnOnce(&mut Config)) -> Hub {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("info")
        .try_init();
    // On disk, not the small /tmp tmpfs: fallbacks keep 1 GiB free.
    let dir = tempfile::tempdir_in("/var/tmp").unwrap();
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
    cfg.site.timezone = "UTC".into();
    cfg.scheduler.enabled = false; // the test drives the clock
    tweak(&mut cfg);
    let fake = FakeDisks::with_data_root(root.join("disks"));
    let hub = app::build_with_backend(
        cfg,
        KdfParams::INSECURE_TEST,
        mb_disk::Backend::Fake(fake.clone()),
    )
    .unwrap();
    let state = hub.state.clone();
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
    let token = Client::new()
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
        state,
        root,
        stop,
        handle,
        _dir: dir,
    }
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
        let r = Client::new()
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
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
            "device never matched: {}",
            self.get("/api/v1/devices").await
        );
    }
    async fn wait_gone(&self, name: &str) {
        for _ in 0..200 {
            if !self
                .get("/api/v1/devices")
                .await
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["device"]["name"] == name)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{name} never disappeared");
    }
    async fn job(&self, id: &str) -> Value {
        self.get(&format!("/api/v1/jobs/{id}")).await["job"].clone()
    }
    async fn wait_final(&self, id: &str) -> Value {
        for _ in 0..1200 {
            let j = self.job(id).await;
            if ["succeeded", "partial", "failed", "cancelled", "missed"]
                .contains(&j["state"].as_str().unwrap_or(""))
            {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job never finished: {}", self.job(id).await);
    }
    async fn scheduled_jobs(&self) -> Vec<Value> {
        self.get("/api/v1/jobs")
            .await
            .as_array()
            .unwrap()
            .iter()
            .filter(|j| !j["schedule_id"].is_null())
            .cloned()
            .collect()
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
    async fn tick(&self, at: Timestamp) -> scheduler::TickReport {
        scheduler::tick(&self.state, at).await.unwrap()
    }
}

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
            json!({ "serial": serial, "size": "2.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == dev && d["status"] == "ready")
        .await;
    let (s, _) = hub
        .post(&format!("/api/v1/disks/{id}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    id
}

#[tokio::test]
async fn scheduled_backup_requests_reminds_uses_plugged_disk_ejects_and_misses() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let v1 = register(&hub, "sdb", "SCHED-0001").await;
    let v2 = register(&hub, "sdc", "SCHED-0002").await;
    let mut shelf = std::collections::HashMap::new();
    for (dev, id) in [("sdb", &v1), ("sdc", &v2)] {
        shelf.insert(id.clone(), (dev, hub.fake.unplug(dev).unwrap()));
        hub.wait_gone(dev).await;
    }

    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"hello").unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;

    // Preview and validation.
    let pv = hub
        .get("/api/v1/schedules/preview?cron=0%202%20*%20*%20*&n=3")
        .await;
    assert_eq!(pv["next"].as_array().unwrap().len(), 3, "{pv}");
    let (s, _) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "x", "source_id": source["id"], "cron": "61 * * * *",
                                           "window_hours": 48, "targets": { "any": "removable" } }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, sched) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "nightly", "source_id": source["id"],
                    "builder": { "every": "day", "hour": 2, "minute": 0 },
                    "window_hours": 48, "targets": { "any": "removable" }, "eject_after": true,
                    "reminders": "4h, every 4h", "escalate_after_hours": 12 }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sched}");
    assert_eq!(sched["cron"], "0 2 * * *");

    let due = Cron::parse("0 2 * * *")
        .unwrap()
        .next_after(Timestamp::now(), &TimeZone::UTC)
        .unwrap();
    let mins = |m: i64| due + SignedDuration::from_mins(m);

    // Before it is due: nothing.
    assert_eq!(hub.tick(mins(-5)).await.created, 0);

    // Due: one job, one plug request for the best disk, with a reason.
    let r = hub.tick(mins(1)).await;
    assert_eq!((r.created, r.requested), (1, 1), "{r:?}");
    let jobs = hub.scheduled_jobs().await;
    assert_eq!(jobs[0]["state"], "waiting_for_disk");
    let requested = jobs[0]["destination_id"].as_str().unwrap().to_string();
    assert!(
        jobs[0]["plan_reason"]
            .as_str()
            .unwrap()
            .contains("free for about"),
        "{}",
        jobs[0]
    );
    let reqs = hub.get("/api/v1/plug-requests").await;
    assert_eq!(reqs[0]["state"], "open");
    assert!(hub.events().await.contains(&"disk.requested".to_string()));

    // Reminders on the schedule's offsets, escalation after 12 h.
    assert_eq!(hub.tick(mins(3 * 60)).await.reminders, 0);
    assert_eq!(hub.tick(mins(4 * 60 + 1)).await.reminders, 1);
    assert_eq!(hub.tick(mins(8 * 60 + 1)).await.reminders, 1);
    hub.tick(mins(12 * 60 + 1)).await;
    let ev = hub.events().await;
    assert_eq!(
        ev.iter().filter(|e| *e == "disk.request_reminder").count(),
        3,
        "{ev:?}"
    );
    assert!(ev.contains(&"disk.request_escalated".to_string()));

    // The *other* disk is plugged in: eligible, so it is used instead.
    let other = if requested == v1 {
        v2.clone()
    } else {
        v1.clone()
    };
    let (dev, d) = shelf.remove(&other).unwrap();
    hub.fake.replug(d);
    hub.wait_device(|x| x["device"]["name"] == dev && x["status"] == "ready")
        .await;
    let r = hub.tick(mins(13 * 60)).await;
    assert_eq!(r.started, 1, "{r:?}");
    let j = hub.wait_final(jobs[0]["id"].as_str().unwrap()).await;
    assert_eq!(j["state"], "succeeded", "{j}");
    assert_eq!(j["destination_id"], other.as_str());
    // Eject after: the disk is ejected without anyone pressing a button.
    hub.wait_device(|x| x["device"]["name"] == dev && x["status"] == "ejected")
        .await;
    assert_eq!(
        hub.get("/api/v1/plug-requests").await[0]["state"],
        "satisfied"
    );
    let detached = hub.fake.unplug(dev).unwrap();
    hub.wait_gone(dev).await;
    shelf.insert(other.clone(), (dev, detached));

    // Next night: rotation asks for the disk that does not have it yet.
    let due2 = Cron::parse("0 2 * * *")
        .unwrap()
        .next_after(mins(13 * 60), &TimeZone::UTC)
        .unwrap();
    let r = hub.tick(due2 + SignedDuration::from_mins(1)).await;
    assert_eq!((r.created, r.requested), (1, 1), "{r:?}");
    let pending: Vec<Value> = hub
        .scheduled_jobs()
        .await
        .into_iter()
        .filter(|j| j["state"] == "waiting_for_disk")
        .collect();
    assert_ne!(
        pending[0]["destination_id"],
        other.as_str(),
        "rotation: {}",
        pending[0]["plan_reason"]
    );

    // Dry run and forecast answer without changing anything.
    let dry = hub.get("/api/v1/plan/dry-run").await;
    assert_eq!(dry["plan"]["choices"].as_array().unwrap().len(), 1, "{dry}");
    let fc = hub.get("/api/v1/plan/forecast").await;
    assert_eq!(fc.as_array().unwrap().len(), 2);

    // The next night comes first: the waiting run is superseded (missed).
    let due3 = due2 + SignedDuration::from_hours(24);
    let r = hub.tick(due3 + SignedDuration::from_mins(1)).await;
    assert_eq!(r.created, 1, "{r:?}");
    assert_eq!(
        hub.job(pending[0]["id"].as_str().unwrap()).await["state"],
        "missed"
    );
    assert!(hub.events().await.contains(&"job.missed".to_string()));

    // A short window that simply runs out: missed at the window end, and
    // the plug request is closed.
    let r = Client::new()
        .put(format!(
            "{}/api/v1/schedules/{}",
            hub.base,
            sched["id"].as_str().unwrap()
        ))
        .bearer_auth(&hub.token)
        .json(
            &json!({ "name": "nightly", "source_id": source["id"], "cron": "0 2 * * *",
                       "window_hours": 2, "targets": { "any": "removable" }, "eject_after": true }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // The run after the change gets the 2 h window …
    let due4 = due3 + SignedDuration::from_hours(24);
    hub.tick(due4 + SignedDuration::from_mins(1)).await;
    let waiting: Vec<Value> = hub
        .scheduled_jobs()
        .await
        .into_iter()
        .filter(|j| j["state"] == "waiting_for_disk")
        .collect();
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        waiting[0]["window_end"],
        (due4 + SignedDuration::from_hours(2)).to_string()
    );
    // … and is missed when that window ends (not superseded).
    let r = hub
        .tick(due4 + SignedDuration::from_hours(2) + SignedDuration::from_mins(1))
        .await;
    assert_eq!((r.missed, r.created), (1, 0), "{r:?}");
    let m = hub.job(waiting[0]["id"].as_str().unwrap()).await;
    assert_eq!(m["state"], "missed");
    assert!(m["error"].is_null(), "window end, not superseded: {m}");
    let reqs = hub.get("/api/v1/plug-requests").await;
    assert!(
        reqs.as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] != "open"),
        "{reqs}"
    );
    assert!(
        reqs.as_array()
            .unwrap()
            .iter()
            .any(|r| r["state"] == "missed"),
        "{reqs}"
    );

    // The calendar: the runs above on their days, coloured by how they
    // ended, and the nightly run planned on each day still to come.
    let today = Timestamp::now().to_zoned(TimeZone::UTC).date();
    let from = today.yesterday().unwrap();
    let cal = hub
        .get(&format!("/api/v1/schedules/calendar?from={from}&days=10"))
        .await;
    let days = cal["days"].as_array().unwrap();
    assert_eq!(days.len(), 10, "{cal}");
    assert_eq!(cal["today"], today.to_string(), "{cal}");
    let states: Vec<&str> = days
        .iter()
        .flat_map(|d| d["runs"].as_array().unwrap())
        .map(|r| r["state"].as_str().unwrap())
        .collect();
    assert!(
        states.contains(&"succeeded") && states.contains(&"missed"),
        "{cal}"
    );
    let planned: Vec<&Value> = days
        .iter()
        .flat_map(|d| d["planned"].as_array().unwrap())
        .collect();
    assert!(planned.len() >= 8, "a run every night: {cal}");
    assert!(
        planned
            .iter()
            .all(|p| p["times"] == json!(["02:00"]) && p["count"] == 1),
        "{cal}"
    );
    assert!(
        days[0]["planned"].as_array().unwrap().is_empty(),
        "yesterday is past"
    );
    for bad in [
        "from=soon&days=7",
        "from=2026-12-01&days=0",
        "from=2026-12-01&days=43",
    ] {
        let r = Client::new()
            .get(format!("{}/api/v1/schedules/calendar?{bad}", hub.base))
            .bearer_auth(&hub.token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad}");
    }

    // Removing a schedule with history hides it, frees its name, and a
    // second remove is 404 (acceptance: "Remove" seemed to do nothing).
    let url = format!(
        "{}/api/v1/schedules/{}",
        hub.base,
        sched["id"].as_str().unwrap()
    );
    for want in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        let r = Client::new()
            .delete(&url)
            .bearer_auth(&hub.token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), want);
    }
    assert!(
        hub.get("/api/v1/schedules")
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
    let (s, again) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "nightly", "source_id": source["id"], "cron": "0 2 * * *",
                    "window_hours": 2, "targets": { "any": "removable" } }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{again}");

    let _ = hub.stop.send(());
    let _ = hub.handle.await;
}

/// ADR-007 §4: the disk is away at the due time, so the backup goes to the
/// fallback; the next run there only adds changes; when the disk is
/// plugged in, both move to it and leave the fallback. A fallback without
/// room is not used: the run waits for the disk as before.
#[tokio::test]
async fn fallback_takes_backups_while_the_disk_is_away_and_moves_them_later() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start(restic).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "FALLBACK-01").await;
    let detached = hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;

    let landing = hub.root.join("landing");
    std::fs::create_dir_all(&landing).unwrap();
    let (_, fb) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "landing", "path": landing }),
        )
        .await;
    let fb = fb["id"].as_str().unwrap().to_string();

    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), vec![b'a'; 200_000]).unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let sid = source["id"].as_str().unwrap().to_string();

    // The fallback must be agreed to, and must be online storage.
    let body = |accepted: bool, fallback: &str| {
        json!({ "name": "nightly", "source_id": sid, "cron": "0 2 * * *", "window_hours": 48,
                "targets": { "destinations": [disk] }, "fallback_id": fallback,
                "fallback_accepted": accepted })
    };
    let (s, e) = hub.post("/api/v1/schedules", body(false, &fb)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    let (s, _) = hub.post("/api/v1/schedules", body(true, &disk)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, sched) = hub.post("/api/v1/schedules", body(true, &fb)).await;
    assert_eq!(s, StatusCode::CREATED, "{sched}");
    assert_eq!(sched["fallback_id"], fb.as_str());

    let due = Cron::parse("0 2 * * *")
        .unwrap()
        .next_after(Timestamp::now(), &TimeZone::UTC)
        .unwrap();
    let day = |d: i64| due + SignedDuration::from_hours(24 * d) + SignedDuration::from_mins(1);

    // Night 1: no disk, so a full backup to the fallback; no plug request.
    let r = hub.tick(day(0)).await;
    assert_eq!((r.created, r.started, r.requested), (1, 1, 0), "{r:?}");
    let j1 = hub.scheduled_jobs().await[0].clone();
    let j1 = hub.wait_final(j1["id"].as_str().unwrap()).await;
    assert_eq!(j1["state"], "succeeded", "{j1}");
    assert_eq!(j1["destination_id"], fb.as_str());
    assert_eq!(j1["move_to"], disk.as_str());
    assert!(hub.events().await.contains(&"fallback.used".to_string()));

    // Night 2: the fallback already holds the source, so only changes.
    std::fs::write(src.join("b.txt"), b"more").unwrap();
    hub.tick(day(1)).await;
    let j2 = hub
        .scheduled_jobs()
        .await
        .into_iter()
        .find(|j| j["id"] != j1["id"])
        .unwrap();
    let j2 = hub.wait_final(j2["id"].as_str().unwrap()).await;
    assert_eq!(j2["state"], "succeeded", "{j2}");
    assert_eq!(j2["destination_id"], fb.as_str());
    let waiting: Vec<Value> = hub
        .get(&format!("/api/v1/snapshots?source_id={sid}"))
        .await
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(waiting.len(), 2);
    assert!(
        waiting
            .iter()
            .all(|s| s["move_to"] == disk.as_str() && s["destination_id"] == fb.as_str())
    );
    let added_2 = waiting
        .iter()
        .map(|s| s["data_added_packed"].as_u64().unwrap())
        .min()
        .unwrap();
    assert!(
        added_2 < 10_000,
        "second fallback run is incremental: {added_2}"
    );

    // The disk is plugged in: one move job copies both, checks, removes
    // them from the fallback.
    hub.fake.replug(detached);
    hub.wait_device(|x| x["device"]["name"] == "sdb" && x["status"] == "ready")
        .await;
    hub.tick(day(1) + SignedDuration::from_hours(1)).await;
    let mv = hub
        .get("/api/v1/jobs")
        .await
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "move")
        .cloned()
        .expect("a move job");
    let mv = hub.wait_final(mv["id"].as_str().unwrap()).await;
    assert_eq!(mv["state"], "succeeded", "{mv}");
    assert_eq!(mv["result"]["moved"], 2, "{mv}");
    let snaps: Vec<Value> = hub
        .get(&format!("/api/v1/snapshots?source_id={sid}"))
        .await
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(snaps.len(), 2, "{snaps:?}");
    assert!(
        snaps
            .iter()
            .all(|s| s["destination_id"] == disk.as_str() && s["move_to"].is_null())
    );
    // The copies keep their jobs, so history and estimates still work.
    assert!(snaps.iter().any(|s| s["job_id"] == j1["id"]));
    assert!(hub.events().await.contains(&"fallback.moved".to_string()));
    let audit = hub.get("/api/v1/audit?limit=200").await.to_string();
    assert!(audit.contains("fallback.removed"), "{audit}");
    // Same chunker parameters on both sides, and a template for the disk.
    let config = |dir: &std::path::Path| {
        let out = std::process::Command::new(restic_binary().unwrap())
            .args(["--json", "--repo"])
            .arg(dir)
            .args(["cat", "config"])
            .env("RESTIC_PASSWORD", hub_password(&hub, &sid))
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        v["chunker_polynomial"].clone()
    };
    let fb_repo = landing.join("magpiebox/repos").join(&sid);
    let tmpl: Vec<_> = std::fs::read_dir(hub.root.join("data/chunker"))
        .unwrap()
        .collect();
    assert_eq!(tmpl.len(), 1, "one template, for the disk's repository");
    let tmpl = tmpl.into_iter().next().unwrap().unwrap().path();
    assert!(
        !tmpl.join("data").exists(),
        "templates keep only config and keys"
    );
    assert_eq!(config(&fb_repo), config(&tmpl));
    assert!(!config(&fb_repo).is_null());

    // No move again for the same disk, nothing left waiting.
    let r = hub.tick(day(1) + SignedDuration::from_hours(2)).await;
    assert_eq!(r.started, 0, "{r:?}");

    // A fallback without room: the run waits for the disk.
    let detached = hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    let fbc = fb.clone();
    hub.state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE destinations SET free_bytes_last = 1000 WHERE id = ?1",
                [&fbc],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let r = hub.tick(day(2)).await;
    assert_eq!((r.created, r.started, r.requested), (1, 0, 1), "{r:?}");
    let ev = hub.events().await;
    assert!(ev.contains(&"fallback.skipped".to_string()), "{ev:?}");
    let w = hub
        .scheduled_jobs()
        .await
        .into_iter()
        .find(|j| j["state"] == "waiting_for_disk")
        .unwrap();
    assert_eq!(w["destination_id"], disk.as_str());
    drop(detached);

    let _ = hub.stop.send(());
    let _ = hub.handle.await;
}

/// The source's repository password, read from the vault (test only).
fn hub_password(hub: &Hub, source_id: &str) -> String {
    let name = format!("source/{source_id}/repo-password");
    let pw = hub
        .state
        .vault
        .get_secret(mb_hub::vault::Tier::Data, &name)
        .unwrap()
        .unwrap();
    String::from_utf8(pw.to_vec()).unwrap()
}

/// A fallback that runs short of room during the backup: the backup stops
/// cleanly and what it wrote is pruned away.
#[tokio::test]
async fn fallback_backup_stops_before_the_storage_is_full() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    // A reserve larger than any test machine's free space.
    let hub = start_with(restic, |c| c.backup.fallback_reserve_mib = 1 << 40).await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let disk = register(&hub, "sdb", "FALLBACK-02").await;
    let _detached = hub.fake.unplug("sdb").unwrap();
    hub.wait_gone("sdb").await;
    let landing = hub.root.join("landing");
    std::fs::create_dir_all(&landing).unwrap();
    let (_, fb) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "landing", "path": landing }),
        )
        .await;
    let fb = fb["id"].as_str().unwrap().to_string();
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"hello").unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (_, source) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": pol["id"] }),
        )
        .await;
    let (s, _) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "nightly", "source_id": source["id"], "cron": "0 2 * * *", "window_hours": 48,
                    "targets": { "destinations": [disk] }, "fallback_id": fb, "fallback_accepted": true }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    // The last known free space says it fits; the real one does not.
    let fbc = fb.clone();
    hub.state
        .db
        .call(move |c| {
            c.execute(
                "UPDATE destinations SET free_bytes_last = ?2 WHERE id = ?1",
                rusqlite::params![fbc, i64::MAX],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let due = Cron::parse("0 2 * * *")
        .unwrap()
        .next_after(Timestamp::now(), &TimeZone::UTC)
        .unwrap();
    let r = hub.tick(due + SignedDuration::from_mins(1)).await;
    assert_eq!(r.started, 1, "{r:?}");
    let j = hub.scheduled_jobs().await[0].clone();
    let j = hub.wait_final(j["id"].as_str().unwrap()).await;
    assert_eq!(j["state"], "failed", "{j}");
    assert!(j["error"].as_str().unwrap().contains("nearly full"), "{j}");
    let log = hub
        .get(&format!("/api/v1/jobs/{}", j["id"].as_str().unwrap()))
        .await["log"]
        .to_string();
    assert!(
        log.contains("removing what the stopped backup wrote"),
        "{log}"
    );
    assert!(
        hub.get(&format!(
            "/api/v1/snapshots?source_id={}",
            source["id"].as_str().unwrap()
        ))
        .await
        .as_array()
        .unwrap()
        .is_empty()
    );

    let _ = hub.stop.send(());
    let _ = hub.handle.await;
}
