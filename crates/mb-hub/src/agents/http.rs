//! The agent port (ADR-007 §2): mutual TLS with the agent CA. Enrolment,
//! the CA and the installer work without a client certificate; everything
//! else needs an enrolled, not revoked agent's certificate.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{FromRequestParts, Path, Query, Request, State},
    http::{Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use hyper_util::rt::TokioIo;
use mb_proto::agent::{
    EnrollRequest, JobResult, LogLine, Poll, Progress, RENEW_HEADER, RenewRequest, RenewResponse,
};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

use super::{
    AgentRow, JobMsg,
    relay::{RestUpstream, Upstream},
};
use crate::{
    error::{HubError, HubResult},
    state::AppState,
    util,
};

/// The TLS peer: SHA-256 of the client certificate, if one was presented.
#[derive(Debug, Clone)]
struct Peer {
    fingerprint: Option<String>,
    addr: SocketAddr,
}

/// An enrolled agent, from its client certificate.
struct Agent(AgentRow, String);

impl FromRequestParts<Arc<AppState>> for Agent {
    type Rejection = HubError;
    async fn from_request_parts(p: &mut Parts, state: &Arc<AppState>) -> Result<Self, HubError> {
        let peer = p
            .extensions
            .get::<Peer>()
            .cloned()
            .ok_or(HubError::Unauthorized)?;
        let fp = peer.fingerprint.ok_or(HubError::Unauthorized)?;
        Ok(Agent(
            super::identify(state, &fp).await?,
            peer.addr.ip().to_string(),
        ))
    }
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/agent/v1/ca.pem", get(ca_pem))
        .route("/agent/v1/install.sh", get(install_sh))
        .route("/agent/v1/install.ps1", get(install_ps1))
        .route("/agent/v1/download/{platform}/{file}", get(download))
        .route("/agent/v1/download/{file}", get(download_sums))
        .route("/agent/v1/enroll", post(enroll))
        .route("/agent/v1/poll", post(poll))
        .route("/agent/v1/renew", post(renew))
        .route("/agent/v1/probe/ping", get(probe_ping))
        .route("/agent/v1/probe/sink", post(probe_sink))
        .route("/agent/v1/probe/source", get(probe_source))
        .route("/agent/v1/jobs/{id}/progress", post(progress))
        .route("/agent/v1/jobs/{id}/log", post(log))
        .route("/agent/v1/jobs/{id}/result", post(result))
        .route("/agent/v1/repo/{token}/", any(repo_root))
        .route("/agent/v1/repo/{token}/{*rest}", any(repo))
        .fallback(|| async { HubError::NotFound })
        .with_state(state)
}

/// Serve the agent port until `shutdown`.
pub async fn serve(
    state: Arc<AppState>,
    listener: TcpListener,
    shutdown: impl std::future::Future<Output = ()>,
) -> anyhow::Result<()> {
    let Some(ca) = state.agent_ca.as_ref() else {
        return Ok(());
    };
    let acceptor = TlsAcceptor::from(ca.tls.clone());
    let app = router(state.clone());
    tracing::info!(listen = %listener.local_addr()?, url = %super::public_url(&state), "agent port listening");
    let limits = crate::netguard::ConnLimits::new(
        crate::netguard::MAX_TOTAL,
        crate::netguard::MAX_PER_ADDRESS,
    );
    let mut errors = crate::netguard::AcceptErrors::default();
    tokio::pin!(shutdown);
    loop {
        let (tcp, addr) = tokio::select! {
            r = listener.accept() => match r {
                Ok(v) => v,
                Err(e) => { errors.failed("agent", &e).await; continue; }
            },
            _ = &mut shutdown => return Ok(()),
        };
        // Over the limit: close at once, so the file is free again (F-014).
        let Some(ticket) = limits.admit(addr.ip(), false) else {
            tracing::debug!(%addr, "agent connection refused: too many open");
            continue;
        };
        let (app, acceptor) = (app.clone(), acceptor.clone());
        tokio::spawn(async move {
            let _ticket = ticket;
            let first = Arc::new(tokio::sync::Notify::new());
            let seen = first.clone();
            let work = async move {
                let tls = match acceptor.accept(tcp).await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::debug!(%addr, error = %e, "agent TLS handshake failed");
                        return;
                    }
                };
                let fingerprint = tls
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|c| c.first())
                    .map(|c| util::sha256_hex(c));
                let peer = Peer { fingerprint, addr };
                let svc = hyper::service::service_fn(move |mut req: hyper::Request<_>| {
                    seen.notify_one();
                    req.extensions_mut().insert(peer.clone());
                    app.clone().oneshot(req)
                });
                let _ = crate::netguard::builder()
                    .serve_connection(TokioIo::new(tls), svc)
                    .await;
            };
            if crate::netguard::until_first_request(first, work)
                .await
                .is_none()
            {
                tracing::debug!(%addr, "agent connection closed: no request in time");
            }
        });
    }
}

