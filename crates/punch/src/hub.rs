//! One UDP socket shared by STUN, hole punching and every tunnel on it.
//!
//! A receive thread sorts what arrives: STUN answers go to whoever asked,
//! tunnel packets are checked against the known pairings (by tag and MAC)
//! and handed to their stream, and probes open new streams or finish a
//! punch. Anything else is dropped.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{anyhow, Result};

use crate::conn::Conn;
use crate::keys::{Keys, Role};
use crate::packet::{Kind, Packet};
use crate::record::now;

/// Probes older or newer than this (clock difference included) are ignored,
/// so a recorded probe can't be replayed later.
const PROBE_WINDOW: u64 = 120;
/// Streams one pairing may have open at once.
const MAX_CONNS_PER_PAIRING: usize = 4;

pub const STUN_SERVERS: &[&str] = &["stun.l.google.com:19302", "stun.cloudflare.com:3478"];

/// A new stream that a probe opened (PC side).
pub struct Accepted {
    /// The pairing token the stream belongs to.
    pub token: String,
    pub conn: Conn,
    pub incoming: Receiver<Vec<u8>>,
    pub peer: SocketAddr,
}

struct Pairing {
    token: String,
    keys: Keys,
    packet_key: [u8; 32],
}

#[derive(Default)]
struct Tables {
    pairings: HashMap<[u8; 8], Pairing>,
    conns: HashMap<([u8; 8], u32), Conn>,
    /// Punches in progress: (tag, conn id) -> where to report the path.
    punches: HashMap<([u8; 8], u32), Sender<SocketAddr>>,
    stun: HashMap<[u8; 12], Sender<SocketAddr>>,
}

struct Shared {
    sock: Arc<UdpSocket>,
    role: Role,
    tables: Mutex<Tables>,
    accept: Mutex<Option<Sender<Accepted>>>,
}

/// The socket and its receive thread. Cheap to clone; the thread ends once
/// every clone is gone.
#[derive(Clone)]
pub struct Hub {
    shared: Arc<Shared>,
}

impl Hub {
    /// Binds UDP `port` (0 = any) on all IPv4 addresses.
    pub fn bind(port: u16, role: Role) -> Result<Self> {
        let sock = UdpSocket::bind(("0.0.0.0", port))?;
        sock.set_read_timeout(Some(Duration::from_millis(500)))?;
        let shared = Arc::new(Shared {
            sock: Arc::new(sock),
            role,
            tables: Mutex::new(Tables::default()),
            accept: Mutex::new(None),
        });
        let weak = Arc::downgrade(&shared);
        let sock = shared.sock.clone();
        std::thread::Builder::new()
            .name("punch-recv".into())
            .spawn(move || recv_loop(sock, weak))?;
        Ok(Self { shared })
    }

    pub fn local_port(&self) -> u16 {
        self.shared.sock.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Lets packets of this pairing in.
    pub fn add_pairing(&self, token: &str) -> [u8; 8] {
        let keys = Keys::from_token(token);
        let tag = keys.tag();
        self.shared.tables.lock().unwrap().pairings.insert(
            tag,
            Pairing {
                token: token.to_string(),
                packet_key: keys.packet_key(),
                keys,
            },
        );
        tag
    }

    /// Keeps only these pairings (and closes streams of the others).
    pub fn retain_pairings(&self, tokens: &[String]) {
        let mut t = self.shared.tables.lock().unwrap();
        t.pairings.retain(|_, p| tokens.contains(&p.token));
        let gone: Vec<_> = t
            .conns
            .keys()
            .filter(|(tag, _)| !t.pairings.contains_key(tag))
            .copied()
            .collect();
        for k in gone {
            if let Some(c) = t.conns.remove(&k) {
                c.close();
            }
        }
    }

    /// New streams opened by the other side's probes arrive here.
    pub fn accept_channel(&self) -> Receiver<Accepted> {
        let (tx, rx) = mpsc::channel();
        *self.shared.accept.lock().unwrap() = Some(tx);
        rx
    }

    /// Our public address as a STUN server sees it (IPv4).
    pub fn stun(&self, server: &str, timeout: Duration) -> Result<SocketAddr> {
        let addr = server
            .to_socket_addrs()?
            .find(|a| a.is_ipv4())
            .ok_or_else(|| anyhow!("no IPv4 address for {server}"))?;
        let mut txid = [0u8; 12];
        getrandom::fill(&mut txid).map_err(|e| anyhow!("random: {e}"))?;
        let (tx, rx) = mpsc::channel();
        self.shared.tables.lock().unwrap().stun.insert(txid, tx);
        let mut req = vec![0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xa4, 0x42];
        req.extend_from_slice(&txid);
        let deadline = std::time::Instant::now() + timeout;
        let result = loop {
            let _ = self.shared.sock.send_to(&req, addr);
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break Err(anyhow!("no answer from {server}"));
            }
            match rx.recv_timeout(left.min(Duration::from_millis(700))) {
                Ok(a) => break Ok(a),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(e) => break Err(anyhow!("{e}")),
            }
        };
        self.shared.tables.lock().unwrap().stun.remove(&txid);
        result
    }

