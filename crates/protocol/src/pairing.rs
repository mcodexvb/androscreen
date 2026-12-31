//! Pairing: proving to both users that the phone and the PC are talking to
//! each other and not to someone in between.
//!
//! The connection is TLS with the PC's self-signed certificate. On first
//! contact neither side can verify the other, so both derive a 6-digit code
//! that a man-in-the-middle cannot force to match:
//!
//! 1. host -> phone  `PAIR_COMMIT  = SHA-256(Nh)`  (host nonce, committed first)
//! 2. phone -> host  `PAIR_NONCE   = Np`
//! 3. host -> phone  `PAIR_REVEAL  = Nh`           (phone checks the commitment)
//! 4. both show `code = SHA-256(label || cert_fp || Nh || Np) mod 10^6`,
//!    where `cert_fp` is the TLS certificate each side actually sees.
//!
//! An attacker relaying between two TLS sessions has to fix each of its own
//! nonces before learning the honest side's nonce, so it matches the codes
//! with probability 1 in a million per attempt, and every attempt needs a
//! user to approve it. After both users confirm, the host issues a random
//! access token; the phone pins the certificate fingerprint and presents the
//! token on later connections, so pairing happens once.

use sha2::{Digest, Sha256};

const LABEL: &[u8] = b"androscreen-pairing-v1";

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Commitment sent in `PAIR_COMMIT`.
pub fn commitment(host_nonce: &[u8; 32]) -> [u8; 32] {
    sha256(host_nonce)
}

/// The 6-digit code both users compare.
pub fn code(cert_fingerprint: &[u8; 32], host_nonce: &[u8; 32], phone_nonce: &[u8; 32]) -> u32 {
    let mut h = Sha256::new();
    h.update(LABEL);
    h.update(cert_fingerprint);
    h.update(host_nonce);
    h.update(phone_nonce);
    let d = h.finalize();
    u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 1_000_000
}

/// "123 456", as shown on both screens.
pub fn format_code(code: u32) -> String {
    let s = format!("{code:06}");
    format!("{} {}", &s[..3], &s[3..])
}

/// Optional PC password: the phone proves it knows it without sending it.
///
/// `key = PBKDF2-HMAC-SHA256(password, "androscreen-password-v1" || cert_fp, 100 000, 32)`
/// `proof = HMAC-SHA256(key, "androscreen-password-proof-v1" || cert_fp || Nh || Np)`
///
/// The proof is bound to this TLS certificate and these nonces, so it can't
/// be replayed. Someone in the middle could still try to guess a weak
/// password offline, which the slow key derivation makes costly; they would
/// also have to get past the 6-digit code.
pub const PASSWORD_ROUNDS: u32 = 100_000;

pub fn password_key(password: &str, cert_fingerprint: &[u8; 32]) -> [u8; 32] {
    let salt = [&b"androscreen-password-v1"[..], &cert_fingerprint[..]].concat();
    pbkdf2_sha256(password.as_bytes(), &salt, PASSWORD_ROUNDS)
}

pub fn password_proof(
    key: &[u8; 32],
    cert_fingerprint: &[u8; 32],
    host_nonce: &[u8; 32],
    phone_nonce: &[u8; 32],
) -> [u8; 32] {
    let msg = [
        &b"androscreen-password-proof-v1"[..],
        cert_fingerprint,
        host_nonce,
        phone_nonce,
    ]
    .concat();
    hmac_sha256(key, &msg)
}

/// Compares without leaking where the first difference is.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// PBKDF2-HMAC-SHA256 with a 32-byte output (one block).
pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut u = hmac_sha256(password, &[salt, &1u32.to_be_bytes()].concat());
    let mut out = u;
    for _ in 1..rounds {
        u = hmac_sha256(password, &u);
        for (o, x) in out.iter_mut().zip(u) {
            *o ^= x;
        }
    }
    out
}

/// What the phone signs to unlock the PC from its lock screen. The
/// challenge comes from the PC's unlock service (which runs as SYSTEM), so
/// software on the PC can't make one up; the prefix keeps these signatures
/// apart from the connection proof below.
pub fn unlock_message(challenge: &[u8; 32]) -> Vec<u8> {
    [&b"androscreen-unlock-v1\0"[..], challenge].concat()
}

/// What the phone signs with its device key when the PC challenges it.
/// Bound to the PC's certificate so a signature can't be used with another PC.
pub fn device_auth_message(cert_fingerprint: &[u8; 32], challenge: &[u8; 32]) -> Vec<u8> {
    [
        &b"androscreen-device-auth-v1"[..],
        cert_fingerprint,
        challenge,
    ]
    .concat()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_pinned() {
        // Same vector as PairingTest.kt on the Android side.
        let fp = [0x11u8; 32];
        let nh = [0x22u8; 32];
        let np = [0x33u8; 32];
        let c = code(&fp, &nh, &np);
        assert_eq!(c, code(&fp, &nh, &np));
        assert!(c < 1_000_000);
        assert_eq!(format_code(c), PINNED);
        assert_ne!(
            code(&[0x12; 32], &nh, &np),
            c,
            "the certificate is part of the code"
        );
    }

    const PINNED: &str = include_str!("pairing_vector.txt");

    #[test]
    fn hmac_and_pbkdf2_match_published_vectors() {
        // RFC 4231 test case 2.
        assert_eq!(
            to_hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 7914 section 11 (first 32 bytes).
        assert_eq!(
            to_hex(&pbkdf2_sha256(b"passwd", b"salt", 1)),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
    }

    #[test]
    fn password_proof_is_pinned() {
        // Same vector as PairingTest.kt on the Android side.
        let key = password_key("hunter2", &[0x11; 32]);
        let proof = password_proof(&key, &[0x11; 32], &[0x22; 32], &[0x33; 32]);
        assert_eq!(to_hex(&proof), PASSWORD_PROOF);
        let other = password_key("hunter3", &[0x11; 32]);
        assert!(!same(
            &password_proof(&other, &[0x11; 32], &[0x22; 32], &[0x33; 32]),
            &proof
        ));
    }

    const PASSWORD_PROOF: &str = "4a656c3b47c687830d61d05d396eac9559d00b30c1f68f22029a2de49764bf87";

    #[test]
    fn hex_roundtrip_and_format() {
        assert_eq!(to_hex(&[0, 255, 16]), "00ff10");
        assert_eq!(from_hex("00ff10").unwrap(), vec![0, 255, 16]);
        assert!(from_hex("0").is_none() && from_hex("zz").is_none());
        assert_eq!(format_code(42), "000 042");
    }
}
