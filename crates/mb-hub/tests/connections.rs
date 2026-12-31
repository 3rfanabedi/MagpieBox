//! Storage connections end to end (Phase 4b) against real local servers:
//! restic's rest-server (normal and append-only), WebDAV and S3 served by
//! `rclone serve`, SFTP through a throwaway sshd, and storage read as a
//! source through `rclone mount`. Also: an unreachable server fails the job
//! with the cause and a notification instead of hanging.
//!
//! Tools: restic (as in `backups.rs`), rclone (`MB_TEST_RCLONE`, else
//! `/usr/local/bin/rclone`; needs `serve s3`, i.e. a current upstream
//! release), `restic-rest-server` (`MB_TEST_REST_SERVER`, else
//! `/usr/bin/restic-rest-server`). Parts whose tool is missing are skipped,
//! unless `MB_REQUIRE_CONNECTION_TOOLS=1`. SFTP and the rclone mount also
//! need root (sshd, FUSE) and are skipped otherwise.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use mb_disk::fake::FakeDisks;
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

fn require_tools() -> bool {
    std::env::var("MB_REQUIRE_CONNECTION_TOOLS").is_ok()
}

fn tool(env: &str, default: &str) -> Option<PathBuf> {
    let p = std::env::var(env).map_or_else(|_| PathBuf::from(default), PathBuf::from);
    if p.exists() {
        Some(p)
    } else {
        assert!(!require_tools(), "{env}: {} not found", p.display());
        None
    }
}

fn restic_binary() -> Option<PathBuf> {
    tool("MB_TEST_RESTIC", "/usr/bin/restic")
}

