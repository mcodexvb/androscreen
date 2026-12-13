//! LAN discovery: phones broadcast a UDP probe, the PC answers with its name,
//! port and certificate fingerprint. Nothing secret is sent; the connection
//! itself is authenticated by pairing.

use crate::service::Control;
use androscreen_protocol::{DiscoveryReply, DISCOVERY_MAGIC, DISCOVERY_PORT, PROTOCOL_VERSION};
use std::net::UdpSocket;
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
                    Ok((n, from)) if &buf[..n] == DISCOVERY_MAGIC => {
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
