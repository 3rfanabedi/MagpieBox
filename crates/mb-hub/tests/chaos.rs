//! Chaos tests (Phase 9): what happens when things go wrong at the worst
//! moment.
//!
//! * a disk pulled out in the middle of a backup;
//! * the hub killed (`kill -9`, like a power cut) in the middle of a
//!   backup: its restic is left orphaned, the next start sweeps it away,
//!   the interrupted job is marked, the repository is checked and the next
//!   backup works;
//! * two disks reporting the same serial number (cheap USB bridges do).
//!
//! Needs restic (`MB_TEST_RESTIC`, else `/usr/bin/restic`); skipped
//! without one unless `MB_REQUIRE_RESTIC=1`.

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

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// A source big enough that a backup takes a few seconds.
fn big_source(dir: &Path, files: usize) {
    std::fs::create_dir_all(dir).unwrap();
    for i in 0..files {
        std::fs::write(
            dir.join(format!("f{i}.bin")),
            noise(2_000_000, i as u64 + 1),
        )
        .unwrap();
    }
}

#[derive(Clone)]
struct Api {
    base: String,
    token: String,
}

impl Api {
    async fn send(&self, m: reqwest::Method, path: &str, body: Value) -> (StatusCode, Value) {
        let r = Client::new()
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
    async fn wait_job(&self, id: &str, secs: u64) -> Value {
        for _ in 0..secs * 10 {
            let j = self.get(&format!("/api/v1/jobs/{id}")).await;
            let st = j["job"]["state"].as_str().unwrap_or_default().to_string();
            if ["succeeded", "partial", "failed", "cancelled"].contains(&st.as_str()) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "job {id} never finished: {}",
            self.get(&format!("/api/v1/jobs/{id}")).await
        );
    }
    /// Until restic is writing (the job log says so).
    async fn wait_writing(&self, id: &str) {
        for _ in 0..600 {
            let j = self.get(&format!("/api/v1/jobs/{id}")).await;
            if j["log"].to_string().contains("backing up") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "the backup never started: {}",
            self.get(&format!("/api/v1/jobs/{id}")).await
        );
    }
    async fn events(&self) -> Vec<Value> {
        self.get("/api/v1/events?limit=1000")
            .await
            .as_array()
            .unwrap()
            .clone()
    }
    async fn job_for(&self, name: &str, paths: &[&Path]) -> String {
        let (_, pol) = self
            .post(
                "/api/v1/policies",
                json!({ "name": format!("p-{name}"), "keep_last": 5 }),
            )
            .await;
        let (s, src) = self
            .post(
                "/api/v1/backup-jobs",
                json!({ "name": name, "paths": paths, "policy_id": pol["id"] }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{src}");
        src["id"].as_str().unwrap().to_string()
    }
    async fn backup(&self, sid: &str, did: &str) -> String {
        let (s, j) = self
            .post(
                &format!("/api/v1/backup-jobs/{sid}/backup"),
                json!({ "destination_id": did }),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{j}");
        j["id"].as_str().unwrap().to_string()
    }
}

async fn setup_and_login(base: &str, data: &Path) -> Api {
    let token = std::fs::read_to_string(data.join("setup-token")).unwrap();
    let c = Client::builder().redirect(Policy::none()).build().unwrap();
    let r = c
        .post(format!("{base}/setup"))
        .form(&[
            ("token", token.trim()),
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
    login(base).await
}

async fn login(base: &str) -> Api {
    let t: Value = Client::new()
        .post(format!("{base}/api/v1/auth/token"))
        .json(&json!({ "username": "admin", "password": PASSWORD, "name": "t" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    Api {
        base: base.to_string(),
        token: t["token"].as_str().unwrap().to_string(),
    }
}

async fn wait_restic_ready(api: &Api) {
    for _ in 0..200 {
        if api.get("/api/v1/backup/status").await["available"] == true {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("restic never became available");
}

struct InProcess {
    api: Api,
    fake: FakeDisks,
    root: PathBuf,
    stop: oneshot::Sender<()>,
    handle: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

async fn start_in_process(restic: PathBuf) -> InProcess {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir_in(
        std::env::var_os("MB_TEST_BIG_TMP").map_or_else(std::env::temp_dir, PathBuf::from),
    )
    .unwrap();
    let root = dir.path().to_path_buf();
    let mut cfg = Config::default();
    // Tests never call GitHub for releases (ADR-013 B).
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.storage.data_dir = root.join("data");
    cfg.agents.enabled = false;
    cfg.connections.run_dir = root.join("run");
    cfg.server.tls = TlsMode::Off;
    cfg.disks.mount_root = root.join("mnt");
    cfg.backup.restic = restic;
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
    let api = setup_and_login(&base, &root.join("data")).await;
    wait_restic_ready(&api).await;
    let (s, r) = api
        .post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    assert!(s.is_success(), "{r}");
    InProcess {
        api,
        fake,
        root,
        stop,
        handle,
        _dir: dir,
    }
}

impl InProcess {
    async fn wait_status(&self, dev: &str, status: &str) -> Value {
        for _ in 0..200 {
            let devs = self.api.get("/api/v1/devices").await;
            if let Some(d) = devs
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["device"]["name"] == dev && d["status"] == status)
            {
                return d.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "{dev} never became {status}: {}",
            self.api.get("/api/v1/devices").await
        );
    }
    async fn register(&self, dev: &str, serial: &str) -> String {
        self.fake
            .plug(blank_usb_disk(dev, serial, SIZE), healthy_smart(serial));
        let d = self.wait_status(dev, "new").await;
        let id = d["disk_id"].as_str().unwrap().to_string();
        self.api.quick_scan(&id).await;
        let (s, b) = self
            .api
            .post(
                &format!("/api/v1/disks/{id}/approve-format"),
                json!({ "serial": serial, "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{b}");
        self.wait_status(dev, "ready").await;
        id
    }
    async fn disk(&self, id: &str) -> Value {
        self.api.get(&format!("/api/v1/disks/{id}")).await["disk"].clone()
    }
    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.handle.await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_pulled_out_mid_backup() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start_in_process(restic).await;
    let disk = hub.register("sdb", "PULL-1").await;
    let src = hub.root.join("src");
    big_source(&src, 40);
    let sid = hub.api.job_for("docs", &[&src]).await;
    let job = hub.api.backup(&sid, &disk).await;
    hub.api.wait_writing(&job).await;

    // Pull it: the device goes, and so does its filesystem (the fake keeps
    // the folder, so it is moved away as a real unplug would make it vanish).
    let content = hub.fake.content_dir("sdb").unwrap();
    let away = content.with_extension("away");
    let detached = hub.fake.unplug("sdb").unwrap();
    std::fs::rename(&content, &away).unwrap();

    let j = hub.api.wait_job(&job, 120).await;
    assert_eq!(
        j["job"]["state"], "failed",
        "a pulled disk fails the job, it does not hang: {j}"
    );
    let pulled = hub
        .api
        .events()
        .await
        .into_iter()
        .find(|e| e["type"] == "disk.unplugged")
        .unwrap_or_else(|| panic!("no disk.unplugged event"));
    assert_eq!(pulled["severity"], "warning", "{pulled}");
    assert!(
        pulled["title"].as_str().unwrap().contains("without eject"),
        "{pulled}"
    );
    let st = hub.disk(&disk).await["state"].clone();
    assert_ne!(st, "writing", "not left as being written: {st}");

    // Plugged in again: its check passes (the interrupted run's lock and
    // half-written data do not count as damage) and the next backup works.
    std::fs::rename(&away, &content).unwrap();
    hub.fake.replug(detached);
    hub.wait_status("sdb", "ready").await;
    let mut check = Value::Null;
    for _ in 0..600 {
        let jobs = hub
            .api
            .get(&format!("/api/v1/jobs?destination_id={disk}"))
            .await;
        if let Some(m) = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["kind"] == "maintenance")
        {
            check = hub.api.wait_job(m["id"].as_str().unwrap(), 120).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !check.is_null() {
        assert_eq!(check["job"]["state"], "succeeded", "{check}");
    }
    assert_ne!(hub.disk(&disk).await["state"], "quarantine");
    let again = hub.api.backup(&sid, &disk).await;
    let j = hub.api.wait_job(&again, 240).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    let snaps = hub
        .api
        .get(&format!("/api/v1/snapshots?source_id={sid}"))
        .await;
    assert_eq!(
        snaps.as_array().unwrap().len(),
        1,
        "only the finished backup made a snapshot: {snaps}"
    );
    hub.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disks_with_the_same_serial_stay_apart() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let hub = start_in_process(restic).await;
    let a = hub.register("sdb", "SAME-SERIAL").await;
    // A second, blank disk behind a bridge that reports the same serial.
    let b = hub.register("sdc", "SAME-SERIAL").await;
    assert_ne!(a, b, "two disks, two identities");
    let (na, nb) = (
        hub.disk(&a).await["name"].clone(),
        hub.disk(&b).await["name"].clone(),
    );
    assert_ne!(na, nb, "{na} {nb}");

    // A backup to each, then both unplugged and plugged back in the other
    // order on the other device names: each is recognised by its identity
    // file, not by the serial.
    let src = hub.root.join("src");
    big_source(&src, 2);
    let sid = hub.api.job_for("docs", &[&src]).await;
    for d in [&a, &b] {
        let j = hub.api.backup(&sid, d).await;
        assert_eq!(hub.api.wait_job(&j, 120).await["job"]["state"], "succeeded");
    }
    for d in [&a, &b] {
        for _ in 0..100 {
            let (s, _) = hub
                .api
                .post(&format!("/api/v1/disks/{d}/eject"), json!({}))
                .await;
            if s == StatusCode::NO_CONTENT {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let da = hub.fake.unplug("sdb").unwrap();
    let db = hub.fake.unplug("sdc").unwrap();
    for _ in 0..100 {
        if hub
            .api
            .get("/api/v1/devices")
            .await
            .as_array()
            .unwrap()
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    hub.fake.replug(db);
    hub.fake.replug(da);
    let on_c = hub.wait_status("sdc", "ready").await;
    let on_b = hub.wait_status("sdb", "ready").await;
    assert_eq!(on_c["disk_id"], b.as_str(), "{on_c}");
    assert_eq!(on_b["disk_id"], a.as_str(), "{on_b}");
    let snaps = hub
        .api
        .get(&format!("/api/v1/snapshots?source_id={sid}"))
        .await;
    let on: Vec<&str> = snaps
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["destination_id"].as_str().unwrap())
        .collect();
    assert!(
        on.contains(&a.as_str()) && on.contains(&b.as_str()),
        "{snaps}"
    );
    hub.stop().await;
}

// ---------------------------------------------------------- a hub killed

struct Process {
    child: std::process::Child,
    base: String,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// The test kills and waits for the child itself.
#[allow(clippy::zombie_processes)]
async fn spawn_hub(root: &Path, port: u16, restic: &Path) -> Process {
    let cfg = root.join("hub.toml");
    std::fs::write(
        &cfg,
        format!(
            "[server]\nlisten = \"127.0.0.1:{port}\"\ntls = \"off\"\n\
             [storage]\ndata_dir = \"{}\"\n\
             [disks]\nenabled = false\nmount_root = \"{}\"\n\
             [agents]\nenabled = false\n\
             [peers]\nenabled = false\n\
             [connections]\nrun_dir = \"{}\"\n\
             [backup]\nrestic = \"{}\"\n",
            root.join("data").display(),
            root.join("mnt").display(),
            root.join("run").display(),
            restic.display()
        ),
    )
    .unwrap();
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("hub.log"))
        .unwrap();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_mb-hub"))
        .arg("--config")
        .arg(&cfg)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..300 {
        if Client::new()
            .get(format!("{base}/healthz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return Process { child, base };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the hub did not start: {}",
        std::fs::read_to_string(root.join("hub.log")).unwrap_or_default()
    );
}

/// restic processes started for this hub (their command line names its
/// folder), with their parent PIDs.
fn our_restics(root: &Path) -> Vec<(u32, u32)> {
    let marker = root.display().to_string();
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else {
            continue;
        };
        let first = cmd.split(|b| *b == 0).next().unwrap_or_default();
        if !String::from_utf8_lossy(first).ends_with("restic") {
            continue;
        }
        if !String::from_utf8_lossy(&cmd).contains(&marker) {
            continue;
        }
        let stat = std::fs::read_to_string(e.path().join("stat")).unwrap_or_default();
        let ppid = stat
            .rfind(')')
            .and_then(|i| stat[i + 1..].split_whitespace().nth(1)?.parse().ok())
            .unwrap_or(0);
        out.push((pid, ppid));
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_killed_mid_backup_recovers() {
    let Some(restic) = restic_binary() else {
        eprintln!("restic not found; skipping");
        return;
    };
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir_in(
        std::env::var_os("MB_TEST_BIG_TMP").map_or_else(std::env::temp_dir, PathBuf::from),
    )
    .unwrap();
    let root = dir.path().to_path_buf();
    let port = free_port();
    let mut hub = spawn_hub(&root, port, &restic).await;
    let api = setup_and_login(&hub.base, &root.join("data")).await;
    wait_restic_ready(&api).await;
    let nas = root.join("nas");
    std::fs::create_dir_all(&nas).unwrap();
    let (s, d) = api
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "NAS", "path": nas }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{d}");
    let did = d["id"].as_str().unwrap().to_string();
    let src = root.join("src");
    big_source(&src, 60);
    let sid = api.job_for("docs", &[&src]).await;
    let job = api.backup(&sid, &did).await;
    api.wait_writing(&job).await;

    // Power cut: the hub dies at once; its restic is left behind.
    hub.child.kill().unwrap();
    let _ = hub.child.wait();
    let left = our_restics(&root);

    let mut hub = spawn_hub(&root, port, &restic).await;
    // The start-up sweep ends restic processes this hub left orphaned
    // (adopted by PID 1). Under a sub-reaper (some CI runners, terminals)
    // they are not PID 1's, and the sweep rightly leaves them alone.
    if left.iter().any(|(_, ppid)| *ppid == 1) {
        let mut gone = false;
        for _ in 0..100 {
            if our_restics(&root)
                .iter()
                .all(|(pid, _)| !left.iter().any(|(l, _)| l == pid))
            {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            gone,
            "orphaned restic still running: {:?}",
            our_restics(&root)
        );
    } else {
        eprintln!("no orphan adopted by PID 1 here ({left:?}); sweep not checked");
        for (pid, _) in &left {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(*pid as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }

    let api = login(&hub.base).await;
    wait_restic_ready(&api).await;
    let j = api.get(&format!("/api/v1/jobs/{job}")).await;
    assert_eq!(
        j["job"]["state"], "failed",
        "the interrupted job is marked: {j}"
    );
    // The repository is fine: a check passes (the dead run's lock is
    // removed), and the next backup works.
    let (s, v) = api
        .post(&format!("/api/v1/destinations/{did}/verify"), json!({}))
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let v = api.wait_job(v["id"].as_str().unwrap(), 240).await;
    assert_eq!(v["job"]["state"], "succeeded", "{v}");
    let again = api.backup(&sid, &did).await;
    let j = api.wait_job(&again, 300).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    hub.child.kill().unwrap();
    let _ = hub.child.wait();
}