    /// This socket's address on the local network (the interface that
    /// routes to the internet), for when both sides sit behind the same NAT.
    pub fn local_endpoint(&self) -> Option<SocketAddr> {
        let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
        probe.connect("8.8.8.8:53").ok()?;
        let ip = probe.local_addr().ok()?.ip();
        (!ip.is_unspecified()).then(|| SocketAddr::new(ip, self.local_port()))
    }

    /// Public endpoints from every STUN server that answers (deduplicated).
    /// Two different answers mean the NAT gives each destination its own
    /// port, which makes punching unlikely to work.
    pub fn public_endpoints(&self) -> Vec<SocketAddr> {
        let mut out = Vec::new();
        for s in STUN_SERVERS {
            match self.stun(s, Duration::from_secs(2)) {
                Ok(a) if !out.contains(&a) => out.push(a),
                Ok(_) => {}
                Err(e) => log::debug!("STUN {s}: {e:#}"),
            }
        }
        out
    }

    /// Sends probes for stream `conn` of the pairing to every candidate
    /// address until one answers (with a probe or an ack) or time runs out.
    /// Returns the address that answered.
    pub fn punch(
        &self,
        token: &str,
        conn: u32,
        targets: &[SocketAddr],
        timeout: Duration,
    ) -> Result<SocketAddr> {
        let tag = self.add_pairing(token);
        let key = Keys::from_token(token).packet_key();
        let (tx, rx) = mpsc::channel();
        self.shared
            .tables
            .lock()
            .unwrap()
            .punches
            .insert((tag, conn), tx);
        let deadline = std::time::Instant::now() + timeout;
        let mut round = 0usize;
        let result = loop {
            let probe = probe_packet(tag, conn, self.shared.role, Kind::Probe).encode(&key);
            for t in targets {
                let _ = self.shared.sock.send_to(&probe, t);
            }
            // Mobile carriers often give each destination its own port,
            // usually close to the one STUN saw. Probing the ports around
            // it finds the one the other side's NAT opened toward us.
            for t in targets.iter().filter(|t| is_public_v4(t)) {
                for port in spray_ports(t.port(), round) {
                    let _ = self
                        .shared
                        .sock
                        .send_to(&probe, SocketAddr::new(t.ip(), port));
                }
            }
            round += 1;
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break Err(anyhow!("no answer through the networks' firewalls"));
            }
            match rx.recv_timeout(left.min(Duration::from_millis(250))) {
                Ok(a) => {
                    // Make sure the other side hears us too.
                    let probe = probe_packet(tag, conn, self.shared.role, Kind::Probe).encode(&key);
                    for _ in 0..3 {
                        let _ = self.shared.sock.send_to(&probe, a);
                    }
                    break Ok(a);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(e) => break Err(anyhow!("{e}")),
            }
        };
        self.shared
            .tables
            .lock()
            .unwrap()
            .punches
            .remove(&(tag, conn));
        result
    }

    /// Opens stream `conn` to `peer` (after a successful punch).
    pub fn open(&self, token: &str, conn: u32, peer: SocketAddr) -> (Conn, Receiver<Vec<u8>>) {
        let tag = self.add_pairing(token);
        let key = Keys::from_token(token).packet_key();
        let (c, rx) = Conn::new(self.shared.sock.clone(), peer, key, tag, conn);
        let mut t = self.shared.tables.lock().unwrap();
        t.conns.retain(|_, c| !c.is_closed());
        t.conns.insert((tag, conn), c.clone());
        (c, rx)
    }

    /// The pairing keys for a token we know (for the DHT side).
    pub fn keys(&self, token: &str) -> Keys {
        let tag = Keys::from_token(token).tag();
        self.shared
            .tables
            .lock()
            .unwrap()
            .pairings
            .get(&tag)
            .map(|p| p.keys.clone())
            .unwrap_or_else(|| Keys::from_token(token))
    }
}

fn is_public_v4(a: &SocketAddr) -> bool {
    match a.ip() {
        std::net::IpAddr::V4(ip) => {
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64))
        }
        _ => false,
    }
}

