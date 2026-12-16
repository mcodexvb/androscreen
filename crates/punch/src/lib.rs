//! Connecting a paired tablet to its PC when both are behind routers that
//! don't let connections in, without any server of ours:
//!
//! 1. Each side publishes an encrypted note in the public BitTorrent DHT
//!    saying where it can be reached (`rendezvous`), under keys only the
//!    pairing knows (`keys`).
//! 2. Both send UDP probes to each other at the same time, so each router
//!    sees outgoing traffic and lets the answers in (`hub`).
//! 3. A reliable stream over that UDP path (`conn`) carries the usual TLS
//!    session; on each end it's bridged to a local TCP socket (`bridge`).

pub mod conn;
pub mod hub;
#[cfg(feature = "jni")]
mod jni;
pub mod keys;
pub mod packet;
pub mod pc;
pub mod record;
pub mod relay;
pub mod rendezvous;
pub mod tablet;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::Receiver;

pub use conn::Conn;
pub use hub::{Accepted, Hub};
pub use keys::{Keys, Role};
pub use pc::{PcPunch, Status};
pub use rendezvous::Rendezvous;

/// The UDP port the PC punches from.
pub const PC_PORT: u16 = 27185;

/// Copies between a tunnel stream and a TCP socket until either ends.
/// `keep` (such as the hub) is held until then.
pub fn bridge(
    conn: Conn,
    incoming: Receiver<Vec<u8>>,
    tcp: TcpStream,
    keep: impl Send + 'static,
) -> std::io::Result<()> {
    let _ = tcp.set_nodelay(true);
    let mut out = tcp.try_clone()?;
    let c = conn.clone();
    std::thread::Builder::new()
        .name("tunnel-down".into())
        .spawn(move || {
            for chunk in incoming {
                if out.write_all(&chunk).is_err() {
                    break;
                }
            }
            let _ = out.shutdown(Shutdown::Both);
            c.close();
            drop(keep);
        })?;
    let mut inp = tcp;
    std::thread::Builder::new()
        .name("tunnel-up".into())
        .spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match inp.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if conn.write(&buf[..n]).is_err() {
                            break;
                        }
                    }
                }
            }
            conn.close();
            let _ = inp.shutdown(Shutdown::Both);
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{SocketAddr, TcpListener};
    use std::time::Duration;

    /// Two hubs on loopback: the tablet punches, the PC accepts, and a lot
    /// of data crosses both ways intact through TCP bridges.
    #[test]
    fn punch_and_stream_over_loopback() {
        let token = "test-token";
        let pc = Hub::bind(0, Role::Pc).unwrap();
        pc.add_pairing(token);
        let accepted = pc.accept_channel();
        let tablet = Hub::bind(0, Role::Tablet).unwrap();
        let pc_addr: SocketAddr = ([127, 0, 0, 1], pc.local_port()).into();
        let peer = tablet
            .punch(token, 42, &[pc_addr], Duration::from_secs(5))
            .unwrap();
        assert_eq!(peer, pc_addr);
        let (tconn, tin) = tablet.open(token, 42, peer);
        let a = accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(a.token, token);
        assert_eq!(a.conn.id(), 42);

        // PC end: bridge to an "echo" server.
        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_addr = echo.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = echo.accept().unwrap();
            let mut r = s.try_clone().unwrap();
            std::io::copy(&mut r, &mut s).unwrap();
        });
        bridge(
            a.conn,
            a.incoming,
            TcpStream::connect(echo_addr).unwrap(),
            pc.clone(),
        )
        .unwrap();

        // Tablet end: bridge to a local client socket.
        let local = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(local.local_addr().unwrap()).unwrap();
        let (srv, _) = local.accept().unwrap();
        bridge(tconn, tin, srv, tablet.clone()).unwrap();

        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut w = client.try_clone().unwrap();
        let send = data.clone();
        let writer = std::thread::spawn(move || w.write_all(&send).unwrap());
        let mut got = vec![0u8; data.len()];
        client
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        client.read_exact(&mut got).unwrap();
        writer.join().unwrap();
        assert!(got == data, "echoed data differs");
    }

    /// Data still arrives intact and in order when the network drops and
    /// reorders packets.
    #[test]
    fn stream_survives_loss() {
        let token = "lossy";
        let pc = Hub::bind(0, Role::Pc).unwrap();
        pc.add_pairing(token);
        let accepted = pc.accept_channel();
        let pc_addr: SocketAddr = ([127, 0, 0, 1], pc.local_port()).into();
        // A relay that drops about 1 in 10 packets each way and delays some.
        let relay = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let mut tablet: Option<SocketAddr> = None;
            let mut rng = 12345u64;
            let mut held: Option<(Vec<u8>, SocketAddr)> = None;
            loop {
                let (n, from) = relay.recv_from(&mut buf).unwrap();
                let to = if from == pc_addr {
                    match tablet {
                        Some(t) => t,
                        None => continue,
                    }
                } else {
                    tablet = Some(from);
                    pc_addr
                };
                rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let r = (rng >> 33) % 100;
                if r < 10 {
                    continue;
                }
                if r < 15 && held.is_none() {
                    held = Some((buf[..n].to_vec(), to));
                    continue;
                }
                relay.send_to(&buf[..n], to).unwrap();
                if let Some((b, t)) = held.take() {
                    relay.send_to(&b, t).unwrap();
                }
            }
        });
        let tablet = Hub::bind(0, Role::Tablet).unwrap();
        let peer = tablet
            .punch(token, 9, &[relay_addr], Duration::from_secs(5))
            .unwrap();
        let (tconn, _tin) = tablet.open(token, 9, peer);
        let a = accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        let data: Vec<u8> = (0..1_000_000u32).map(|i| (i * 13 % 241) as u8).collect();
        let send = data.clone();
        std::thread::spawn(move || tconn.write(&send).unwrap());
        let mut got = Vec::new();
        while got.len() < data.len() {
            got.extend(a.incoming.recv_timeout(Duration::from_secs(20)).unwrap());
        }
        assert!(got == data, "data differs after loss");
    }

    /// A slow reader doesn't make memory grow: the sender is held back,
    /// and everything still arrives once the reader catches up.
    #[test]
    fn slow_reader_holds_the_sender_back() {
        let token = "slow";
        let pc = Hub::bind(0, Role::Pc).unwrap();
        pc.add_pairing(token);
        let accepted = pc.accept_channel();
        let tablet = Hub::bind(0, Role::Tablet).unwrap();
        let pc_addr: SocketAddr = ([127, 0, 0, 1], pc.local_port()).into();
        let peer = tablet
            .punch(token, 5, &[pc_addr], Duration::from_secs(5))
            .unwrap();
        let (tconn, _tin) = tablet.open(token, 5, peer);
        let a = accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        let data: Vec<u8> = (0..6_000_000u32).map(|i| (i % 253) as u8).collect();
        let send = data.clone();
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = sent.clone();
        std::thread::spawn(move || {
            tconn.write(&send).unwrap();
            s2.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        // Nobody reads for a while: the sender must not be able to finish.
        std::thread::sleep(Duration::from_secs(2));
        assert!(!sent.load(std::sync::atomic::Ordering::SeqCst));
        let mut got = Vec::new();
        while got.len() < data.len() {
            got.extend(a.incoming.recv_timeout(Duration::from_secs(20)).unwrap());
        }
        assert!(got == data);
    }

    /// Packets recorded and replayed from another address don't divert or
    /// end the stream.
    #[test]
    fn replays_from_elsewhere_are_harmless() {
        use crate::packet::{Kind, Packet};
        let token = "replay";
        let pc = Hub::bind(0, Role::Pc).unwrap();
        pc.add_pairing(token);
        let accepted = pc.accept_channel();
        let tablet = Hub::bind(0, Role::Tablet).unwrap();
        let pc_addr: SocketAddr = ([127, 0, 0, 1], pc.local_port()).into();
        let peer = tablet
            .punch(token, 11, &[pc_addr], Duration::from_secs(5))
            .unwrap();
        let (tconn, _tin) = tablet.open(token, 11, peer);
        let a = accepted.recv_timeout(Duration::from_secs(5)).unwrap();
        tconn.write(b"first").unwrap();
        assert_eq!(
            a.incoming.recv_timeout(Duration::from_secs(5)).unwrap(),
            b"first"
        );
        // The attacker has a copy of packet 1 and a Close, made with the real
        // keys (as if recorded on the way), and sends them from elsewhere.
        let key = Keys::from_token(token).packet_key();
        let tag = Keys::from_token(token).tag();
        let attacker = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        for kind in [Kind::Data, Kind::Close] {
            let p = Packet {
                kind,
                tag,
                conn: 11,
                seq: 1,
                ack: 0,
                sack: 0,
                payload: b"first".to_vec(),
            };
            attacker.send_to(&p.encode(&key), pc_addr).unwrap();
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(!a.conn.is_closed(), "a replayed Close ended the stream");
        tconn.write(b"second").unwrap();
        assert_eq!(
            a.incoming.recv_timeout(Duration::from_secs(5)).unwrap(),
            b"second"
        );
        // And the PC still answers the real tablet, not the attacker.
        a.conn.write(b"reply").unwrap();
        assert_eq!(_tin.recv_timeout(Duration::from_secs(5)).unwrap(), b"reply");
    }

    /// A hub ignores probes made with another pairing's keys.
    #[test]
    fn strangers_cannot_open_streams() {
        let pc = Hub::bind(0, Role::Pc).unwrap();
        pc.add_pairing("real");
        let accepted = pc.accept_channel();
        let stranger = Hub::bind(0, Role::Tablet).unwrap();
        let pc_addr: SocketAddr = ([127, 0, 0, 1], pc.local_port()).into();
        assert!(stranger
            .punch("guess", 7, &[pc_addr], Duration::from_millis(800))
            .is_err());
        assert!(accepted.try_recv().is_err());
    }
}