async fn ca_pem(State(state): State<Arc<AppState>>) -> HubResult<Response> {
    let ca = state.agent_ca.as_ref().ok_or(HubError::NotFound)?;
    Ok((
        [(header::CONTENT_TYPE, "application/x-pem-file")],
        ca.ca_pem.clone(),
    )
        .into_response())
}

async fn enroll(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> HubResult<Json<mb_proto::agent::EnrollResponse>> {
    let ip = req
        .extensions()
        .get::<Peer>()
        .map(|p| p.addr.ip().to_string())
        .unwrap_or_default();
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| HubError::BadRequest("request too large".into()))?;
    let body: EnrollRequest =
        serde_json::from_slice(&bytes).map_err(|e| HubError::BadRequest(e.to_string()))?;
    Ok(Json(super::enroll(&state, body, &ip).await?))
}

async fn poll(
    State(state): State<Arc<AppState>>,
    Agent(agent, ip): Agent,
    Json(p): Json<Poll>,
) -> HubResult<Response> {
    let renew = super::needs_renewal(&state, &agent);
    let mut r = match super::poll(&state, &agent, p.host, &ip).await? {
        Some(a) => Json(a).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    };
    if renew {
        r.headers_mut()
            .insert(RENEW_HEADER, header::HeaderValue::from_static("1"));
    }
    Ok(r)
}

async fn renew(
    State(state): State<Arc<AppState>>,
    Extension(peer): Extension<Peer>,
    Agent(agent, ip): Agent,
    Json(r): Json<RenewRequest>,
) -> HubResult<Json<RenewResponse>> {
    let presented = peer.fingerprint.ok_or(HubError::Unauthorized)?;
    Ok(Json(
        super::renew(&state, &agent, &presented, &r.csr_pem, &ip).await?,
    ))
}

/// Link test (agents only): a round trip.
async fn probe_ping(_a: Agent) -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Link test: read and discard the upload; answer how many bytes arrived.
async fn probe_sink(_a: Agent, req: Request) -> HubResult<String> {
    use futures_util::StreamExt;
    let mut body = req.into_body().into_data_stream();
    let mut n = 0u64;
    while let Some(c) = body.next().await {
        n += c.map_err(|e| HubError::BadRequest(e.to_string()))?.len() as u64;
        if n > PROBE_MAX {
            break;
        }
    }
    Ok(n.to_string())
}

#[derive(serde::Deserialize)]
struct SourceQuery {
    bytes: u64,
}

