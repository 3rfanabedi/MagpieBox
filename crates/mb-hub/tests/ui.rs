//! The web UI in a real browser (Phase 6): headless Chromium driven by
//! `scripts/ui-check.py` against a hub with fake disks. Every page opens
//! without a console error at desktop and phone width, and the plug-in
//! assistant follows a disk from the shelf to "safe to remove".
//!
//! Needs Chromium (`MB_TEST_CHROMIUM`, else `chromium`, `chromium-browser`
//! or `google-chrome` on the PATH) and python3; skipped without them
//! unless `MB_REQUIRE_CHROMIUM=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![recursion_limit = "256"]

use std::{path::PathBuf, process::Stdio, time::Duration};

use mb_disk::fake::{FakeDisks, blank_usb_disk, healthy_smart};
use mb_hub::{
    app,
    config::{Config, TlsMode},
    crypto::KdfParams,
};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
};

const PASSWORD: &str = "admin password 123";
const PASSPHRASE: &str = "vault passphrase 456";
const SIZE: u64 = 4_000_787_030_016;

fn chromium_present() -> bool {
    let found = std::env::var_os("MB_TEST_CHROMIUM").is_some()
        || ["chromium", "chromium-browser", "google-chrome"]
            .iter()
            .any(|c| {
                std::env::var_os("PATH")
                    .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(c).is_file()))
            });
    assert!(
        found || std::env::var("MB_REQUIRE_CHROMIUM").is_err(),
        "MB_REQUIRE_CHROMIUM is set but no Chromium was found"
    );
    found
}

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ui-check.py")
}

struct Hub {
    base: String,
    token: String,
    cookie: PathBuf,
    fake: FakeDisks,
    stop: oneshot::Sender<()>,
    _dir: tempfile::TempDir,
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

    /// Run the browser through `steps`; `on_say` is called for each
    /// `{"say": …}` step while the browser waits.
    async fn browse(&self, steps: Value, width: u32, mut on_say: impl AsyncFnMut(&str)) {
        // One browser at a time: several at once overload small CI runners.
        static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one = ONE.lock().await;
        let file = self._dir.path().join("steps.json");
        std::fs::write(&file, steps.to_string()).unwrap();
        let mut child = tokio::process::Command::new("python3")
            .arg("-I")
            .arg(script())
            .arg(&self.base)
            .arg(&self.cookie)
            .arg(&file)
            .arg(width.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut out = String::new();
        while let Some(l) = lines.next_line().await.unwrap() {
            out.push_str(&l);
            out.push('\n');
            if let Some(what) = l.strip_prefix("@@") {
                on_say(what).await;
                stdin.write_all(b"go\n").await.unwrap();
            }
        }
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use tokio::io::AsyncReadExt;
            let _ = e.read_to_string(&mut err).await;
        }
        let status = child.wait().await.unwrap();
        assert!(
            status.success(),
            "UI check failed at {width} px:\n{out}\n{err}"
        );
    }
}

async fn start() -> Hub {
    start_named("site-a").await
}

async fn start_named(name: &str) -> Hub {
    start_with(name, std::env::var_os("MB_TEST_RESTIC").map(PathBuf::from)).await
}

async fn start_with(name: &str, restic: Option<PathBuf>) -> Hub {
    start_custom(name, restic, |_| {}).await
}