/// rclone recent enough for `serve s3`.
fn rclone_binary() -> Option<PathBuf> {
    let p = tool("MB_TEST_RCLONE", "/usr/local/bin/rclone")?;
    let ok = Command::new(&p)
        .args(["serve", "s3", "--help"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok || !require_tools(), "{} has no `serve s3`", p.display());
    ok.then_some(p)
}

fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .map(|s| {
            s.lines()
                .any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false)
}

/// A child process killed when dropped.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn serve(cmd: &mut Command, port: u16) -> Server {
    let log = std::env::var_os("MB_TEST_SERVER_LOGS")
        .map(|d| std::fs::File::create(Path::new(&d).join(format!("server-{port}.log"))).unwrap());
    // Started through `setpriv --pdeathsig KILL`, so the kernel stops the
    // server even when the test run itself is killed or times out (Drop
    // never runs then); wrapped at once, so it is reaped on every other path.
    let setpriv = Path::new("/usr/bin/setpriv");
    let mut wrapped = if setpriv.exists() {
        let mut w = Command::new(setpriv);
        w.args(["--pdeathsig", "KILL", "--"]).arg(cmd.get_program());
        w
    } else {
        Command::new(cmd.get_program())
    };
    wrapped.args(cmd.get_args());
    for (k, v) in cmd.get_envs() {
        match v {
            Some(v) => wrapped.env(k, v),
            None => wrapped.env_remove(k),
        };
    }
    let server = Server(
        wrapped
            .stdout(Stdio::null())
            .stderr(log.map_or_else(Stdio::null, Stdio::from))
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("server on port {port} did not start: {wrapped:?}");
}

struct Hub {
    base: String,
    token: String,
    root: PathBuf,
    state: std::sync::Arc<mb_hub::state::AppState>,
    stop: oneshot::Sender<()>,
    handle: JoinHandle<()>,
    _dir: tempfile::TempDir,
}

async fn start(restic: PathBuf, rclone: Option<&Path>) -> Hub {
    start_with(restic, rclone, |_| {}).await
}

async fn start_with(
    restic: PathBuf,
    rclone: Option<&Path>,
    tweak: impl FnOnce(&mut Config),
) -> Hub {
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
    cfg.server.tls = TlsMode::Off;
    cfg.disks.mount_root = root.join("mnt");
    cfg.backup.restic = restic;
    cfg.scheduler.enabled = false;
    cfg.connections.run_dir = root.join("run");
    cfg.connections.probe_seconds = 5;
    if let Some(r) = rclone {
        cfg.connections.rclone = r.to_path_buf();
    }
    tweak(&mut cfg);
    let hub = app::build_with_backend(
        cfg,
        KdfParams::INSECURE_TEST,
        mb_disk::Backend::Fake(FakeDisks::with_data_root(root.join("disks"))),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (stop, rx) = oneshot::channel::<()>();
    let state = hub.state.clone();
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
        root,
        state,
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
    async fn call(&self, method: reqwest::Method, path: &str, body: Value) -> (StatusCode, Value) {
        let r = Client::new()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status();
        (s, r.json().await.unwrap_or(Value::Null))
    }
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(reqwest::Method::POST, path, body).await
    }
    async fn wait_job(&self, id: &str) -> Value {
        for _ in 0..2400 {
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
    async fn events(&self) -> Vec<String> {
        self.get("/api/v1/events?limit=1000")
            .await
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["type"].as_str().unwrap().to_string())
            .collect()
    }
    async fn connection(&self, name: &str, spec: Value, secret: Option<&str>) -> String {
        let (s, d) = self
            .post(
                "/api/v1/destinations",
                json!({ "name": name, "spec": spec, "secret": secret }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{d}");
        assert!(
            d.get("settings").is_none() || !d.to_string().contains(secret.unwrap_or("\u{0}")),
            "secret leaked: {d}"
        );
        d["id"].as_str().unwrap().to_string()
    }
    async fn source(&self, name: &str, body: Value) -> String {
        let (_, pol) = self
            .post(
                "/api/v1/policies",
                json!({ "name": format!("p-{name}"), "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
            )
            .await;
        let mut b = body;
        b["name"] = name.into();
        b["policy_id"] = pol["id"].clone();
        let (s, src) = self.post("/api/v1/backup-jobs", b).await;
        assert_eq!(s, StatusCode::CREATED, "{src}");
        src["id"].as_str().unwrap().to_string()
    }
    async fn backup(&self, source: &str, dest: &str) -> Value {
        let (s, job) = self
            .post(
                &format!("/api/v1/backup-jobs/{source}/backup"),
                json!({ "destination_id": dest }),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{job}");
        self.wait_job(job["id"].as_str().unwrap()).await
    }
    async fn restore_latest(&self, source: &str, dest: &str, into: &Path) -> Value {
        let snaps = self
            .get(&format!("/api/v1/snapshots?source_id={source}"))
            .await;
        let snap = snaps
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["destination_id"] == dest && s["status"] == "present")
            .unwrap_or_else(|| panic!("no snapshot on {dest}: {snaps}"))
            .clone();
        let (s, job) = self
            .post(
                &format!(
                    "/api/v1/repositories/{}/snapshots/{}/restore",
                    snap["repo_id"].as_str().unwrap(),
                    snap["id"].as_str().unwrap()
                ),
                json!({ "target": into }),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{job}");
        self.wait_job(job["id"].as_str().unwrap()).await
    }
    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.handle.await;
    }
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x & 0xff) as u8
        })
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Back up, check the online data read-back, restore and compare.
async fn round_trip(hub: &Hub, source: &str, src_dir: &Path, dest: &str, label: &str) {
    let (s, t) = hub
        .post(&format!("/api/v1/destinations/{dest}/test"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(t["ok"], true, "{label} test: {t}");
    let j = hub.backup(source, dest).await;
    assert_eq!(j["job"]["state"], "succeeded", "{label}: {j}");
    assert_eq!(
        j["job"]["result"]["verified_subset"], "1/12",
        "{label}: {j}"
    );
    let out = hub.root.join(format!("restore-{label}"));
    let r = hub.restore_latest(source, dest, &out).await;
    assert_eq!(r["job"]["state"], "succeeded", "{label}: {r}");
    let restored = out.join(src_dir.strip_prefix("/").unwrap());
    assert_eq!(
        std::fs::read(restored.join("data.bin")).unwrap(),
        std::fs::read(src_dir.join("data.bin")).unwrap(),
        "{label}: restored data differs"
    );
}

#[tokio::test]
async fn rest_webdav_s3_round_trips_append_only_and_unreachable() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let rest_server = tool("MB_TEST_REST_SERVER", "/usr/bin/restic-rest-server");
    let hub = start(restic, Some(&rclone)).await;
    let srv = hub.root.join("servers");
    for d in ["rest", "rest-ao", "dav", "s3/bucket"] {
        std::fs::create_dir_all(srv.join(d)).unwrap();
    }
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("data.bin"), noise(300_000, 3)).unwrap();
    let source = hub.source("docs", json!({ "paths": [src] })).await;

    // WebDAV (as Nextcloud would be reached), password in the vault.
    let dav_port = free_port();
    let _dav = serve(
        Command::new(&rclone)
            .args(["serve", "webdav"])
            .arg(srv.join("dav"))
            .args([
                "--addr",
                &format!("127.0.0.1:{dav_port}"),
                "--user",
                "mb",
                "--pass",
                "dav secret 1",
            ]),
        dav_port,
    )
    .await;
    let dav = hub
        .connection(
            "cloud",
            json!({ "kind": "webdav", "url": format!("http://127.0.0.1:{dav_port}/"), "vendor": "other", "user": "mb", "path": "Backups" }),
            Some("dav secret 1"),
        )
        .await;
    round_trip(&hub, &source, &src, &dav, "webdav").await;
    assert!(
        srv.join(format!("dav/Backups/magpiebox/repos/{source}/config"))
            .exists()
    );

    // A wrong password: the test says so, nothing hangs.
    let (s, _) = Client::new()
        .put(format!("{}/api/v1/destinations/{dav}/secret", hub.base))
        .bearer_auth(&hub.token)
        .json(&json!({ "secret": "wrong" }))
        .send()
        .await
        .map(|r| (r.status(), ()))
        .unwrap();
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, t) = hub
        .post(&format!("/api/v1/destinations/{dav}/test"), json!({}))
        .await;
    assert_eq!(t["ok"], false, "{t}");

    // S3 (rclone serve s3 stands in for AWS/MinIO). Throwaway keys, made
    // per run (rclone refuses short ones).
    let s3_port = free_port();
    let (key_id, key) = (
        format!("mb{}", hex(&noise(8, u64::from(s3_port)))),
        hex(&noise(16, u64::from(s3_port) + 1)),
    );
    let _s3 = serve(
        Command::new(&rclone)
            .args(["serve", "s3"])
            .arg(srv.join("s3"))
            .args([
                "--addr",
                &format!("127.0.0.1:{s3_port}"),
                "--auth-key",
                &format!("{key_id},{key}"),
            ]),
        s3_port,
    )
    .await;
    let s3 = hub
        .connection(
            "s3",
            json!({ "kind": "s3", "endpoint": format!("http://127.0.0.1:{s3_port}"), "bucket": "bucket", "prefix": "site1",
                    "region": "us-east-1", "access_key_id": key_id }),
            Some(&key),
        )
        .await;
    round_trip(&hub, &source, &src, &s3, "s3").await;
    // Folders of the bucket, through rclone, for the folder picker.
    let s3_spec = json!({ "kind": "s3", "endpoint": format!("http://127.0.0.1:{s3_port}"), "bucket": "bucket", "prefix": "",
                          "region": "us-east-1", "access_key_id": key_id });
    let (s, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": s3_spec, "secret": key, "path": "" }),
        )
        .await;
    assert_eq!(
        (s, &r["folders"]),
        (StatusCode::OK, &json!(["site1"])),
        "{r}"
    );
    let (_, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": s3_spec, "secret": key, "path": "site1" }),
        )
        .await;
    assert_eq!(r["folders"], json!(["magpiebox", "magpiebox-hub"]), "{r}");

    if let Some(rs) = &rest_server {
        // rest-server: repositories one level deep.
        let port = free_port();
        let _rest = serve(
            Command::new(rs).arg("--path").arg(srv.join("rest")).args([
                "--listen",
                &format!("127.0.0.1:{port}"),
                "--no-auth",
            ]),
            port,
        )
        .await;
        let rest = hub
            .connection(
                "rest",
                json!({ "kind": "rest", "url": format!("http://127.0.0.1:{port}/") }),
                None,
            )
            .await;
        round_trip(&hub, &source, &src, &rest, "rest").await;
        assert!(srv.join(format!("rest/magpiebox-{source}/config")).exists());

        // Append-only: the hub never forgets or prunes there.
        let port = free_port();
        let _ao = serve(
            Command::new(rs)
                .arg("--path")
                .arg(srv.join("rest-ao"))
                .args([
                    "--listen",
                    &format!("127.0.0.1:{port}"),
                    "--no-auth",
                    "--append-only",
                ]),
            port,
        )
        .await;
        let ao = hub
            .connection("rest-ao", json!({ "kind": "rest", "url": format!("http://127.0.0.1:{port}"), "append_only": true }), None)
            .await;
        for i in 0..2 {
            std::fs::write(src.join("change.txt"), format!("{i}")).unwrap();
            let j = hub.backup(&source, &ao).await;
            assert_eq!(j["job"]["state"], "succeeded", "{j}");
            assert_eq!(j["job"]["result"]["pruned"], 0);
        }
        let snaps = hub
            .get(&format!("/api/v1/snapshots?source_id={source}"))
            .await;
        let on_ao = snaps
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["destination_id"] == ao.as_str())
            .count();
        assert_eq!(
            on_ao, 2,
            "keep-last 1, but nothing is deleted on an append-only server: {snaps}"
        );
    }

    // Unreachable: a server that is not there. The job fails with the cause
    // within the probe limit, the destination is marked, admins are told.
    let gone = hub
        .connection(
            "gone",
            json!({ "kind": "rest", "url": format!("http://127.0.0.1:{}", free_port()) }),
            None,
        )
        .await;
    let started = std::time::Instant::now();
    let j = hub.backup(&source, &gone).await;
    assert_eq!(j["job"]["state"], "failed", "{j}");
    let err = j["job"]["error"].as_str().unwrap();
    assert!(
        err.contains("unreachable") && err.contains("connection refused"),
        "{err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "took {:?}",
        started.elapsed()
    );
    let d = hub.get(&format!("/api/v1/destinations/{gone}")).await;
    assert_eq!(d["health"], "warning", "{d}");
    assert!(
        hub.events()
            .await
            .contains(&"destination.unreachable".to_string())
    );
    let (_, t) = hub
        .post(&format!("/api/v1/destinations/{gone}/test"), json!({}))
        .await;
    assert_eq!(t["ok"], false);

    // No credential files are left behind.
    let left: Vec<_> = std::fs::read_dir(hub.root.join("run"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        left.iter()
            .all(|e| !e.file_name().to_string_lossy().starts_with("job-")),
        "{left:?}"
    );
    hub.stop().await;
}

/// The Add storage wizard tries the details before saving them: a wrong
/// password comes back as "not connected" with what to change, the folder
/// picker lists a cloud drive's folders, and nothing is stored.
#[tokio::test]
async fn wizard_tests_details_before_saving_and_lists_folders() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic, Some(&rclone)).await;
    let dav_root = hub.root.join("dav");
    std::fs::create_dir_all(dav_root.join("Photos/2024")).unwrap();
    std::fs::create_dir_all(dav_root.join("Work")).unwrap();
    std::fs::write(dav_root.join("notes.txt"), b"not a folder").unwrap();
    let port = free_port();
    let _dav = serve(
        Command::new(&rclone)
            .args(["serve", "webdav"])
            .arg(&dav_root)
            .args([
                "--addr",
                &format!("127.0.0.1:{port}"),
                "--user",
                "mb",
                "--pass",
                "dav pw",
            ]),
        port,
    )
    .await;
    let spec = json!({ "kind": "webdav", "url": format!("http://127.0.0.1:{port}/"), "vendor": "other", "user": "mb", "path": "" });
    let before = hub.get("/api/v1/destinations").await;

    let (s, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": spec, "secret": "dav pw" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["folders"], json!(["Photos", "Work"]), "{r}");

    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": spec, "secret": "wrong" }),
        )
        .await;
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["message"]
            .as_str()
            .unwrap()
            .contains("user name or password"),
        "{r}"
    );
    // Nextcloud needs its /remote.php/dav/files/<user>/ address: said so.
    let mut nc = spec.clone();
    nc["vendor"] = json!("nextcloud");
    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": nc, "secret": "dav pw" }),
        )
        .await;
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["message"]
            .as_str()
            .unwrap()
            .contains("/remote.php/dav/files/"),
        "{r}"
    );
    // As a source, reading is what counts.
    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": spec, "secret": "dav pw", "purpose": "source" }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");

    let (s, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": spec, "secret": "dav pw", "path": "/Photos/" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r,
        json!({ "path": "Photos", "exists": true, "folders": ["2024"] })
    );
    // A new folder is not there until the first backup makes it.
    let (s, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": spec, "secret": "dav pw", "path": "Photos/new" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["exists"], false, "{r}");
    let (s, _) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": spec, "secret": "dav pw", "path": "Photos/../.." }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // A local folder: missing, then there.
    let dir = hub.root.join("wizard-local");
    let local = json!({ "kind": "local_path", "path": dir });
    let (_, r) = hub
        .post("/api/v1/destinations/test", json!({ "spec": local }))
        .await;
    assert_eq!(r["ok"], false, "{r}");
    std::fs::create_dir_all(&dir).unwrap();
    let (_, r) = hub
        .post("/api/v1/destinations/test", json!({ "spec": local }))
        .await;
    assert_eq!(r["ok"], true, "{r}");
    // Its folder is chosen from the hub's own folders, from the top.
    std::fs::create_dir_all(dir.join("photos")).unwrap();
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    let rel = dir.strip_prefix("/").unwrap().display().to_string();
    let (s, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": { "kind": "local_path", "path": "" }, "path": rel }),
        )
        .await;
    assert_eq!(
        (s, &r["folders"]),
        (StatusCode::OK, &json!(["photos"])),
        "{r}"
    );
    let (_, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": { "kind": "local_path", "path": "" }, "path": "" }),
        )
        .await;
    let top = r["folders"].as_array().unwrap();
    assert!(
        top.contains(&json!("tmp")) && !top.contains(&json!("proc")),
        "{r}"
    );
    // A rest-server is never a source; an unreachable one is not connected.
    let rest = json!({ "kind": "rest", "url": "http://127.0.0.1:1" });
    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": rest, "purpose": "source" }),
        )
        .await;
    assert_eq!(r["ok"], false, "{r}");
    let (_, r) = hub
        .post("/api/v1/destinations/test", json!({ "spec": rest }))
        .await;
    assert_eq!(r["ok"], false, "{r}");

    // Nothing was saved, and no credential files are left behind.
    let after = hub.get("/api/v1/destinations").await;
    assert_eq!(before, after);
    let left: Vec<_> = std::fs::read_dir(hub.root.join("run"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("trial-") || n.starts_with("job-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");

    // Editing a saved connection: tested with its stored password, then
    // changed; the password is kept unless a new one is typed.
    let id = hub.connection("dav", spec.clone(), Some("dav pw")).await;
    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": spec, "id": id }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    let (_, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": spec, "id": id, "path": "Photos" }),
        )
        .await;
    assert_eq!(r["folders"], json!(["2024"]), "{r}");
    let mut work = spec.clone();
    work["path"] = json!("Work");
    let at = format!("/api/v1/destinations/{id}");
    let put = |body: Value| hub.call(reqwest::Method::PUT, &at, body);
    let (s, r) = put(json!({ "name": "dav-work", "spec": work })).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["name"], "dav-work", "{r}");
    let saved = hub.get("/api/v1/destinations").await;
    let saved = saved
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(saved["settings"]["path"], "Work", "{saved}");
    assert!(!saved.to_string().contains("dav pw"), "secret leaked");
    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": work, "id": id }),
        )
        .await;
    assert_eq!(r["ok"], true, "the stored password was kept: {r}");
    // A new password replaces it; the kind cannot change.
    let (s, _) = put(json!({ "name": "dav-work", "spec": work, "secret": "wrong" })).await;
    assert_eq!(s, StatusCode::OK);
    let (_, r) = hub
        .post(
            "/api/v1/destinations/test",
            json!({ "spec": work, "id": id }),
        )
        .await;
    assert_eq!(r["ok"], false, "{r}");
    let (s, _) = put(json!({ "name": "dav-work", "spec": work, "secret": "dav pw" })).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = put(json!({ "name": "dav-work", "spec": local })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Not removed while a backup job reads from it.
    let (s, r) = hub
        .post(
            &format!("/api/v1/destinations/{id}/use-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let job = hub
        .source("from-dav", json!({ "storage_id": id, "paths": [] }))
        .await;
    let del = format!("/api/v1/destinations/{id}");
    let (s, r) = hub.call(reqwest::Method::DELETE, &del, Value::Null).await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    assert!(r.to_string().contains("from-dav"), "{r}");
    let (s, _) = hub
        .call(
            reqwest::Method::DELETE,
            &format!("/api/v1/backup-jobs/{job}"),
            Value::Null,
        )
        .await;
    assert!(s.is_success(), "{s}");
    let (s, _) = hub.call(reqwest::Method::DELETE, &del, Value::Null).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // What a location is used for: a store-only one cannot be backed up
    // from until that is ticked; a rest-server can only store; at least
    // one use.
    let (s, r) = hub
        .post(
            "/api/v1/destinations",
            json!({ "name": "store-only", "spec": local, "uses": { "from": false, "store": true } }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{r}");
    assert_eq!(
        (r["use_from"].clone(), r["use_store"].clone()),
        (json!(false), json!(true))
    );
    let so = r["id"].as_str().unwrap().to_string();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p-uses", "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }))
        .await;
    let mk =
        json!({ "name": "from-store-only", "storage_id": so, "paths": [], "policy_id": pol["id"] });
    let (s, r) = hub.post("/api/v1/backup-jobs", mk.clone()).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{r}");
    let sources = hub.get("/api/v1/sources").await;
    assert!(!sources.to_string().contains(&so), "{sources}");
    // Storage added without uses only stores backups too.
    std::fs::create_dir_all(hub.root.join("plain")).unwrap();
    let (_, plain) = hub
        .post(
            "/api/v1/destinations",
            json!({ "name": "plain", "spec": { "kind": "local_path", "path": hub.root.join("plain") } }),
        )
        .await;
    assert_eq!(
        (plain["use_from"].clone(), plain["use_store"].clone()),
        (json!(false), json!(true)),
        "{plain}"
    );
    // Picked as a source under Sources (an older PUT with uses works too).
    let (s, r) = hub
        .post(
            &format!("/api/v1/destinations/{so}/use-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["from"], true, "{r}");
    let (s, r) = hub.post("/api/v1/backup-jobs", mk).await;
    assert_eq!(s, StatusCode::CREATED, "{r}");
    let (s, r) = hub
        .post(
            &format!("/api/v1/destinations/{so}/stop-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "a job reads from it: {r}");
    // Storage no job reads stops being a source and stays as storage.
    let (s, r) = hub
        .post(
            &format!(
                "/api/v1/destinations/{}/use-as-source",
                plain["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert!(
        hub.get("/api/v1/sources")
            .await
            .to_string()
            .contains(plain["id"].as_str().unwrap())
    );
    let (s, r) = hub
        .post(
            &format!(
                "/api/v1/destinations/{}/stop-as-source",
                plain["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["from"], false, "{r}");
    assert!(
        !hub.get("/api/v1/sources")
            .await
            .to_string()
            .contains(plain["id"].as_str().unwrap())
    );
    let d = hub
        .get(&format!(
            "/api/v1/destinations/{}",
            plain["id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(d["use_store"], true, "still storage: {d}");
    // Backed up from now: that use cannot be turned off under the job.
    let (s, r) = hub
        .call(
            reqwest::Method::PUT,
            &format!("/api/v1/destinations/{so}"),
            json!({ "name": "store-only", "spec": local, "uses": { "from": false, "store": true } }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    for (uses, what) in [
        (json!({ "from": false, "store": false }), "no use"),
        (json!({ "from": true, "store": true }), "rest as a source"),
    ] {
        let (s, r) = hub
            .post(
                "/api/v1/destinations",
                json!({ "name": "r", "spec": rest, "uses": uses }),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {r}");
    }

    // Database servers and hypervisors are tried the same way: nothing
    // saved, wrong details come back as "not connected" with the reason.
    let file = hub.root.join("app.sqlite");
    let db = json!({ "name": "app", "engine": "sqlite", "address": file });
    let (s, r) = hub.post("/api/v1/databases/test", db.clone()).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["ok"], false, "missing file: {r}");
    assert!(!r["message"].as_str().unwrap().is_empty(), "{r}");
    std::fs::write(&file, b"").unwrap();
    let (s, r) = hub.post("/api/v1/databases/test", db.clone()).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let sqlite_works = r["ok"] == true;
    if sqlite_works {
        assert!(r["inventory"]["server_version"].is_string(), "{r}");
    }
    let hv = json!({ "name": "esx", "kind": "vmware", "url": "https://127.0.0.1:1/sdk", "username": "root", "password": "x", "fingerprint": "", "agent_id": "none" });
    let (s, r) = hub.post("/api/v1/hypervisors/test", hv).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(hub.get("/api/v1/databases").await, json!([]));
    assert_eq!(hub.get("/api/v1/hypervisors").await, json!([]));
    // A database server that passes is saved, renamed and removed.
    if sqlite_works {
        let (s, r) = hub.post("/api/v1/databases", db.clone()).await;
        assert_eq!(s, StatusCode::CREATED, "{r}");
        let dbid = r["id"].as_str().unwrap().to_string();
        let mut renamed = db.clone();
        renamed["name"] = json!("app-two");
        let (s, r) = hub
            .call(
                reqwest::Method::PUT,
                &format!("/api/v1/databases/{dbid}"),
                renamed,
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{r}");
        let list = hub.get("/api/v1/databases").await;
        assert_eq!(list[0]["name"], "app-two", "{list}");
        let (s, _) = hub
            .call(
                reqwest::Method::DELETE,
                &format!("/api/v1/databases/{dbid}"),
                Value::Null,
            )
            .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(hub.get("/api/v1/databases").await, json!([]));
    }

    // The same storage can be added again under the same name.
    let again = hub
        .connection("dav-work", work.clone(), Some("dav pw"))
        .await;
    assert_ne!(again, id);
    hub.stop().await;
}

#[tokio::test]
async fn webdav_storage_as_a_source() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    if !is_root() || !Path::new("/dev/fuse").exists() {
        eprintln!("rclone mount needs root and /dev/fuse; skipping");
        return;
    }
    let hub = start(restic, Some(&rclone)).await;
    let dav_root = hub.root.join("dav");
    std::fs::create_dir_all(dav_root.join("Photos/2024")).unwrap();
    std::fs::write(dav_root.join("Photos/2024/a.jpg"), noise(200_000, 9)).unwrap();
    std::fs::write(dav_root.join("Photos/b.txt"), b"hello").unwrap();
    let port = free_port();
    let _dav = serve(
        Command::new(&rclone)
            .args(["serve", "webdav"])
            .arg(&dav_root)
            .args([
                "--addr",
                &format!("127.0.0.1:{port}"),
                "--user",
                "mb",
                "--pass",
                "dav pw",
            ]),
        port,
    )
    .await;
    let cloud = hub
        .connection(
            "nextcloud",
            json!({ "kind": "webdav", "url": format!("http://127.0.0.1:{port}/"), "vendor": "other", "user": "mb" }),
            Some("dav pw"),
        )
        .await;
    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, nas) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "nas", "path": target }),
        )
        .await;
    let nas = nas["id"].as_str().unwrap().to_string();
    let (s, r) = hub
        .post(
            &format!("/api/v1/destinations/{cloud}/use-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let source = hub
        .source(
            "photos",
            json!({ "storage_id": cloud, "paths": ["Photos"] }),
        )
        .await;

    let first = hub.backup(&source, &nas).await;
    assert_eq!(first["job"]["state"], "succeeded", "{first}");
    assert_eq!(first["job"]["result"]["summary"]["files_new"], 2, "{first}");
    // Unchanged files are recognised by size and mtime: not downloaded again.
    let second = hub.backup(&source, &nas).await;
    assert_eq!(
        second["job"]["result"]["summary"]["files_new"], 0,
        "{second}"
    );
    assert_eq!(
        second["job"]["result"]["summary"]["files_unmodified"], 2,
        "{second}"
    );

    let out = hub.root.join("restored");
    let r = hub.restore_latest(&source, &nas, &out).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let mount = hub.root.join(format!("run/src-{source}"));
    let restored = out
        .join(mount.strip_prefix("/").unwrap())
        .join("Photos/2024/a.jpg");
    assert_eq!(std::fs::read(restored).unwrap(), noise(200_000, 9));
    // The source mount is gone after the job, and it was read-only.
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(
        !mounts.contains(&mount.display().to_string()),
        "still mounted"
    );
    // The whole storage backed up into itself: its own repository (and any
    // other MagpieBox repository on it) is never part of the snapshot.
    let whole = hub
        .source("whole", json!({ "storage_id": cloud, "paths": [] }))
        .await;
    for _ in 0..2 {
        let r = hub.backup(&whole, &cloud).await;
        assert_eq!(r["job"]["state"], "succeeded", "{r}");
        assert_eq!(
            r["job"]["result"]["summary"]["total_files_processed"], 2,
            "{r}"
        );
    }
    assert!(
        dav_root
            .join("magpiebox/repos")
            .join(&whole)
            .join("config")
            .exists()
    );
    // Picking it as a source again reminds which jobs it stores backups
    // of; it is not refused.
    let (s, r) = hub
        .post(
            &format!("/api/v1/destinations/{cloud}/use-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert!(
        r["reminder"].as_str().is_some_and(|m| m.contains("whole")),
        "{r}"
    );
    // A rest-server cannot be a source.
    let rest = hub
        .connection(
            "rest",
            json!({ "kind": "rest", "url": "http://127.0.0.1:1" }),
            None,
        )
        .await;
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p2", "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }))
        .await;
    let (s, _) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "bad", "storage_id": rest, "paths": [], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = hub
        .post(
            &format!("/api/v1/destinations/{rest}/use-as-source"),
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    hub.stop().await;
}

#[tokio::test]
async fn sftp_with_generated_key_and_confirmed_host_key() {
    let Some(restic) = restic_binary() else {
        return;
    };
    let sshd = Path::new("/usr/sbin/sshd");
    if !is_root() || !sshd.exists() || !Path::new("/usr/bin/ssh-keygen").exists() {
        eprintln!("SFTP test needs root, sshd and ssh-keygen; skipping");
        return;
    }
    let hub = start(restic, None).await;
    let (_sshd, port, authorized) = start_sshd(&hub.root).await;
    let ssh = hub.root.join("sshd");

    let (s, d) = hub
        .post(
            "/api/v1/destinations",
            json!({ "name": "offsite", "spec": { "kind": "sftp", "host": "127.0.0.1", "port": port, "user": "root",
                    "path": ssh.join("files") } }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{d}");
    let id = d["id"].as_str().unwrap().to_string();
    let public = d["public_key"].as_str().unwrap();
    assert!(public.starts_with("ssh-ed25519 "), "{d}");
    let fp = d["host_key_fingerprint"].as_str().unwrap().to_string();
    assert!(fp.starts_with("SHA256:"));

    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("data.bin"), noise(100_000, 5)).unwrap();
    let source = hub.source("docs", json!({ "paths": [src] })).await;

    // Until the host key is confirmed, nothing connects.
    let (s, e) = hub
        .post(
            &format!("/api/v1/backup-jobs/{source}/backup"),
            json!({ "destination_id": id }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(e["message"].as_str().unwrap().contains("host key"), "{e}");
    let (s, _) = hub
        .post(
            &format!("/api/v1/destinations/{id}/host-key"),
            json!({ "fingerprint": "SHA256:wrong" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = hub
        .post(
            &format!("/api/v1/destinations/{id}/host-key"),
            json!({ "fingerprint": fp }),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // The server does not know the hub's key yet.
    let (_, t) = hub
        .post(&format!("/api/v1/destinations/{id}/test"), json!({}))
        .await;
    assert_eq!(t["ok"], false, "{t}");
    std::fs::write(&authorized, format!("{public}\n")).unwrap();
    round_trip(&hub, &source, &src, &id, "sftp").await;
    assert!(
        ssh.join(format!("files/magpiebox/repos/{source}/config"))
            .exists()
    );
    // Its folders, with the stored key: from the top for an absolute path.
    let files = ssh.join("files");
    let (s, r) = hub
        .post(
            "/api/v1/destinations/browse",
            json!({ "spec": { "kind": "sftp", "host": "127.0.0.1", "port": port, "user": "root", "path": "/" },
                    "id": id, "path": files.strip_prefix("/").unwrap() }),
        )
        .await;
    assert_eq!(
        (s, &r["folders"]),
        (StatusCode::OK, &json!(["magpiebox", "magpiebox-hub"])),
        "{r}"
    );
    // The private key never appears in the API.
    let all = hub.get("/api/v1/destinations").await.to_string();
    assert!(!all.contains("PRIVATE KEY"));
    hub.stop().await;
}

/// A throwaway sshd on 127.0.0.1 (root only): its server, port and
/// authorized_keys file (empty at first). Files go under `root/sshd/files`.
async fn start_sshd(root: &Path) -> (Server, u16, PathBuf) {
    let ssh = root.join("sshd");
    std::fs::create_dir_all(ssh.join("files")).unwrap();
    let host_key = ssh.join("host");
    assert!(
        Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&host_key)
            .status()
            .unwrap()
            .success()
    );
    let authorized = ssh.join("authorized");
    std::fs::write(&authorized, "").unwrap();
    let port = free_port();
    std::fs::write(
        ssh.join("sshd.conf"),
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nPasswordAuthentication no\n\
             KbdInteractiveAuthentication no\nPermitRootLogin prohibit-password\nStrictModes no\nPidFile {}\n\
             Subsystem sftp internal-sftp\n",
            host_key.display(),
            authorized.display(),
            ssh.join("pid").display()
        ),
    )
    .unwrap();
    let server = serve(
        Command::new("/usr/sbin/sshd")
            .arg("-D")
            .arg("-f")
            .arg(ssh.join("sshd.conf")),
        port,
    )
    .await;
    (server, port, authorized)
}

/// An enrolled agent running in this process.
struct RunningAgent {
    id: String,
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl RunningAgent {
    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn start_agent(hub: &Hub, restic: &Path, name: &str) -> RunningAgent {
    let addr = loop {
        if let Some(a) = hub.state.agent_addr.get() {
            break *a;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let url = format!("https://127.0.0.1:{}", addr.port());
    let (s, tok) = hub
        .post("/api/v1/agents/tokens", json!({ "name": name }))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{tok}");
    let adir = hub.root.join(format!("agent-{name}"));
    // As the MSI and the Windows installer do: fetch the CA by the pin.
    let pin = tok["install"]["pin"].as_str().unwrap();
    let e = mb_agent::enroll(
        &adir,
        &url,
        mb_agent::CaSource::Pin(pin),
        tok["token"].as_str().unwrap(),
        restic,
    )
    .await
    .unwrap();
    let agent = mb_agent::Agent::load(
        &adir,
        restic.to_path_buf(),
        hub.root.join(format!("work-{name}")),
    )
    .unwrap();
    let (stop, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        agent
            .run(async {
                let _ = rx.await;
            })
            .await
    });
    for _ in 0..200 {
        let list = hub.get("/api/v1/agents").await;
        if list
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == e.agent_id.as_str() && a["online"] == true)
        {
            return RunningAgent {
                id: e.agent_id,
                stop,
                task,
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("agent {name} never came online");
}

/// Phase 5: an agent backs up to object storage, rest-server (also
/// append-only) and SFTP through the hub; the agent never gets the
/// storage credentials and restores come back identical.
#[tokio::test]
async fn agent_backs_up_to_s3_rest_server_and_sftp() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic.clone(), Some(&rclone)).await;
    let agent = start_agent(&hub, &restic, "edge").await;
    let srv = hub.root.join("servers");
    for d in ["rest", "rest-ao", "s3/bucket"] {
        std::fs::create_dir_all(srv.join(d)).unwrap();
    }
    let src = hub.root.join("edge-src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("data.bin"), noise(400_000, 9)).unwrap();
    let source = hub
        .source(
            "edge-files",
            json!({ "agent_id": agent.id, "paths": [src] }),
        )
        .await;
    let check = |label: &'static str, j: Value| {
        assert_eq!(j["job"]["state"], "succeeded", "{label}: {j}");
        assert!(
            j["log"]
                .to_string()
                .contains("handing the backup to agent edge"),
            "{label}: {j}"
        );
    };
    let restored = |label: &str| hub.root.join(format!("restored-{label}"));
    let same = |label: &str| {
        assert_eq!(
            std::fs::read(
                restored(label)
                    .join(src.strip_prefix("/").unwrap())
                    .join("data.bin")
            )
            .unwrap(),
            noise(400_000, 9),
            "{label}"
        );
    };

    // S3 (rclone serve s3 stands in for AWS/MinIO).
    let s3_port = free_port();
    let (key_id, key) = (
        format!("mb{}", hex(&noise(8, u64::from(s3_port)))),
        hex(&noise(16, u64::from(s3_port) + 1)),
    );
    let _s3 = serve(
        Command::new(&rclone)
            .args(["serve", "s3"])
            .arg(srv.join("s3"))
            .args([
                "--addr",
                &format!("127.0.0.1:{s3_port}"),
                "--auth-key",
                &format!("{key_id},{key}"),
            ]),
        s3_port,
    )
    .await;
    let s3 = hub
        .connection(
            "s3",
            json!({ "kind": "s3", "endpoint": format!("http://127.0.0.1:{s3_port}"), "bucket": "bucket", "prefix": "site1",
                    "region": "us-east-1", "access_key_id": key_id }),
            Some(&key),
        )
        .await;
    check("s3", hub.backup(&source, &s3).await);
    assert!(
        srv.join(format!("s3/bucket/site1/magpiebox/repos/{source}/config"))
            .exists()
    );
    let r = hub.restore_latest(&source, &s3, &restored("s3")).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    same("s3");
    // The agent's machine holds no storage credentials.
    let agent_files = walk(&hub.root.join("agent-edge"));
    assert!(
        agent_files.iter().all(|c| !c.contains(&key)),
        "credential on the agent"
    );

    if let Some(rs) = tool("MB_TEST_REST_SERVER", "/usr/bin/restic-rest-server") {
        for (dir, ao) in [("rest", false), ("rest-ao", true)] {
            let port = free_port();
            let mut cmd = Command::new(&rs);
            cmd.arg("--path").arg(srv.join(dir)).args([
                "--listen",
                &format!("127.0.0.1:{port}"),
                "--no-auth",
            ]);
            if ao {
                cmd.arg("--append-only");
            }
            let _rest = serve(&mut cmd, port).await;
            let rest = hub
                .connection(
                    dir,
                    json!({ "kind": "rest", "url": format!("http://127.0.0.1:{port}/"), "append_only": ao }),
                    None,
                )
                .await;
            check("rest", hub.backup(&source, &rest).await);
            // Incremental, through the same pass-through.
            std::fs::write(src.join("more.txt"), dir).unwrap();
            check("rest again", hub.backup(&source, &rest).await);
            assert!(
                srv.join(format!("{dir}/magpiebox-{source}/config"))
                    .exists()
            );
            let r = hub.restore_latest(&source, &rest, &restored(dir)).await;
            assert_eq!(r["job"]["state"], "succeeded", "{r}");
            same(dir);
            std::fs::remove_file(src.join("more.txt")).unwrap();
        }
    }

    let sshd_ok = Path::new("/usr/sbin/sshd").exists() && Path::new("/usr/bin/ssh-keygen").exists();
    if is_root() && sshd_ok {
        let (_sshd, port, authorized) = start_sshd(&hub.root).await;
        let files = hub.root.join("sshd/files");
        let (s, d) = hub
            .post(
                "/api/v1/destinations",
                json!({ "name": "offsite", "spec": { "kind": "sftp", "host": "127.0.0.1", "port": port, "user": "root",
                        "path": files } }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{d}");
        let id = d["id"].as_str().unwrap().to_string();
        std::fs::write(
            &authorized,
            format!("{}\n", d["public_key"].as_str().unwrap()),
        )
        .unwrap();
        let (s, _) = hub
            .post(
                &format!("/api/v1/destinations/{id}/host-key"),
                json!({ "fingerprint": d["host_key_fingerprint"] }),
            )
            .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        check("sftp", hub.backup(&source, &id).await);
        assert!(
            files
                .join(format!("magpiebox/repos/{source}/config"))
                .exists()
        );
        let r = hub.restore_latest(&source, &id, &restored("sftp")).await;
        assert_eq!(r["job"]["state"], "succeeded", "{r}");
        same("sftp");
    } else {
        eprintln!("SFTP part needs root, sshd and ssh-keygen; skipping it");
    }
    agent.stop().await;
    hub.stop().await;
}

/// Phase 5: an agent renews its certificate when the hub asks, keeps
/// working with the new one, and the old one is refused once the new one
/// is in use. Offline, back online and expiring certificates are reported.
#[tokio::test]
async fn agent_renews_its_certificate_and_offline_is_reported() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic.clone(), Some(&rclone)).await;
    let agent = start_agent(&hub, &restic, "renewing").await;
    let adir = hub.root.join("agent-renewing");
    let first = std::fs::read_to_string(adir.join("client.pem")).unwrap();
    let old_dir = hub.root.join("agent-old-cert");
    std::fs::create_dir_all(&old_dir).unwrap();
    for f in ["client.pem", "ca.pem", "agent.json"] {
        std::fs::copy(adir.join(f), old_dir.join(f)).unwrap();
    }
    // As if it had been running for 700 days: 30 days left, inside the
    // default 90-day renewal window.
    let soon = mb_hub::util::rfc3339(mb_hub::util::now() + time::Duration::days(30));
    let aid = agent.id.clone();
    hub.state
        .db
        .call(move |c| {
            Ok(c.execute(
                "UPDATE agents SET cert_not_after = ?2 WHERE id = ?1",
                [&aid, &soon],
            )?)
        })
        .await
        .unwrap();
    let before = hub.get("/api/v1/agents").await[0]["cert_not_after"].clone();

    // The first poll answer (after its long-poll wait) asks for renewal.
    let mut renewed = false;
    for _ in 0..80 {
        if hub
            .events()
            .await
            .contains(&"agent.cert_renewed".to_string())
        {
            renewed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(renewed, "no renewal: {:?}", hub.events().await);
    // The hub records the renewal when it issues the certificate; the agent
    // writes it once the answer arrives.
    let mut second = first.clone();
    for _ in 0..40 {
        second = std::fs::read_to_string(adir.join("client.pem")).unwrap();
        if second != first {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_ne!(first, second, "client.pem was not replaced");
    let a = &hub.get("/api/v1/agents").await[0];
    assert!(a["cert_renewed_at"].is_string(), "{a}");
    assert_ne!(a["cert_not_after"], before);
    assert_eq!(
        hub.events()
            .await
            .iter()
            .filter(|e| *e == "agent.cert_renewed")
            .count(),
        1,
        "renewed once only"
    );

    // restic on the agent uses the new certificate.
    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, nas) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "nas", "path": target }),
        )
        .await;
    let nas = nas["id"].as_str().unwrap().to_string();
    let src = hub.root.join("renew-src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.txt"), b"after renewal").unwrap();
    let source = hub
        .source(
            "renew-files",
            json!({ "agent_id": agent.id, "paths": [src] }),
        )
        .await;
    let r = hub.backup(&source, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");

    // The new certificate is in use: the old one is refused now.
    let old = mb_agent::Agent::load(&old_dir, restic.clone(), hub.root.join("work-old")).unwrap();
    let err = old.poll().await.unwrap_err();
    assert!(format!("{err:#}").contains("refused"), "{err:#}");

    // Offline after the limit, back online at the next poll.
    let state = hub.state.clone();
    mb_hub::agents::check(&state, mb_hub::util::now() + time::Duration::minutes(11))
        .await
        .unwrap();
    assert!(hub.events().await.contains(&"agent.offline".to_string()));
    let mut back = false;
    for _ in 0..80 {
        if hub.events().await.contains(&"agent.online".to_string()) {
            back = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(back, "never back online: {:?}", hub.events().await);

    // A certificate near its end is reported once (an agent offline for
    // months cannot renew by itself).
    for _ in 0..2 {
        mb_hub::agents::check(&state, mb_hub::util::now() + time::Duration::days(725))
            .await
            .unwrap();
    }
    assert_eq!(
        hub.events()
            .await
            .iter()
            .filter(|e| *e == "agent.cert_expiring")
            .count(),
        1
    );
    agent.stop().await;
    hub.stop().await;
}

/// Phase 5: a link test measures the agent's link and its source's size;
/// the estimate uses them for a first backup and past runs afterwards.
#[tokio::test]
async fn agent_link_test_and_backup_estimates() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic.clone(), Some(&rclone)).await;
    let agent = start_agent(&hub, &restic, "linked").await;
    let src = hub.root.join("linked-src");
    std::fs::create_dir_all(src.join("d")).unwrap();
    std::fs::write(src.join("a.bin"), noise(3_000_000, 4)).unwrap();
    std::fs::write(src.join("d/b.bin"), noise(1_000_000, 5)).unwrap();
    let source = hub
        .source(
            "linked-files",
            json!({ "agent_id": agent.id, "paths": [src] }),
        )
        .await;

    let e = hub
        .get(&format!("/api/v1/backup-jobs/{source}/estimate"))
        .await;
    assert_eq!(e["basis"], "unknown", "{e}");

    let (s, r) = hub
        .post(
            &format!("/api/v1/agents/{}/probe", agent.id),
            json!({ "source_id": source }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert!(r["up_bytes_per_s"].as_f64().unwrap() > 1e6, "{r}");
    assert!(r["down_bytes_per_s"].as_f64().unwrap() > 1e6, "{r}");
    assert!(r["rtt_ms"].as_f64().unwrap() < 1000.0, "{r}");
    assert_eq!(
        r["size"],
        json!({ "bytes": 4_000_000, "files": 2, "complete": true })
    );
    let a = &hub.get("/api/v1/agents").await[0];
    assert!(a["link"]["measured_at"].is_string(), "{a}");

    let e = hub
        .get(&format!("/api/v1/backup-jobs/{source}/estimate"))
        .await;
    assert_eq!(e["basis"], "size_and_link", "{e}");
    assert_eq!(e["expected_bytes"], 4_000_000);
    assert!(e["seconds"].as_u64().unwrap() >= 15, "{e}");

    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, nas) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "nas", "path": target }),
        )
        .await;
    let nas = nas["id"].as_str().unwrap().to_string();
    let r = hub.backup(&source, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let e = hub
        .get(&format!("/api/v1/backup-jobs/{source}/estimate"))
        .await;
    assert_eq!(e["basis"], "history", "{e}");
    assert!(e["expected_bytes"].as_u64().unwrap() >= 4_000_000, "{e}");

    // A source on another agent, or none, is refused.
    let (s, _) = hub
        .post(
            &format!("/api/v1/agents/{}/probe", agent.id),
            json!({ "source_id": "nope" }),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    agent.stop().await;
    hub.stop().await;
}

/// The contents of every file below `dir`, lossily as text.
fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else if let Ok(b) = std::fs::read(&p) {
            out.push(String::from_utf8_lossy(&b).into_owned());
        }
    }
    out
}

/// Phase 5: an agent enrols with a one-time token, backs up files and a
/// command's output through the hub's relay into a folder destination,
/// runs hooks, and is refused once revoked.
#[tokio::test]
async fn agent_enrols_backs_up_files_and_a_command_and_is_revoked() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic.clone(), Some(&rclone)).await;
    let addr = loop {
        if let Some(a) = hub.state.agent_addr.get() {
            break *a;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let url = format!("https://127.0.0.1:{}", addr.port());
    let (s, tok) = hub
        .post("/api/v1/agents/tokens", json!({ "name": "web-1" }))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{tok}");
    assert!(
        tok["install"]["linux"]
            .as_str()
            .unwrap()
            .contains("--pinnedpubkey 'sha256//")
    );
    let token = tok["token"].as_str().unwrap().to_string();
    // The installer fetches the CA with a pinned key; here it is read directly.
    let ca = hub.root.join("data/agents/ca.crt");
    let adir = hub.root.join("agent");
    assert!(
        mb_agent::enroll(
            &adir,
            &url,
            mb_agent::CaSource::File(&ca),
            "mba_wrong",
            &restic
        )
        .await
        .is_err()
    );
    let e = mb_agent::enroll(&adir, &url, mb_agent::CaSource::File(&ca), &token, &restic)
        .await
        .unwrap();
    assert_eq!(e.name, "web-1");
    assert!(
        mb_agent::enroll(
            &hub.root.join("agent2"),
            &url,
            mb_agent::CaSource::File(&ca),
            &token,
            &restic
        )
        .await
        .is_err(),
        "a token works once"
    );
    // DOS-04: wrong tokens are limited per address (two were used above);
    // after five, even a good token from there waits.
    for _ in 0..3 {
        assert!(
            mb_agent::enroll(
                &hub.root.join("agent3"),
                &url,
                mb_agent::CaSource::File(&ca),
                "mba_wrong",
                &restic
            )
            .await
            .is_err()
        );
    }
    let (_, tok2) = hub
        .post("/api/v1/agents/tokens", json!({ "name": "web-2" }))
        .await;
    let limited = mb_agent::enroll(
        &hub.root.join("agent3"),
        &url,
        mb_agent::CaSource::File(&ca),
        tok2["token"].as_str().unwrap(),
        &restic,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{limited:#}").contains("429")
            || format!("{limited:#}").to_lowercase().contains("too many"),
        "{limited:#}"
    );
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(adir.join("client.pem"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let agent = mb_agent::Agent::load(&adir, restic.clone(), hub.root.join("agent-work")).unwrap();
    let (astop, arx) = oneshot::channel::<()>();
    let agent_task = tokio::spawn(async move {
        agent
            .run(async {
                let _ = arx.await;
            })
            .await
    });
    let mut online = false;
    for _ in 0..200 {
        let list = hub.get("/api/v1/agents").await;
        if list[0]["online"] == true && list[0]["host"]["os"] == "linux" {
            online = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(online, "{}", hub.get("/api/v1/agents").await);

    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, nas) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "nas", "path": target }),
        )
        .await;
    let nas = nas["id"].as_str().unwrap().to_string();

    // Files on the agent's machine.
    let src = hub.root.join("agent-src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.txt"), noise(100_000, 3)).unwrap();
    std::fs::write(src.join("sub/b.txt"), b"hello").unwrap();
    let files = hub
        .source(
            "agent-files",
            json!({ "agent_id": e.agent_id, "paths": [src] }),
        )
        .await;
    let r = hub.backup(&files, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert_eq!(r["job"]["result"]["summary"]["files_new"], 2, "{r}");
    let log = r["log"].to_string();
    assert!(log.contains("handing the backup to agent web-1"), "{log}");
    // The hub still checks and catalogues the repository itself.
    assert!(log.contains("checking repository structure"), "{log}");
    let again = hub.backup(&files, &nas).await;
    assert_eq!(again["job"]["result"]["summary"]["files_new"], 0, "{again}");
    let out = hub.root.join("restored-files");
    let rr = hub.restore_latest(&files, &nas, &out).await;
    assert_eq!(rr["job"]["state"], "succeeded", "{rr}");
    assert_eq!(
        std::fs::read(out.join(src.strip_prefix("/").unwrap()).join("sub/b.txt")).unwrap(),
        b"hello"
    );

    // Restore onto the agent's own machine.
    let snaps = hub
        .get(&format!("/api/v1/snapshots?source_id={files}"))
        .await;
    let snap = snaps
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["status"] == "present")
        .unwrap()
        .clone();
    let on_agent = hub.root.join("restored-on-agent");
    let (s, job) = hub
        .post(
            &format!(
                "/api/v1/repositories/{}/snapshots/{}/restore",
                snap["repo_id"].as_str().unwrap(),
                snap["id"].as_str().unwrap()
            ),
            json!({ "target": on_agent, "agent_id": e.agent_id }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{job}");
    let r = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert!(r["log"].to_string().contains("restores into"), "{r}");
    assert_eq!(
        std::fs::read(
            on_agent
                .join(src.strip_prefix("/").unwrap())
                .join("sub/b.txt")
        )
        .unwrap(),
        b"hello"
    );
    // Never over existing files.
    let (_, job) = hub
        .post(
            &format!(
                "/api/v1/repositories/{}/snapshots/{}/restore",
                snap["repo_id"].as_str().unwrap(),
                snap["id"].as_str().unwrap()
            ),
            json!({ "target": on_agent, "agent_id": e.agent_id }),
        )
        .await;
    let r = hub.wait_job(job["id"].as_str().unwrap()).await;
    assert_eq!(r["job"]["state"], "failed", "{r}");
    assert!(
        r["job"]["error"].as_str().unwrap().contains("not empty"),
        "{r}"
    );

    // A command's output (a database dump, say), with a before-hook.
    let dump = hub
        .source(
            "agent-dump",
            json!({
                "agent_id": e.agent_id,
                "producer": { "kind": "command", "filename": "app.sql", "command": ["/bin/echo", "CREATE TABLE t;"] },
                "hooks": { "before": ["/bin/true"], "after": ["/bin/true"] }
            }),
        )
        .await;
    let r = hub.backup(&dump, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let out = hub.root.join("restored-dump");
    let rr = hub.restore_latest(&dump, &nas, &out).await;
    assert_eq!(rr["job"]["state"], "succeeded", "{rr}");
    assert_eq!(
        std::fs::read_to_string(out.join("app.sql")).unwrap(),
        "CREATE TABLE t;\n"
    );

    // A failing before-hook stops the backup with a clear reason.
    let hooked = hub
        .source(
            "agent-hooked",
            json!({ "agent_id": e.agent_id, "paths": [src], "hooks": { "before": ["/bin/false"] } }),
        )
        .await;
    let r = hub.backup(&hooked, &nas).await;
    assert_eq!(r["job"]["state"], "failed", "{r}");
    assert!(
        r["job"]["error"]
            .as_str()
            .unwrap()
            .contains("before the backup failed"),
        "{r}"
    );

    // Revoked: its sources are disabled and the agent is refused.
    let (s, _) = hub
        .post(&format!("/api/v1/agents/{}/revoke", e.agent_id), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let src_row = hub.get(&format!("/api/v1/backup-jobs/{files}")).await;
    assert_eq!(src_row["source"]["enabled"], false, "{src_row}");
    let again = mb_agent::Agent::load(&adir, restic.clone(), hub.root.join("agent-work")).unwrap();
    let err = again.poll().await.unwrap_err();
    assert!(format!("{err:#}").contains("revoked"), "{err:#}");
    let _ = astop.send(());
    let _ = agent_task.await;
    hub.stop().await;
}

/// Phase 5 step 5 on the machine running the test (needs root, Incus with
/// a running container `mbt1` holding /root/marker, and libvirt with a
/// running guest `mbvm1`; set MB_TEST_GUESTS=1): the agent lists them,
/// backs them up (one snapshot per guest; libvirt through an overlay that
/// is merged back), and restores each as a new guest.
#[tokio::test]
async fn agent_backs_up_and_restores_incus_and_libvirt_guests() {
    if std::env::var("MB_TEST_GUESTS").is_err() {
        eprintln!("MB_TEST_GUESTS not set; skipping");
        return;
    }
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic.clone(), Some(&rclone)).await;
    let agent = start_agent(&hub, &restic, "kvm-host").await;
    let target = hub.root.join("nas");
    std::fs::create_dir_all(&target).unwrap();
    let (_, nas) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "nas", "path": target }),
        )
        .await;
    let nas = nas["id"].as_str().unwrap().to_string();
    let sh = |cmd: &str| {
        let o = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };

    // Inventory: both guests and the host's file systems.
    let inv = hub
        .get(&format!(
            "/api/v1/agents/{}/inventory?refresh=true",
            agent.id
        ))
        .await;
    let guests = inv["inventory"]["guests"].as_array().unwrap();
    let find = |p: &str, id: &str| {
        guests
            .iter()
            .find(|g| g["platform"] == p && g["id"] == id)
            .cloned()
    };
    let ct = find("incus", "mbt1").expect("mbt1 listed");
    assert_eq!(ct["kind"], "container");
    assert_eq!(ct["state"], "running");
    let vm = find("libvirt", "mbvm1").expect("mbvm1 listed");
    assert_eq!(vm["modes"], json!(["snapshot", "stop"]), "{vm}");
    assert!(
        inv["inventory"]["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["path"] == "/")
    );
    // Cached for the picker.
    let again = hub
        .get(&format!("/api/v1/agents/{}/inventory", agent.id))
        .await;
    assert_eq!(again["taken_at"], inv["taken_at"]);

    // A guest source needs an agent and a selection.
    let (s, _) = hub
        .post("/api/v1/backup-jobs", json!({ "name": "x", "policy_id": "nope",
               "producer": { "kind": "guests", "platform": "incus", "include": [] }, "agent_id": agent.id }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Incus, live.
    let cts = hub
        .source("cts", json!({ "agent_id": agent.id,
                "producer": { "kind": "guests", "platform": "incus", "include": ["mbt1"], "mode": "snapshot" } }))
        .await;
    let r = hub.backup(&cts, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert_eq!(r["job"]["result"]["guests"][0]["name"], "mbt1", "{r}");
    let snaps = hub.get(&format!("/api/v1/snapshots?source_id={cts}")).await;
    let ct_snap = snaps[0].clone();
    assert!(
        ct_snap["tags"]
            .as_array()
            .unwrap()
            .contains(&json!("mb-guest=incus:mbt1")),
        "{ct_snap}"
    );
    assert!(
        ct_snap["tags"]
            .as_array()
            .unwrap()
            .contains(&json!("mb-guest-kind=container"))
    );

    // Stop mode: stopped for the backup, running again afterwards.
    let stop = hub
        .source("cts-stop", json!({ "agent_id": agent.id,
                "producer": { "kind": "guests", "platform": "incus", "include": ["mbt1"], "mode": "stop" } }))
        .await;
    let r = hub.backup(&stop, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert!(r["log"].to_string().contains("stopping mbt1"), "{r}");
    assert_eq!(sh("incus list mbt1 -f csv -c s"), "RUNNING");

    // libvirt, all guests, live: the overlay is merged back afterwards.
    let vms = hub
        .source("vms", json!({ "agent_id": agent.id,
                "producer": { "kind": "guests", "platform": "libvirt", "all": true, "exclude": ["mbvm1-copy"] } }))
        .await;
    let r = hub.backup(&vms, &nas).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert!(r["log"].to_string().contains("disks merged back"), "{r}");
    assert!(
        sh("virsh -c qemu:///system domblklist mbvm1")
            .contains("/var/lib/libvirt/images/mbvm1.qcow2"),
        "back on its own image"
    );
    assert_eq!(sh("virsh -c qemu:///system domstate mbvm1"), "running");
    let vm_snap = hub.get(&format!("/api/v1/snapshots?source_id={vms}")).await[0].clone();

    // A selection that matches nothing fails with a reason.
    let none = hub
        .source(
            "none",
            json!({ "agent_id": agent.id,
                "producer": { "kind": "guests", "platform": "incus", "include": ["no-such"] } }),
        )
        .await;
    let r = hub.backup(&none, &nas).await;
    assert_eq!(r["job"]["state"], "failed");
    assert!(
        r["job"]["error"].as_str().unwrap().contains("matches"),
        "{r}"
    );

    // Restores as new guests; an existing name is refused.
    let restore = |snap: &Value, new_id: &str| {
        let path = format!(
            "/api/v1/repositories/{}/snapshots/{}/restore-guest",
            snap["repo_id"].as_str().unwrap(),
            snap["id"].as_str().unwrap()
        );
        let body = json!({ "new_id": new_id, "start": true });
        let hub = &hub;
        async move { hub.post(&path, body).await }
    };
    let (s, j) = restore(&ct_snap, "mbt1").await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let r = hub.wait_job(j["id"].as_str().unwrap()).await;
    assert_eq!(r["job"]["state"], "failed", "{r}");
    assert!(
        r["job"]["error"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{r}"
    );

    let (_, j) = restore(&ct_snap, "mbt1-copy").await;
    let r = hub.wait_job(j["id"].as_str().unwrap()).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert_eq!(sh("incus exec mbt1-copy -- cat /root/marker"), "hello");
    sh("incus delete -f mbt1-copy");

    let (_, j) = restore(&vm_snap, "mbvm1-copy").await;
    let r = hub.wait_job(j["id"].as_str().unwrap()).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    assert!(
        sh("virsh -c qemu:///system domblklist mbvm1-copy")
            .contains("/var/lib/libvirt/images/mbvm1-copy/vda.qcow2")
    );
    assert_eq!(sh("virsh -c qemu:///system domstate mbvm1-copy"), "running");
    assert_ne!(
        sh("virsh -c qemu:///system domuuid mbvm1-copy"),
        sh("virsh -c qemu:///system domuuid mbvm1")
    );
    sh(
        "virsh -c qemu:///system destroy mbvm1-copy; virsh -c qemu:///system undefine mbvm1-copy; rm -rf /var/lib/libvirt/images/mbvm1-copy",
    );

    let _ = agent.stop.send(());
    let _ = agent.task.await;
}

/// ADR-013 C: the agent reports its protocol; the Agents list shows its
/// version against the hub's; the Upgrade button refuses an agent that is
/// already current, and one on a hub without signed agent files.
#[tokio::test]
async fn agent_upgrade_status_and_refusals() {
    let (Some(restic), Some(rclone)) = (restic_binary(), rclone_binary()) else {
        eprintln!("restic or rclone missing; skipping");
        return;
    };
    let hub = start(restic.clone(), Some(&rclone)).await;
    let agent = start_agent(&hub, &restic, "upgr").await;
    let list = hub.get("/api/v1/agents").await;
    let a = list
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == agent.id.as_str())
        .unwrap()
        .clone();
    assert_eq!(a["host"]["protocol"], mb_proto::agent::PROTOCOL, "{a}");
    assert_eq!(a["upgrade"]["status"], "current", "{a}");
    assert_eq!(a["upgrade"]["hub_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(a["upgrade"]["can_upgrade"], false);
    let (s, r) = hub
        .post(&format!("/api/v1/agents/{}/upgrade", agent.id), json!({}))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    assert!(r.to_string().contains("already runs"), "{r}");
    let (s, _) = hub
        .post("/api/v1/agents/no-such-agent/upgrade", json!({}))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    agent.stop().await;
}

/// A backup job chooses the folder its backups go to on a storage
/// (owner 2026-12-29): listed below the storage's own folder, made by the
/// first backup, and kept for the backups already there when changed.
#[tokio::test]
async fn a_job_keeps_its_backups_in_the_folder_it_chose() {
    let Some(restic) = restic_binary() else {
        return;
    };
    let hub = start(restic, None).await;
    let place = hub.root.join("nas");
    std::fs::create_dir_all(place.join("Backups/old")).unwrap();
    std::fs::create_dir_all(place.join("Photos")).unwrap();
    let dest = hub
        .connection("nas", json!({ "kind": "local_path", "path": place }), None)
        .await;

    // The folders inside the storage, from its own folder down.
    let (s, r) = hub
        .post(&format!("/api/v1/destinations/{dest}/folders"), json!({}))
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["folders"], json!(["Backups", "Photos"]), "{r}");
    let (_, r) = hub
        .post(
            &format!("/api/v1/destinations/{dest}/folders"),
            json!({ "path": "Backups/hub" }),
        )
        .await;
    assert_eq!(r["exists"], false, "a new folder: {r}");
    let (s, _) = hub
        .post(
            &format!("/api/v1/destinations/{dest}/folders"),
            json!({ "path": "../etc" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("data.bin"), noise(50_000, 9)).unwrap();
    let mut folders = serde_json::Map::new();
    folders.insert(dest.clone(), json!("/Backups/hub/"));
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    let bad = json!({ "name": "x", "paths": [src], "policy_id": pol["id"], "dest_folders": { dest.clone(): "a/../b" } });
    let (s, _) = hub.post("/api/v1/backup-jobs", bad).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, job) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "docs", "paths": [src], "policy_id": pol["id"], "dest_folders": folders }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");
    assert_eq!(
        job["dest_folders"][&dest], "Backups/hub",
        "normalised: {job}"
    );
    let id = job["id"].as_str().unwrap().to_string();
    round_trip(&hub, &id, &src, &dest, "folder").await;
    assert!(
        place
            .join(format!("Backups/hub/magpiebox/repos/{id}/config"))
            .exists()
    );

    // Another folder later: the backups already there stay where they are.
    let mut body = job.clone();
    for k in ["id", "kind", "created_at", "updated_at"] {
        body.as_object_mut().unwrap().remove(k);
    }
    body["dest_folders"] = json!({ dest.clone(): "Elsewhere" });
    let at = format!("/api/v1/backup-jobs/{id}");
    let (s, r) = hub.call(reqwest::Method::PUT, &at, body).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let j = hub.backup(&id, &dest).await;
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    assert!(!place.join("Elsewhere").exists());
    hub.stop().await;
}

#[tokio::test]
async fn a_speed_limit_slows_network_storage_only() {
    let Some(restic) = restic_binary() else {
        return;
    };
    let Some(rs) = tool("MB_TEST_REST_SERVER", "/usr/bin/restic-rest-server") else {
        eprintln!("rest-server missing; skipping");
        return;
    };
    let hub = start(restic, None).await;
    let src = hub.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    // Random data: restic cannot compress it, so 2 MiB really travel.
    std::fs::write(src.join("data.bin"), noise(2 << 20, 21)).unwrap();

    // Limits are checked: 0 (none) or 16 KiB/s and up, known fields only.
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "p", "keep_last": 1, "guard_keep_newest": 1, "guard_min_age_days": 0 }),
        )
        .await;
    for bad in [
        json!({ "upload_kib": 5 }),
        json!({ "download_kib": 20_000_000u64 }),
        json!({ "up": 100 }),
    ] {
        let (s, r) = hub
            .post(
                "/api/v1/backup-jobs",
                json!({ "name": "x", "paths": [src], "policy_id": pol["id"], "bandwidth": bad }),
            )
            .await;
        assert!(s.is_client_error(), "{bad} accepted: {r}");
    }
    let limit = json!({ "upload_kib": 64, "download_kib": 64 });
    let (s, job) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "slow", "paths": [src], "policy_id": pol["id"], "bandwidth": limit }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");
    assert_eq!(job["bandwidth"], limit, "{job}");
    let id = job["id"].as_str().unwrap().to_string();

    // An edit that leaves the limits out keeps them.
    let mut body = job.clone();
    for k in ["id", "kind", "created_at", "updated_at", "bandwidth"] {
        body.as_object_mut().unwrap().remove(k);
    }
    let (s, r) = hub
        .call(
            reqwest::Method::PUT,
            &format!("/api/v1/backup-jobs/{id}"),
            body,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["bandwidth"], limit, "{r}");

    // A folder on the hub itself: full speed despite the limit.
    let place = hub.root.join("local");
    std::fs::create_dir_all(&place).unwrap();
    let local = hub
        .connection("here", json!({ "kind": "local_path", "path": place }), None)
        .await;
    let t = std::time::Instant::now();
    let j = hub.backup(&id, &local).await;
    let fast = t.elapsed();
    assert_eq!(j["job"]["state"], "succeeded", "{j}");

    // A rest-server over the network: 2 MiB at 64 KiB/s takes 32 s or more.
    let port = free_port();
    let _rest = serve(
        Command::new(&rs)
            .arg("--path")
            .arg(hub.root.join("rest"))
            .args(["--listen", &format!("127.0.0.1:{port}"), "--no-auth"]),
        port,
    )
    .await;
    let rest = hub
        .connection(
            "rest",
            json!({ "kind": "rest", "url": format!("http://127.0.0.1:{port}/") }),
            None,
        )
        .await;
    let t = std::time::Instant::now();
    let j = hub.backup(&id, &rest).await;
    let slow = t.elapsed();
    assert_eq!(j["job"]["state"], "succeeded", "{j}");
    // The same job, the same work: only the upload is slower (2 MiB at
    // 64 KiB/s is 32 s); were the folder limited too, both would match.
    // Half of that is the margin: the rest of a run (checks, the hub's
    // own steps) varies by several seconds on slow CI machines.
    assert!(
        slow >= fast + Duration::from_secs(16),
        "upload limit not applied to the network only: folder {fast:?}, rest-server {slow:?}"
    );

    // Restores read back at the download limit, and the data is intact.
    let t = std::time::Instant::now();
    let r = hub
        .restore_latest(&id, &local, &hub.root.join("from-folder"))
        .await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let fast = t.elapsed();
    let out = hub.root.join("restored");
    let t = std::time::Instant::now();
    let r = hub.restore_latest(&id, &rest, &out).await;
    assert_eq!(r["job"]["state"], "succeeded", "{r}");
    let slow = t.elapsed();
    assert!(
        slow >= fast + Duration::from_secs(16),
        "download limit not applied: folder {fast:?}, rest-server {slow:?}"
    );
    assert_eq!(
        std::fs::read(out.join(src.strip_prefix("/").unwrap()).join("data.bin")).unwrap(),
        std::fs::read(src.join("data.bin")).unwrap()
    );
    hub.stop().await;
}
