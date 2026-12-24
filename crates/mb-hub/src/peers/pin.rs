//! Peer links trust exactly one key: the other hub's TLS public key, pinned
//! at pairing as `sha256//<base64>` of its SubjectPublicKeyInfo (the format
//! of `curl --pinnedpubkey`, as for agent installs). No CA is involved, so
//! a self-signed hub certificate works and nothing else is accepted.

use std::sync::Arc;

use base64::Engine;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::WebPkiSupportedAlgorithms,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};

/// `sha256//<base64>` of a certificate's public key.
pub fn of_cert(cert: &CertificateDer<'_>) -> Result<String, rustls::Error> {
    let ee = webpki::EndEntityCert::try_from(cert)
        .map_err(|e| rustls::Error::General(format!("the hub's certificate: {e}")))?;
    let d = Sha256::digest(ee.subject_public_key_info().as_ref());
    Ok(format!(
        "sha256//{}",
        base64::engine::general_purpose::STANDARD.encode(d)
    ))
}

/// Accepts the server only if its key matches `expect`; with `None`, any
/// key, recording the one seen (used once, for the first contact at
/// pairing, whose result both admins then confirm with the code).
#[derive(Debug)]
struct Pin {
    expect: Option<String>,
    seen: Arc<std::sync::Mutex<Option<String>>>,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = of_cert(end_entity)?;
        if let Ok(mut s) = self.seen.lock() {
            *s = Some(got.clone());
        }
        match &self.expect {
            Some(e) if *e != got => Err(rustls::Error::General(
                "the other hub's key is not the one pinned at pairing".into(),
            )),
            _ => Ok(ServerCertVerified::assertion()),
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

/// `<protocol> <oldest accepted>`; must match the constants in mb-proto.
const LINK_VALUE: &str = "1 1";

/// An HTTP client for one peer: pinned to `expect` (or recording the key
/// it sees), short timeouts, no redirects, no proxy from the environment.
pub fn client(
    expect: Option<&str>,
    timeout: std::time::Duration,
) -> anyhow::Result<(reqwest::Client, Arc<std::sync::Mutex<Option<String>>>)> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let seen = Arc::new(std::sync::Mutex::new(None));
    let verifier = Pin {
        expect: expect.map(str::to_string),
        seen: seen.clone(),
        algs: provider.signature_verification_algorithms,
    };
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    // Every call says which protocol this hub speaks (ADR-013 part D).
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        mb_proto::peer::LINK_HEADER,
        reqwest::header::HeaderValue::from_static(LINK_VALUE),
    );
    let c = reqwest::Client::builder()
        .default_headers(headers)
        .use_preconfigured_tls(tls)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(timeout)
        .build()?;
    Ok((c, seen))
}

#[cfg(test)]
mod link_tests {
    #[test]
    fn the_header_matches_the_protocol() {
        assert_eq!(
            super::LINK_VALUE,
            format!(
                "{} {}",
                mb_proto::peer::LINK_PROTOCOL,
                mb_proto::peer::MIN_LINK_PROTOCOL
            )
        );
    }
}