async fn start_custom(name: &str, restic: Option<PathBuf>, tweak: impl FnOnce(&mut Config)) -> Hub {
    let _ = rustls::crypto::ring::default_provider().install_default();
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
    cfg.site.name = name.into();
    cfg.peers.allow_http = true;
    cfg.peers.sync_seconds = 3600;
    if let Some(r) = restic {
        cfg.backup.restic = r;
    }
    tweak(&mut cfg);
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
    tokio::spawn(async move {
        app::run_on(hub, listener, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    let setup = std::fs::read_to_string(root.join("data/setup-token")).unwrap();
    let c = Client::builder().redirect(Policy::none()).build().unwrap();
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
    // A browser session (the cookie) and an API token for the test itself.
    let r = c
        .post(format!("{base}/login"))
        .form(&[("username", "admin"), ("password", PASSWORD)])
        .send()
        .await
        .unwrap();
    let session = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| v.strip_prefix("mb_session="))
        .and_then(|v| v.split(';').next())
        .expect("a session cookie")
        .to_string();
    let cookie = root.join("cookie");
    std::fs::write(&cookie, session).unwrap();
    let token: Value = Client::new()
        .post(format!("{base}/api/v1/auth/token"))
        .json(&json!({ "username": "admin", "password": PASSWORD, "name": "ui" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    Hub {
        base,
        token: token["token"].as_str().unwrap().to_string(),
        cookie,
        fake,
        stop,
        _dir: dir,
    }
}

/// Every page has a Help link to its page of docs/help, for the version the
/// hub runs, opening in a new tab (scripts/help-check.py checks the map).
const HELP_LINK: &str = "(function () { var a = document.querySelector('a.app-top-help'); \
    if (!a) throw new Error('no Help link on ' + location.hash); \
    var m = /^https:\\/\\/github\\.com\\/3rfanabedi\\/MagpieBox\\/blob\\/(v\\d+\\.\\d+\\.\\d+|main)\\/docs\\/help\\/[A-Za-z-]+\\.md(#[a-z0-9-]+)?$/.test(a.href); \
    if (!m || a.target !== '_blank' || !/noopener/.test(a.rel)) throw new Error('bad Help link ' + a.href + ' on ' + location.hash); \
    return location.hash + ' -> ' + a.href.split('/docs/help/')[1]; })()";

#[tokio::test(flavor = "multi_thread")]
async fn pages_open_and_the_plug_in_assistant_follows_a_disk() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;

    // A registered disk, ejected and unplugged: on the shelf.
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake
        .plug(blank_usb_disk("sdb", "UI-1", SIZE), healthy_smart("UI-1"));
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.quick_scan(&id).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{id}/approve-format"),
            json!({ "serial": "UI-1", "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "ready")
        .await;
    let (s, b) = hub
        .post(&format!("/api/v1/disks/{id}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
    let unplugged = hub.fake.unplug("sdb").unwrap();
    for _ in 0..200 {
        let v = hub.get(&format!("/api/v1/disks/{id}")).await;
        if v["disk"]["state"] == "on_shelf" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A backup job, for the job page and the Copies page.
    let folder = hub._dir.path().join("books");
    std::fs::create_dir_all(&folder).unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (s, job) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "books", "paths": [folder], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");
    let jid = job["id"].as_str().unwrap().to_string();

    // Every page, at desktop and phone width.
    let pages = [
        ("copies", "Copies of every backup job"),
        ("reports", "Disk ageing"),
        (&*format!("source/{jid}/copies"), "Copy rule"),
        ("overview", "Overview"),
        ("disks", "USB disks plugged in"),
        ("disks/online", "Online storage reachable"),
        ("disks/plug", "MagpieBox asks for a shelf disk"),
        ("disks/devices", "Allow-rules"),
        ("disks/labels", "Disk labels"),
        (&*format!("disk/{id}"), "MBX-01"),
        ("plug", "Plug-in assistant"),
        ("sources", "Sources ready"),
        ("source-new", "Kind of source"),
        ("location-new", "A database server"),
        ("storage-new", "Kind of storage"),
        ("jobs", "Backup jobs"),
        ("job-new", "What to back up"),
        ("schedules", "past backups and planned runs"),
        ("verification", "Verification"),
        ("catalogue", "Snapshots"),
        ("sites", "This hub"),
        ("logs", "Activity"),
        ("notifications", "Notifications"),
        ("settings", "My account"),
        ("settings/recovery", "Recovery Kit"),
        ("settings/updates", "Turn checks on"),
        ("more", "You and this hub"),
    ];
    let steps: Vec<Value> = pages
        .iter()
        .flat_map(|(p, t)| {
            [
                json!({ "go": p }),
                json!({ "wait_for": t }),
                json!({ "check": true }),
                json!({ "js": HELP_LINK }),
            ]
        })
        .collect();
    for width in [1280, 390] {
        hub.browse(Value::Array(steps.clone()), width, async |_| {})
            .await;
    }

    // On a phone, "More" in the bottom bar opens the list of the other
    // areas (it once led to "This page does not exist").
    hub.browse(
        json!([
            { "go": "overview" },
            { "wait_for": "Hub health" },
            { "click": "More" },
            { "wait_for": "You and this hub" },
            { "absent": "This page does not exist" },
            { "click": "Schedules & policies" },
            { "wait_for": "past backups and planned runs" },
            { "check": true },
        ]),
        390,
        async |_| {},
    )
    .await;

    // The calendar moves like any calendar: a month back and forward, back
    // to today, a week; a day opens its details.
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let today = jiff::Zoned::now().date();
    let this = format!("{} {}", MONTHS[today.month() as usize - 1], today.year());
    let next = today
        .first_of_month()
        .checked_add(jiff::Span::new().months(1))
        .unwrap();
    let next = format!("{} {}", MONTHS[next.month() as usize - 1], next.year());
    // A nightly schedule (planned runs) and some past runs that ended
    // differently (their colours).
    let (s, sc) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "nightly", "source_id": jid, "cron": "0 2 * * *",
                    "window_hours": 6, "targets": { "any": "removable" } }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sc}");
    {
        let db = rusqlite::Connection::open(hub._dir.path().join("data/hub.db")).unwrap();
        for (i, (ago, state)) in [
            (1, "succeeded"),
            (2, "failed"),
            (3, "partial"),
            (4, "missed"),
            (5, "succeeded"),
        ]
        .into_iter()
        .enumerate()
        {
            let at =
                (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * ago)).to_string();
            db.execute(
                "INSERT INTO jobs (id, kind, state, source_id, requested_by, created_at, started_at, finished_at)
                 VALUES (?1, 'backup', ?2, ?3, 'schedule', ?4, ?4, ?4)",
                rusqlite::params![format!("cal-{i}"), state, jid, at],
            )
            .unwrap();
        }
    }
    let tap = |label: &str| json!({ "js": format!("document.querySelector('button[aria-label=\"{label}\"]').click()") });
    for width in [1280, 390] {
        hub.browse(
            json!([
                { "go": "schedules/calendar" },
                { "wait_for": "Partial or missed" },
                { "wait_for": this },
                tap("Next month"),
                { "wait_for": next },
                { "click": "Today" },
                { "wait_for": this },
                { "shot": format!("calendar-month-{width}") },
                { "js": "[...document.querySelectorAll('.app-cal2-day.is-past button')].pop().click()" },
                { "wait_for": "1 ran · 0 planned" },
                { "wait_for": "Open" },
                { "shot": format!("calendar-day-{width}") },
                { "check": true },
                { "click": "Week" },
                tap("Previous week"),
                tap("Next week"),
                { "wait_for": "Today" },
                { "shot": format!("calendar-week-{width}") },
                { "check": true },
            ]),
            width,
            async |_| {},
        )
        .await;
    }

    // Add storage (Disks & storage): the details are tested before they
    // are saved: a wrong folder says "Not connected" and the form stays to
    // fix it; a change asks for a new test; Next opens only once it
    // passed. Then Sources picks it to back up from.
    // "Next" by its exact text: the Nextcloud card starts with it too.
    const NEXT: &str = "[...document.querySelectorAll('button')].find(b => b.textContent.trim() === 'Next').click()";
    let place = hub._dir.path().join("wizard-nas");
    std::fs::create_dir_all(&place).unwrap();
    hub.browse(
        json!([
            { "go": "storage-new" },
            { "wait_for": "Kind of storage" },
            { "absent": "A database server" },
            { "click": "Folder on this machine" },
            { "js": NEXT },
            { "wait_for": "Test connection" },
            { "set": ["Directory", "/nonexistent/magpiebox-wizard"] },
            { "click": "Test connection" },
            { "wait_for": "Not connected" },
            // The folder is chosen from the hub's folders, starting at
            // what is typed.
            { "set": ["Directory", hub._dir.path()] },
            { "click": "Choose a folder" },
            { "wait_for": "Folders on this hub" },
            { "wait_for": "wizard-nas" },
            { "click": "wizard-nas" },
            { "wait_for": place.display().to_string() },
            { "check": true },
            { "shot": "storage-folder-picker" },
            { "click": "Use this folder" },
            { "absent": "Folders on this hub" },
            { "wait_for": "The details changed" },
            { "click": "Test again" },
            { "wait_for": "the hub can write there" },
            { "js": NEXT },
            { "wait_for": "Name and save" },
            { "check": true },
            { "set": ["Name", "wizard-nas"] },
            { "click": "Save storage" },
            { "wait_for": "Change details" },
            // Change it: the same steps without the kind, tested again.
            { "js": "document.querySelector('a[href^=\"#storage-edit/\"]').click()" },
            { "wait_for": "Change wizard-nas" },
            { "click": "Test connection" },
            { "wait_for": "the hub can write there" },
            { "js": NEXT },
            { "wait_for": "Name and save" },
            { "set": ["Name", "nas-two"] },
            { "click": "Save changes" },
            { "wait_for": "nas-two" },
            // Storage is not a source until it is picked under Sources.
            { "go": "sources/storage" },
            { "wait_for": "Storage backed up from" },
            { "absent": "nas-two" },
            { "go": "source-new" },
            { "wait_for": "Kind of source" },
            { "absent": "Folder on this machine" },
            { "click": "Storage you already added" },
            { "js": NEXT },
            { "click": "Back up from nas-two" },
            { "wait_for": "can be read" },
            { "go": "sources/storage" },
            { "wait_for": "nas-two" },
            { "wait_for": "Not a source" },
            { "check": true },
            // The job wizard: sources to back up from, storage to store on.
            { "go": "job-new" },
            { "wait_for": "nas-two" },
            { "absent": "No sources yet" },
            { "check": true },
            // A database server is tested the same way before it is saved.
            { "go": "source-new" },
            { "wait_for": "Kind of source" },
            { "click": "A database server" },
            { "js": NEXT },
            { "wait_for": "Test the connection first" },
            { "set": ["Engine", "sqlite"] },
            { "click": "Test connection" },
            { "wait_for": "Not connected" },
            { "check": true },
        ]),
        390,
        async |_| {},
    )
    .await;

    // The job wizard on to "Store on": the storage added above is offered,
    // and the folder the job keeps its backups in is chosen inside it.
    std::fs::create_dir_all(place.join("Backups")).unwrap();
    hub.browse(
        json!([
            { "go": "job-new" },
            { "wait_for": "nas-two" },
            { "click": "This hub" },
            { "js": NEXT },
            { "set": ["Or type paths (one per line)", "/etc"] },
            { "js": NEXT },
            { "wait_for": "Limit the network speed" },
            { "absent": "Upload (Mbit/s)" },
            { "tick": "Limit the network speed" },
            { "wait_for": "Upload (Mbit/s)" },
            { "set": ["Upload (Mbit/s)", "20"] },
            { "set": ["Download (Mbit/s)", "fast"] },
            { "wait_for": "A number from 0.13 up, or empty for no limit." },
            { "set": ["Download (Mbit/s)", ""] },
            { "absent": "A number from 0.13 up" },
            { "check": true },
            { "shot": "job-speed-limit" },
            { "js": NEXT },
            { "wait_for": "↑ 20 Mbit/s" },
            { "wait_for": "Store the backups on" },
            { "set": ["Store the backups on", "pick"] },
            { "wait_for": "nas-two" },
            { "absent": "No storage yet" },
            { "tick": "nas-two" },
            { "wait_for": "Folder: the top" },
            { "click": "Choose a folder" },
            { "wait_for": "Folder on nas-two" },
            { "click": "Backups" },
            { "wait_for": "Backups go to: Backups/magpiebox/repos" },
            { "check": true },
            { "shot": "job-folder-picker" },
            { "click": "Use this folder" },
            { "absent": "Folder on nas-two" },
            { "wait_for": "Folder: Backups" },
            { "js": NEXT },
            { "wait_for": "nas-two › Backups" },
            { "check": true },
        ]),
        1280,
        async |_| {},
    )
    .await;

    // Find a file: nothing is backed up in this test, so the index answers
    // with nothing, and says so.
    hub.browse(
        json!([
            { "go": "catalogue/find" },
            { "wait_for": "Find a file" },
            { "set": ["File or folder name", "invoice"] },
            { "click": "Search" },
            { "wait_for": "Nothing with that name in the index." },
            { "check": true },
        ]),
        390,
        async |_| {},
    )
    .await;

    // An ntfy channel and the heartbeat card on the Notifications page.
    hub.browse(
        json!([
            { "go": "notifications" },
            { "wait_for": "Heartbeat" },
            { "click": "Add channel" },
            { "set": ["Kind", "ntfy"] },
            { "set": ["Name", "phone"] },
            { "set": ["Topic", "magpiebox-test-7f3k2"] },
            { "check": true },
            { "click": "Add channel" },
            { "wait_for": "https://ntfy.sh/magpiebox-test-7f3k2" },
        ]),
        1280,
        async |_| {},
    )
    .await;

    // A copy rule set in the browser: the job has no copy, so it is short.
    hub.browse(
        json!([
            { "go": "copies" },
            { "wait_for": "No rule" },
            { "click": "Set rule" },
            { "wait_for": "Copy rule for books" },
            { "set": ["Copies", "2"] },
            { "set": ["Offsite", "1"] },
            { "check": true },
            { "click": "Save rule" },
            { "wait_for": "Too few copies" },
            { "expect": "0 of 2 copies, 0 of 1 offsite copies" },
            { "expect": "2 copies, 1 offsite" },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let rule = hub.get("/api/v1/assurance/copies").await;
    assert_eq!(rule[0]["rule"]["copies"], 2, "{rule}");

    // Restore drills turned on from the job page (off by default).
    hub.browse(
        json!([
            { "go": format!("source/{jid}/copies") },
            { "wait_for": "Restore drills" },
            { "expect": "Off. A drill reads a sample" },
            { "click": "Turn on…" },
            { "tick": "Run restore drills" },
            { "set": ["Every (days)", "14"] },
            { "check": true },
            { "click": "Save" },
            { "wait_for": "every 14 days" },
            { "go": "verification/drills" },
            { "wait_for": "Restore drills" },
            { "expect": "books" },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let d = hub.get("/api/v1/assurance/copies").await;
    assert_eq!(d[0]["drill"]["every_days"], 14, "{d}");

    // The assistant: plug in, nothing waits, eject, safe to remove.
    let mut replug = Some(unplugged);
    hub.browse(
        json!([
            { "go": format!("plug/{id}") },
            { "wait_for": "Plug in MBX-01" },
            { "expect": "Waiting for the disk" },
            { "say": "plug-in" },
            { "wait_for": "MBX-01 is done", "max": 20 },
            { "expect": "Nothing is waiting for this disk." },
            { "click": "Safe eject" },
            { "wait_for": "Safe to remove MBX-01", "max": 20 },
        ]),
        1280,
        async |what| {
            assert_eq!(what, "plug-in");
            hub.fake.replug(replug.take().unwrap());
        },
    )
    .await;
    let v = hub.get(&format!("/api/v1/disks/{id}")).await;
    assert_eq!(v["disk"]["state"], "on_shelf", "{v}");
    let _ = hub.stop.send(());
}

/// Linking two hubs in the browser: hub A asks, both pages show the same
/// code, B's admin approves and shares a folder, A's admin confirms, and A
/// shows B's folder under "At other sites".
#[tokio::test(flavor = "multi_thread")]
async fn smart_numbers_are_accepted_on_the_disk_page() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let mut smart = healthy_smart("UI-2");
    smart.pending_sectors = Some(1);
    hub.fake.plug(blank_usb_disk("sdb", "UI-2", SIZE), smart);
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.quick_scan(&id).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{id}/approve-format"),
            json!({ "serial": "UI-2", "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "ready")
        .await;
    let steps = json!([
        { "go": format!("disk/{id}") },
        { "wait_for": "1 sectors pending reallocation" },
        { "click": "Accept these SMART numbers" },
        { "wait_for": "Type accept to confirm" },
        { "check": true },
        { "set": ["Type accept to confirm", "accept"] },
        { "click": "Accept" },
        { "wait_for": "SMART numbers accepted" },
        { "expect": "1 pending" },
        { "expect": "Healthy" },
        { "click": "Stop accepting SMART numbers" },
        { "wait_for": "Accepted SMART numbers cleared" },
        { "absent": "Stop accepting SMART numbers" },
    ]);
    hub.browse(steps, 1280, async |_| {}).await;
    let d = hub.get(&format!("/api/v1/disks/{id}")).await;
    assert_eq!(d["disk"]["health"], "warning", "{d}");
}

/// The disk page's Tools tab: a surface scan and an erase test, through
/// the buttons and the typed confirmation.
#[tokio::test(flavor = "multi_thread")]
async fn disk_tools_run_from_the_disk_page() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake
        .plug(blank_usb_disk("sdb", "UI-4", SIZE), healthy_smart("UI-4"));
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.quick_scan(&id).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{id}/approve-format"),
            json!({ "serial": "UI-4", "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "ready")
        .await;
    hub.fake.set_bad_sectors("sdb", &[42], &[]);
    let steps = json!([
        { "go": format!("disk/{id}/tools") },
        { "wait_for": "Surface scan" },
        { "check": true },
        { "click": "Start surface scan" },
        { "wait_for": "Surface scan started" },
        { "wait_for": "could not be read", "max": 20 },
        { "expect": "Sectors: 42" },
        { "click": "Erase test…" },
        { "wait_for": "Type erase MBX-01 to confirm" },
        { "set": ["Type erase MBX-01 to confirm", "erase MBX-01"] },
        { "click": "Erase and test" },
        { "wait_for": "Every sector was written and read back", "max": 30 },
        { "check": true },
        { "shot": "disk-tools" },
    ]);
    hub.browse(steps, 390, async |_| {}).await;
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "ready")
        .await;
    let v = hub.get(&format!("/api/v1/disks/{id}")).await;
    assert_eq!(v["disk"]["name"], "MBX-01", "{v}");
}

/// A running backup's page: what it does, the bar, speed, time left, the
/// file being read, and "Stopping…" after *Stop job*. restic sits behind
/// a script that prints slow progress lines first. The script waits until
/// the browser is this test's (other UI tests may hold it for minutes), or
/// the job could be over before the page opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_backup_page_shows_live_progress_and_stops() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let restic = std::env::var_os("MB_TEST_RESTIC")
        .map(PathBuf::from)
        .or_else(|| {
            ["/usr/bin/restic", "/usr/local/bin/restic"]
                .iter()
                .map(PathBuf::from)
                .find(|p| p.exists())
        });
    let Some(restic) = restic else {
        eprintln!("restic not found; skipping");
        return;
    };
    let tools = tempfile::tempdir().unwrap();
    let slow = tools.path().join("slow-restic");
    let gate = tools.path().join("browser-ready");
    let mut body = format!(
        "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = backup ]; then\n\
         n=0; while [ ! -e '{}' ] && [ $n -lt 6000 ]; do sleep 0.1; n=$((n+1)); done\n",
        gate.display()
    );
    for i in 1..=100u64 {
        body.push_str(&format!(
            "echo '{{\"message_type\":\"status\",\"seconds_elapsed\":{i},\"seconds_remaining\":{r},\"percent_done\":{p},\"total_files\":100,\"files_done\":{i},\"total_bytes\":100000000,\"bytes_done\":{b},\"current_files\":[\"/data/photos/holiday-{i}.jpg\"]}}'\nsleep 0.3\n",
            r = 100 - i,
            p = i as f64 / 100.0,
            b = i * 1_000_000
        ));
    }
    body.push_str(&format!("fi; done\nexec '{}' \"$@\"\n", restic.display()));
    std::fs::write(&slow, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();

    let hub = start_with("site-a", Some(slow)).await;
    for _ in 0..200 {
        if hub.get("/api/v1/backup/status").await["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake
        .plug(blank_usb_disk("sdb", "UI-3", SIZE), healthy_smart("UI-3"));
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let disk = d["disk_id"].as_str().unwrap().to_string();
    hub.quick_scan(&disk).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{disk}/approve-format"),
            json!({ "serial": "UI-3", "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "ready")
        .await;
    let folder = hub._dir.path().join("photos");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.jpg"), b"x").unwrap();
    let (_, pol) = hub
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (_, job) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "photos", "paths": [folder], "policy_id": pol["id"] }),
        )
        .await;
    let (s, run) = hub
        .post(
            &format!("/api/v1/backup-jobs/{}/backup", job["id"].as_str().unwrap()),
            json!({ "destination_id": disk }),
        )
        .await;
    assert!(s.is_success(), "{run}");
    let id = run["id"].as_str().unwrap().to_string();
    let steps = json!([
        { "say": "ready" },
        { "go": format!("job/{id}") },
        { "wait_for": "Reading now", "max": 90 },
        { "expect": "Backing up" },
        { "expect": "/data/photos/holiday-" },
        { "wait_for": "at the average speed so far", "max": 15 },
        { "absent": "DATA ADDED" },
        { "check": true },
        { "shot": "live-job" },
        { "click": "Stop job" },
        // It may stop before the page asks again, so the answer to the click
        // is what is certain to show; the API test covers "stopping".
        { "wait_for": "Stop asked for", "max": 10 },
        { "wait_for": "Run again", "max": 60 },
    ]);
    hub.browse(steps, 390, async |_| {
        std::fs::write(&gate, b"").unwrap();
    })
    .await;
    let v = hub.get(&format!("/api/v1/jobs/{id}")).await;
    assert_eq!(v["job"]["state"], "cancelled", "{v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_hubs_are_linked_from_the_sites_page() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let a = start_named("site-a").await;
    let b = start_named("site-b").await;
    let folder = b._dir.path().join("share");
    std::fs::create_dir_all(&folder).unwrap();
    let (s, d) = b
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "hdd1", "path": folder }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{d}");

    a.browse(
        json!([
            { "go": "sites" },
            { "wait_for": "Linked hubs" },
            { "click": "Link another hub" },
            { "set": ["Find hubs on", "127.0.0.1/32"] },
            { "click": "Find hubs", "wait": 2 },
            { "wait_for": "addresses tried" },
            { "set": ["The other hub", b.base] },
            { "click": "Partner" },
            { "set": ["This hub’s address", a.base] },
            { "check": true },
            { "click": "Contact it", "wait": 2 },
            { "wait_for": "Linking with site-b: compare the code" },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let code = a.get("/api/v1/peers").await[0]["code"]
        .as_str()
        .unwrap()
        .to_string();
    b.browse(
        json!([
            { "go": "sites" },
            { "wait_for": "site-a asks to link with this hub (partner)" },
            { "expect": code },
            { "click": "Compare and approve" },
            { "wait_for": "Compare this code", "max": 3 },
            { "tick": "hdd1" },
            { "set": ["Space it may use", "5"] },
            { "check": true },
            { "click": "The code matches: link", "wait": 2 },
        ]),
        1280,
        async |_| {},
    )
    .await;
    a.browse(
        json!([
            { "go": "sites" },
            { "click": "Compare and confirm" },
            { "expect": code },
            { "click": "The code matches: link", "wait": 3 },
            { "wait_for": "partner", "max": 5 },
            { "go": "disks/sites" },
            { "wait_for": "destinations of linked hubs" },
            { "wait_for": "hdd1" },
            { "expect": "usable, up to 5 GB" },
            { "check": true },
            { "go": "sites" },
            { "click": "site-b" },
            { "wait_for": "Destinations it shares with this hub" },
            { "check": true },
        ]),
        1280,
        async |_| {},
    )
    .await;
    assert_eq!(a.get("/api/v1/peers").await[0]["state"], "active");
    assert_eq!(
        b.get("/api/v1/peers").await[0]["shares"][0]["quota_bytes"],
        5_000_000_000u64
    );
}

/// Actions through a same-organisation link in the browser: hub A turns
/// off one of B's backup jobs and asks to delete another; B's admin sees
/// the request and approves it by typing the same words.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_hub_acts_and_asks_for_approval() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let a = start_named("site-a").await;
    let b = start_named("site-b").await;
    let folder = b._dir.path().join("docs");
    std::fs::create_dir_all(&folder).unwrap();
    let (_, pol) = b
        .post("/api/v1/policies", json!({ "name": "p", "keep_daily": 7 }))
        .await;
    let (_, keep) = b
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "keep-me", "paths": [folder], "policy_id": pol["id"] }),
        )
        .await;
    let (_, gone) = b
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "old-job", "paths": [folder], "policy_id": pol["id"] }),
        )
        .await;
    // Pair by API (the browser pairing has its own test).
    let (s, p) = a
        .post(
            "/api/v1/peers",
            json!({ "url": b.base, "kind": "organisation", "our_url": a.base }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    let pid = p["id"].as_str().unwrap().to_string();
    let incoming = b.get("/api/v1/peers").await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.post(
        &format!("/api/v1/peers/{incoming}/confirm"),
        json!({ "level": "admin", "allow_destructive": true }),
    )
    .await;
    a.post(&format!("/api/v1/peers/{pid}/confirm"), json!({}))
        .await;
    a.post(&format!("/api/v1/peers/{pid}/refresh"), json!({}))
        .await;
    assert_eq!(a.get("/api/v1/peers").await[0]["state"], "active");

    a.browse(
        json!([
            { "go": format!("site/{pid}/jobs") },
            { "wait_for": "Its backup jobs" },
            { "js": "[].slice.call(document.querySelectorAll('tr')).filter(function(r){return /keep-me/.test(r.textContent)})[0].querySelector('button').parentNode.querySelectorAll('button').length" },
            { "js": "var r=[].slice.call(document.querySelectorAll('tr')).filter(function(r){return /keep-me/.test(r.textContent)})[0]; [].slice.call(r.querySelectorAll('button')).filter(function(b){return b.textContent==='Turn off'})[0].click(); 1", "wait": 2 },
            { "wait_for": "Turned off at site-b" },
            { "js": "var r=[].slice.call(document.querySelectorAll('tr')).filter(function(r){return /old-job/.test(r.textContent)})[0]; [].slice.call(r.querySelectorAll('button')).filter(function(b){return b.textContent==='Delete…'})[0].click(); 1", "wait": 1 },
            { "set": ["Type", "delete backup job old-job"] },
            { "click": "Ask for approval", "wait": 2 },
            { "wait_for": "waiting for an admin of site-b" },
            { "check": true },
        ]),
        1280,
        async |_| {},
    )
    .await;
    assert_eq!(
        b.get(&format!(
            "/api/v1/backup-jobs/{}",
            keep["id"].as_str().unwrap()
        ))
        .await["source"]["enabled"],
        false
    );
    b.browse(
        json!([
            { "go": "sites/approvals" },
            { "wait_for": "Waiting for your approval" },
            { "expect": "delete backup job old-job" },
            { "check": true },
            { "click": "Approve…" },
            { "set": ["Type", "delete backup job old-job"] },
            { "click": "Approve and do it", "wait": 2 },
            { "wait_for": "Approved and done" },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let r = Client::new()
        .get(format!(
            "{}/api/v1/backup-jobs/{}",
            b.base,
            gone["id"].as_str().unwrap()
        ))
        .bearer_auth(&b.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND, "deleted after approval");
}

/// Screenshots of the Overview with a month of history and several open
/// items, for checking the layout by eye:
/// `MB_UI_SHOTS=/some/dir cargo test -p mb-hub --test ui overview_screenshots -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn overview_screenshots() {
    let Some(shots) = std::env::var_os("MB_UI_SHOTS") else {
        eprintln!("MB_UI_SHOTS not set; skipping");
        return;
    };
    if !chromium_present() {
        return;
    }
    let hub = start().await;
    for _ in 0..200 {
        if hub.get("/api/v1/backup/status").await["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A new disk waiting for approval (a warning).
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake
        .plug(blank_usb_disk("sdb", "UI-9", SIZE), healthy_smart("UI-9"));
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let src = hub._dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), "hello").unwrap();
    let dest_dir = hub._dir.path().join("dest");
    std::fs::create_dir_all(&dest_dir).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "nas", "path": dest_dir }),
        )
        .await;
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "daily", "keep_last": 10 }),
        )
        .await;
    let mut ids = vec![];
    for (name, path) in [
        ("documents", src.clone()),
        ("photos", hub._dir.path().join("missing")),
        ("mail-server", hub._dir.path().join("mail")),
        ("database dumps", hub._dir.path().join("dumps")),
    ] {
        let (_, job) = hub
            .post(
                "/api/v1/backup-jobs",
                json!({ "name": name, "paths": [path], "policy_id": pol["id"] }),
            )
            .await;
        let (_, run) = hub
            .post(
                &format!("/api/v1/backup-jobs/{}/backup", job["id"].as_str().unwrap()),
                json!({ "destination_id": dest["id"] }),
            )
            .await;
        ids.push(run["id"].as_str().unwrap().to_string());
    }
    for id in &ids {
        for _ in 0..600 {
            let st = hub.get(&format!("/api/v1/jobs/{id}")).await["job"]["state"].clone();
            if ["succeeded", "failed", "partial"].contains(&st.as_str().unwrap_or("")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    // A month of history: copies of the first run, a few of them failed.
    {
        let db = rusqlite::Connection::open(hub._dir.path().join("data/hub.db")).unwrap();
        let now = time::OffsetDateTime::now_utc();
        for day in 1..30i64 {
            for k in 0..3i64 {
                let t = now - time::Duration::days(day) - time::Duration::hours(k * 5);
                let ts = t
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                let state = if (day * 3 + k) % 17 == 0 {
                    "failed"
                } else if (day + k) % 11 == 0 {
                    "partial"
                } else {
                    "succeeded"
                };
                db.execute(
                    "INSERT INTO jobs (id, kind, state, source_id, destination_id, repo_id, requested_by, created_at, started_at, finished_at, restic_version, result, error)
                     SELECT ?1, kind, ?2, source_id, destination_id, repo_id, requested_by, ?3, ?3, ?3, restic_version, result, NULL FROM jobs WHERE id = ?4",
                    rusqlite::params![format!("hist-{day}-{k}"), state, ts, ids[0]],
                )
                .unwrap();
            }
        }
    }
    for (w, name) in [(1440, "desktop"), (1100, "laptop"), (390, "phone")] {
        hub.browse(
            json!([
                { "go": "overview" },
                { "wait_for": "Hub health" },
                { "check": true },
                { "shot": format!("overview-{name}"), "full": true }
            ]),
            w,
            async |_| {},
        )
        .await;
    }
    let _ = shots;
    let _ = hub.stop.send(());
}

/// Notifications › Remote monitoring: the settings save, and the SNMP
/// trap channel form asks for v3 credentials. Screenshots with
/// `MB_UI_SHOTS=dir`.
#[tokio::test]
async fn remote_monitoring_settings_save_from_the_page() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    for (w, name) in [(1440, "desktop"), (390, "phone")] {
        hub.browse(
            json!([
                { "go": "notifications/monitoring" },
                { "wait_for": "OpenTelemetry (OTLP)" },
                { "wait_for": "SNMP polling" },
                // The by-hand snmpd setup is folded away under the button.
                { "js": "document.querySelectorAll('details').forEach(function (d) { d.open = true; }); 'ok'" },
                { "expect": "pass_persist ." },
                { "check": true },
                { "shot": format!("monitoring-{name}"), "full": true },
                // Every program the hub uses, under About this hub.
                { "go": "settings/about" },
                { "wait_for": "Tools on this hub" },
                // This test hub does not report missing programs ([tools]
                // check = false), and the card says so rather than "complete".
                { "expect": "Missing programs are not reported on this hub" },
                { "absent": "programs MagpieBox uses on this hub are installed" },
                { "click": "Show all" },
                { "expect": "apt.postgresql.org" },
                { "check": true }
            ]),
            w,
            async |_| {},
        )
        .await;
    }
    hub.browse(
        json!([
            { "go": "notifications/monitoring" },
            { "wait_for": "Syslog" },
            { "tick": "Send to a syslog server", "on": true },
            { "set": ["Server", "logs.example.org"] },
            { "set": ["Transport", "tcp"] },
            { "click": "Save monitoring settings" },
            { "wait_for": "Saved." },
            { "expect": "on · logs.example.org (TCP)" },
            { "go": "notifications/channels" },
            { "click": "Add channel" },
            { "set": ["Kind", "snmp_trap"] },
            { "wait_for": "Sent with net-snmp" },
            { "set": ["SNMP version", "v3"] },
            { "expect": "Authentication passphrase" },
            { "check": true },
            { "shot": "channel-snmp" }
        ]),
        1100,
        async |_| {},
    )
    .await;
    let m = hub.get("/api/v1/monitoring").await;
    assert_eq!(m["settings"]["syslog"]["host"], "logs.example.org");
    assert_eq!(m["settings"]["syslog"]["transport"], "tcp");
    assert_eq!(m["settings"]["syslog"]["enabled"], true);
    let _ = hub.stop.send(());
}

/// The README's screenshot: a healthy hub with a month of history.
/// `MB_UI_SHOTS=dir cargo test -p mb-hub --test ui readme_screenshot -- --ignored`
/// Writes small demo folders under /srv/demo-data and /mnt/office-nas
/// (both removed at the end); run it on a test machine.
#[tokio::test]
#[ignore = "makes the README screenshot"]
async fn readme_screenshot() {
    if std::env::var_os("MB_UI_SHOTS").is_none() || !chromium_present() {
        eprintln!("MB_UI_SHOTS not set or no Chromium; skipping");
        return;
    }
    let hub = start_named("home-office").await;
    for _ in 0..200 {
        if hub.get("/api/v1/backup/status").await["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    let mut disk = blank_usb_disk("sdb", "WX41D29KXN7T", SIZE);
    disk.model = Some("WD Elements 25A3".into());
    hub.fake.plug(disk, healthy_smart("WX41D29KXN7T"));
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.quick_scan(&id).await;
    let (s, b) = hub
        .post(
            &format!("/api/v1/disks/{id}/approve-format"),
            json!({ "serial": "WX41D29KXN7T", "size": "4.00 TB", "erase": "", "filesystem": "ext4" }),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{b}");
    hub.wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "ready")
        .await;

    let root = std::path::Path::new("/srv/demo-data");
    let dest_dir = std::path::Path::new("/mnt/office-nas");
    std::fs::create_dir_all(dest_dir).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "office-nas", "path": dest_dir }),
        )
        .await;
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "daily", "keep_last": 30 }),
        )
        .await;
    let mut ids = vec![];
    for name in ["documents", "photos", "website", "accounts"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..20 {
            std::fs::write(
                dir.join(format!("file-{i}.txt")),
                format!("{name} {i}\n").repeat(200),
            )
            .unwrap();
        }
        let (_, job) = hub
            .post(
                "/api/v1/backup-jobs",
                json!({ "name": name, "paths": [dir], "policy_id": pol["id"] }),
            )
            .await;
        let (_, run) = hub
            .post(
                &format!("/api/v1/backup-jobs/{}/backup", job["id"].as_str().unwrap()),
                json!({ "destination_id": dest["id"] }),
            )
            .await;
        ids.push(run["id"].as_str().unwrap().to_string());
    }
    for id in &ids {
        for _ in 0..600 {
            let st = hub.get(&format!("/api/v1/jobs/{id}")).await["job"]["state"].clone();
            if ["succeeded", "failed", "partial"].contains(&st.as_str().unwrap_or("")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    // A month of nightly runs: nearly all fine, one partial run.
    {
        let db = rusqlite::Connection::open(hub._dir.path().join("data/hub.db")).unwrap();
        let now = time::OffsetDateTime::now_utc();
        for day in 1..30i64 {
            for (k, first) in ids.iter().enumerate() {
                let t = now - time::Duration::days(day) - time::Duration::minutes(k as i64 * 7);
                let ts = t
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                let state = if day == 12 && k == 1 {
                    "partial"
                } else {
                    "succeeded"
                };
                db.execute(
                    "INSERT INTO jobs (id, kind, state, source_id, destination_id, repo_id, requested_by, created_at, started_at, finished_at, restic_version, result, error)
                     SELECT ?1, kind, ?2, source_id, destination_id, repo_id, requested_by, ?3, ?3, ?3, restic_version, result, NULL FROM jobs WHERE id = ?4",
                    rusqlite::params![format!("hist-{day}-{k}"), state, ts, first],
                )
                .unwrap();
            }
        }
    }
    hub.browse(
        json!([
            { "go": "overview" },
            { "wait_for": "Hub health" },
            { "shot": "readme-overview" }
        ]),
        1440,
        async |_| {},
    )
    .await;
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dest_dir);
    let _ = hub.stop.send(());
}

/// Needs attention: a failed run is dismissed from the Overview. Editing
/// a job: moving it to other storage warns that the old backups stay
/// where they are and that the new storage starts with a full backup, and
/// asks for a confirmation before it can be saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_is_dismissed_and_a_storage_change_is_confirmed() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    let mut dests = vec![];
    for name in ["nas-old", "nas-new"] {
        let dir = hub._dir.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let (s, d) = hub
            .post(
                "/api/v1/destinations",
                json!({ "kind": "local_path", "name": name, "path": dir }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{d}");
        dests.push(d["id"].as_str().unwrap().to_string());
    }
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "daily", "keep_last": 10 }),
        )
        .await;
    let (s, job) = hub
        .post(
            "/api/v1/backup-jobs",
            json!({ "name": "documents", "paths": ["/etc"], "policy_id": pol["id"] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{job}");
    let jid = job["id"].as_str().unwrap().to_string();
    let (s, sc) = hub
        .post(
            "/api/v1/schedules",
            json!({ "name": "documents: daily at 02:00", "source_id": jid, "cron": "0 2 * * *", "window_hours": 4,
                    "targets": { "destinations": [dests[0]] }, "eject_after": false, "check_data": true, "enabled": true }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{sc}");
    {
        // Backups on nas-old already, and a failed run there.
        let db = rusqlite::Connection::open(hub._dir.path().join("data/hub.db")).unwrap();
        db.execute(
            "INSERT INTO repositories (id, source_id, destination_id, rel_path, created_at, last_backup_at)
             VALUES ('repo-old', ?1, ?2, 'magpiebox/documents', '2026-12-20T02:00:00Z', '2026-12-23T02:00:00Z')",
            rusqlite::params![jid, dests[0]],
        )
        .unwrap();
        let now = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        db.execute(
            "INSERT INTO jobs (id, kind, state, source_id, destination_id, requested_by, created_at, finished_at, error)
             VALUES ('run-failed', 'backup', 'failed', ?1, ?2, 'scheduler', ?3, ?3, 'the share was full')",
            rusqlite::params![jid, dests[0], now],
        )
        .unwrap();
    }

    hub.browse(
        json!([
            { "go": "overview" },
            { "wait_for": "Backup failed: documents" },
            { "click": "Dismiss" },
            // The only item: the list goes, the hub is healthy again.
            { "wait_for": "every check passing" },
            { "absent": "Backup failed: documents" },
            { "check": true },
            { "go": "job/run-failed" },
            { "wait_for": "Dismissed: it does not need attention" },
            { "expect": "Needs attention again" },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let j = hub.get("/api/v1/jobs/run-failed").await;
    assert!(j["job"]["dismissed_at"].is_string(), "{j}");

    hub.browse(
        json!([
            { "go": format!("job-edit/{jid}") },
            { "wait_for": "Edit documents" },
            { "click": "Store on" },
            { "wait_for": "Store the backups on" },
            { "absent": "This job moves to other storage" },
            { "tick": "nas-old", "on": false },
            { "tick": "nas-new", "on": true },
            { "wait_for": "This job moves to other storage" },
            { "expect": "are not moved and not deleted" },
            { "expect": "the first run there is a full backup" },
            { "expect": "Confirm the change of storage" },
            { "tick": "I understand: the backups on the old storage stay where they are", "on": true },
            { "absent": "Confirm the change of storage" },
            { "check": true },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let _ = hub.stop.send(());
}

/// A new disk is checked before it is formatted: Approve and format…
/// appears once the quick scan passed, and the dialog shows the size as
/// the hub wants it typed.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_disk_is_checked_before_it_can_be_formatted() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake
        .plug(blank_usb_disk("sdb", "UI-Q", SIZE), healthy_smart("UI-Q"));
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.browse(
        json!([
            { "go": format!("disk/{id}") },
            { "wait_for": "Check the disk first" },
            { "absent": "Approve and format" },
            { "check": true },
            { "click": "Run the quick scan" },
            { "wait_for": "The disk passed its check", "max": 30 },
            { "click": "Approve and format" },
            { "wait_for": "Type the size as shown" },
            { "expect": "4.00 TB" },
            { "check": true },
        ]),
        1280,
        async |_| {},
    )
    .await;
    assert!(
        hub.fake.log().iter().all(|l| !l.starts_with("format")),
        "nothing formatted from the dialog alone"
    );
    let _ = hub.stop.send(());
}

/// A disk with the user's own files: keep them and choose a folder for
/// the backups (or erase it all), from the disk page.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_chosen_on_the_users_own_disk() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake.plug(
        mb_disk::fake::user_usb_disk("sdc", "UI-MINE", SIZE, "exfat", "1A2B-3C4D"),
        healthy_smart("UI-MINE"),
    );
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdc" && d["status"] == "foreign")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    let content = hub.fake.content_dir("sdc").unwrap();
    for f in ["Photos", "Archive/2025"] {
        std::fs::create_dir_all(content.join(f)).unwrap();
    }
    for width in [1280, 390] {
        hub.browse(
            json!([
                { "go": format!("disk/{id}") },
                { "wait_for": "This disk has files on it" },
                { "expect": "Keep my files, use a folder" },
                { "absent": "Approve and format" },
                { "check": true },
                { "click": "Choose a folder" },
                { "wait_for": "Folder for the backups" },
                { "wait_for": "Photos" },
                { "expect": "exFAT" },
                { "check": true },
                { "click": "Archive" },
                { "wait_for": "2025" },
                { "set": ["New folder inside this one (optional)", "MagpieBox"] },
                { "click": "Use a new folder" },
                { "wait_for": "MagpieBox makes it when you click Use this folder" },
                { "expect": "Archive/MagpieBox" },
                { "shot": format!("user-disk-folder-{width}") },
                { "check": true },
                { "click": "Cancel" },
                { "absent": "Folder for the backups" },
            ]),
            width,
            async |_| {},
        )
        .await;
    }
    hub.browse(
        json!([
            { "go": format!("disk/{id}") },
            { "wait_for": "This disk has files on it" },
            { "click": "Choose a folder" },
            { "wait_for": "Photos" },
            { "click": "Archive" },
            { "wait_for": "2025" },
            { "set": ["New folder inside this one (optional)", "MagpieBox"] },
            { "click": "Use a new folder" },
            { "wait_for": "MagpieBox makes it when you click Use this folder" },
            { "click": "Use this folder" },
            { "absent": "Folder for the backups" },
            { "wait_for": "Your own disk: MagpieBox uses one folder on it" },
            { "expect": "safe to unplug" },
            { "absent": "This disk has files on it" },
            { "check": true },
            { "go": format!("disk/{id}/tools") },
            { "wait_for": "not on your own disk" },
            { "absent": "Erase test…" },
            { "check": true },
        ]),
        1280,
        async |_| {},
    )
    .await;
    assert!(content.join("Archive/MagpieBox/mb-disk.json").exists());
    assert!(content.join("Photos").is_dir(), "the user's folders stay");
    assert!(hub.fake.log().iter().all(|l| !l.starts_with("format")));
    let _ = hub.stop.send(());
}

/// Disk inventory › Offline: a disk that was unplugged before it was
/// formatted is listed with what can be done, and removed for good.
#[tokio::test(flavor = "multi_thread")]
async fn offline_disks_are_listed_and_can_be_removed() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;
    hub.fake.plug(
        blank_usb_disk("sdb", "UI-OFF", SIZE),
        healthy_smart("UI-OFF"),
    );
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdb" && d["status"] == "new")
        .await;
    let id = d["disk_id"].as_str().unwrap().to_string();
    hub.fake.unplug("sdb").unwrap();
    for _ in 0..100 {
        if hub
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
    let model = hub.get(&format!("/api/v1/disks/{id}")).await["disk"]["model"]
        .as_str()
        .unwrap_or("disk")
        .to_string();
    let name = format!("{model} UI-OFF");
    hub.browse(
        json!([
            { "go": "disks/offline" },
            { "wait_for": "USB disks not plugged in" },
            { "expect": "new, never formatted" },
            { "expect": "Online storage that is off or unreachable" },
            { "check": true },
            { "click": "Remove…" },
            { "wait_for": format!("Type remove {name} to confirm") },
            { "set": [format!("Type remove {name} to confirm"), format!("remove {name}")] },
            { "click": "Remove" },
            { "wait_for": format!("{name} removed") },
            { "absent": "new, never formatted" },
        ]),
        1280,
        async |_| {},
    )
    .await;
    let list = hub.get("/api/v1/disks").await;
    assert!(
        !list
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == id.as_str()),
        "{list}"
    );
    let _ = hub.stop.send(());
}

/// Dialogs fit the window (head and buttons visible, on a phone too), fields
/// side by side line up even when one label takes two lines, and a dialog
/// closes by itself once it has saved (owner, 2026-12-29), except the one
/// that then shows its result (an agent's install command).
#[tokio::test(flavor = "multi_thread")]
async fn dialogs_fit_line_up_and_close_after_saving() {
    if !chromium_present() {
        eprintln!("Chromium not found; skipping");
        return;
    }
    let hub = start().await;
    // Fails the run when the open dialog leaves the window, or when two
    // fields side by side do not start their inputs at the same height.
    let fits = r#"(function () {
      var d = document.querySelector('[role=dialog]');
      if (!d) throw new Error('no dialog');
      var r = d.getBoundingClientRect();
      if (r.top < -1 || r.bottom > innerHeight + 1 || r.right > innerWidth + 1) throw new Error('the dialog does not fit: ' + JSON.stringify(r));
      [].forEach.call(d.querySelectorAll('.app-grid2'), function (g) {
        var c = [].map.call(g.querySelectorAll(':scope > .mb-field'), function (f) { return f.querySelector('input, select, textarea'); }).filter(Boolean);
        for (var i = 0; i + 1 < c.length; i++) {
          var a = c[i].getBoundingClientRect(), b = c[i + 1].getBoundingClientRect();
          if (b.left > a.left + 10 && Math.abs(a.top - b.top) > 1) throw new Error('fields side by side do not line up: ' + (c[i].id || i));
        }
      });
      return 'ok';
    })()"#;
    let db = hub._dir.path().join("app.db");
    let sqlite = std::process::Command::new("sqlite3")
        .arg(&db)
        .arg("CREATE TABLE t (x); INSERT INTO t VALUES (1);")
        .status()
        .is_ok_and(|s| s.success());
    for width in [1440, 1024, 390] {
        hub.browse(
            json!([
                { "go": "sources/databases" },
                { "wait_for": "Add database server" },
                { "click": "Add database server" },
                { "wait_for": "Add a database server" },
                { "js": fits },
                { "set": ["Engine", "oracle"] },
                { "js": fits },
                { "set": ["Engine", "sqlserver"] },
                { "js": fits },
                { "check": true }
            ]),
            width,
            async |_| {},
        )
        .await;
    }
    let mut steps = vec![
        json!({ "go": "notifications/recipients" }),
        json!({ "wait_for": "Add recipient" }),
        json!({ "click": "Add recipient" }),
        json!({ "wait_for": "Add a recipient" }),
        json!({ "set": ["Name", "Ops"] }),
        json!({ "set": ["Email", "ops@example.org"] }),
        json!({ "click": "Add recipient", "wait": 2 }),
        json!({ "absent": "Add a recipient" }),
        json!({ "expect": "ops@example.org" }),
        // Closes, and the next dialog (the token, shown once) opens.
        json!({ "go": "settings/tokens" }),
        json!({ "wait_for": "Create token" }),
        json!({ "click": "Create token" }),
        json!({ "wait_for": "Create an API token" }),
        json!({ "set": ["Name", "ci"] }),
        json!({ "click": "Create token", "wait": 2 }),
        json!({ "absent": "Create an API token" }),
        json!({ "expect": "I have saved it" }),
        json!({ "click": "I have saved it" }),
        json!({ "absent": "I have saved it" }),
        // Stays open: it shows the install command it made.
        json!({ "go": "sources/machines" }),
        json!({ "wait_for": "Add agent" }),
        json!({ "click": "Add agent" }),
        json!({ "wait_for": "Add an agent" }),
        json!({ "set": ["Name", "pve-test"] }),
        json!({ "click": "Create install command", "wait": 2 }),
        json!({ "expect": "Install the agent on pve-test" }),
        json!({ "click": "Done" }),
        json!({ "absent": "Install the agent on" }),
    ];
    if sqlite {
        steps.extend([
            json!({ "go": "sources/databases" }),
            json!({ "wait_for": "Add database server" }),
            json!({ "click": "Add database server" }),
            json!({ "wait_for": "Add a database server" }),
            json!({ "set": ["Engine", "sqlite"] }),
            json!({ "set": ["Name", "appdb"] }),
            json!({ "set": ["Database file or folder (absolute path)", db.to_str().unwrap()] }),
            json!({ "click": "Test connection", "wait": 3 }),
            json!({ "wait_for": "Connected" }),
            json!({ "click": "Add server", "wait": 2 }),
            json!({ "absent": "Add a database server" }),
            json!({ "expect": "appdb" }),
        ]);
    }
    hub.browse(Value::Array(steps), 1440, async |_| {}).await;
}

/// The screenshots of the help pages (`docs/help/img`), from a demo hub:
/// `scripts/help-shots.sh` runs this. Each shot is named after the help
/// page that shows it; `scripts/help-check.py` checks that every image a
/// help page uses exists.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes the help screenshots"]
async fn help_screenshots() {
    if std::env::var_os("MB_UI_SHOTS").is_none() || !chromium_present() {
        eprintln!("MB_UI_SHOTS not set or no Chromium; skipping");
        return;
    }
    // Example addresses: the screenshots are public, this machine's own
    // names and addresses never appear in them (MB_UI_FORBID checks).
    let demo = |agents: &'static str| {
        move |c: &mut Config| {
            c.agents.public_url = Some(agents.into());
            // Like an installed hub: missing programs are reported
            // (help-shots.sh puts stand-ins for the ones this machine lacks).
            c.tools.check = true;
        }
    };
    let hub = start_custom(
        "home-office",
        None,
        demo("https://backup.home.example:8444"),
    )
    .await;
    for _ in 0..200 {
        if hub.get("/api/v1/backup/status").await["available"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    hub.post("/api/v1/allow-rules", json!({ "kind": "any_usb" }))
        .await;

    // Two registered USB disks: MBX-01 plugged in, MBX-02 on the shelf.
    let mut disks = vec![];
    for (dev, serial, model) in [
        ("sdb", "WX41D29KXN7T", "WD Elements 25A3"),
        ("sdc", "NAB4KQ7R", "Seagate Expansion HDD"),
    ] {
        let mut disk = blank_usb_disk(dev, serial, SIZE);
        disk.model = Some(model.into());
        hub.fake.plug(disk, healthy_smart(serial));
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
        disks.push(id);
    }
    let (mbx1, mbx2) = (disks[0].clone(), disks[1].clone());

    // Online storage and four backup jobs with a month of history.
    let root = std::path::Path::new("/srv/demo-data");
    let nas = std::path::Path::new("/mnt/office-nas");
    std::fs::create_dir_all(nas.join("Backups")).unwrap();
    let (_, dest) = hub
        .post(
            "/api/v1/destinations",
            json!({ "kind": "local_path", "name": "office-nas", "path": nas }),
        )
        .await;
    let dest = dest["id"].as_str().unwrap().to_string();
    let (_, pol) = hub
        .post(
            "/api/v1/policies",
            json!({ "name": "daily, weekly, monthly", "keep_daily": 7, "keep_weekly": 4, "keep_monthly": 6 }),
        )
        .await;
    let mut jobs = vec![];
    let mut runs = vec![];
    for name in ["documents", "photos", "website", "accounts"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..20 {
            std::fs::write(
                dir.join(format!("{name}-{i:02}.txt")),
                format!("{name} {i}\n").repeat(400),
            )
            .unwrap();
        }
        let (s, job) = hub
            .post(
                "/api/v1/backup-jobs",
                json!({ "name": name, "paths": [dir], "policy_id": pol["id"],
                        "bandwidth": if name == "photos" { json!({ "upload_kib": 2441, "download_kib": 0 }) } else { json!({}) } }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{job}");
        let jid = job["id"].as_str().unwrap().to_string();
        let (_, run) = hub
            .post(
                &format!("/api/v1/backup-jobs/{jid}/backup"),
                json!({ "destination_id": dest }),
            )
            .await;
        runs.push(run["id"].as_str().unwrap().to_string());
        jobs.push(jid);
    }
    let wait_done = async |id: &str| {
        for _ in 0..900 {
            let st = hub.get(&format!("/api/v1/jobs/{id}")).await["job"]["state"].clone();
            if ["succeeded", "failed", "partial"].contains(&st.as_str().unwrap_or("")) {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("job {id} did not end");
    };
    for id in &runs {
        assert_eq!(wait_done(id).await, "succeeded");
    }
    // documents also to the USB disk that is plugged in.
    let (_, run) = hub
        .post(
            &format!("/api/v1/backup-jobs/{}/backup", jobs[0]),
            json!({ "destination_id": mbx1 }),
        )
        .await;
    let usb_run = run["id"].as_str().unwrap().to_string();
    wait_done(&usb_run).await;

    // Schedules: nightly to the NAS, weekly to any shelf disk.
    for (k, (jid, name)) in jobs
        .iter()
        .zip(["documents", "photos", "website", "accounts"])
        .enumerate()
    {
        let (s, b) = hub
            .post(
                "/api/v1/schedules",
                json!({ "name": format!("{name} nightly"), "source_id": jid, "cron": format!("{} 2 * * *", k * 15),
                        "window_hours": 6, "targets": { "destinations": [dest] } }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
    }
    // MBX-02 goes on the shelf; its weekly schedule asks for it (due every
    // minute until the request is open, then weekly).
    let (s, b) = hub
        .post(&format!("/api/v1/disks/{mbx2}/eject"), json!({}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
    let unplugged = hub.fake.unplug("sdc").unwrap();
    for _ in 0..200 {
        if hub.get(&format!("/api/v1/disks/{mbx2}")).await["disk"]["state"] == "on_shelf" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let weekly = |cron: &str| {
        json!({ "name": "photos weekly offline copy", "source_id": jobs[1], "cron": cron,
                "window_hours": 48, "targets": { "destinations": [mbx2] }, "eject_after": true })
    };
    let (s, sched) = hub.post("/api/v1/schedules", weekly("* * * * *")).await;
    assert_eq!(s, StatusCode::CREATED, "{sched}");
    let mut asked = false;
    for _ in 0..240 {
        let r = hub.get("/api/v1/plug-requests").await;
        if r.as_array()
            .is_some_and(|a| a.iter().any(|q| q["state"] == "open"))
        {
            asked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(asked, "no plug request for MBX-02");
    let c = Client::new();
    let r = c
        .put(format!(
            "{}/api/v1/schedules/{}",
            hub.base,
            sched["id"].as_str().unwrap()
        ))
        .bearer_auth(&hub.token)
        .json(&weekly("0 9 * * 6"))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());

    // A month of nightly runs: nearly all fine, one partial, one failed.
    {
        let db = rusqlite::Connection::open(hub._dir.path().join("data/hub.db")).unwrap();
        let now = time::OffsetDateTime::now_utc();
        for day in 1..40i64 {
            for (k, first) in runs.iter().enumerate() {
                let t = now - time::Duration::days(day) - time::Duration::minutes(k as i64 * 15);
                let ts = t
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                let (state, error) = match (day, k) {
                    (12, 1) => ("partial", None),
                    (5, 2) => (
                        "failed",
                        Some("storage unreachable: office-nas did not answer"),
                    ),
                    _ => ("succeeded", None),
                };
                db.execute(
                    "INSERT INTO jobs (id, kind, state, source_id, destination_id, repo_id, requested_by, created_at, started_at, finished_at, restic_version, result, error)
                     SELECT ?1, kind, ?2, source_id, destination_id, repo_id, 'scheduler', ?3, ?3, ?3, restic_version, result, ?5 FROM jobs WHERE id = ?4",
                    rusqlite::params![format!("hist-{day}-{k}"), state, ts, first, error],
                )
                .unwrap();
            }
        }
    }
    let _ = (&unplugged, &mbx1);

    let light = json!({ "js": "localStorage.setItem('mb-theme','light'); setTimeout(function(){ location.reload(); }, 50); 1", "wait": 2.5 });
    // The text each page waits for is checked by the other UI tests; here
    // a page gets time to load, and the images are looked at.
    let page = |go: &str, _wait: &str, shot: &str, tall: u32| {
        vec![
            json!({ "go": go, "wait": 3 }),
            json!({ "shot": shot, "exact": true, "tall": tall }),
        ]
    };
    let mut steps = vec![json!({ "go": "overview" }), light.clone()];
    for (go, wait, shot, tall) in [
        ("overview", "Hub health", "overview", 1500),
        ("disks/usb", "Shelf", "disks-usb", 1200),
        (&*format!("disk/{mbx1}"), "MBX-01", "disk-page", 1300),
        (
            &*format!("disk/{mbx1}/backups"),
            "MBX-01",
            "disk-backups",
            1000,
        ),
        (
            &*format!("disk/{mbx1}/tools"),
            "Surface scan",
            "disk-tools",
            1300,
        ),
        (
            &*format!("disk/{mbx1}/history"),
            "MBX-01",
            "disk-history",
            1000,
        ),
        ("disks/online", "office-nas", "disks-online", 1000),
        ("disks/offline", "MBX-02", "disks-offline", 1000),
        ("disks/plug", "MBX-02", "disks-plug", 1100),
        ("disks/devices", "Allow-rules", "disks-devices", 1200),
        ("disks/labels", "Disk labels", "disks-labels", 1100),
        (
            &*format!("storage/{dest}"),
            "office-nas",
            "storage-page",
            1200,
        ),
        ("storage-new", "Kind of storage", "storage-new", 1100),
        ("sources/all", "Sources ready", "sources", 1100),
        ("source-new", "Kind of source", "source-new", 1100),
        ("jobs/jobs", "documents", "jobs", 1100),
        ("jobs/history", "documents", "jobs-history", 1100),
        ("jobs/problems", "failed", "jobs-problems", 1000),
        (
            &*format!("source/{}", jobs[0]),
            "documents",
            "job-page",
            1400,
        ),
        (
            &*format!("source/{}/copies", jobs[0]),
            "Copy rule",
            "job-copies",
            1200,
        ),
        (
            &*format!("source/{}/runs", jobs[0]),
            "documents",
            "job-runs",
            1100,
        ),
        (&*format!("job/{}", runs[0]), "succeeded", "run-page", 1400),
        (
            "schedules/calendar",
            "past backups and planned runs",
            "schedules-calendar",
            1300,
        ),
        (
            "schedules/schedules",
            "documents nightly",
            "schedules-list",
            1100,
        ),
        (
            "schedules/policies",
            "daily, weekly, monthly",
            "schedules-policies",
            1000,
        ),
        (
            "schedules/capacity",
            "Capacity forecast",
            "schedules-capacity",
            1000,
        ),
        (
            "verification/readback",
            "Verification",
            "verification",
            1200,
        ),
        (
            "verification/copies",
            "Copies of every backup job",
            "verification-copies",
            1200,
        ),
        (
            "verification/drills",
            "Verification",
            "verification-drills",
            1000,
        ),
        (
            "verification/reports",
            "Disk ageing",
            "verification-reports",
            1400,
        ),
        ("catalogue/browse", "Snapshots", "catalogue", 1200),
        ("catalogue/find", "Find a file", "catalogue-find", 900),
        ("logs/events", "Activity", "logs", 1100),
        ("logs/audit", "Audit log", "logs-audit", 1100),
        (
            "notifications/channels",
            "Notifications",
            "notifications",
            1100,
        ),
        (
            "notifications/routes",
            "Notifications",
            "notifications-routes",
            1000,
        ),
        (
            "notifications/recipients",
            "Notifications",
            "notifications-recipients",
            1000,
        ),
        (
            "notifications/log",
            "Notifications",
            "notifications-log",
            1000,
        ),
        ("settings/account", "My account", "settings-account", 1000),
        ("settings/tokens", "My API tokens", "settings-tokens", 900),
        ("settings/users", "Users", "settings-users", 900),
        ("settings/vault", "Vault", "settings-vault", 1000),
        (
            "settings/recovery",
            "Recovery Kit",
            "settings-recovery",
            1200,
        ),
        ("settings/updates", "Updates", "settings-updates", 1000),
        ("settings/about", "About this hub", "settings-about", 1300),
        ("sites/links", "Linked hubs", "sites", 1000),
        ("sites/hub", "This hub", "sites-hub", 1000),
    ] {
        steps.extend(page(go, wait, shot, tall));
    }
    hub.browse(Value::Array(steps), 1280, async |_| {}).await;
    // The wizards and dialogs, step by step.
    const NEXT: &str = "[...document.querySelectorAll('button')].find(b => b.textContent.trim() === 'Next').click()";
    let shot = |name: &str, tall: u32| json!({ "shot": name, "exact": true, "tall": tall });
    let dialog = |name: &str| json!({ "shot": name, "exact": true, "el": ".mb-dialog" });
    let next = json!({ "js": NEXT, "wait": 1 });
    hub.browse(
        json!([
            { "go": "overview" },
            light,
            // Add storage: SFTP, then a folder on this machine.
            { "go": "storage-new" },
            { "click": "SFTP (SSH)" },
            next,
            shot("storage-new-sftp", 1300),
            { "go": "logs", "wait": 1 },
            { "go": "storage-new" },
            { "click": "S3 or S3-compatible" },
            next,
            shot("storage-new-s3", 1300),
            // Add a source: a machine with the agent, a database server.
            { "go": "source-new" },
            { "click": "Another machine" },
            next,
            shot("source-new-machine", 1000),
            { "set": ["Name of the machine", "pve-01"] },
            { "click": "Make the install command", "wait": 2 },
            { "wait_for": "Waiting for pve-01 to connect" },
            shot("source-new-machine-command", 1200),
            { "go": "logs", "wait": 1 },
            { "go": "source-new" },
            { "click": "A database server" },
            next,
            shot("source-new-database", 1300),
            // A backup job, every step.
            { "go": "job-new", "wait": 3 },
            shot("job-new-from", 1100),
            { "click": "This hub" },
            next,
            { "set": ["Or type paths (one per line)", "/srv/demo-data/projects"] },
            shot("job-new-what", 1200),
            next,
            { "tick": "Limit the network speed" },
            { "set": ["Upload (Mbit/s)", "20"] },
            shot("job-new-options", 1600),
            next,
            { "set": ["Store the backups on", "pick"] },
            { "tick": "office-nas" },
            { "wait_for": "Folder: the top" },
            shot("job-new-store", 1300),
            next,
            shot("job-new-when", 1300),
            next,
            shot("job-new-keep", 1400),
            next,
            shot("job-new-review", 1400),
            // The calendar: a day's runs.
            { "go": "schedules/calendar", "wait": 3 },
            { "js": "[...document.querySelectorAll('.app-cal2-day.is-past button')].pop().click()", "wait": 1.5 },
            shot("schedules-calendar-day", 1500),
            { "go": "logs", "wait": 1 },
            { "go": "schedules/calendar", "wait": 3 },
            { "click": "Week", "wait": 1.5 },
            shot("schedules-calendar-week", 1100),
            // Restore: a snapshot, and Find a file.
            { "go": "catalogue/browse", "wait": 3 },
            { "click": "Restore…", "wait": 1.5 },
            shot("catalogue-restore", 1700),
            { "go": "catalogue/find", "wait": 3 },
            { "set": ["File or folder name", "documents-03"] },
            { "click": "Search", "wait": 3 },
            shot("catalogue-find-results", 1100),
            // Notifications: add a channel; a copy rule.
            { "go": "notifications/channels", "wait": 3 },
            { "click": "Add channel", "wait": 1 },
            { "set": ["Kind", "ntfy"] },
            { "set": ["Name", "my phone"] },
            dialog("notifications-add-channel"),
            { "go": "verification/copies", "wait": 3 },
            { "click": "Set rule", "wait": 1 },
            { "set": ["Copies", "2"] },
            { "set": ["Offsite", "1"] },
            dialog("verification-copy-rule"),
            { "go": "settings/users", "wait": 3 },
        ]),
        1280,
        async |_| {},
    )
    .await;

    // A new disk: checked first, then approved and formatted.
    hub.fake.plug(
        {
            let mut d = blank_usb_disk("sdd", "ZR51K0P3", SIZE);
            d.model = Some("Toshiba Canvio Basics".into());
            d
        },
        healthy_smart("ZR51K0P3"),
    );
    let d = hub
        .wait_device(|d| d["device"]["name"] == "sdd" && d["status"] == "new")
        .await;
    let fresh = d["disk_id"].as_str().unwrap().to_string();
    hub.browse(
        json!([
            { "go": "overview" },
            light,
            { "go": format!("disk/{fresh}"), "wait": 3 },
            shot("disk-new", 1200),
            { "click": "Run the quick scan" },
            { "wait_for": "The disk passed its check", "max": 60 },
            shot("disk-new-scanned", 1200),
            { "click": "Approve and format", "wait": 1 },
            dialog("disk-approve-format"),
            { "go": "overview", "wait": 3 },
            shot("overview-attention", 900),
        ]),
        1280,
        async |_| {},
    )
    .await;

    // Two hubs linked as partners: home-office shares office-nas.
    let b = start_custom(
        "branch-office",
        None,
        demo("https://backup.branch.example:8444"),
    )
    .await;
    b.browse(
        json!([
            { "go": "overview" },
            light,
            { "go": "sites" },
            { "wait_for": "Linked hubs" },
            { "click": "Link another hub" },
            { "set": ["Find hubs on", "192.0.2.0/24"] },
            { "set": ["The other hub", hub.base] },
            { "click": "Partner" },
            { "set": ["This hub’s address", b.base] },
            shot("sites-link", 1200),
            { "click": "Contact it", "wait": 2 },
            { "wait_for": "Linking with home-office: compare the code" },
            shot("sites-code", 1000),
        ]),
        1280,
        async |_| {},
    )
    .await;
    hub.browse(
        json!([
            { "go": "overview" },
            light,
            { "go": "sites" },
            { "wait_for": "branch-office asks to link with this hub (partner)" },
            shot("sites-request", 1000),
            { "click": "Compare and approve" },
            { "wait_for": "Compare this code", "max": 3 },
            { "tick": "office-nas" },
            { "set": ["Space it may use", "500"] },
            dialog("sites-approve"),
            { "click": "The code matches: link", "wait": 2 },
        ]),
        1280,
        async |_| {},
    )
    .await;
    b.browse(
        json!([
            { "go": "overview" },
            light,
            { "go": "sites" },
            { "click": "Compare and confirm" },
            { "click": "The code matches: link", "wait": 3 },
            { "wait_for": "partner", "max": 5 },
            { "go": "sites/links", "wait": 2 },
            shot("sites-linked", 1000),
            { "click": "home-office", "wait": 3 },
            shot("site-page", 1300),
            { "go": "disks/sites", "wait": 3 },
            shot("disks-sites", 1000),
        ]),
        1280,
        async |_| {},
    )
    .await;
    let _ = b.stop.send(());

    hub.browse(
        json!([
            { "go": "overview" },
            light,
            { "go": "overview" },
            { "wait_for": "Hub health" },
            { "shot": "overview-phone", "exact": true },
        ]),
        390,
        async |_| {},
    )
    .await;

    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(nas);
    let _ = hub.stop.send(());
}
