//! Waiting for paired tablets at the cloud relay (see relay/ and the punch
//! crate's relay module): the last resort when a tablet can't reach this PC
//! directly or by hole punching.
//!
//! For each paired tablet with a device key, one idle WebSocket waits in
//! that pairing's room. When the tablet joins, the relay says "start"; the
//! socket is bridged to our own listener as an internet connection (login
//! with the device key only, never pairing), and a new idle socket takes its
//! place.

use std::collections::HashSet;
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use androscreen_punch::relay;

use crate::identity::PairedDevices;
use crate::service::Control;

/// Relay sessions show up as this documentation-range address (with a
/// counter), so they count as internet peers and each gets its own slot.
fn relay_peer() -> SocketAddr {
    static N: AtomicU16 = AtomicU16::new(1);
    let n = N.fetch_add(1, Ordering::Relaxed);
    SocketAddr::from((Ipv6Addr::new(0x2001, 0xdb8, 0x7e1a, 0, 0, 0, 0, n), 443))
}

pub fn spawn(
    url: String,
    target: SocketAddr,
    ctl: Arc<Control>,
    paired: Arc<PairedDevices>,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("relay".into())
        .spawn(move || {
            log::info!("relay: waiting for tablets at {url}");
            let running: Arc<Mutex<HashSet<String>>> = Arc::default();
            while !ctl.stopping() {
                let tokens: Vec<String> = paired
                    .list()
                    .into_iter()
                    .filter(|d| d.device_key.is_some())
                    .map(|d| d.token_hash)
                    .collect();
                for t in tokens {
                    if !running.lock().unwrap().insert(t.clone()) {
                        continue;
                    }
                    let (url, ctl, paired, running) =
                        (url.clone(), ctl.clone(), paired.clone(), running.clone());
                    let _ =
                        std::thread::Builder::new()
                            .name("relay-wait".into())
                            .spawn(move || {
                                wait_loop(&url, &t, target, &ctl, &paired);
                                running.lock().unwrap().remove(&t);
                            });
                }
                for _ in 0..60 {
                    if ctl.stopping() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        })
        .ok()
}

/// One pairing: keep an idle socket in its room until the host stops or
/// the pairing is removed.
fn wait_loop(
    url: &str,
    token_hash: &str,
    target: SocketAddr,
    ctl: &Control,
    paired: &PairedDevices,
) {
    let room = relay::room(token_hash);
    let still_paired = || paired.list().iter().any(|d| d.token_hash == token_hash);
    let mut backoff = Duration::from_secs(2);
    while !ctl.stopping() && still_paired() {
        let mut ws = match relay::open(url, &room, "pc") {
            Ok(ws) => {
                backoff = Duration::from_secs(2);
                ws
            }
            Err(e) => {
                log::info!("relay: {e:#}; retrying in {} s", backoff.as_secs());
                sleep_unless_stopping(ctl, backoff);
                backoff = (backoff * 2).min(Duration::from_secs(120));
                continue;
            }
        };
        let stop = || ctl.stopping() || !still_paired();
        if let Err(e) = relay::wait_start(&mut ws, &stop) {
            log::debug!("relay: {e:#}");
            sleep_unless_stopping(ctl, Duration::from_secs(1));
            continue;
        }
        let peer = relay_peer();
        match crate::tunnel::connect_as(target, peer, ctl) {
            Ok(tcp) => {
                log::info!("relay: a tablet joined; bridged in as {peer}");
                std::thread::spawn(move || relay::bridge(ws, tcp));
            }
            Err(e) => log::warn!("relay: {e:#}"),
        }
    }
}

fn sleep_unless_stopping(ctl: &Control, d: Duration) {
    let until = std::time::Instant::now() + d;
    while std::time::Instant::now() < until && !ctl.stopping() {
        std::thread::sleep(Duration::from_millis(200));
    }
}