/// Ports probed besides the advertised one, per 250 ms round.
const SPRAY_PER_ROUND: usize = 48;
/// How far from the advertised port to look.
const SPRAY_RANGE: i32 = 1024;

/// Round `round`'s batch of ports near `base`: +1, -1, +2, -2, … out to
/// `SPRAY_RANGE`, then from the start again.
fn spray_ports(base: u16, round: usize) -> Vec<u16> {
    let total = (SPRAY_RANGE * 2) as usize;
    (0..SPRAY_PER_ROUND)
        .map(|i| (round * SPRAY_PER_ROUND + i) % total)
        .filter_map(|n| {
            let k = (n / 2) as i32 + 1;
            let off = if n % 2 == 0 { k } else { -k };
            u16::try_from(base as i32 + off).ok().filter(|p| *p >= 1024)
        })
        .collect()
}

fn probe_packet(tag: [u8; 8], conn: u32, role: Role, kind: Kind) -> Packet {
    let mut payload = vec![match role {
        Role::Pc => 0u8,
        Role::Tablet => 1u8,
    }];
    payload.extend_from_slice(&now().to_be_bytes());
    Packet {
        kind,
        tag,
        conn,
        seq: 0,
        ack: 0,
        sack: 0,
        payload,
    }
}

/// A probe's sender role and whether its time is recent.
fn probe_ok(p: &Packet, expect: Role) -> bool {
    if p.payload.len() != 9 {
        return false;
    }
    let role = match p.payload[0] {
        0 => Role::Pc,
        1 => Role::Tablet,
        _ => return false,
    };
    let t = u64::from_be_bytes(p.payload[1..9].try_into().unwrap());
    role == expect && now().abs_diff(t) <= PROBE_WINDOW
}

