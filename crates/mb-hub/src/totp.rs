//! RFC 6238 TOTP (SHA-1, 6 digits, 30 s), the profile every authenticator
//! app supports. HMAC comes from the RustCrypto `hmac` crate.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

pub const PERIOD: u64 = 30;
pub const DIGITS: u32 = 6;
/// Accept codes one step either side of now (clock drift).
pub const SKEW_STEPS: u64 = 1;

pub fn generate_secret() -> [u8; 20] {
    crate::util::random_bytes::<20>()
}

pub fn secret_base32(secret: &[u8]) -> String {
    data_encoding::BASE32_NOPAD.encode(secret)
}

pub fn otpauth_uri(issuer: &str, account: &str, secret: &[u8]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits={DIGITS}&period={PERIOD}",
        enc(issuer),
        enc(account),
        secret_base32(secret),
        enc(issuer)
    )
}

fn hotp(secret: &[u8], counter: u64, digits: u32) -> u32 {
    let mut mac = match Hmac::<Sha1>::new_from_slice(secret) {
        Ok(m) => m,
        Err(_) => unreachable!("HMAC accepts any key length"),
    };
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let offset = (h[h.len() - 1] & 0x0f) as usize;
    let bin = (u32::from(h[offset]) & 0x7f) << 24
        | u32::from(h[offset + 1]) << 16
        | u32::from(h[offset + 2]) << 8
        | u32::from(h[offset + 3]);
    bin % 10u32.pow(digits)
}

pub fn code_at(secret: &[u8], unix: u64) -> String {
    format!(
        "{:0width$}",
        hotp(secret, unix / PERIOD, DIGITS),
        width = DIGITS as usize
    )
}

/// Verify `code` at time `unix`. Returns the matched time step, which the
/// caller stores so the same code cannot be used twice. Steps at or before
/// `last_step` are rejected (replay).
pub fn verify(secret: &[u8], code: &str, unix: u64, last_step: Option<u64>) -> Option<u64> {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let now_step = unix / PERIOD;
    let lo = now_step.saturating_sub(SKEW_STEPS);
    (lo..=now_step + SKEW_STEPS).find(|&step| {
        last_step.is_none_or(|last| step > last)
            && crate::util::constant_time_eq(
                format!(
                    "{:0width$}",
                    hotp(secret, step, DIGITS),
                    width = DIGITS as usize
                )
                .as_bytes(),
                code.as_bytes(),
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238 Appendix B, SHA-1 seed.
    const SEED: &[u8] = b"12345678901234567890";

    #[test]
    fn rfc6238_vectors_8_digits() {
        for (t, want) in [
            (59u64, 94287082u32),
            (1111111109, 7081804),
            (1111111111, 14050471),
            (1234567890, 89005924),
            (2000000000, 69279037),
            (20000000000, 65353130),
        ] {
            assert_eq!(hotp(SEED, t / PERIOD, 8), want, "t={t}");
        }
    }

    #[test]
    fn six_digit_codes_and_skew() {
        assert_eq!(code_at(SEED, 59), "287082");
        assert_eq!(code_at(SEED, 1111111109), "081804");
        let t = 1234567890;
        let code = code_at(SEED, t);
        assert_eq!(verify(SEED, &code, t, None), Some(t / PERIOD));
        assert!(
            verify(SEED, &code, t + PERIOD, None).is_some(),
            "one step late is ok"
        );
        assert!(
            verify(SEED, &code, t + 2 * PERIOD, None).is_none(),
            "two steps late"
        );
    }

    #[test]
    fn replay_rejected() {
        let t = 1234567890;
        let code = code_at(SEED, t);
        let step = verify(SEED, &code, t, None).unwrap();
        assert_eq!(verify(SEED, &code, t, Some(step)), None);
    }

    #[test]
    fn malformed_codes_rejected() {
        for c in ["", "12345", "1234567", "abcdef", "12 456"] {
            assert_eq!(verify(SEED, c, 59, None), None, "{c:?}");
        }
    }

    #[test]
    fn otpauth_uri_format() {
        let u = otpauth_uri("MagpieBox", "alice@home", SEED);
        assert_eq!(
            u,
            "otpauth://totp/MagpieBox:alice%40home?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\
             &issuer=MagpieBox&algorithm=SHA1&digits=6&period=30"
        );
    }
}
