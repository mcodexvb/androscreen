//! The PC side: publishes where it can be reached, watches for tablets that
//! want to connect, punches back toward them, and hands each new stream to
//! the host.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::hub::{Accepted, Hub};
use crate::keys::{Keys, Role};
use crate::record::{now, Record};
use crate::rendezvous::Rendezvous;

/// How often the PC looks for tablets asking to connect.
const POLL: Duration = Duration::from_secs(8);
/// How often the PC republishes its record (and refreshes its address).
const REPUBLISH: Duration = Duration::from_secs(5 * 60);
/// Keeps the router's mapping of our UDP port alive.
const NAT_KEEPALIVE: Duration = Duration::from_secs(25);
/// Tablet requests older than this are ignored.
const REQUEST_MAX_AGE: u64 = 90;

/// Status for the PC app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Published; reachable at these public addresses.
    Ready(Vec<SocketAddr>),
    /// STUN found no public address (no internet, or UDP blocked).
    NoAddress,
    /// The DHT couldn't be joined or written.
    Failed(String),
}

pub struct PcPunch {
    stop: Arc<AtomicBool>,
    hub: Hub,
}

impl PcPunch {
    /// Starts on UDP `port`. `tokens` lists the token hashes (paired.json)
    /// of the paired tablets allowed in
    /// (asked again on every round, so pairings and removals apply live).
    /// Each new stream goes to `on_stream`.
    pub fn start(
        port: u16,
        tokens: impl Fn() -> Vec<String> + Send + 'static,
        on_stream: impl Fn(Accepted) + Send + 'static,
        on_status: impl Fn(Status) + Send + 'static,
    ) -> Result<Self> {
        let hub = Hub::bind(port, Role::Pc)?;
        let stop = Arc::new(AtomicBool::new(false));
        let accepted = hub.accept_channel();
        std::thread::Builder::new()
            .name("punch-accept".into())
            .spawn(move || {
                for a in accepted {
                    on_stream(a);
                }
            })?;
        let (h, s) = (hub.clone(), stop.clone());
        std::thread::Builder::new()
            .name("punch-pc".into())
            .spawn(move || run(h, s, tokens, on_status))?;
        Ok(Self { stop, hub })
    }

    pub fn port(&self) -> u16 {
        self.hub.local_port()
    }
}

impl Drop for PcPunch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.hub.retain_pairings(&[]);
    }
}

fn run(
    hub: Hub,
    stop: Arc<AtomicBool>,
    tokens: impl Fn() -> Vec<String>,
    on_status: impl Fn(Status),
) {
    let rv = match Rendezvous::public() {
        Ok(r) => Arc::new(r),
        Err(e) => {
            on_status(Status::Failed(format!("joining the DHT: {e:#}")));
            return;
        }
    };
    let mut endpoints: Vec<SocketAddr> = Vec::new();
    let mut published: HashMap<String, Instant> = HashMap::new();
    let mut seen: HashMap<String, u32> = HashMap::new();
    let mut last_stun = Instant::now() - NAT_KEEPALIVE * 2;
    let mut last_status = None;
    while !stop.load(Ordering::SeqCst) {
        let toks = tokens();
        hub.retain_pairings(&toks);
        for t in &toks {
            hub.add_pairing(t);
        }
        if last_stun.elapsed() >= NAT_KEEPALIVE {
            last_stun = Instant::now();
            let now_eps = hub.public_endpoints();
            if !now_eps.is_empty() && now_eps != endpoints {
                log::info!("tunnel: public address {now_eps:?}");
                endpoints = now_eps;
                published.clear();
            }
            let status = if endpoints.is_empty() {
                Status::NoAddress
            } else {
                Status::Ready(endpoints.clone())
            };
            if last_status.as_ref() != Some(&status) {
                on_status(status.clone());
                last_status = Some(status);
            }
        }
        published.retain(|t, _| toks.contains(t));
        seen.retain(|t, _| toks.contains(t));
        for t in &toks {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let keys = Keys::from_token(t);
            if !endpoints.is_empty() && published.get(t).is_none_or(|at| at.elapsed() >= REPUBLISH)
            {
                // The LAN address too: a tablet behind the same NAT (same
                // hotspot, same carrier) reaches us there, since few NATs
                // loop traffic back in.
                let mut all: Vec<String> = endpoints.iter().map(|e| e.to_string()).collect();
                all.extend(hub.local_endpoint().map(|e| e.to_string()));
                let rec = Record {
                    endpoints: all,
                    time: now(),
                    conn: 0,
                };
                match rv.publish(&keys, Role::Pc, &rec) {
                    Ok(()) => {
                        published.insert(t.clone(), Instant::now());
                    }
                    Err(e) => log::warn!("tunnel: {e:#}"),
                }
            }
            let Some(req) = rv.fetch(&keys, Role::Tablet, REQUEST_MAX_AGE) else {
                continue;
            };
            if req.conn == 0 || seen.get(t) == Some(&req.conn) {
                continue;
            }
            seen.insert(t.clone(), req.conn);
            let targets: Vec<SocketAddr> = req
                .endpoints
                .iter()
                .filter_map(|e| e.parse().ok())
                .collect();
            log::info!(
                "tunnel {}: a tablet asks to connect from {targets:?}",
                req.conn
            );
            let (h, tok) = (hub.clone(), t.clone());
            let _ = std::thread::Builder::new()
                .name("punch-out".into())
                .spawn(move || {
                    // Opening our side of the hole; the hub opens the stream
                    // as soon as the tablet's probe or answer gets through.
                    if let Err(e) = h.punch(&tok, req.conn, &targets, Duration::from_secs(30)) {
                        log::info!("tunnel {}: {e:#}", req.conn);
                    }
                });
        }
        let until = Instant::now() + POLL;
        while Instant::now() < until && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}
