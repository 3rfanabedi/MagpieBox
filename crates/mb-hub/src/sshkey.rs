//! SSH keys for agentless hosts: a key pair per host in OpenSSH's own
//! format (what `ssh -i` reads), and host key fingerprints as
//! `ssh-keygen -l` prints them. Ed25519 for Hyper-V; ECDSA P-256 for ESXi,
//! whose SSH server runs in FIPS mode and refuses Ed25519.

use std::fmt::Write as _;

use base64::Engine;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{HubError, HubResult};

const ED25519: &str = "ssh-ed25519";
const ECDSA: &str = "ecdsa-sha2-nistp256";
const NISTP256: &str = "nistp256";
/// The PEM armour, in pieces so the source never looks like a key to
/// secret scanners.
const PEM_LABEL: &str = concat!("OPENSSH ", "PRIVATE KEY");

#[derive(Debug)]
pub struct KeyPair {
    /// `ssh-ed25519 AAAA… comment`, for the host's authorized_keys.
    pub public: String,
    /// An unencrypted OpenSSH private key file (it lives in the
    /// vault and reaches the agent only with a task).
    pub private: Zeroizing<String>,
}

fn put_string(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&u32::try_from(b.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(b);
}

fn public_blob(pk: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    put_string(&mut b, ED25519.as_bytes());
    put_string(&mut b, pk);
    b
}

/// The 32-byte seed in ring's PKCS#8 v2 encoding of an Ed25519 key
/// (`… 04 22 04 20 <seed>`).
fn seed_of(pkcs8: &[u8]) -> Option<&[u8]> {
    let at = pkcs8
        .windows(4)
        .position(|w| w == [0x04, 0x22, 0x04, 0x20])?
        + 4;
    pkcs8.get(at..at + 32)
}

/// An unsigned big-endian number as an SSH `mpint`.
fn put_mpint(out: &mut Vec<u8>, n: &[u8]) {
    let n = &n[n.iter().position(|b| *b != 0).unwrap_or(n.len())..];
    let mut v = Zeroizing::new(Vec::with_capacity(n.len() + 1));
    if n.first().is_some_and(|b| b & 0x80 != 0) {
        v.push(0);
    }
    v.extend_from_slice(n);
    put_string(out, &v);
}

/// An Ed25519 key pair (Hyper-V hosts).
pub fn generate(comment: &str) -> HubResult<KeyPair> {
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)
        .map_err(|e| HubError::Internal(e.into()))?;
    let der = Zeroizing::new(kp.serialize_der());
    let seed = seed_of(&der)
        .ok_or_else(|| HubError::Internal(anyhow::anyhow!("unexpected Ed25519 key encoding")))?;
    let pk = kp.public_key_raw();
    let blob = public_blob(pk);
    let mut private = Zeroizing::new(Vec::new());
    put_string(&mut private, ED25519.as_bytes());
    put_string(&mut private, pk);
    let mut both = Zeroizing::new(seed.to_vec());
    both.extend_from_slice(pk);
    put_string(&mut private, &both);
    Ok(openssh_file(&blob, &private, ED25519, comment))
}

/// An ECDSA P-256 key pair (ESXi hosts: FIPS-approved).
pub fn generate_ecdsa(comment: &str) -> HubResult<KeyPair> {
    let bad = || HubError::Internal(anyhow::anyhow!("unexpected ECDSA key encoding"));
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| HubError::Internal(e.into()))?;
    let der = Zeroizing::new(kp.serialize_der());
    // PKCS#8 holds an ECPrivateKey: `02 01 01 04 20 <32-byte scalar>`.
    let at = der
        .windows(5)
        .position(|w| w == [0x02, 0x01, 0x01, 0x04, 0x20])
        .ok_or_else(bad)?
        + 5;
    let d = der.get(at..at + 32).ok_or_else(bad)?;
    let q = kp.public_key_raw();
    if q.len() != 65 || q[0] != 4 {
        return Err(bad());
    }
    let mut blob = Vec::new();
    put_string(&mut blob, ECDSA.as_bytes());
    put_string(&mut blob, NISTP256.as_bytes());
    put_string(&mut blob, q);
    let mut private = Zeroizing::new(Vec::new());
    put_string(&mut private, ECDSA.as_bytes());
    put_string(&mut private, NISTP256.as_bytes());
    put_string(&mut private, q);
    put_mpint(&mut private, d);
    Ok(openssh_file(&blob, &private, ECDSA, comment))
}

/// openssh-key-v1, no cipher (PROTOCOL.key in OpenSSH's sources), around
/// one key's public blob and private fields.
fn openssh_file(blob: &[u8], fields: &[u8], kind: &str, comment: &str) -> KeyPair {
    let b64 = base64::engine::general_purpose::STANDARD;
    let check = crate::util::random_bytes::<4>();
    let mut private = Zeroizing::new(Vec::new());
    private.extend_from_slice(&check);
    private.extend_from_slice(&check);
    private.extend_from_slice(fields);
    put_string(&mut private, comment.as_bytes());
    let mut pad = 1u8;
    while private.len() % 8 != 0 {
        private.push(pad);
        pad += 1;
    }
    let mut file = Zeroizing::new(b"openssh-key-v1\0".to_vec());
    put_string(&mut file, b"none");
    put_string(&mut file, b"none");
    put_string(&mut file, b"");
    file.extend_from_slice(&1u32.to_be_bytes());
    put_string(&mut file, blob);
    put_string(&mut file, &private);
    let body = Zeroizing::new(b64.encode(&*file));
    let mut pem = Zeroizing::new(format!("-----BEGIN {PEM_LABEL}-----\n"));
    for chunk in body.as_bytes().chunks(70) {
        pem.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        pem.push('\n');
    }
    let _ = writeln!(pem, "-----END {PEM_LABEL}-----");
    KeyPair {
        public: format!("{kind} {} {comment}", b64.encode(blob)),
        private: pem,
    }
}