/// Link test: `bytes` of zeros (TLS does not compress); the agent hangs up
/// when its time is up.
async fn probe_source(_a: Agent, Query(q): Query<SourceQuery>) -> Response {
    const CHUNK: usize = 64 * 1024;
    let total = q.bytes.min(PROBE_MAX);
    let chunk = axum::body::Bytes::from(vec![0u8; CHUNK]);
    let stream = futures_util::stream::unfold(0u64, move |sent| {
        let chunk = chunk.clone();
        async move {
            if sent >= total {
                return None;
            }
            let n = (total - sent).min(CHUNK as u64);
            Some((
                Ok::<_, std::convert::Infallible>(chunk.slice(..n as usize)),
                sent + n,
            ))
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// One direction of a link test never moves more than this.
const PROBE_MAX: u64 = 1 << 30;

/// 204, or 409 when the hub wants the job stopped.
fn ack(cancelled: bool) -> StatusCode {
    if cancelled {
        StatusCode::CONFLICT
    } else {
        StatusCode::NO_CONTENT
    }
}

async fn progress(
    State(state): State<Arc<AppState>>,
    Agent(agent, ip): Agent,
    Path(id): Path<String>,
    Json(p): Json<Progress>,
) -> HubResult<StatusCode> {
    // Progress is the heartbeat while a job runs (there are no polls then).
    super::touch(&state, &agent.id, &ip).await;
    Ok(ack(state.agents.deliver(
        &agent.id,
        &id,
        JobMsg::Progress(p),
    )?))
}

async fn log(
    State(state): State<Arc<AppState>>,
    Agent(agent, _): Agent,
    Path(id): Path<String>,
    Json(l): Json<LogLine>,
) -> HubResult<StatusCode> {
    Ok(ack(state.agents.deliver(&agent.id, &id, JobMsg::Log(l))?))
}

async fn result(
    State(state): State<Arc<AppState>>,
    Agent(agent, _): Agent,
    Path(id): Path<String>,
    Json(r): Json<JobResult>,
) -> HubResult<StatusCode> {
    state.agents.deliver(&agent.id, &id, JobMsg::Result(r))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn repo_root(
    State(state): State<Arc<AppState>>,
    agent: Agent,
    Path(token): Path<String>,
    req: Request,
) -> HubResult<Response> {
    forward(&state, agent, &token, "", req).await
}

async fn repo(
    State(state): State<Arc<AppState>>,
    agent: Agent,
    Path((token, rest)): Path<(String, String)>,
    req: Request,
) -> HubResult<Response> {
    forward(&state, agent, &token, &rest, req).await
}

/// restic's REST paths an agent may delete: only its own locks. Creating
/// the repository and changing its config are the hub's.
fn append_only(method: &Method, rest: &str) -> HubResult<()> {
    let refused = match *method {
        Method::DELETE => !rest.starts_with("locks/"),
        Method::POST => rest.is_empty() || rest == "config",
        _ => false,
    };
    if refused {
        return Err(HubError::Forbidden);
    }
    Ok(())
}

const REQUEST_HEADERS: [header::HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::RANGE,
    header::ACCEPT,
];
const RESPONSE_HEADERS: [header::HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
];

/// Pass one restic REST request to the job's repository endpoint.
async fn forward(
    state: &Arc<AppState>,
    Agent(agent, _): Agent,
    token: &str,
    rest: &str,
    req: Request,
) -> HubResult<Response> {
    let route = state
        .agents
        .route(token)
        .filter(|r| r.agent_id == agent.id)
        .ok_or(HubError::NotFound)?;
    if rest.split('/').any(|s| s == ".." || s == ".") {
        return Err(HubError::BadRequest("bad repository path".into()));
    }
    append_only(req.method(), rest)?;
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    match &route.upstream {
        Upstream::Socket(socket, prefix) => {
            let rest = if prefix.is_empty() {
                rest.to_string()
            } else {
                format!("{prefix}/{rest}")
            };
            forward_socket(socket, &rest, &query, req).await
        }
        Upstream::Rest(up) => forward_rest(up, rest, &query, req).await,
    }
}

pub(crate) async fn forward_socket(
    socket: &std::path::Path,
    rest: &str,
    query: &str,
    req: Request,
) -> HubResult<Response> {
    let (parts, body) = req.into_parts();
    let mut up = hyper::Request::builder()
        .method(parts.method)
        .uri(format!("/{rest}{query}"))
        .header(header::HOST, "restic");
    for h in REQUEST_HEADERS {
        if let Some(v) = parts.headers.get(&h) {
            up = up.header(h, v);
        }
    }
    let up = up.body(body).map_err(|e| HubError::Internal(e.into()))?;
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|e| HubError::Unreachable(format!("repository endpoint: {e}")))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| HubError::Internal(e.into()))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let resp = sender
        .send_request(up)
        .await
        .map_err(|e| HubError::Unreachable(format!("repository endpoint: {e}")))?;
    let (p, b) = resp.into_parts();
    let mut out = Response::builder().status(p.status);
    for h in RESPONSE_HEADERS {
        if let Some(v) = p.headers.get(&h) {
            out = out.header(h, v);
        }
    }
    out.body(Body::new(b))
        .map_err(|e| HubError::Internal(e.into()))
}

/// A rest-server may not be append-only itself, so the hub refuses to
/// overwrite anything that exists (all repository files are named by
/// their content or a random id; only locks come and go).
async fn forward_rest(
    up: &RestUpstream,
    rest: &str,
    query: &str,
    req: Request,
) -> HubResult<Response> {
    let url = format!("{}{rest}{query}", up.base);
    let unreachable = |e: reqwest::Error| HubError::Unreachable(format!("rest-server: {e}"));
    let with_login = |b: reqwest::RequestBuilder| match &up.login {
        Some((u, p)) => b.basic_auth(u, Some(p.as_str())),
        None => b,
    };
    if req.method() == Method::POST && !rest.starts_with("locks/") {
        let head = with_login(up.client.head(&url))
            .send()
            .await
            .map_err(unreachable)?;
        if head.status().is_success() {
            return Err(HubError::Forbidden);
        }
    }
    let (parts, body) = req.into_parts();
    let mut b = with_login(up.client.request(parts.method, &url));
    for h in REQUEST_HEADERS {
        if let Some(v) = parts.headers.get(&h) {
            b = b.header(h, v);
        }
    }
    let resp = b
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(unreachable)?;
    let mut out = Response::builder().status(resp.status());
    for h in RESPONSE_HEADERS {
        if let Some(v) = resp.headers().get(&h) {
            out = out.header(h, v);
        }
    }
    out.body(Body::from_stream(resp.bytes_stream()))
        .map_err(|e| HubError::Internal(e.into()))
}

/// Binaries for installers: `<bin_dir>/<os>-<arch>/<file>`.
async fn download(
    State(state): State<Arc<AppState>>,
    Path((platform, file)): Path<(String, String)>,
) -> HubResult<Response> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            && !s.starts_with('.')
    };
    if !ok(&platform)
        || !ok(&file)
        || !matches!(
            file.as_str(),
            "mb-agent" | "restic" | "mb-agent.exe" | "restic.exe" | "magpiebox-agent.msi"
        )
    {
        return Err(HubError::NotFound);
    }
    let path = super::bin_dir(&state).join(&platform).join(&file);
    let data = tokio::fs::read(&path)
        .await
        .map_err(|_| HubError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], data).into_response())
}

