//! Spike S4: Rust feasibility for mb-hub.
//!
//! Proves: rcgen CA + CSR signing, rustls mTLS with client identity, SSE,
//! embedded static files, Askama templates, and a streaming reverse proxy from
//! mTLS to a rest-server listening on a Unix socket (ADR-002).
//!
//! Throwaway code: not part of the product workspace.

use std::{convert::Infallible, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use askama::Template;
use axum::{
    Extension, Router,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{any, get},
};
use base64::Engine;
use futures_util::{Stream, StreamExt};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, date_time_ymd,
};
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, UnixStream};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

#[derive(Clone, Debug)]
struct ClientId(String);

#[derive(Debug)]
struct AppState {
    allowed_fingerprint: String,
    upstream_sock: PathBuf,
    upstream_user: String,
    upstream_auth: HeaderValue,
}

#[derive(Template)]
#[template(path = "ui.html")]
struct UiPage {
    client: String,
}

#[derive(rust_embed::RustEmbed)]
#[folder = "assets/"]
struct Assets;

fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn write_private(path: &std::path::Path, contents: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    std::io::Write::write_all(&mut f, contents.as_bytes())?;
    Ok(())
}

fn ca_params(cn: &str) -> Result<CertificateParams> {
    let mut p = CertificateParams::new(Vec::<String>::new())?;
    p.distinguished_name.push(DnType::CommonName, cn);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    p.not_before = date_time_ymd(2026, 1, 1);
    p.not_after = date_time_ymd(2036, 1, 1);
    Ok(p)
}

/// Create a hub CA, a server cert, an agent key + CSR signed by the hub, and a
/// "rogue" client cert from an unrelated CA.
fn pki(dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;

    // Hub CA.
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params("mb-spike-hub-ca")?.self_signed(&ca_key)?;
    std::fs::write(dir.join("ca.pem"), ca_cert.pem())?;
    let issuer = Issuer::new(ca_params("mb-spike-hub-ca")?, ca_key);

    // Hub server certificate.
    let srv_key = KeyPair::generate()?;
    let mut sp = CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])?;
    sp.distinguished_name
        .push(DnType::CommonName, "mb-spike-hub");
    sp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    std::fs::write(
        dir.join("server.pem"),
        sp.signed_by(&srv_key, &issuer)?.pem(),
    )?;
    write_private(&dir.join("server.key"), &srv_key.serialize_pem())?;

    // Agent side: generate key and CSR. The CSR asks for a misleading CN.
    let agent_key = KeyPair::generate()?;
    let mut req = CertificateParams::new(Vec::<String>::new())?;
    req.distinguished_name
        .push(DnType::CommonName, "i-am-admin");
    let csr_pem = req.serialize_request(&agent_key)?.pem()?;
    std::fs::write(dir.join("agent.csr"), &csr_pem)?;

    // Hub side: parse + verify the CSR, keep only its public key, and issue a
    // certificate with hub-chosen subject and usages.
    let csr = CertificateSigningRequestParams::from_pem(&csr_pem)?;
    let mut ap = CertificateParams::new(Vec::<String>::new())?;
    ap.distinguished_name.push(DnType::CommonName, "agent-0001");
    ap.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let agent_cert = ap.signed_by(&csr.public_key, &issuer)?;
    std::fs::write(dir.join("agent.pem"), agent_cert.pem())?;
    std::fs::write(dir.join("agent.fp"), fingerprint(agent_cert.der()))?;
    // restic --tls-client-cert wants certificate and key in one PEM file.
    write_private(
        &dir.join("agent-bundle.pem"),
        &format!("{}{}", agent_cert.pem(), agent_key.serialize_pem()),
    )?;

    // Rogue client: valid cert, but from an unrelated CA.
    let rogue_ca_key = KeyPair::generate()?;
    let rogue_issuer = Issuer::new(ca_params("rogue-ca")?, rogue_ca_key);
    let rogue_key = KeyPair::generate()?;
    let mut rp = CertificateParams::new(Vec::<String>::new())?;
    rp.distinguished_name.push(DnType::CommonName, "agent-0001");
    rp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    write_private(
        &dir.join("rogue-bundle.pem"),
        &format!(
            "{}{}",
            rp.signed_by(&rogue_key, &rogue_issuer)?.pem(),
            rogue_key.serialize_pem()
        ),
    )?;
    Ok(())
}

async fn whoami(Extension(ClientId(fp)): Extension<ClientId>) -> String {
    format!("client-fingerprint {fp}\n")
}

