//! LAN discovery: phones broadcast a UDP probe, the PC answers with its name,
//! port and certificate fingerprint. Nothing secret is sent; the connection
//! itself is authenticated by pairing.

use crate::service::Control;
use androscreen_protocol::{DiscoveryReply, DISCOVERY_MAGIC, DISCOVERY_PORT, PROTOCOL_VERSION};
use std::net::{IpAddr, UdpSocket};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Answers probes until `control` is stopped.
pub(crate) fn spawn(
    name: String,
    port: u16,
    fingerprint: String,
    control: Arc<Control>,
) -> Option<JoinHandle<()>> {
    let socket = match UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("LAN discovery disabled: can't listen on UDP {DISCOVERY_PORT}: {e}");
            return None;
        }
    };
    // Wake up regularly to notice a stop.
    let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
    let reply = serde_json::to_vec(&DiscoveryReply {
        protocol_version: PROTOCOL_VERSION,
        name,
        port,
        fingerprint,
    })
    .expect("serializing discovery reply");
    log::info!("answering LAN discovery on UDP {DISCOVERY_PORT}");
    let thread = std::thread::Builder::new()
        .name("discovery".into())
        .spawn(move || {
            let mut buf = [0u8; 256];
            while !control.stopping() {
                match socket.recv_from(&mut buf) {
                    Ok((n, from)) if &buf[..n] == DISCOVERY_MAGIC && is_local(from.ip()) => {
                        log::debug!("discovery probe from {from}");
                        let _ = socket.send_to(&reply, from);
                    }
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(e) => log::debug!("discovery socket: {e}"),
                }
            }
        })
        .expect("spawning discovery thread");
    Some(thread)
}

/// Probes only count from the local network. Answering the whole internet
/// (a PC with a public address) would hand out the PC's name and make it a
/// small UDP amplifier for spoofed traffic.
fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private()
                || v4.is_link_local()
                || v4.is_loopback()
                // Carrier-grade NAT range, used by some phone hotspots.
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_local;

    #[test]
    fn only_local_addresses_get_answers() {
        for ok in [
            "192.168.1.5",
            "10.0.0.2",
            "172.16.4.4",
            "169.254.1.1",
            "127.0.0.1",
            "100.70.1.1",
        ] {
            assert!(is_local(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["8.8.8.8", "100.200.1.1", "172.32.0.1"] {
            assert!(!is_local(bad.parse().unwrap()), "{bad}");
        }
    }
}
