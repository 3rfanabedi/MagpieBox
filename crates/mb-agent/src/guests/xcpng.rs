//! XCP-ng / XenServer, agentless (ADR-007 §1a): the agent talks to the
//! pool's XAPI over HTTPS (JSON-RPC), with the certificate pinned to the
//! fingerprint the user confirmed; nothing is installed in dom0.
//!
//! A backup is the XVA export (`/export`, uncompressed so restic can
//! deduplicate) of a temporary snapshot, or of the VM itself after a clean
//! shutdown. A restore is an `/import` streamed from `restic dump`; XAPI
//! gives the copy new UUIDs and MAC addresses.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use mb_proto::guest::{Guest, GuestKind, GuestMode, GuestRestore, Platform, Remote};
use mb_restic::StdinSource;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::WebPkiSupportedAlgorithms,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{GuestRef, Prepared, RestoreCtx, Undo, cancelled, stream_file};
use crate::Agent;

/// Most calls; shutdown, snapshot and import get longer.
const CALL_LIMIT: Duration = Duration::from_secs(120);
const SLOW_LIMIT: Duration = Duration::from_secs(900);
const NULL: &str = "OpaqueRef:NULL";

/// Accepts exactly one certificate (by SHA-256), or, with no pin, any
/// certificate, only to report its fingerprint.
#[derive(Debug)]
struct Pinned {
    sha256: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = hex::encode(Sha256::digest(end_entity.as_ref()));
        *self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fp.clone());
        match &self.sha256 {
            None => Ok(ServerCertVerified::assertion()),
            Some(want) if want.eq_ignore_ascii_case(&fp) => Ok(ServerCertVerified::assertion()),
            Some(_) => Err(rustls::Error::General(format!(
                "the server's certificate changed (now SHA-256 {fp}); confirm the new one in MagpieBox"
            ))),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

pub(super) fn client(
    pin: Option<&str>,
    seen: Arc<Mutex<Option<String>>>,
) -> Result<reqwest::Client, String> {
    let provider = rustls::crypto::ring::default_provider();
    let algs = provider.signature_verification_algorithms;
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            sha256: pin.map(str::to_string),
            seen,
            algs,
        }))
        .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .connect_timeout(Duration::from_secs(20))
        .user_agent(concat!("mb-agent/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// `https://host[:port]`, nothing else.
pub(super) fn base_url(url: &str) -> Result<String, String> {
    let u = url.trim().trim_end_matches('/');
    let host = u
        .strip_prefix("https://")
        .ok_or("the address must start with https://")?;
    if host.is_empty() || host.contains(['/', '?', '#', '@', ' ']) {
        return Err("the address is https:// and a host name or IP, without a path".into());
    }
    Ok(u.to_string())
}

/// The certificate fingerprint of `url`, for the user to confirm.
pub async fn fingerprint(url: &str) -> Result<String, String> {
    let url = base_url(url)?;
    let seen = Arc::default();
    let http = client(None, Arc::clone(&seen))?;
    // Any answer (or an HTTP error) means the handshake happened.
    let _ = http
        .get(&url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    let fp = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    fp.ok_or_else(|| format!("{url} sent no certificate"))
}

/// A logged-in XAPI session.
pub struct Xapi {
    http: reqwest::Client,
    url: String,
    pin: String,
    session: Zeroizing<String>,
}

impl Xapi {
    pub async fn login(r: &Remote) -> Result<Xapi, String> {
        let url = base_url(&r.url)?;
        let http = client(Some(&r.fingerprint), Arc::default())?;
        let mut x = Xapi {
            http,
            url,
            pin: r.fingerprint.clone(),
            session: Zeroizing::new(String::new()),
        };
        let s = x
            .rpc(
                "session.login_with_password",
                vec![
                    json!(r.username),
                    json!(r.password),
                    json!("2.21"),
                    json!("MagpieBox"),
                ],
                CALL_LIMIT,
            )
            .await?;
        x.session = Zeroizing::new(s.as_str().ok_or("XAPI: no session")?.to_string());
        Ok(x)
    }

    async fn rpc(
        &self,
        method: &str,
        params: Vec<Value>,
        limit: Duration,
    ) -> Result<Value, String> {
        let body = json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 });
        let resp = self
            .http
            .post(format!("{}/jsonrpc", self.url))
            .json(&body)
            .timeout(limit)
            .send()
            .await
            .map_err(|e| format!("XAPI {}: {}", self.url, error_chain(&e)))?;
        let v: Value = resp
            .json()
            .await
            .map_err(|e| format!("XAPI {method}: unreadable answer: {e}"))?;
        if let Some(e) = v.get("error") {
            let msg = e.get("message").and_then(Value::as_str).unwrap_or("error");
            let data = e
                .get("data")
                .and_then(Value::as_array)
                .map(|d| {
                    d.iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.starts_with("OpaqueRef:"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            return Err(match msg {
                "SESSION_AUTHENTICATION_FAILED" => {
                    "XCP-ng refused the user name or password".to_string()
                }
                _ if data.is_empty() => format!("XAPI {method}: {msg}"),
                _ => format!("XAPI {method}: {msg} {data}"),
            });
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    /// A call in this session.
    async fn call(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        self.call_for(method, args, CALL_LIMIT).await
    }

    async fn call_for(
        &self,
        method: &str,
        args: &[Value],
        limit: Duration,
    ) -> Result<Value, String> {
        let mut p = vec![json!(self.session.as_str())];
        p.extend_from_slice(args);
        self.rpc(method, p, limit).await
    }

    async fn text(&self, method: &str, args: &[Value]) -> Result<String, String> {
        Ok(self
            .call(method, args)
            .await?
            .as_str()
            .unwrap_or_default()
            .to_string())
    }

    pub async fn logout(self) {
        let _ = self
            .rpc(
                "session.logout",
                vec![json!(self.session.as_str())],
                CALL_LIMIT,
            )
            .await;
    }
}

pub(super) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        let m = c.to_string();
        if !s.contains(&m) {
            s.push_str(": ");
            s.push_str(&m);
        }
        cur = c.source();
    }
    s
}

/// XAPI numbers arrive as numbers or as strings.
fn num(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn refs(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Every VM of the pool (not templates, snapshots or dom0).
pub async fn list(r: &Remote) -> Result<Vec<Guest>, String> {
    let x = Xapi::login(r).await?;
    let out = list_in(&x).await;
    x.logout().await;
    out
}

async fn list_in(x: &Xapi) -> Result<Vec<Guest>, String> {
    let (vms, vbds, vdis) = tokio::try_join!(
        x.call("VM.get_all_records", &[]),
        x.call("VBD.get_all_records", &[]),
        x.call("VDI.get_all_records", &[]),
    )?;
    let empty = serde_json::Map::new();
    let (vms, vbds, vdis) = (
        vms.as_object().unwrap_or(&empty),
        vbds.as_object().unwrap_or(&empty),
        vdis.as_object().unwrap_or(&empty),
    );
    let flag = |r: &Value, k: &str| r.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut out = Vec::new();
    for vm in vms.values() {
        if flag(vm, "is_a_template") || flag(vm, "is_a_snapshot") || flag(vm, "is_control_domain") {
            continue;
        }
        let s = |k: &str| {
            vm.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let disk: u64 = refs(vm.get("VBDs").unwrap_or(&Value::Null))
            .iter()
            .filter_map(|b| vbds.get(b))
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("Disk"))
            .filter_map(|b| b.get("VDI").and_then(Value::as_str))
            .filter_map(|d| vdis.get(d))
            .filter_map(|d| d.get("virtual_size").and_then(num))
            .sum();
        out.push(Guest {
            platform: Platform::Xcpng,
            kind: GuestKind::Vm,
            id: s("uuid"),
            name: s("name_label"),
            state: s("power_state").to_lowercase(),
            disk_bytes: (disk > 0).then_some(disk),
            memory_bytes: vm.get("memory_static_max").and_then(num).filter(|m| *m > 0),
            modes: vec![GuestMode::Snapshot, GuestMode::Stop],
            note: None,
        });
    }
    Ok(out)
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// What a backup changed on the pool: undone by [`finish`].
pub struct Pending {
    x: Xapi,
    snapshot: Option<String>,
    start: Option<String>,
}

fn snapshot_prefix(agent: &Agent) -> String {
    format!("magpiebox-{}-", agent.state.name)
}

pub async fn prepare(
    agent: &Agent,
    g: &GuestRef<'_>,
    r: &Remote,
    say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    if !is_uuid(g.id) {
        return Err(format!("{} is not a VM UUID", g.id));
    }
    let x = Xapi::login(r).await?;
    let mut pending = Pending {
        x,
        snapshot: None,
        start: None,
    };
    match prepare_in(agent, g, &mut pending, say).await {
        Ok(uuid) => {
            let stdin = export_source(&pending.x, g.id, &uuid)?;
            Ok(Prepared {
                paths: Vec::new(),
                stdin: Some(stdin),
                undo: Undo::Xapi(pending),
            })
        }
        Err(e) => {
            let _ = finish(pending, say).await;
            Err(e)
        }
    }
}

/// Returns the UUID to export: a new snapshot, or the (stopped) VM.
async fn prepare_in(
    agent: &Agent,
    g: &GuestRef<'_>,
    p: &mut Pending,
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    let x = &p.x;
    let vm = x.text("VM.get_by_uuid", &[json!(g.id)]).await?;
    let state = x.text("VM.get_power_state", &[json!(vm)]).await?;
    // Snapshots this agent left behind (it stopped mid-backup).
    let prefix = snapshot_prefix(agent);
    for s in refs(&x.call("VM.get_snapshots", &[json!(vm)]).await?) {
        if x.text("VM.get_name_label", &[json!(s)])
            .await?
            .starts_with(&prefix)
        {
            say(format!(
                "removing a snapshot left by an earlier backup of {}",
                g.id
            ));
            destroy_snapshot(x, &s).await?;
        }
    }
    if state == "Halted" {
        return Ok(g.id.to_string());
    }
    match g.mode {
        GuestMode::Stop => {
            say(format!("shutting {} down for the backup", g.id));
            // Never forced: a VM that does not shut down fails the backup.
            x.call_for("VM.clean_shutdown", &[json!(vm)], SLOW_LIMIT)
                .await
                .map_err(|e| format!("{e} (the VM needs its guest tools, or must answer ACPI)"))?;
            p.start = Some(vm);
            Ok(g.id.to_string())
        }
        _ => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let name = format!("{prefix}{now}");
            let snap = x
                .call_for("VM.snapshot", &[json!(vm), json!(name)], SLOW_LIMIT)
                .await?
                .as_str()
                .unwrap_or_default()
                .to_string();
            p.snapshot = Some(snap.clone());
            x.text("VM.get_uuid", &[json!(snap)]).await
        }
    }
}

/// `mb-agent xapi-export` streams the export to restic; the session goes
/// in its environment.
fn export_source(x: &Xapi, vm_uuid: &str, export_uuid: &str) -> Result<StdinSource, String> {
    let exe = std::env::current_exe().map_err(|e| format!("own binary: {e}"))?;
    // A binary replaced by an upgrade shows as "… (deleted)".
    let exe = exe.display().to_string();
    let exe = exe.trim_end_matches(" (deleted)").to_string();
    Ok(StdinSource {
        filename: format!("xcpng-{vm_uuid}.xva"),
        env: vec![
            ("MB_XAPI_URL".into(), Zeroizing::new(x.url.clone())),
            ("MB_XAPI_PIN".into(), Zeroizing::new(x.pin.clone())),
            ("MB_XAPI_SESSION".into(), x.session.clone()),
            (
                "MB_XAPI_UUID".into(),
                Zeroizing::new(export_uuid.to_string()),
            ),
        ],
        command: vec![exe, "xapi-export".into()],
    })
}

/// The export, written to standard output (`mb-agent xapi-export`).
pub async fn export_to_stdout() -> Result<(), String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let var = |k: &str| std::env::var(k).map_err(|_| format!("{k} is not set"));
    let (url, pin, session, uuid) = (
        var("MB_XAPI_URL")?,
        var("MB_XAPI_PIN")?,
        Zeroizing::new(var("MB_XAPI_SESSION")?),
        var("MB_XAPI_UUID")?,
    );
    let http = client(Some(&pin), Arc::default())?;
    let q = query(&[
        ("session_id", session.as_str()),
        ("uuid", uuid.as_str()),
        ("use_compression", "false"),
    ]);
    let resp = http
        .get(format!("{}/export?{}", base_url(&url)?, q.as_str()))
        .send()
        .await
        .map_err(|e| format!("XAPI export: {}", error_chain(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("XAPI export: HTTP {}", resp.status()));
    }
    let mut out = tokio::io::stdout();
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        // A broken stream must fail the backup, not end it early.
        let chunk = chunk.map_err(|e| format!("XAPI export broke off: {}", error_chain(&e)))?;
        out.write_all(&chunk)
            .await
            .map_err(|e| format!("writing the export: {e}"))?;
    }
    out.flush().await.map_err(|e| e.to_string())
}

/// A snapshot and its disks (snapshot disks are not shared with the VM).
async fn destroy_snapshot(x: &Xapi, snap: &str) -> Result<(), String> {
    let mut vdis = Vec::new();
    for b in refs(&x.call("VM.get_VBDs", &[json!(snap)]).await?) {
        if x.text("VBD.get_type", &[json!(b)]).await? == "Disk" {
            let d = x.text("VBD.get_VDI", &[json!(b)]).await?;
            if d != NULL {
                vdis.push(d);
            }
        }
    }
    x.call_for("VM.destroy", &[json!(snap)], SLOW_LIMIT).await?;
    for d in vdis {
        x.call_for("VDI.destroy", &[json!(d)], SLOW_LIMIT).await?;
    }
    Ok(())
}

pub async fn finish(p: Pending, say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Some(s) = &p.snapshot
        && let Err(e) = destroy_snapshot(&p.x, s).await
    {
        errors.push(format!("could not remove the backup snapshot: {e}"));
    }
    if let Some(vm) = &p.start {
        say("starting the VM again".into());
        if let Err(e) =
            p.x.call_for(
                "VM.start",
                &[json!(vm), json!(false), json!(false)],
                SLOW_LIMIT,
            )
            .await
        {
            errors.push(format!("could not start the VM again: {e}"));
        }
    }
    p.x.logout().await;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

async fn storage_repository(x: &Xapi, storage: &str) -> Result<String, String> {
    if storage.is_empty() {
        let pool = refs(&x.call("pool.get_all", &[]).await?)
            .into_iter()
            .next()
            .ok_or("XAPI: no pool")?;
        let sr = x.text("pool.get_default_SR", &[json!(pool)]).await?;
        if sr == NULL || sr.is_empty() {
            return Err("the pool has no default storage; choose one".into());
        }
        return Ok(sr);
    }
    if is_uuid(storage) {
        return x.text("SR.get_by_uuid", &[json!(storage)]).await;
    }
    match refs(&x.call("SR.get_by_name_label", &[json!(storage)]).await?).as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("no storage named {storage}")),
        _ => Err(format!(
            "several storages are named {storage}; give its UUID"
        )),
    }
}

pub async fn restore(ctx: &RestoreCtx<'_>, g: &GuestRestore) -> Result<String, String> {
    let r = g
        .remote
        .as_ref()
        .ok_or("the hub sent no XCP-ng connection")?;
    let x = Xapi::login(r).await?;
    let out = restore_in(ctx, g, &x).await;
    x.logout().await;
    out
}

async fn restore_in(ctx: &RestoreCtx<'_>, g: &GuestRestore, x: &Xapi) -> Result<String, String> {
    use tokio::io::AsyncReadExt;
    if !refs(&x.call("VM.get_by_name_label", &[json!(g.new_id)]).await?).is_empty() {
        return Err(format!(
            "a VM named {} already exists; choose another name",
            g.new_id
        ));
    }
    let file = &stream_file(g)?;
    let sr = storage_repository(x, &g.storage).await?;
    // XAPI refuses a chunked upload (IMPORT_ERROR_CANNOT_HANDLE_CHUNKED).
    let size = ctx
        .restic
        .file_size(ctx.repo, ctx.snapshot_id, file)
        .await
        .map_err(|e| e.to_string())?;
    let task = x
        .text(
            "task.create",
            &[json!("MagpieBox restore"), json!(g.new_id)],
        )
        .await?;
    (ctx.say)(format!("importing into XCP-ng as {}", g.new_id));
    let mut dump = ctx
        .restic
        .dump_command(ctx.repo, ctx.snapshot_id, file)
        .map_err(|e| e.to_string())?
        .spawn()
        .map_err(|e| format!("could not start restic: {e}"))?;
    let stdout = dump.stdout.take().ok_or("no restic output")?;
    let body =
        reqwest::Body::wrap_stream(futures_util::stream::unfold(stdout, |mut o| async move {
            let mut buf = vec![0u8; 256 * 1024];
            match o.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(buf), o))
                }
                Err(e) => Some((Err(e), o)),
            }
        }));
    let q = query(&[
        ("session_id", x.session.as_str()),
        ("sr_id", sr.as_str()),
        ("task_id", task.as_str()),
    ]);
    let put = x
        .http
        .put(format!("{}/import?{}", x.url, q.as_str()))
        .header(reqwest::header::CONTENT_LENGTH, size)
        .body(body)
        .send();
    let mut cancel = ctx.cancel.clone();
    let sent = tokio::select! {
        r = put => Some(r),
        _ = cancelled(&mut cancel) => None,
    };
    let Some(sent): Option<reqwest::Result<reqwest::Response>> = sent else {
        let _ = dump.kill().await;
        let _ = x.call("task.cancel", &[json!(task)]).await;
        let _ = x.call("task.destroy", &[json!(task)]).await;
        return Err("cancelled".into());
    };
    let dumped = dump.wait().await.map_err(|e| e.to_string())?;
    let result = async {
        // XAPI's answer first: when it gives up, restic dump fails too.
        let resp = sent.map_err(|e| format!("XAPI import: {}", error_chain(&e)))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("XAPI import: HTTP {status} {}", text.trim()));
        }
        if !dumped.success() {
            let mut b = Vec::new();
            if let Some(e) = dump.stderr.as_mut() {
                let _ = e.take(64 * 1024).read_to_end(&mut b).await;
            }
            return Err(format!(
                "restic dump failed: {}",
                String::from_utf8_lossy(&b).lines().last().unwrap_or("")
            ));
        }
        // The import goes on in the task after the upload.
        loop {
            match x.text("task.get_status", &[json!(task)]).await?.as_str() {
                "pending" => tokio::time::sleep(Duration::from_secs(2)).await,
                "success" => break,
                other => {
                    let info = x.call("task.get_error_info", &[json!(task)]).await?;
                    return Err(format!("XAPI import {other}: {}", refs(&info).join(" ")));
                }
            }
        }
        let res = x.text("task.get_result", &[json!(task)]).await?;
        opaque_refs(&res)
            .into_iter()
            .next()
            .ok_or_else(|| format!("XAPI import gave no VM ({res})"))
    }
    .await;
    let _ = x.call("task.destroy", &[json!(task)]).await;
    let vm = result?;
    x.call("VM.set_name_label", &[json!(vm), json!(g.new_id)])
        .await?;
    let uuid = x.text("VM.get_uuid", &[json!(vm)]).await?;
    if g.start {
        x.call_for(
            "VM.start",
            &[json!(vm), json!(false), json!(false)],
            SLOW_LIMIT,
        )
        .await?;
    }
    Ok(format!(
        "restored as VM {} ({uuid}){}",
        g.new_id,
        if g.start { " and started it" } else { "" }
    ))
}

