//! The agent CA (ADR-007), separate from the web UI's TLS: it signs the
//! agent port's server certificate and every agent's client certificate.
//!
//! `<data_dir>/agents/`: `ca.crt`, `ca.key`, `server.key` (kept, so the
//! public-key pin in install commands stays valid), `server.crt` (re-issued
//! when the host's names or addresses change), `server.json`.

use std::{net::IpAddr, path::Path, sync::Arc};

use anyhow::{Context, Result};
use base64::Engine as _;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};
use serde::{Deserialize, Serialize};
use time::Duration;

use crate::util;

/// How long an agent's certificate is valid. Agents renew well before.
pub const CLIENT_CERT_DAYS: i64 = 730;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ServerMeta {
    names: Vec<String>,
    not_after: String,
}

/// Loaded CA material.
pub struct AgentCa {
    pub ca_pem: String,
    /// SHA-256 of the CA certificate (hex), shown to admins.
    pub ca_fingerprint: String,
    /// `sha256//<base64>` of the server certificate's public key, for
    /// `curl --pinnedpubkey` in install commands.
    pub server_pin: String,
    issuer: Issuer<'static, KeyPair>,
    pub tls: Arc<ServerConfig>,
}

impl std::fmt::Debug for AgentCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentCa")
            .field("ca_fingerprint", &self.ca_fingerprint)
            .finish_non_exhaustive()
    }
}

/// Names and addresses agents may use to reach this hub.
pub fn host_names(public_url: Option<&str>, public_names: &[String]) -> Vec<String> {
    let mut names = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    if let Ok(h) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        let h = h.trim();
        if !h.is_empty() {
            names.push(h.to_string());
        }
    }
    if let Ok(addrs) = nix::ifaddrs::getifaddrs() {
        for a in addrs {
            let ip: Option<IpAddr> = a.address.and_then(|s| {
                s.as_sockaddr_in()
                    .map(|v| IpAddr::V4(v.ip()))
                    .or_else(|| s.as_sockaddr_in6().map(|v| IpAddr::V6(v.ip())))
            });
            if let Some(ip) = ip
                && !ip.is_loopback()
                && !matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80)
            {
                names.push(ip.to_string());
            }
        }
    }
    if let Some(host) = public_url.and_then(url_host) {
        names.push(host);
    }
    names.extend(public_names.iter().cloned());
    names.sort();
    names.dedup();
    names
}

/// The first private (RFC 1918) IPv4 address of this host.
pub fn primary_ipv4() -> Option<std::net::Ipv4Addr> {
    nix::ifaddrs::getifaddrs()
        .ok()?
        .filter_map(|a| a.address.and_then(|s| s.as_sockaddr_in().map(|v| v.ip())))
        .find(|ip| ip.is_private())
}

fn url_host(u: &str) -> Option<String> {
    let rest = u.strip_prefix("https://")?;
    let authority = rest.split('/').next()?;
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next()?.to_string()
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(h, _)| h)
            .to_string()
    };
    (!host.is_empty()).then_some(host)
}