/// The agent files' checksums and their release signature (ADR-013): an
/// agent checks them before it upgrades itself.
async fn download_sums(
    State(state): State<Arc<AppState>>,
    Path(file): Path<String>,
) -> HubResult<Response> {
    let sums = mb_proto::agent::AGENT_SUMS;
    if file != sums && file != format!("{sums}.sig") {
        return Err(HubError::NotFound);
    }
    let data = tokio::fs::read(super::bin_dir(&state).join(&file))
        .await
        .map_err(|_| HubError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], data).into_response())
}

/// The Linux installer for this hub's address and key pin.
fn linux_installer(url: &str, pin: &str) -> String {
    INSTALL_SH
        .replace("@URL@", url)
        .replace("@PIN@", pin)
        .replace("@MEMORY_PATH@", mb_proto::agent::MEMORY_DROPIN_PATH)
        .replace("@MEMORY_DROPIN@", mb_proto::agent::MEMORY_DROPIN)
}

/// The Linux installer. It contains no secrets: the token is an argument.
async fn install_sh(State(state): State<Arc<AppState>>) -> HubResult<Response> {
    let ca = state.agent_ca.as_ref().ok_or(HubError::NotFound)?;
    let script = linux_installer(&super::public_url(&state), &ca.server_pin);
    Ok((
        [(header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8")],
        script,
    )
        .into_response())
}

/// The Windows installer (PowerShell 5.1+, as Administrator). No secrets
/// either.
async fn install_ps1(State(state): State<Arc<AppState>>) -> HubResult<Response> {
    let ca = state.agent_ca.as_ref().ok_or(HubError::NotFound)?;
    let script = INSTALL_PS1
        .replace("@URL@", &super::public_url(&state))
        .replace("@PIN@", &ca.server_pin);
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        script,
    )
        .into_response())
}