/// `k=v&…`, percent-encoded (it holds the session: kept zeroized).
fn query(pairs: &[(&str, &str)]) -> Zeroizing<String> {
    let mut q = Zeroizing::new(String::new());
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            q.push('&');
        }
        q.push_str(k);
        q.push('=');
        for b in v.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                q.push(char::from(b));
            } else {
                q.push_str(&format!("%{b:02X}"));
            }
        }
    }
    q
}

/// `OpaqueRef:…` values in a task result (XML-RPC text).
fn opaque_refs(s: &str) -> Vec<String> {
    s.match_indices("OpaqueRef:")
        .map(|(i, _)| {
            s[i..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == '-')
                .collect::<String>()
        })
        .filter(|r| r != NULL)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(base_url("https://10.0.0.5/").unwrap(), "https://10.0.0.5");
        assert!(base_url("http://10.0.0.5").is_err());
        assert!(base_url("https://h/x").is_err());
        assert!(is_uuid("3f78a2f9-258c-a253-a997-73263ef703cc"));
        assert!(!is_uuid("3f78a2f9258ca253a99773263ef703cc"));
        assert_eq!(
            opaque_refs(
                "<value><array><data><value>OpaqueRef:ab-12</value></data></array></value>"
            ),
            vec!["OpaqueRef:ab-12"]
        );
        assert_eq!(num(&json!("42")), Some(42));
        assert_eq!(num(&json!(42)), Some(42));
        assert_eq!(
            query(&[("session_id", "OpaqueRef:a b"), ("x", "1")]).as_str(),
            "session_id=OpaqueRef%3Aa%20b&x=1"
        );
    }
}
