//! Remote monitoring end to end: a real hub sends to local receivers
//! (syslog over UDP and TCP, an OTLP collector, chat and PagerDuty
//! webhooks, SNMP traps and v3 informs) and serves /metrics and the
//! snapshot SNMP polls read.
//!
//! One test function: the exporters' kick and status are per process.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    path::Path,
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
use tokio::{io::AsyncReadExt, net::UdpSocket, sync::oneshot};

const PASSWORD: &str = "admin password 123";
const PASSPHRASE: &str = "vault passphrase 456";

fn api() -> Client {
    Client::builder().redirect(Policy::none()).build().unwrap()
}

async fn start(dir: &Path) -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut cfg = Config::default();
    cfg.updates.check = false;
    cfg.tools.check = false;
    cfg.storage.data_dir = dir.to_path_buf();
    cfg.agents.listen = "127.0.0.1:0".parse().unwrap();
    cfg.server.tls = TlsMode::Off;
    cfg.site.name = "test".into();
    cfg.disks.enabled = false;
    // The test collector and receivers listen on 127.0.0.1.
    cfg.security.allow_internal_targets = true;
    cfg.connections.run_dir = dir.join("run/net");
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
    (format!("http://localhost:{port}"), stop, handle)
}

async fn setup(base: &str, dir: &Path) -> String {
    let token = std::fs::read_to_string(dir.join("setup-token")).unwrap();
    let c = Client::builder()
        .redirect(Policy::none())
        .cookie_store(true)
        .build()
        .unwrap();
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
    let r = api()
        .post(format!("{base}/api/v1/auth/token"))
        .json(&json!({ "username": "admin", "password": PASSWORD, "name": "test" }))
        .send()
        .await
        .unwrap();
    r.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..100 {
        if let Some(v) = f() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

type Seen = Arc<Mutex<Vec<(String, Option<String>, Value)>>>;

/// A collector for OTLP and the chat webhooks: records path, the
/// Authorization header and the JSON body.
async fn collector() -> (u16, Seen) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    let app = axum::Router::new().fallback(
        move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let s = s.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let v = serde_json::from_slice(&body).unwrap_or(Value::Null);
                s.lock().unwrap().push((uri.path().to_string(), auth, v));
                (axum::http::StatusCode::ACCEPTED, "{}")
            }
        },
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, seen)
}