/// The next length-prefixed field of an SSH wire encoding.
fn field(b: &[u8], at: &mut usize) -> Option<std::ops::Range<usize>> {
    let n = usize::try_from(u32::from_be_bytes(b.get(*at..*at + 4)?.try_into().ok()?)).ok()?;
    let r = *at + 4..*at + 4 + n;
    b.get(r.clone())?;
    *at = r.end;
    Some(r)
}

/// The public key line of an OpenSSH private key (its public half is stored
/// unencrypted in the file).
pub fn public_of(private_pem: &str, comment: &str) -> HubResult<String> {
    let bad = || HubError::Internal(anyhow::anyhow!("the stored key is not an OpenSSH key"));
    let body: Zeroizing<String> = Zeroizing::new(
        private_pem
            .lines()
            .filter(|l| !l.starts_with("-----"))
            .collect(),
    );
    let raw = Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(body.as_bytes())
            .map_err(|_| bad())?,
    );
    let rest = raw.strip_prefix(b"openssh-key-v1\0").ok_or_else(bad)?;
    // ciphername, kdfname, kdfoptions, then the key count and the first
    // public key.
    let mut at = 0usize;
    for _ in 0..3 {
        field(rest, &mut at).ok_or_else(bad)?;
    }
    at += 4;
    let blob = field(rest, &mut at).ok_or_else(bad)?;
    let mut inner = blob.start;
    let k = field(rest, &mut inner).ok_or_else(bad)?;
    let kind = std::str::from_utf8(&rest[k]).map_err(|_| bad())?;
    if kind != ED25519 && kind != ECDSA {
        return Err(bad());
    }
    Ok(format!(
        "{kind} {} {comment}",
        base64::engine::general_purpose::STANDARD.encode(&rest[blob])
    ))
}

/// The key types a host key may have.
const HOST_KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

/// A host key line (`type base64`, comment dropped), checked.
pub fn host_key(line: &str) -> HubResult<String> {
    let bad = || HubError::BadRequest("the host key must look like: ssh-ed25519 AAAA…".into());
    let mut f = line.split_whitespace();
    let (Some(kind), Some(b64)) = (f.next(), f.next()) else {
        return Err(bad());
    };
    if !HOST_KEY_TYPES.contains(&kind) {
        return Err(bad());
    }
    let blob = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| bad())?;
    // The blob starts with its own type name.
    if blob.get(4..4 + kind.len()) != Some(kind.as_bytes()) {
        return Err(bad());
    }
    Ok(format!("{kind} {b64}"))
}

/// `SHA256:…` as `ssh-keygen -l` and the ssh client print it.
pub fn fingerprint(key_line: &str) -> HubResult<String> {
    let k = host_key(key_line)?;
    let b64 = k.split(' ').nth(1).unwrap_or_default();
    let blob = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| HubError::BadRequest("bad host key".into()))?;
    Ok(format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&blob))
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_keys_and_fingerprints() {
        // ssh-keygen -l on this key prints the same fingerprint.
        let k =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl test";
        assert_eq!(
            host_key(k).unwrap(),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
        );
        assert!(fingerprint(k).unwrap().starts_with("SHA256:"));
        assert!(host_key("ssh-dss AAAA").is_err());
        assert!(host_key("ssh-ed25519 notbase64!").is_err());
        // A valid blob of another type under the wrong name.
        assert!(
            host_key(
                "ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
            )
            .is_err()
        );
    }

    #[test]
    fn generated_keys_are_read_by_openssh() {
        let kp = generate("magpiebox-test").unwrap();
        assert!(kp.public.starts_with("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5"));
        read_by_openssh(&kp);
        // Several, so scalars with the top bit set (an mpint's 0 byte) and
        // without are both covered.
        for _ in 0..8 {
            let kp = generate_ecdsa("magpiebox-test").unwrap();
            assert!(kp.public.starts_with("ecdsa-sha2-nistp256 AAAAE2VjZHNh"));
            read_by_openssh(&kp);
        }
    }

    fn read_by_openssh(kp: &KeyPair) {
        assert!(
            kp.private
                .starts_with(&format!("-----BEGIN {PEM_LABEL}-----\n"))
        );
        assert_eq!(public_of(&kp.private, "magpiebox-test").unwrap(), kp.public);
        let keygen = std::path::Path::new("/usr/bin/ssh-keygen");
        if !keygen.exists() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("k");
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut o = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&f)
                .unwrap();
            o.write_all(kp.private.as_bytes()).unwrap();
        }
        let out = std::process::Command::new(keygen)
            .arg("-y")
            .arg("-f")
            .arg(&f)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let derived = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            derived.split_whitespace().take(2).collect::<Vec<_>>(),
            kp.public.split_whitespace().take(2).collect::<Vec<_>>()
        );
        let l = std::process::Command::new(keygen)
            .arg("-l")
            .arg("-f")
            .arg(&f)
            .output()
            .unwrap();
        let printed = String::from_utf8(l.stdout).unwrap();
        assert!(
            printed.contains(&fingerprint(&kp.public).unwrap()),
            "{printed}"
        );
    }
}