async fn events() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let ticks = tokio_stream::wrappers::IntervalStream::new(tokio::time::interval(
        Duration::from_millis(500),
    ));
    let stream = ticks.enumerate().map(|(seq, _)| {
        Ok(Event::default()
            .id(seq.to_string())
            .event("tick")
            .data(format!("{{\"seq\":{seq}}}")))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn static_file(Path(path): Path<String>) -> Response {
    let Some(file) = Assets::get(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = if path.ends_with(".css") {
        "text/css"
    } else {
        "application/octet-stream"
    };
    ([(header::CONTENT_TYPE, mime)], file.data.into_owned()).into_response()
}

async fn ui(Extension(ClientId(fp)): Extension<ClientId>) -> Response {
    match (UiPage { client: fp }).render() {
        Ok(html) => ([(header::CONTENT_TYPE, "text/html")], html).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Streaming reverse proxy: mTLS-authenticated agent -> rest-server on a Unix
/// socket. The agent never sees or sends rest-server credentials.
async fn proxy(
    State(st): State<Arc<AppState>>,
    Extension(ClientId(fp)): Extension<ClientId>,
    Path(rest): Path<String>,
    req: Request,
) -> Response {
    if fp != st.allowed_fingerprint {
        return (StatusCode::FORBIDDEN, "no active job for this agent\n").into_response();
    }
    match forward(&st, &rest, req).await {
        Ok(resp) => resp,
        Err(e) => (StatusCode::BAD_GATEWAY, format!("upstream: {e:#}\n")).into_response(),
    }
}

async fn forward(st: &AppState, rest: &str, req: Request) -> Result<Response> {
    if rest.split('/').any(|seg| seg == "..") {
        bail!("path traversal rejected");
    }
    let (mut parts, body) = req.into_parts();
    let query = parts
        .uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    parts.uri = format!("/{}/{rest}{query}", st.upstream_user).parse()?;
    parts
        .headers
        .insert(header::HOST, HeaderValue::from_static("localhost"));
    parts
        .headers
        .insert(header::AUTHORIZATION, st.upstream_auth.clone());
    let upstream_req = axum::http::Request::from_parts(parts, body);

    let stream = UnixStream::connect(&st.upstream_sock)
        .await
        .context("connect rest-server socket")?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let resp = sender.send_request(upstream_req).await?;
    Ok(resp.map(Body::new))
}

async fn serve(dir: PathBuf, listen: String, sock: PathBuf, auth_file: PathBuf) -> Result<()> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let mut roots = RootCertStore::empty();
    for ca in CertificateDer::pem_file_iter(dir.join("ca.pem"))? {
        roots.add(ca?)?;
    }
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build()?;
    let chain =
        CertificateDer::pem_file_iter(dir.join("server.pem"))?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(dir.join("server.key"))?;
    let tls = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));

    let creds = std::fs::read_to_string(&auth_file)?;
    let creds = creds.trim();
    let user = creds.split(':').next().unwrap_or_default().to_string();
    let mut auth = HeaderValue::from_str(&format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(creds)
    ))?;
    auth.set_sensitive(true);
    let state = Arc::new(AppState {
        allowed_fingerprint: std::fs::read_to_string(dir.join("agent.fp"))?
            .trim()
            .to_string(),
        upstream_sock: sock,
        upstream_user: user,
        upstream_auth: auth,
    });

    let app = Router::new()
        .route("/whoami", get(whoami))
        .route("/events", get(events))
        .route("/ui", get(ui))
        .route("/static/{*path}", get(static_file))
        .route("/repo/{*rest}", any(proxy))
        .with_state(state);

    let listener = TcpListener::bind(&listen).await?;
    eprintln!("s4-hub listening on {listen} (mTLS required)");
    loop {
        let (tcp, peer) = listener.accept().await?;
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let tls = match acceptor.accept(tcp).await {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("tls handshake from {peer} rejected: {e}");
                    return;
                }
            };
            let Some(fp) = tls
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|c| c.first())
                .map(|c| fingerprint(c))
            else {
                return;
            };
            let svc = hyper::service::service_fn(move |mut req: hyper::Request<_>| {
                req.extensions_mut().insert(ClientId(fp.clone()));
                app.clone().oneshot(req)
            });
            if let Err(e) = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls), svc)
                .await
            {
                eprintln!("connection from {peer}: {e}");
            }
        });
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("pki") if args.len() == 3 => pki(std::path::Path::new(&args[2])),
        Some("serve") if args.len() == 6 => {
            serve(
                PathBuf::from(&args[2]),
                args[3].clone(),
                PathBuf::from(&args[4]),
                PathBuf::from(&args[5]),
            )
            .await
        }
        _ => bail!(
            "usage: s4-hub pki <dir> | s4-hub serve <pki-dir> <listen> <rest-server.sock> <user:pass file>"
        ),
    }
}
