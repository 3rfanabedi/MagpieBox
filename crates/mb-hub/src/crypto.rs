//! Thin wrappers over audited primitives: XChaCha20-Poly1305 and Argon2id.
//! No custom cryptography lives here, only parameter choices.

use anyhow::{Result, anyhow};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::util;

pub type Key = Zeroizing<[u8; 32]>;

pub fn random_key() -> Key {
    Zeroizing::new(util::random_bytes::<32>())
}

/// Encrypt `plaintext`; `aad` binds the ciphertext to its purpose/name.
pub fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<([u8; 24], Vec<u8>)> {
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| anyhow!("bad key length"))?;
    let nonce = util::random_bytes::<24>();
    let ct = cipher
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok((nonce, ct))
}

/// Decrypt. Fails on a wrong key, wrong `aad` or any tampering.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| anyhow!("bad key length"))?;
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| anyhow!("bad nonce length"))?;
    cipher
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| anyhow!("decryption failed (wrong key or corrupted data)"))
}

/// Argon2id parameters, stored next to each passphrase key slot so they can
/// be raised later without breaking existing vaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// Memory in KiB.
    pub m: u32,
    /// Iterations.
    pub t: u32,
    /// Parallelism.
    pub p: u32,
}

impl KdfParams {
    /// 64 MiB, 3 passes, 1 lane: OWASP-recommended range, fits a 1 GB box.
    pub const PRODUCTION: KdfParams = KdfParams {
        m: 64 * 1024,
        t: 3,
        p: 1,
    };
    /// Only for tests.
    pub const INSECURE_TEST: KdfParams = KdfParams { m: 64, t: 1, p: 1 };

    fn argon2(&self) -> Result<Argon2<'static>> {
        let params = Params::new(self.m, self.t, self.p, Some(32))
            .map_err(|e| anyhow!("argon2 params: {e}"))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }
}

pub fn derive_key(passphrase: &[u8], salt: &[u8], params: KdfParams) -> Result<Key> {
    let mut out = Zeroizing::new([0u8; 32]);
    params
        .argon2()?
        .hash_password_into(passphrase, salt, out.as_mut())
        .map_err(|e| anyhow!("argon2: {e}"))?;
    Ok(out)
}

/// Hash a login password as a PHC string (`$argon2id$v=19$...`).
pub fn hash_password(password: &str, params: KdfParams) -> Result<String> {
    use argon2::PasswordHasher;
    Ok(params
        .argon2()?
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("hash password: {e}"))?
        .to_string())
}

/// Verify a login password. Parameters come from the stored hash.
pub fn verify_password(password: &str, phc: &str) -> bool {
    use argon2::PasswordVerifier;
    Argon2::default()
        .verify_password(password.as_bytes(), phc)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_round_trip_and_aad_binding() {
        let k = random_key();
        let (n, ct) = seal(&k, b"name-a", b"secret").unwrap();
        assert_eq!(open(&k, &n, b"name-a", &ct).unwrap().as_slice(), b"secret");
        assert!(open(&k, &n, b"name-b", &ct).is_err(), "aad must bind");
        let other = random_key();
        assert!(open(&other, &n, b"name-a", &ct).is_err(), "wrong key");
        let mut tampered = ct.clone();
        tampered[0] ^= 1;
        assert!(open(&k, &n, b"name-a", &tampered).is_err(), "tamper");
    }

    #[test]
    fn nonces_are_not_reused() {
        let k = random_key();
        let (n1, _) = seal(&k, b"", b"x").unwrap();
        let (n2, _) = seal(&k, b"", b"x").unwrap();
        assert_ne!(n1, n2);
    }

    #[test]
    fn kdf_is_deterministic_per_salt() {
        let p = KdfParams::INSECURE_TEST;
        let a = derive_key(b"pw", b"saltsaltsaltsalt", p).unwrap();
        let b = derive_key(b"pw", b"saltsaltsaltsalt", p).unwrap();
        let c = derive_key(b"pw", b"othersaltothersa", p).unwrap();
        assert_eq!(*a, *b);
        assert_ne!(*a, *c);
    }

    #[test]
    fn password_hash_verify() {
        let h = hash_password("correct horse", KdfParams::INSECURE_TEST).unwrap();
        assert!(h.starts_with("$argon2id$v=19$"));
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("correct horse", "not a hash"));
    }
}
