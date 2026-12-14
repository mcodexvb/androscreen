//! What each side publishes in the DHT: where it can be reached right now.
//! Encrypted with the pairing's record key (ChaCha20-Poly1305), so the DHT
//! only stores random-looking bytes.

use anyhow::{anyhow, Result};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Public "ip:port" endpoints of this side's UDP socket.
    pub endpoints: Vec<String>,
    /// Unix seconds when published; stale records are ignored.
    pub time: u64,
    /// Tablet only: the connection id it will use.
    #[serde(default)]
    pub conn: u32,
}

impl Record {
    pub fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|e| anyhow!("random: {e}"))?;
        let plain = serde_json::to_vec(self)?;
        let cipher = ChaCha20Poly1305::new(key.into());
        let sealed = cipher
            .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
            .map_err(|_| anyhow!("encrypting the record"))?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    pub fn open(key: &[u8; 32], data: &[u8]) -> Result<Self> {
        if data.len() < 12 + 16 {
            return Err(anyhow!("record too short"));
        }
        let cipher = ChaCha20Poly1305::new(key.into());
        let plain = cipher
            .decrypt(Nonce::from_slice(&data[..12]), &data[12..])
            .map_err(|_| anyhow!("record doesn't decrypt"))?;
        Ok(serde_json::from_slice(&plain)?)
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_key() {
        let r = Record {
            endpoints: vec!["203.0.113.5:40000".into()],
            time: 123,
            conn: 7,
        };
        let k = [3u8; 32];
        let sealed = r.seal(&k).unwrap();
        assert!(sealed.len() < 1000, "fits a DHT item");
        assert_eq!(Record::open(&k, &sealed).unwrap(), r);
        assert!(Record::open(&[4u8; 32], &sealed).is_err());
    }
}
