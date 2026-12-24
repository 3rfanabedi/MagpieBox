//! Syslog (RFC 5424) to the admin's log server: UDP (RFC 5426), TCP with
//! octet counting (RFC 6587) or TLS (RFC 5425). One connection, opened
//! when needed and again after an error.

use std::{sync::Arc, time::Duration};

use tokio::{
    io::AsyncWriteExt,
    net::{TcpStream, UdpSocket},
};
use tokio_rustls::client::TlsStream;

use super::settings::{Syslog, Transport};

const CONNECT: Duration = Duration::from_secs(10);
/// Longest message: what receivers accept over UDP without fragments
/// trouble; TCP and TLS take more, but a log line rarely needs it.
const MAX: usize = 8 * 1024;

/// Syslog severities (RFC 5424 §6.2.1).
pub fn severity_of_event(s: &str) -> u8 {
    match s {
        "critical" => 2,
        "warning" => 4,
        _ => 6,
    }
}

pub fn severity_of_log(l: tracing::Level) -> u8 {
    match l {
        tracing::Level::ERROR => 3,
        tracing::Level::WARN => 4,
        tracing::Level::INFO => 6,
        _ => 7,
    }
}

fn printable(s: &str, max: usize) -> String {
    let t: String = s
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(max)
        .collect();
    if t.is_empty() { "-".into() } else { t }
}

fn sd_value(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(']', "\\]")
}

/// One RFC 5424 message.
pub fn format(
    facility: u8,
    severity: u8,
    time: time::OffsetDateTime,
    host: &str,
    msgid: &str,
    text: &str,
) -> String {
    let ts = time
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "-".into());
    let msg: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let mut m = format!(
        "<{}>1 {} {} magpiebox {} {} [origin software=\"MagpieBox\" swVersion=\"{}\"] {}",
        u16::from(facility) * 8 + u16::from(severity),
        ts,
        printable(host, 255),
        std::process::id(),
        printable(msgid, 32),
        sd_value(env!("CARGO_PKG_VERSION")),
        msg
    );
    if m.len() > MAX {
        let mut cut = MAX;
        while !m.is_char_boundary(cut) {
            cut -= 1;
        }
        m.truncate(cut);
    }
    m
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".into())
}

enum Conn {
    Udp(UdpSocket),
    Tcp(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

pub struct Sender {
    cfg: Syslog,
    conn: Option<Conn>,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("host", &self.cfg.host)
            .finish()
    }
}

fn tls_config(ca_pem: Option<&str>) -> Result<Arc<rustls::ClientConfig>, String> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let extra: Vec<CertificateDer<'static>> = match ca_pem {
        Some(p) => CertificateDer::pem_slice_iter(p.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("the CA certificate: {e}"))?,
        None => Vec::new(),
    };
    let verifier =
        rustls_platform_verifier::Verifier::new_with_extra_roots(extra, provider.clone())
            .map_err(|e| format!("TLS: {e}"))?;
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

impl Sender {
    pub fn new(cfg: Syslog) -> Sender {
        Sender { cfg, conn: None }
    }

    async fn connect(&self) -> Result<Conn, String> {
        let addr = format!(
            "{}:{}",
            self.cfg.host.trim_matches(['[', ']']),
            self.cfg.port()
        );
        let addr = if self.cfg.host.contains(':') && !self.cfg.host.starts_with('[') {
            format!("[{}]:{}", self.cfg.host, self.cfg.port())
        } else {
            addr
        };
        match self.cfg.transport {
            Transport::Udp => {
                let target = tokio::net::lookup_host(&addr)
                    .await
                    .map_err(|e| format!("{addr}: {e}"))?
                    .next()
                    .ok_or_else(|| format!("{addr}: no address"))?;
                let bind = if target.is_ipv6() {
                    "[::]:0"
                } else {
                    "0.0.0.0:0"
                };
                let s = UdpSocket::bind(bind).await.map_err(|e| e.to_string())?;
                s.connect(target)
                    .await
                    .map_err(|e| format!("{addr}: {e}"))?;
                Ok(Conn::Udp(s))
            }
            Transport::Tcp | Transport::Tls => {
                let tcp = tokio::time::timeout(CONNECT, TcpStream::connect(&addr))
                    .await
                    .map_err(|_| format!("{addr}: timed out"))?
                    .map_err(|e| format!("{addr}: {e}"))?;
                if self.cfg.transport == Transport::Tcp {
                    return Ok(Conn::Tcp(tcp));
                }
                let cfg = tls_config(self.cfg.ca_pem.as_deref())?;
                let name = rustls::pki_types::ServerName::try_from(
                    self.cfg.host.trim_matches(['[', ']']).to_string(),
                )
                .map_err(|e| format!("TLS server name: {e}"))?;
                let tls = tokio::time::timeout(
                    CONNECT,
                    tokio_rustls::TlsConnector::from(cfg).connect(name, tcp),
                )
                .await
                .map_err(|_| format!("{addr}: TLS handshake timed out"))?
                .map_err(|e| format!("{addr}: TLS: {e}"))?;
                Ok(Conn::Tls(Box::new(tls)))
            }
        }
    }

    /// Send messages; on an error the connection is dropped (the next call
    /// connects again) and the error returned.
    pub async fn send(&mut self, msgs: &[String]) -> Result<(), String> {
        if self.conn.is_none() {
            self.conn = Some(self.connect().await?);
        }
        let r = match self.conn.as_mut() {
            Some(Conn::Udp(s)) => {
                let mut r = Ok(());
                for m in msgs {
                    if let Err(e) = s.send(m.as_bytes()).await {
                        r = Err(e.to_string());
                        break;
                    }
                }
                r
            }
            Some(Conn::Tcp(s)) => write_framed(s, msgs).await,
            Some(Conn::Tls(s)) => write_framed(s.as_mut(), msgs).await,
            None => Ok(()),
        };
        if r.is_err() {
            self.conn = None;
        }
        r
    }
}

async fn write_framed<W: AsyncWriteExt + Unpin>(w: &mut W, msgs: &[String]) -> Result<(), String> {
    let mut buf = Vec::new();
    for m in msgs {
        buf.extend_from_slice(format!("{} {m}", m.len()).as_bytes());
    }
    tokio::time::timeout(CONNECT, async {
        w.write_all(&buf).await?;
        w.flush().await
    })
    .await
    .map_err(|_| "write timed out".to_string())?
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc5424_shape() {
        let t = time::macros::datetime!(2026-12-24 10:00:00.5 UTC);
        let m = format(
            16,
            4,
            t,
            "hub one",
            "job.failed",
            "Backup failed\nsecond line",
        );
        assert!(
            m.starts_with("<132>1 2026-12-24T10:00:00.5Z hubone magpiebox "),
            "{m}"
        );
        assert!(
            m.contains(" job.failed [origin software=\"MagpieBox\" swVersion=\""),
            "{m}"
        );
        assert!(m.ends_with("] Backup failed second line"), "{m}");
        let long = format(16, 6, t, "h", "log", &"é".repeat(9000));
        assert!(long.len() <= MAX);
    }
}
