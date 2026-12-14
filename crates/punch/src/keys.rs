//! Keys derived from a pairing token, which only the PC and that tablet know.
//!
//! - Two DHT signing keys (one per side), so each side knows where the
//!   other publishes, and nobody else can publish there.
//! - An encryption key for the published records, so the DHT only ever
//!   sees random-looking bytes.
//! - A MAC key for the UDP packets, so strangers can't start or disturb a
//!   tunnel.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// Which side of the pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Pc,
    Tablet,
}

impl Role {
    pub fn other(self) -> Self {
        match self {
            Role::Pc => Role::Tablet,
            Role::Tablet => Role::Pc,
        }
    }

    fn label(self) -> &'static [u8] {
        match self {
            Role::Pc => b"pc",
            Role::Tablet => b"tablet",
        }
    }
}

#[derive(Clone)]
pub struct Keys {
    secret: [u8; 32],
}

/// What the PC keeps of a pairing: hex SHA-256 of the tablet's access token
/// (see paired.json). The punch keys come from this, so the PC can derive
/// them without storing the token; the tablet computes it from its token.
pub fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Keys {
    /// Keys for a pairing, from its token hash (`token_hash`).
    pub fn from_token(token: &str) -> Self {
        let secret: [u8; 32] = Sha256::new()
            .chain_update(b"androscreen-punch-v1\0")
            .chain_update(token.as_bytes())
            .finalize()
            .into();
        Self { secret }
    }

    fn derive(&self, label: &[u8]) -> [u8; 32] {
        let mut m = <HmacSha256 as KeyInit>::new_from_slice(&self.secret).expect("any key size");
        m.update(label);
        m.finalize().into_bytes().into()
    }

    /// The seed of the DHT signing key `role` publishes with.
    pub fn signing_seed(&self, role: Role) -> [u8; 32] {
        self.derive(&[b"sign:".as_slice(), role.label()].concat())
    }

    pub fn signing_key(&self, role: Role) -> mainline::SigningKey {
        mainline::SigningKey::from_bytes(&self.signing_seed(role))
    }

    pub fn public_key(&self, role: Role) -> [u8; 32] {
        self.signing_key(role).verifying_key().to_bytes()
    }

    /// Key for the records published in the DHT.
    pub fn record_key(&self) -> [u8; 32] {
        self.derive(b"record")
    }

    /// Key for authenticating UDP packets.
    pub fn packet_key(&self) -> [u8; 32] {
        self.derive(b"packet")
    }

    /// A short id that tells the PC which paired tablet a packet is for.
    pub fn tag(&self) -> [u8; 8] {
        let d = self.derive(b"tag");
        d[..8].try_into().unwrap()
    }
}

/// Truncated HMAC-SHA256 over `data`.
pub fn mac(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
    let mut m = <HmacSha256 as KeyInit>::new_from_slice(key).expect("any key size");
    m.update(data);
    let out = m.finalize().into_bytes();
    out[..16].try_into().unwrap()
}

/// Constant-time comparison of two MACs.
pub fn mac_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_derive_the_same_keys() {
        let a = Keys::from_token("abc");
        let b = Keys::from_token("abc");
        assert_eq!(a.public_key(Role::Pc), b.public_key(Role::Pc));
        assert_ne!(a.public_key(Role::Pc), a.public_key(Role::Tablet));
        assert_eq!(a.record_key(), b.record_key());
        assert_ne!(a.record_key(), Keys::from_token("abd").record_key());
        let m = mac(&a.packet_key(), b"hi");
        assert!(mac_eq(&m, &mac(&b.packet_key(), b"hi")));
        assert!(!mac_eq(&m, &mac(&b.packet_key(), b"ho")));
    }
}
