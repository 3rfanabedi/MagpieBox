//! The hub's agent CA, fetched before enrolment from a server trusted only
//! because its public key matches the pin in the install command
//! (`sha256//<base64>`, the format of `curl --pinnedpubkey`). The MSI and
//! `mb-agent enroll --pin` use this instead of curl.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use base64::Engine;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::WebPkiSupportedAlgorithms,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};

#[derive(Debug)]
struct SpkiPin {
    sha256: Vec<u8>,
    algs: WebPkiSupportedAlgorithms,
}

/// The SHA-256 of a certificate's SubjectPublicKeyInfo.
fn spki_sha256(cert: &CertificateDer<'_>) -> Result<Vec<u8>, rustls::Error> {
    let ee = webpki::EndEntityCert::try_from(cert)
        .map_err(|e| rustls::Error::General(format!("the hub's certificate: {e}")))?;
    Ok(Sha256::digest(ee.subject_public_key_info().as_ref()).to_vec())
}

impl ServerCertVerifier for SpkiPin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if spki_sha256(end_entity)? == self.sha256 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the hub's key does not match the pin in the install command".into(),
            ))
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

fn parse(pin: &str) -> Result<Vec<u8>> {
    let b64 = pin
        .trim()
        .strip_prefix("sha256//")
        .context("the pin must look like sha256//<base64>")?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("the pin is not valid base64")?;
    if raw.len() != 32 {
        bail!("the pin is not a SHA-256 hash");
    }
    Ok(raw)
}

/// `GET <url>/agent/v1/ca.pem` from the pinned hub.
pub async fn fetch_ca(url: &str, pin: &str) -> Result<Vec<u8>> {
    let provider = rustls::crypto::ring::default_provider();
    let verifier = SpkiPin {
        sha256: parse(pin)?,
        algs: provider.signature_verification_algorithms,
    };
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()?;
    let resp = client
        .get(format!(
            "{}{}/ca.pem",
            url.trim_end_matches('/'),
            mb_proto::agent::PREFIX
        ))
        .send()
        .await
        .with_context(|| format!("connect to {url}"))?
        .error_for_status()?;
    let pem = resp.bytes().await?.to_vec();
    if !pem.starts_with(b"-----BEGIN CERTIFICATE-----") {
        bail!("the hub sent no CA certificate");
    }
    Ok(pem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_curl_style_sha256() {
        let ok = format!(
            "sha256//{}",
            base64::engine::general_purpose::STANDARD.encode([7u8; 32])
        );
        assert_eq!(parse(&ok).unwrap(), vec![7u8; 32]);
        assert!(parse("sha1//AAAA").is_err());
        assert!(parse("sha256//AAAA").is_err());
        assert!(parse("sha256//not base64!").is_err());
    }

    #[test]
    fn spki_hash_matches_what_the_hub_pins() {
        // The hub pins rcgen's SubjectPublicKeyInfo; webpki must see the same.
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["hub".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let want = Sha256::digest(rcgen::PublicKeyData::subject_public_key_info(&key)).to_vec();
        assert_eq!(spki_sha256(cert.der()).unwrap(), want);
    }
}