const INSTALL_PS1: &str = r#"# MagpieBox agent installer (Windows). Served by the hub; usage in an
# elevated PowerShell:
#   curl.exe ... -o $env:TEMP\mb-install.ps1 URL/agent/v1/install.ps1
#   powershell -ExecutionPolicy Bypass -File $env:TEMP\mb-install.ps1 -Token TOKEN
# Without -Token on an enrolled machine it only upgrades the binaries.
param([string]$Url = '@URL@', [string]$Pin = '@PIN@', [string]$Token = '')
$ErrorActionPreference = 'Stop'
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this in PowerShell as Administrator.'
}
$Prog = Join-Path $env:ProgramFiles 'MagpieBox'
$Data = Join-Path $env:ProgramData 'MagpieBox'
$Dir = Join-Path $Data 'agent'
if (-not $Token -and -not (Test-Path (Join-Path $Dir 'agent.json'))) {
    throw 'Missing -Token (this machine is not enrolled yet).'
}
switch ($env:PROCESSOR_ARCHITECTURE) {
    'AMD64' { $Arch = 'x86_64' }
    default { throw "Unsupported CPU: $env:PROCESSOR_ARCHITECTURE" }
}
function Get-Hub([string]$Path, [string]$Out) {
    & curl.exe -fsS -k --pinnedpubkey $Pin -o $Out "$Url$Path"
    if ($LASTEXITCODE -ne 0) { throw "Download of $Path failed (curl exit $LASTEXITCODE)." }
}
$Tmp = Join-Path $env:TEMP ('mb-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $Tmp | Out-Null
try {
    Get-Hub "/agent/v1/download/windows-$Arch/mb-agent.exe" "$Tmp\mb-agent.exe"
    Get-Hub "/agent/v1/download/windows-$Arch/restic.exe" "$Tmp\restic.exe"
    New-Item -ItemType Directory -Force -Path $Prog, $Dir | Out-Null
    # Only SYSTEM and Administrators may read the agent's key and state.
    & icacls.exe $Data /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    $svc = Get-Service -Name 'MagpieBoxAgent' -ErrorAction SilentlyContinue
    try {
        if ($svc -and $svc.Status -ne 'Stopped') { Stop-Service -Name 'MagpieBoxAgent' }
        # The service reports Stopped a moment before its process is gone.
        Get-Process -Name 'mb-agent' -ErrorAction SilentlyContinue | Wait-Process -Timeout 120 -ErrorAction SilentlyContinue
        for ($i = 0; ; $i++) {
            try { Copy-Item -Force "$Tmp\mb-agent.exe", "$Tmp\restic.exe" $Prog; break }
            catch { if ($i -ge 10) { throw }; Start-Sleep -Seconds 2 }
        }
    } finally {
        # Never leave an installed agent stopped, even if the copy failed.
        if ($svc) { Start-Service -Name 'MagpieBoxAgent' -ErrorAction SilentlyContinue }
    }
} finally {
    Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
$Agent = Join-Path $Prog 'mb-agent.exe'
if ($Token) {
    $env:MB_AGENT_TOKEN = $Token
    & $Agent enroll --url $Url --pin $Pin
    $code = $LASTEXITCODE
    Remove-Item Env:\MB_AGENT_TOKEN
    if ($code -ne 0) { throw 'Enrolment failed.' }
} else {
    Write-Output 'Already enrolled: binaries upgraded.'
}
if (-not $svc) {
    New-Service -Name 'MagpieBoxAgent' -DisplayName 'MagpieBox agent' `
        -Description 'Backs up this machine for MagpieBox.' `
        -BinaryPathName ('"' + $Agent + '" service') -StartupType Automatic | Out-Null
}
Start-Service -Name 'MagpieBoxAgent'
Write-Output 'MagpieBox agent installed and running (Get-Service MagpieBoxAgent).'
"#;

const INSTALL_SH: &str = r#"#!/bin/sh
# MagpieBox agent installer (Linux). Served by the hub; usage:
#   curl ... /agent/v1/install.sh | sh -s -- --url URL --pin PIN --token TOKEN
# Without --token on an enrolled machine it only upgrades the binaries.
set -eu
URL="@URL@"; PIN="@PIN@"; TOKEN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --url) URL="$2"; shift 2 ;;
    --pin) PIN="$2"; shift 2 ;;
    --token) TOKEN="$2"; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
[ "$(id -u)" -eq 0 ] || { echo "Run as root." >&2; exit 1; }
DIR=/etc/magpiebox-agent
if [ -z "$TOKEN" ] && [ ! -f "$DIR/agent.json" ]; then
  echo "Missing --token (this machine is not enrolled yet)." >&2; exit 2