fn recv_loop(sock: Arc<UdpSocket>, weak: Weak<Shared>) {
    let mut buf = vec![0u8; 2048];
    loop {
        let r = sock.recv_from(&mut buf);
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let (n, from) = match r {
            Ok(x) => x,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        // Windows reports ICMP "port unreachable" from an
                        // earlier send as a failed receive.
                        | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                continue
            }
            Err(e) => {
                log::warn!("punch socket: {e}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let b = &buf[..n];
        if let Some((txid, addr)) = parse_stun(b) {
            if let Some(tx) = shared.tables.lock().unwrap().stun.get(&txid) {
                let _ = tx.send(addr);
            }
            continue;
        }
        let Some(tag) = Packet::peek_tag(b) else {
            continue;
        };
        on_packet(&shared, tag, b, from);
    }
}

fn on_packet(shared: &Shared, tag: [u8; 8], b: &[u8], from: SocketAddr) {
    let mut t = shared.tables.lock().unwrap();
    let Some(pairing) = t.pairings.get(&tag) else {
        return;
    };
    let key = pairing.packet_key;
    let token = pairing.token.clone();
    let Some(p) = Packet::decode(b, &key) else {
        return;
    };
    let id = (tag, p.conn);
    match p.kind {
        Kind::Probe | Kind::ProbeAck => {
            if !probe_ok(&p, shared.role.other()) {
                return;
            }
            if !t.conns.contains_key(&id) && !t.punches.contains_key(&id) {
                log::info!("tunnel {}: {:?} from {from}", p.conn, p.kind);
            }
            if p.kind == Kind::Probe {
                let ack = probe_packet(tag, p.conn, shared.role, Kind::ProbeAck).encode(&key);
                let _ = shared.sock.send_to(&ack, from);
            }
            let pending = t.punches.get(&id).map(|tx| tx.send(from)).is_some();
            if t.conns.get(&id).is_some_and(|c| !c.is_closed()) {
                // The other side is still punching; the stream follows its
                // newest address.
                return;
            }
            // A new stream: only the PC opens them, on the tablet's probe or
            // on the answer to its own probe.
            if shared.role != Role::Pc || !(p.kind == Kind::Probe || pending) {
                return;
            }
            t.conns.retain(|_, c| !c.is_closed());
            if t.conns.keys().filter(|(g, _)| *g == tag).count() >= MAX_CONNS_PER_PAIRING {
                return;
            }
            let accept = shared.accept.lock().unwrap().clone();
            let Some(accept) = accept else {
                return;
            };
            let (conn, incoming) = Conn::new(shared.sock.clone(), from, key, tag, p.conn);
            t.conns.insert(id, conn.clone());
            log::info!("tunnel {}: opened from {from}", p.conn);
            if accept
                .send(Accepted {
                    token,
                    conn: conn.clone(),
                    incoming,
                    peer: from,
                })
                .is_err()
            {
                conn.close();
                t.conns.remove(&id);
            }
        }
        _ => {
            let c = t.conns.get(&id).cloned();
            drop(t);
            match c {
                Some(c) if !c.is_closed() => c.handle(p, from),
                Some(_) => {
                    shared.tables.lock().unwrap().conns.remove(&id);
                }
                None => {}
            }
        }
    }
}

/// A STUN Binding success response: its transaction id and the
/// (XOR-)MAPPED-ADDRESS (IPv4 or IPv6).
pub(crate) fn parse_stun(b: &[u8]) -> Option<([u8; 12], SocketAddr)> {
    if b.len() < 20 || b[0..2] != [0x01, 0x01] || b[4..8] != [0x21, 0x12, 0xa4, 0x42] {
        return None;
    }
    let txid: [u8; 12] = b[8..20].try_into().unwrap();
    let len = u16::from_be_bytes([b[2], b[3]]) as usize;
    let attrs = b.get(20..20 + len)?;
    let mut i = 0;
    let mut mapped = None;
    while i + 4 <= attrs.len() {
        let ty = u16::from_be_bytes([attrs[i], attrs[i + 1]]);
        let alen = u16::from_be_bytes([attrs[i + 2], attrs[i + 3]]) as usize;
        let v = attrs.get(i + 4..i + 4 + alen)?;
        let xor = ty == 0x0020;
        if (xor || ty == 0x0001) && v.len() >= 8 {
            let mut port = u16::from_be_bytes([v[2], v[3]]);
            if xor {
                port ^= 0x2112;
            }
            let addr = match v[1] {
                1 => {
                    let mut o: [u8; 4] = v[4..8].try_into().unwrap();
                    if xor {
                        for (k, x) in o.iter_mut().enumerate() {
                            *x ^= [0x21, 0x12, 0xa4, 0x42][k];
                        }
                    }
                    SocketAddr::from((o, port))
                }
                2 if v.len() >= 20 => {
                    let mut o: [u8; 16] = v[4..20].try_into().unwrap();
                    if xor {
                        let mut mask = vec![0x21, 0x12, 0xa4, 0x42];
                        mask.extend_from_slice(&txid);
                        for (x, m) in o.iter_mut().zip(mask) {
                            *x ^= m;
                        }
                    }
                    SocketAddr::from((o, port))
                }
                _ => return None,
            };
            if xor || mapped.is_none() {
                mapped = Some(addr);
            }
        }
        i += 4 + alen.div_ceil(4) * 4;
    }
    mapped.map(|a| (txid, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_address() {
        let mut b = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xa4, 0x42];
        b.extend_from_slice(&[9; 12]);
        // XOR-MAPPED-ADDRESS 203.0.113.5:40000
        let port = 40000u16 ^ 0x2112;
        let ip = [203 ^ 0x21, 0x12, 113 ^ 0xa4, 5 ^ 0x42];
        b.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
        b.extend_from_slice(&port.to_be_bytes());
        b.extend_from_slice(&ip);
        let (txid, a) = parse_stun(&b).unwrap();
        assert_eq!(txid, [9; 12]);
        assert_eq!(a, "203.0.113.5:40000".parse().unwrap());
        assert!(parse_stun(&b[..10]).is_none());
        // Truncated or lying attribute lengths don't panic.
        let mut bad = b.clone();
        bad[22] = 0xff;
        let _ = parse_stun(&bad);
        for n in 0..b.len() {
            let _ = parse_stun(&b[..n]);
        }
    }

    #[test]
    fn spray_covers_the_range_around_the_port() {
        let mut all = std::collections::HashSet::new();
        for r in 0..(2 * SPRAY_RANGE as usize / SPRAY_PER_ROUND + 1) {
            all.extend(spray_ports(40000, r));
        }
        assert!(all.contains(&40001) && all.contains(&38976) && all.contains(&41024));
        assert!(!all.contains(&40000));
        assert!(spray_ports(1030, 0).iter().all(|p| *p >= 1024));
    }

    #[test]
    fn stale_or_reflected_probes_are_refused() {
        let mut p = probe_packet([1; 8], 3, Role::Tablet, Kind::Probe);
        assert!(probe_ok(&p, Role::Tablet));
        // Our own probe sent back to us.
        assert!(!probe_ok(&p, Role::Pc));
        // Recorded long ago.
        p.payload[1..9].copy_from_slice(&(now() - 600).to_be_bytes());
        assert!(!probe_ok(&p, Role::Tablet));
    }
}
