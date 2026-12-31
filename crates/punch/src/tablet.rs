//! The tablet side: asks the PC to connect through the DHT, punches toward
//! it, and returns the stream.

use std::net::SocketAddr;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};

use crate::conn::Conn;
use crate::hub::Hub;
use crate::keys::{Keys, Role};
use crate::record::{now, Record};
use crate::rendezvous::Rendezvous;

/// The PC republishes every 5 minutes; older records mean it's off.
const PC_RECORD_MAX_AGE: u64 = 20 * 60;

/// A punched stream to the PC. Keep it (with its hub) while in use.
pub struct Tunnel {
    pub hub: Hub,
    pub conn: Conn,
    pub incoming: Receiver<Vec<u8>>,
    pub peer: SocketAddr,
}

/// Reaches the PC of this pairing through both networks' firewalls.
/// `access_token` is the tablet's login token.
pub fn connect(rv: &Arc<Rendezvous>, access_token: &str, timeout: Duration) -> Result<Tunnel> {
    let hashed = crate::keys::token_hash(access_token);
    let token = hashed.as_str();
    let deadline = Instant::now() + timeout;
    let hub = Hub::bind(0, Role::Tablet)?;
    hub.add_pairing(token);
    let keys = Keys::from_token(token);
    let endpoints = hub.public_endpoints();
    if endpoints.is_empty() {
        return Err(anyhow!(
            "couldn't find this network's public address (no internet, or UDP is blocked)"
        ));
    }
    let mut conn = 0u32;
    while conn == 0 {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).map_err(|e| anyhow!("random: {e}"))?;
        conn = u32::from_be_bytes(b);
    }
    // Ask the PC to punch back (it checks every few seconds). Publishing
    // takes a few seconds, so it runs while we look up the PC.
    let mut all: Vec<String> = endpoints.iter().map(|e| e.to_string()).collect();
    all.extend(hub.local_endpoint().map(|e| e.to_string()));
    let rec = Record {
        endpoints: all,
        time: now(),
        conn,
    };
    {
        let (rv, keys) = (rv.clone(), keys.clone());
        std::thread::spawn(move || {
            if let Err(e) = rv.publish(&keys, Role::Tablet, &rec) {
                log::warn!("tunnel: {e:#}");
            }
        });
    }
    // A PC that is on publishes within seconds of starting; don't wait the
    // whole timeout for one that is off.
    let lookup_until = deadline.min(Instant::now() + Duration::from_secs(25));
    let pc = loop {
        if let Some(r) = rv.fetch(&keys, Role::Pc, PC_RECORD_MAX_AGE) {
            break r;
        }
        if Instant::now() + Duration::from_secs(3) >= lookup_until {
            return Err(anyhow!(
                "the PC isn't announcing itself (is it on, with internet access allowed?)"
            ));
        }
        std::thread::sleep(Duration::from_secs(2));
    };
    let targets: Vec<SocketAddr> = pc.endpoints.iter().filter_map(|e| e.parse().ok()).collect();
    if targets.is_empty() {
        return Err(anyhow!("the PC published no address"));
    }
    log::info!("tunnel {conn}: this network is {endpoints:?}; the PC is at {targets:?}");
    let left = deadline.saturating_duration_since(Instant::now());
    let peer = hub
        .punch(token, conn, &targets, left.max(Duration::from_secs(5)))
        .map_err(|e| {
            anyhow!(
                "{e} (this network {}, the PC {})",
                endpoints
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                pc.endpoints.join(", ")
            )
        })?;
    log::info!("tunnel {conn}: punched through to {peer}");
    let (c, incoming) = hub.open(token, conn, peer);
    Ok(Tunnel {
        hub,
        conn: c,
        incoming,
        peer,
    })
}
