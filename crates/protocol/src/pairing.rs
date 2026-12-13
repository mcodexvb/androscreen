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
    fn hex_roundtrip_and_format() {
        assert_eq!(to_hex(&[0, 255, 16]), "00ff10");
        assert_eq!(from_hex("00ff10").unwrap(), vec![0, 255, 16]);
        assert!(from_hex("0").is_none() && from_hex("zz").is_none());
        assert_eq!(format_code(42), "000 042");
    }
}
