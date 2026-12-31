//! Finding each other through the public BitTorrent DHT (BEP 44 mutable
//! items). Each side publishes an encrypted record under a signing key
//! derived from the pairing token; the other side knows that key and reads
//! it. No server of ours is involved, and the DHT only sees random bytes
//! under a random-looking key.

#![allow(deprecated)] // mainline's blocking API is the simple fit here

use anyhow::{anyhow, Result};
use mainline::{Dht, MutableItem};

use crate::keys::{Keys, Role};
use crate::record::{now, Record};

pub struct Rendezvous {
    dht: Dht,
}

impl Rendezvous {
    /// Joins the public DHT as a client (it doesn't store others' data).
    pub fn public() -> Result<Self> {
        Ok(Self {
            dht: Dht::client()?,
        })
    }

    /// For tests: a DHT made of the given bootstrap nodes only.
    pub fn with_bootstrap(bootstrap: &[String]) -> Result<Self> {
        let dht = Dht::builder()
            .bootstrap(bootstrap)
            .bind_address(std::net::Ipv4Addr::LOCALHOST)
            .build()?;
        Ok(Self { dht })
    }

    /// Publishes our record for this pairing.
    pub fn publish(&self, keys: &Keys, role: Role, record: &Record) -> Result<()> {
        let value = record.seal(&keys.record_key())?;
        // Milliseconds keep the sequence rising even for quick republishes.
        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(1);
        let item = MutableItem::new(keys.signing_key(role), &value, seq, None);
        self.dht
            .put_mutable(item, None)
            .map(|_| ())
            .map_err(|e| anyhow!("publishing to the DHT: {e}"))
    }

    /// The other side's newest record, if it is younger than `max_age` s.
    pub fn fetch(&self, keys: &Keys, other: Role, max_age: u64) -> Option<Record> {
        let item = self
            .dht
            .get_mutable_most_recent(&keys.public_key(other), None)?;
        let r = Record::open(&keys.record_key(), item.value()).ok()?;
        (now().abs_diff(r.time) <= max_age).then_some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_and_fetch_on_a_test_network() {
        let net = mainline::Testnet::builder(5).build().unwrap();
        let a = Rendezvous::with_bootstrap(&net.bootstrap).unwrap();
        let b = Rendezvous::with_bootstrap(&net.bootstrap).unwrap();
        let keys = Keys::from_token("pairing-token");
        let rec = Record {
            endpoints: vec!["198.51.100.7:27185".into()],
            time: now(),
            conn: 0,
        };
        a.publish(&keys, Role::Pc, &rec).unwrap();
        assert_eq!(b.fetch(&keys, Role::Pc, 60), Some(rec));
        // Another pairing sees nothing.
        assert_eq!(b.fetch(&Keys::from_token("other"), Role::Pc, 60), None);
        // Nothing published for the tablet yet.
        assert_eq!(b.fetch(&keys, Role::Tablet, 60), None);
    }
}
