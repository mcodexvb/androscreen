//! The UDP packets of a tunnel. Every packet carries a MAC made with the
//! pairing's packet key, so nobody without the pairing can open or disturb
//! a tunnel.
//!
//! Layout: "AS" | kind u8 | pairing tag [8] | conn u32 | seq u32 | ack u32 |
//! sack u64 | payload | MAC [16]. Numbers are big-endian.

use crate::keys::{mac, mac_eq};

pub const HEADER: usize = 31;
pub const MAC_LEN: usize = 16;
/// Payload per packet; keeps packets under ~1200 bytes, which passes
/// through almost every network without fragmenting.
pub const MAX_PAYLOAD: usize = 1150;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Hole punching: "I'm here". Payload: 1 byte role.
    Probe = 1,
    /// Answer to a probe.
    ProbeAck = 2,
    Data = 3,
    Ack = 4,
    Close = 5,
    Keepalive = 6,
}

impl Kind {
    fn from(b: u8) -> Option<Self> {
        Some(match b {
            1 => Kind::Probe,
            2 => Kind::ProbeAck,
            3 => Kind::Data,
            4 => Kind::Ack,
            5 => Kind::Close,
            6 => Kind::Keepalive,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub kind: Kind,
    pub tag: [u8; 8],
    pub conn: u32,
    pub seq: u32,
    pub ack: u32,
    /// Bit i: packet `ack + 1 + i` has arrived.
    pub sack: u64,
    pub payload: Vec<u8>,
}

impl Packet {
    pub fn encode(&self, key: &[u8; 32]) -> Vec<u8> {
        let mut b = Vec::with_capacity(HEADER + self.payload.len() + MAC_LEN);
        b.extend_from_slice(b"AS");
        b.push(self.kind as u8);
        b.extend_from_slice(&self.tag);
        b.extend_from_slice(&self.conn.to_be_bytes());
        b.extend_from_slice(&self.seq.to_be_bytes());
        b.extend_from_slice(&self.ack.to_be_bytes());
        b.extend_from_slice(&self.sack.to_be_bytes());
        b.extend_from_slice(&self.payload);
        let m = mac(key, &b);
        b.extend_from_slice(&m);
        b
    }

    /// Ours at all (by magic), and which pairing it claims to be for.
    pub fn peek_tag(b: &[u8]) -> Option<[u8; 8]> {
        (b.len() >= HEADER + MAC_LEN && &b[..2] == b"AS").then(|| b[3..11].try_into().unwrap())
    }

    /// Parses and checks the MAC.
    pub fn decode(b: &[u8], key: &[u8; 32]) -> Option<Self> {
        if b.len() < HEADER + MAC_LEN || &b[..2] != b"AS" {
            return None;
        }
        let (body, tag) = b.split_at(b.len() - MAC_LEN);
        if !mac_eq(&mac(key, body), tag) {
            return None;
        }
        let u32_at = |i: usize| u32::from_be_bytes(body[i..i + 4].try_into().unwrap());
        Some(Self {
            kind: Kind::from(body[2])?,
            tag: body[3..11].try_into().unwrap(),
            conn: u32_at(11),
            seq: u32_at(15),
            ack: u32_at(19),
            sack: u64::from_be_bytes(body[23..31].try_into().unwrap()),
            payload: body[HEADER..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let p = Packet {
            kind: Kind::Data,
            tag: [1; 8],
            conn: 9,
            seq: 5,
            ack: 3,
            sack: 0b101,
            payload: vec![1, 2, 3],
        };
        let k = [7u8; 32];
        let mut b = p.encode(&k);
        assert_eq!(Packet::peek_tag(&b), Some([1; 8]));
        assert_eq!(Packet::decode(&b, &k), Some(p));
        assert_eq!(Packet::decode(&b, &[8u8; 32]), None);
        b[HEADER] ^= 1;
        assert_eq!(Packet::decode(&b, &k), None);
    }
}
