//! HTTPS for the hub's web UI and API.
//!
//! `tls = "auto"` keeps a small local CA in `<data_dir>/tls/` (`ca.crt`,
//! `ca.key`) and a server certificate signed by it (`hub.crt`, `hub.key`).
//! Browsers show a warning until the CA is trusted; `mbctl` pins `ca.crt`.
//! The server certificate is re-issued when the configured names change or
//! it is within 30 days of expiry.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use time::Duration;

use crate::{
    config::{Config, TlsMode},
    util,
};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ServerCertMeta {
    names: Vec<String>,
    not_after: String,
}

/// The hub's TLS setup: the rustls config, the CA fingerprint in auto mode,
/// and the server key's pin (`sha256//…`, what peers pin at pairing).
#[derive(Debug)]
pub struct Tls {
    pub config: Arc<ServerConfig>,
    pub ca_fingerprint: Option<String>,
    pub pin: String,
}

/// Build the rustls server config, or `None` for `tls = "off"`.
pub fn server_config(cfg: &Config) -> Result<Option<Tls>> {
    let (chain, key, fingerprint) = match cfg.server.tls {
        TlsMode::Off => return Ok(None),
        TlsMode::Files => {
            let cert = cfg
                .server
                .cert_file
                .as_deref()
                .context("server.cert_file")?;
            let key = cfg.server.key_file.as_deref().context("server.key_file")?;
            (
                CertificateDer::pem_file_iter(cert)
                    .with_context(|| format!("read {}", cert.display()))?
                    .collect::<Result<Vec<_>, _>>()?,
                PrivateKeyDer::from_pem_file(key)
                    .with_context(|| format!("read {}", key.display()))?,
                None,
            )
        }
        TlsMode::Auto => {
            let dir = cfg.storage.data_dir.join("tls");
            let fp = ensure_auto_certs(&dir, &names(cfg), &cfg.site.name)?;
            (
                CertificateDer::pem_file_iter(dir.join("hub.crt"))?
                    .collect::<Result<Vec<_>, _>>()?,
                PrivateKeyDer::from_pem_file(dir.join("hub.key"))?,
                Some(fp),
            )
        }
    };
    let pin = crate::peers::pin::of_cert(chain.first().context("no TLS certificate")?)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut sc = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("TLS certificate and key do not match")?;
    sc.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Some(Tls {
        config: Arc::new(sc),
        ca_fingerprint: fingerprint,
        pin,
    }))
}

fn names(cfg: &Config) -> Vec<String> {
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
    names.extend(cfg.server.public_names.iter().cloned());
    names.sort();
    names.dedup();
    names
}

fn ensure_auto_certs(dir: &Path, names: &[String], site: &str) -> Result<String> {
    util::create_private_dir(dir)?;
    let ca_crt = dir.join("ca.crt");
    let ca_key = dir.join("ca.key");
    if !ca_crt.exists() || !ca_key.exists() {
        let _ = std::fs::remove_file(&ca_crt);
        let _ = std::fs::remove_file(&ca_key);
        let key = KeyPair::generate()?;
        let cert = ca_params(site)?.self_signed(&key)?;
        util::write_private_new(&ca_key, key.serialize_pem().as_bytes())?;
        std::fs::write(&ca_crt, cert.pem())?;
        tracing::info!(path = %ca_crt.display(), "created hub TLS CA");
    }
    let ca_pem = std::fs::read_to_string(&ca_crt)?;
    let issuer = Issuer::from_ca_cert_pem(
        &ca_pem,
        KeyPair::from_pem(&std::fs::read_to_string(&ca_key)?)?,
    )?;

    let meta_path = dir.join("hub.json");
    let current: Option<ServerCertMeta> = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let fresh = current.as_ref().is_some_and(|m| {
        m.names == names
            && util::parse_rfc3339(&m.not_after)
                .is_some_and(|t| t - util::now() > Duration::days(30))
            && dir.join("hub.crt").exists()
            && dir.join("hub.key").exists()
    });
    if !fresh {
        let key = KeyPair::generate()?;
        let mut p = CertificateParams::new(names.to_vec())?;
        p.distinguished_name
            .push(DnType::CommonName, format!("MagpieBox hub {site}"));
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let now = util::now();
        p.not_before = now - Duration::hours(1);
        // Browsers reject server certificates valid for more than ~398 days.
        p.not_after = now + Duration::days(397);
        let cert = p.signed_by(&key, &issuer)?;
        let _ = std::fs::remove_file(dir.join("hub.key"));
        util::write_private_new(&dir.join("hub.key"), key.serialize_pem().as_bytes())?;
        std::fs::write(dir.join("hub.crt"), cert.pem())?;
        std::fs::write(
            &meta_path,
            serde_json::to_string_pretty(&ServerCertMeta {
                names: names.to_vec(),
                not_after: util::rfc3339(p.not_after),
            })?,
        )?;
        tracing::info!(?names, "issued hub TLS server certificate");
    }
    let der = CertificateDer::from_pem_slice(ca_pem.as_bytes())?;
    Ok(util::sha256_hex(&der))
}

fn ca_params(site: &str) -> Result<CertificateParams> {
    let mut p = CertificateParams::new(Vec::<String>::new())?;
    p.distinguished_name
        .push(DnType::CommonName, format!("MagpieBox hub CA {site}"));
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let now = util::now();
    p.not_before = now - Duration::hours(1);
    p.not_after = now + Duration::days(3650);
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_certs_created_reused_and_reissued_on_name_change() {
        let dir = tempfile::tempdir().unwrap();
        let tls = dir.path().join("tls");
        let n1 = vec!["localhost".to_string()];
        let fp1 = ensure_auto_certs(&tls, &n1, "home").unwrap();
        let crt1 = std::fs::read(tls.join("hub.crt")).unwrap();
        let fp2 = ensure_auto_certs(&tls, &n1, "home").unwrap();
        assert_eq!(fp1, fp2, "CA is stable");
        assert_eq!(
            crt1,
            std::fs::read(tls.join("hub.crt")).unwrap(),
            "cert reused"
        );
        let n2 = vec!["backup.lan".to_string(), "localhost".to_string()];
        ensure_auto_certs(&tls, &n2, "home").unwrap();
        assert_ne!(
            crt1,
            std::fs::read(tls.join("hub.crt")).unwrap(),
            "re-issued"
        );
        use std::os::unix::fs::PermissionsExt;
        for f in ["ca.key", "hub.key"] {
            let mode = std::fs::metadata(tls.join(f)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{f}");
        }
    }
}