fi
case "$(uname -m)" in
  x86_64|amd64) ARCH=x86_64 ;;
  aarch64|arm64) ARCH=aarch64 ;;
  *) echo "Unsupported CPU: $(uname -m)" >&2; exit 1 ;;
esac
get() { curl -fsS -k --pinnedpubkey "$PIN" "$URL$1" -o "$2"; }
install -d -m 0700 "$DIR" /var/lib/magpiebox-agent
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
get /agent/v1/ca.pem "$TMP/ca.pem"
get "/agent/v1/download/linux-$ARCH/mb-agent" "$TMP/mb-agent"
get "/agent/v1/download/linux-$ARCH/restic" "$TMP/restic"
install -m 0755 "$TMP/mb-agent" /usr/local/bin/mb-agent
install -m 0755 "$TMP/restic" /usr/local/lib/magpiebox-restic
install -m 0644 "$TMP/ca.pem" "$DIR/ca.pem"
if [ -n "$TOKEN" ]; then
  /usr/local/bin/mb-agent enroll --url "$URL" --ca "$DIR/ca.pem" --token "$TOKEN"
else
  echo "Already enrolled: binaries upgraded."
fi
if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
  cat > /etc/systemd/system/mb-agent.service <<'UNIT'
[Unit]
Description=MagpieBox agent
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/mb-agent run
Restart=always
RestartSec=10s
UMask=0077
# No core files: memory holds repository passwords and the agent key.
LimitCORE=0
# Stopping or restarting the agent also stops restic and hooks it started.
KillMode=control-group
TimeoutStopSec=90s
# Backups give way to the machine's real work: lowest CPU and disk priority
# that still makes progress.
Nice=10
CPUWeight=20
IOSchedulingClass=best-effort
IOSchedulingPriority=7
IOWeight=20

[Install]
WantedBy=multi-user.target
UNIT
  # A soft memory limit, so the files a backup reads do not fill this
  # machine's RAM as cache (systemctl edit mb-agent changes it).
  install -d -m 0755 "$(dirname "@MEMORY_PATH@")"
  cat > "@MEMORY_PATH@" <<'DROPIN'
@MEMORY_DROPIN@DROPIN
  chmod 0644 "@MEMORY_PATH@"
  systemctl daemon-reload
  systemctl enable mb-agent
  systemctl restart mb-agent
  echo "MagpieBox agent installed and running (systemctl status mb-agent)."
else
  echo "Installed. Start it with: /usr/local/bin/mb-agent run"
fi
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_linux_installer_sets_the_agents_memory_limit() {
        let sh = linux_installer("https://hub.example:8444", "sha256//AAAA");
        assert!(!sh.contains('@'), "a placeholder is left: {sh}");
        let want = format!(
            "cat > \"{p}\" <<'DROPIN'\n{d}DROPIN\n  chmod 0644 \"{p}\"",
            p = mb_proto::agent::MEMORY_DROPIN_PATH,
            d = mb_proto::agent::MEMORY_DROPIN
        );
        assert!(sh.contains(&want), "{sh}");
        assert!(mb_proto::agent::MEMORY_DROPIN.contains("\nMemoryHigh=1G\n"));
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("install.sh");
        std::fs::write(&f, &sh).unwrap();
        let st = std::process::Command::new("sh")
            .arg("-n")
            .arg(&f)
            .status()
            .unwrap();
        assert!(st.success(), "sh -n failed");
    }

    #[test]
    fn agents_may_add_but_never_delete_or_rewrite_the_repository() {
        for (m, p, ok) in [
            (Method::GET, "config", true),
            (Method::POST, "data/ab12", true),
            (Method::POST, "snapshots/ab12", true),
            (Method::POST, "locks/ab12", true),
            (Method::DELETE, "locks/ab12", true),
            (Method::DELETE, "data/ab12", false),
            (Method::DELETE, "snapshots/ab12", false),
            (Method::DELETE, "keys/ab12", false),
            (Method::DELETE, "", false),
            (Method::POST, "", false),
            (Method::POST, "config", false),
        ] {
            assert_eq!(append_only(&m, p).is_ok(), ok, "{m} {p}");
        }
    }
}
