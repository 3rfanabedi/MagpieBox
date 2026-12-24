//! The signed on-disk identity file `/mb-disk.json` (ADR-004, layer V).
//!
//! ```json
//! { "format": "magpiebox-disk/1",
//!   "key_id": "<16 hex>", "signed": "<base64 of payload JSON>",
//!   "signature": "<base64 Ed25519 signature over the decoded `signed` bytes>",
//!   "payload": { ...human-readable copy, ignored when verifying... } }
//! ```
//!
//! Verification uses only the `signed` bytes, so the readable copy can never
//! be trusted by accident.

use base64::Engine;
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

pub const FORMAT: &str = "magpiebox-disk/1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub disk_id: String,
    pub seq_number: i64,
    pub name: String,
    pub site_id: String,
    pub fs_uuid: String,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub model: Option<String>,
    pub size_bytes: u64,
    pub created_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct File {
    format: String,
    key_id: String,
    signed: String,
    signature: String,
    payload: serde_json::Value,
}

pub fn key_id(public: &VerifyingKey) -> String {
    crate::util::sha256_hex(public.as_bytes())[..16].to_string()
}

pub fn encode(payload: &Payload, key: &SigningKey) -> anyhow::Result<Vec<u8>> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let bytes = serde_json::to_vec(payload)?;
    let sig = key.sign(&bytes);
    let file = File {
        format: FORMAT.into(),
        key_id: key_id(&key.verifying_key()),
        signed: b64.encode(&bytes),
        signature: b64.encode(sig.to_bytes()),
        payload: serde_json::to_value(payload)?,
    };
    let mut out = serde_json::to_vec_pretty(&file)?;
    out.push(b'\n');
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decoded {
    Valid(Payload),
    /// Well-formed but signed by a key we do not know.
    UnknownSigner {
        disk_id: Option<String>,
    },
    Invalid(String),
}

/// Verify against the hub's own key and any trusted peer keys.
pub fn decode(bytes: &[u8], trusted: &[VerifyingKey]) -> Decoded {
    let b64 = base64::engine::general_purpose::STANDARD;
    let file: File = match serde_json::from_slice(bytes) {
        Ok(f) => f,
        Err(e) => return Decoded::Invalid(format!("not a MagpieBox identity file: {e}")),
    };
    if file.format != FORMAT {
        return Decoded::Invalid(format!("unsupported format {:?}", file.format));
    }
    let (Ok(signed), Ok(sig)) = (b64.decode(&file.signed), b64.decode(&file.signature)) else {
        return Decoded::Invalid("bad base64".into());
    };
    let Ok(sig) = ed25519_dalek::Signature::from_slice(&sig) else {
        return Decoded::Invalid("bad signature length".into());
    };
    let Some(key) = trusted.iter().find(|k| key_id(k) == file.key_id) else {
        let disk_id = serde_json::from_slice::<Payload>(&signed)
            .ok()
            .map(|p| p.disk_id);
        return Decoded::UnknownSigner { disk_id };
    };
    if key.verify(&signed, &sig).is_err() {
        return Decoded::Invalid("signature does not verify".into());
    }
    match serde_json::from_slice::<Payload>(&signed) {
        Ok(p) => Decoded::Valid(p),
        Err(e) => Decoded::Invalid(format!("signed payload unreadable: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Payload {
        Payload {
            disk_id: "d1".into(),
            seq_number: 3,
            name: "MBX-03".into(),
            site_id: "s".into(),
            fs_uuid: "fs".into(),
            serial: Some("WD-1".into()),
            wwn: None,
            model: None,
            size_bytes: 42,
            created_at: "2026-10-25T00:00:00Z".into(),
        }
    }

    #[test]
    fn round_trip_unknown_signer_and_tampering() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let other = SigningKey::from_bytes(&[8u8; 32]);
        let bytes = encode(&payload(), &key).unwrap();
        assert_eq!(
            decode(&bytes, &[key.verifying_key()]),
            Decoded::Valid(payload())
        );
        assert_eq!(
            decode(&bytes, &[other.verifying_key()]),
            Decoded::UnknownSigner {
                disk_id: Some("d1".into())
            }
        );

        // Editing the human-readable copy changes nothing.
        let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        v["payload"]["disk_id"] = "evil".into();
        assert_eq!(
            decode(&serde_json::to_vec(&v).unwrap(), &[key.verifying_key()]),
            Decoded::Valid(payload())
        );

        // Editing the signed bytes breaks the signature.
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut p = payload();
        p.disk_id = "evil".into();
        v["signed"] = b64.encode(serde_json::to_vec(&p).unwrap()).into();
        assert!(matches!(
            decode(&serde_json::to_vec(&v).unwrap(), &[key.verifying_key()]),
            Decoded::Invalid(_)
        ));
        assert!(matches!(
            decode(b"garbage", &[key.verifying_key()]),
            Decoded::Invalid(_)
        ));
    }
}