pub fn load(dir: &Path, names: &[String], site: &str) -> Result<AgentCa> {
    util::create_private_dir(dir)?;
    let (ca_crt, ca_key) = (dir.join("ca.crt"), dir.join("ca.key"));
    if !ca_crt.exists() || !ca_key.exists() {
        let _ = std::fs::remove_file(&ca_crt);
        let _ = std::fs::remove_file(&ca_key);
        let key = KeyPair::generate()?;
        let mut p = CertificateParams::new(Vec::<String>::new())?;
        p.distinguished_name
            .push(DnType::CommonName, format!("MagpieBox agent CA {site}"));
        p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let now = util::now();
        p.not_before = now - Duration::hours(1);
        p.not_after = now + Duration::days(3650);
        let cert = p.self_signed(&key)?;
        util::write_private_new(&ca_key, key.serialize_pem().as_bytes())?;
        std::fs::write(&ca_crt, cert.pem())?;
        tracing::info!(path = %ca_crt.display(), "created agent CA");
    }
    let ca_pem = std::fs::read_to_string(&ca_crt)?;
    let issuer = Issuer::from_ca_cert_pem(
        &ca_pem,
        KeyPair::from_pem(&std::fs::read_to_string(&ca_key)?)?,
    )?;

    // The server key is kept for good: install commands pin its public key.
    let server_key_path = dir.join("server.key");
    if !server_key_path.exists() {
        util::write_private_new(
            &server_key_path,
            KeyPair::generate()?.serialize_pem().as_bytes(),
        )?;
    }
    let server_key = KeyPair::from_pem(&std::fs::read_to_string(&server_key_path)?)?;
    let meta_path = dir.join("server.json");
    let current: Option<ServerMeta> = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let fresh = current.is_some_and(|m| {
        m.names == names
            && util::parse_rfc3339(&m.not_after)
                .is_some_and(|t| t - util::now() > Duration::days(60))
            && dir.join("server.crt").exists()
    });
    if !fresh {
        let mut p = CertificateParams::new(Vec::<String>::new())?;
        p.subject_alt_names = names
            .iter()
            .map(|n| match n.parse::<IpAddr>() {
                Ok(ip) => Ok(SanType::IpAddress(ip)),
                Err(_) => n.clone().try_into().map(SanType::DnsName),
            })
            .collect::<Result<_, _>>()?;
        p.distinguished_name
            .push(DnType::CommonName, format!("MagpieBox agent port {site}"));
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let now = util::now();
        p.not_before = now - Duration::hours(1);
        p.not_after = now + Duration::days(3650);
        let cert = p.signed_by(&server_key, &issuer)?;
        std::fs::write(dir.join("server.crt"), cert.pem())?;
        std::fs::write(
            &meta_path,
            serde_json::to_string_pretty(&ServerMeta {
                names: names.to_vec(),
                not_after: util::rfc3339(p.not_after),
            })?,
        )?;
        tracing::info!(?names, "issued agent port certificate");
    }

    let ca_der = CertificateDer::from_pem_slice(ca_pem.as_bytes())?;
    let mut roots = RootCertStore::empty();
    roots.add(ca_der.clone())?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    // Enrolment happens before an agent has a certificate; every other
    // call checks for one (see `http::AgentPeer`).
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .allow_unauthenticated()
        .build()
        .context("client certificate verifier")?;
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(dir.join("server.crt"))?.collect::<Result<_, _>>()?;
    let mut sc = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, PrivateKeyDer::from_pem_file(&server_key_path)?)
        .context("agent port certificate and key do not match")?;
    sc.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let spki = rcgen::PublicKeyData::subject_public_key_info(&server_key);
    Ok(AgentCa {
        ca_fingerprint: util::sha256_hex(&ca_der),
        server_pin: format!(
            "sha256//{}",
            base64::engine::general_purpose::STANDARD.encode(util::sha256(&spki))
        ),
        ca_pem,
        issuer,
        tls: Arc::new(sc),
    })
}

/// A signed client certificate for an enrolling agent.
#[derive(Debug)]
pub struct Issued {
    pub pem: String,
    pub fingerprint: String,
    pub not_after: String,
}

impl AgentCa {
    /// Sign `csr_pem` for agent `agent_id`. The CSR's subject is replaced:
    /// the certificate names the agent id only.
    pub fn sign(&self, csr_pem: &str, agent_id: &str) -> Result<Issued> {
        let mut csr = CertificateSigningRequestParams::from_pem(csr_pem)
            .context("not a valid certificate request")?;
        let p = &mut csr.params;
        p.distinguished_name = rcgen::DistinguishedName::new();
        p.distinguished_name
            .push(DnType::CommonName, format!("agent {agent_id}"));
        p.subject_alt_names = Vec::new();
        p.is_ca = IsCa::ExplicitNoCa;
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let now = util::now();
        p.not_before = now - Duration::hours(1);
        p.not_after = now + Duration::days(CLIENT_CERT_DAYS);
        let not_after = util::rfc3339(p.not_after);
        let cert = csr.signed_by(&self.issuer)?;
        Ok(Issued {
            fingerprint: util::sha256_hex(cert.der()),
            pem: cert.pem(),
            not_after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ca_signs_agent_requests_and_keeps_the_server_key() {
        let dir = tempfile::tempdir().unwrap();
        let names = vec!["localhost".to_string(), "10.0.0.5".to_string()];
        let a = load(dir.path(), &names, "site").unwrap();
        let b = load(dir.path(), &["other.lan".to_string()], "site").unwrap();
        assert_eq!(a.server_pin, b.server_pin, "pin survives re-issue");
        assert_eq!(a.ca_fingerprint, b.ca_fingerprint);

        let key = KeyPair::generate().unwrap();
        let mut req = CertificateParams::new(vec!["evil.example".to_string()]).unwrap();
        req.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let csr = req.serialize_request(&key).unwrap().pem().unwrap();
        let issued = b.sign(&csr, "agent-1").unwrap();
        let der = CertificateDer::from_pem_slice(issued.pem.as_bytes()).unwrap();
        let (_, x) = x509_parser::parse_x509_certificate(&der).unwrap();
        assert!(!x.is_ca(), "an agent can never get a CA certificate");
        assert!(x.subject().to_string().contains("agent agent-1"));
        assert_eq!(
            url_host("https://backup.lan:8444/x").as_deref(),
            Some("backup.lan")
        );
        assert_eq!(
            url_host("https://[fd00::1]:8444").as_deref(),
            Some("fd00::1")
        );
    }
}