async fn test_event(base: &str, t: &str, msg: &str) -> i64 {
    api()
        .post(format!("{base}/api/v1/events/test"))
        .bearer_auth(t)
        .json(&json!({ "message": msg }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["seq"]
        .as_i64()
        .unwrap()
}

async fn channel(base: &str, t: &str, body: Value) -> String {
    let r = api()
        .post(format!("{base}/api/v1/notifications/channels"))
        .bearer_auth(t)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::CREATED,
        "{}",
        r.text().await.unwrap()
    );
    let ch: Value = r.json().await.unwrap();
    let id = ch["channel"]["id"].as_str().unwrap().to_string();
    let r = api()
        .post(format!("{base}/api/v1/notifications/routes"))
        .bearer_auth(t)
        .json(&json!({ "event_pattern": "system.*", "channel_id": id }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    id
}

#[tokio::test]
async fn monitoring_reaches_syslog_otlp_chat_pagerduty_and_snmp() {
    let dir = tempfile::tempdir().unwrap();
    let (base, stop, handle) = start(dir.path()).await;
    let t = setup(&base, dir.path()).await;
    let a = api();

    // --- Syslog over UDP and OTLP, with a token header. ---
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_port = udp.local_addr().unwrap().port();
    let (otlp_port, otlp) = collector().await;
    let set = |s: Value, headers: Option<&str>| {
        let mut b = json!({ "settings": s });
        if let Some(h) = headers {
            b["otlp_headers"] = json!(h);
        }
        a.put(format!("{base}/api/v1/monitoring"))
            .bearer_auth(&t)
            .json(&b)
            .send()
    };
    let bad = set(
        json!({ "otlp": { "enabled": true, "endpoint": "ftp://x" } }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let r = set(
        json!({
            "otlp": { "enabled": true, "endpoint": format!("http://127.0.0.1:{otlp_port}"), "interval_seconds": 10 },
            "syslog": { "enabled": true, "host": "127.0.0.1", "port": udp_port, "transport": "udp", "facility": "local3" },
        }),
        Some("Authorization: Bearer otlp-test-token"),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["otlp_headers_set"], true);
    assert!(
        !v.to_string().contains("otlp-test-token"),
        "headers are never shown"
    );

    let seq = test_event(&base, &t, "hello monitoring").await;
    let mut buf = vec![0u8; 9000];
    let msg = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let n = udp.recv(&mut buf).await.unwrap();
            let m = String::from_utf8_lossy(&buf[..n]).to_string();
            if m.contains("hello monitoring") {
                return m;
            }
        }
    })
    .await
    .expect("syslog over UDP");
    // local3 (19) * 8 + info (6) = 158.
    assert!(msg.starts_with("<158>1 "), "{msg}");
    assert!(
        msg.contains(" magpiebox ") && msg.contains(" system.test "),
        "{msg}"
    );

    let log = until("OTLP log", || {
        otlp.lock()
            .unwrap()
            .iter()
            .find(|(p, _, v)| p == "/v1/logs" && v.to_string().contains("hello monitoring"))
            .cloned()
    })
    .await;
    assert_eq!(log.1.as_deref(), Some("Bearer otlp-test-token"));
    let rec = &log.2["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(rec["severityText"], "INFO");
    assert!(rec["attributes"].to_string().contains(&seq.to_string()));
    let m = until("OTLP metrics", || {
        otlp.lock()
            .unwrap()
            .iter()
            .find(|(p, _, _)| p == "/v1/metrics")
            .cloned()
    })
    .await;
    let names = m.2.to_string();
    assert!(
        names.contains("mb_vault_unlocked") && names.contains("mb_events_total"),
        "{names}"
    );

    // --- Syslog over TCP (octet counting). ---
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp_port = tcp.local_addr().unwrap().port();
    let r = set(
        json!({ "syslog": { "enabled": true, "host": "127.0.0.1", "port": tcp_port, "transport": "tcp" } }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    test_event(&base, &t, "over tcp").await;
    let framed = tokio::time::timeout(Duration::from_secs(10), async {
        let (mut s, _) = tcp.accept().await.unwrap();
        let mut got = Vec::new();
        let mut b = [0u8; 4096];
        loop {
            let n = s.read(&mut b).await.unwrap();
            got.extend_from_slice(&b[..n]);
            let text = String::from_utf8_lossy(&got).to_string();
            if text.contains("over tcp") || n == 0 {
                return text;
            }
        }
    })
    .await
    .expect("syslog over TCP");
    // "LEN MSG": the length counts the message's bytes exactly.
    let (len, rest) = framed.split_once(' ').unwrap();
    let len: usize = len.parse().unwrap();
    let first = &rest.as_bytes()[..len];
    let first = std::str::from_utf8(first).unwrap();
    assert!(
        first.starts_with("<134>1 ") && first.ends_with("over tcp"),
        "local0 info: {first}"
    );

    // Turn the exporters off again.
    set(json!({}), Some("")).await.unwrap();

    // --- /metrics in both formats, and the SNMP snapshot. ---
    let prom = a
        .get(format!("{base}/metrics"))
        .bearer_auth(&t)
        .send()
        .await
        .unwrap();
    assert!(
        prom.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert!(prom.text().await.unwrap().contains("mb_events_total "));
    let om = a
        .get(format!("{base}/metrics"))
        .bearer_auth(&t)
        .header("accept", "application/openmetrics-text; version=1.0.0")
        .send()
        .await
        .unwrap();
    assert!(
        om.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/openmetrics-text")
    );
    let om = om.text().await.unwrap();
    assert!(
        om.ends_with("# EOF\n") && om.contains("# TYPE mb_events counter"),
        "{om}"
    );
    assert_eq!(
        a.get(format!("{base}/api/v1/monitoring/snapshot"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let snap: Value = a
        .get(format!("{base}/api/v1/monitoring/snapshot"))
        .bearer_auth(&t)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap["site"], "test");
    assert_eq!(snap["vault_unlocked"], true);

    // --- Slack and PagerDuty. ---
    let (chat_port, chat) = collector().await;
    channel(&base, &t, json!({ "kind": "slack", "name": "slack", "url": format!("http://127.0.0.1:{chat_port}/slack") })).await;
    channel(&base, &t, json!({ "kind": "pagerduty", "name": "pd", "routing_key": "R0UT1NGKEY0123456789abcdefABCDEF",
                               "api_url": format!("http://127.0.0.1:{chat_port}/pd") })).await;
    let r = a
        .post(format!("{base}/api/v1/notifications/channels"))
        .bearer_auth(&t)
        .json(&json!({ "kind": "discord", "name": "d", "url": "http://discord.example/x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::BAD_REQUEST,
        "chat webhooks need https"
    );
    let listed = a
        .get(format!("{base}/api/v1/notifications/channels"))
        .bearer_auth(&t)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !listed.contains("/slack") && !listed.contains("R0UT1NGKEY"),
        "secrets are not listed: {listed}"
    );

    // --- SNMP: a v2c trap to a UDP socket; a v3 inform to snmptrapd. ---
    let have_snmp = Path::new("/usr/bin/snmptrap").exists();
    let trap_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let trap_port = trap_sock.local_addr().unwrap().port();
    if have_snmp {
        channel(
            &base,
            &t,
            json!({ "kind": "snmp_trap", "name": "nms", "target": format!("127.0.0.1:{trap_port}"),
                                   "version": "v2c", "community": "community-test" }),
        )
        .await;
    }
    let trapd = if have_snmp && Path::new("/usr/sbin/snmptrapd").exists() {
        Some(snmptrapd(dir.path()).await)
    } else {
        eprintln!("net-snmp not installed: SNMP part skipped");
        None
    };
    if let Some((port, _, _)) = &trapd {
        channel(&base, &t, json!({ "kind": "snmp_trap", "name": "nms-v3", "target": format!("127.0.0.1:{port}"),
                                   "version": "v3", "user": "mbtrap", "auth": "SHA-256", "privacy": "AES",
                                   "auth_pass": "auth passphrase 1", "priv_pass": "priv passphrase 1",
                                   "inform": true })).await;
    }

    test_event(&base, &t, "to the chat apps").await;
    let slack = until("Slack", || {
        chat.lock()
            .unwrap()
            .iter()
            .find(|(p, _, _)| p == "/slack")
            .cloned()
    })
    .await;
    assert!(
        slack.2["text"]
            .as_str()
            .unwrap()
            .contains("to the chat apps")
    );
    let pd = until("PagerDuty", || {
        chat.lock()
            .unwrap()
            .iter()
            .find(|(p, _, _)| p == "/pd")
            .cloned()
    })
    .await;
    assert_eq!(pd.2["routing_key"], "R0UT1NGKEY0123456789abcdefABCDEF");
    assert_eq!(pd.2["event_action"], "trigger");

    if have_snmp {
        let mut b = vec![0u8; 4096];
        let n = tokio::time::timeout(Duration::from_secs(15), trap_sock.recv(&mut b))
            .await
            .expect("v2c trap")
            .unwrap();
        let pkt = &b[..n];
        let has = |s: &[u8]| pkt.windows(s.len()).any(|w| w == s);
        assert!(has(b"community-test") && has(b"system.test") && has(b"to the chat apps"));
    }
    if let Some((_, out, mut child)) = trapd {
        let got = until("snmptrapd", || {
            let s = std::fs::read_to_string(&out).unwrap_or_default();
            s.contains("to the chat apps").then_some(s)
        })
        .await;
        // Authenticated and decrypted by net-snmp itself: the event's
        // varbinds under the MagpieBox OID.
        assert!(
            got.contains("8072.9999.9999.7.2.2") && got.contains("system.test"),
            "{got}"
        );
        eprintln!("snmptrapd received:\n{got}");
        let _ = child.kill().await;
    }
    let _ = stop.send(());
    let _ = handle.await;
}

/// A foreground snmptrapd that accepts the v3 user's authPriv informs.
async fn snmptrapd(dir: &Path) -> (u16, std::path::PathBuf, tokio::process::Child) {
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let d = dir.join("trapd");
    std::fs::create_dir_all(&d).unwrap();
    let conf = d.join("snmptrapd.conf");
    std::fs::write(
        &conf,
        "createUser mbtrap SHA-256 \"auth passphrase 1\" AES \"priv passphrase 1\"\nauthUser log mbtrap priv\n",
    )
    .unwrap();
    let out = d.join("out.log");
    let child = tokio::process::Command::new("/usr/sbin/snmptrapd")
        .args(["-f", "-n", "-C", "-c"])
        .arg(&conf)
        .args(["-On", "-Lf"])
        .arg(&out)
        .arg(format!("udp:127.0.0.1:{port}"))
        .env("SNMP_PERSISTENT_DIR", &d)
        .env("MIBS", "")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    (port, out, child)
}
