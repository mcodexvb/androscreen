//! Paired tablets reaching this PC through routers that let nothing in:
//! the punch crate finds the tablet through the BitTorrent DHT and opens a
//! UDP path through both firewalls. Each stream is bridged to an ordinary
//! TCP connection to our own listener, so the usual TLS, login and device
//! key check run unchanged. The listener knows the connection came through a
//! tunnel (`Control::tunnels`), so it counts as an internet peer: login
//! with a device key only, never pairing.

use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use androscreen_punch::{bridge, Accepted, PcPunch, Status, PC_PORT};

use crate::identity::PairedDevices;
use crate::service::Control;

/// `target` is our own listener.
pub fn spawn(target: SocketAddr, ctl: Arc<Control>, paired: Arc<PairedDevices>) -> Option<PcPunch> {
    let tokens = move || {
        paired
            .list()
            .into_iter()
            // Only tablets with a device key may log in from outside anyway.
            .filter(|d| d.device_key.is_some())
            .map(|d| d.token_hash)
            .collect::<Vec<_>>()
    };
    let on_stream = move |a: Accepted| {
        if let Err(e) = attach(a, target, &ctl) {
            log::warn!("tunnel: {e:#}");
        }
    };
    let on_status = |s: Status| match s {
        Status::Ready(addrs) => log::info!(
            "tablets on other networks can find this PC (public UDP {})",
            addrs
                .iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Status::NoAddress => {
            log::info!("tunnel: no public address found (no internet, or UDP blocked)")
        }
        Status::Failed(e) => log::warn!("tunnel: {e}"),
    };
    // The fixed port keeps the router's mapping stable; any port works if
    // it's taken.
    let started = PcPunch::start(PC_PORT, tokens.clone(), on_stream.clone(), on_status)
        .or_else(|_| PcPunch::start(0, tokens, on_stream, on_status));
    match started {
        Ok(p) => {
            log::info!("tunnel: listening on UDP {}", p.port());
            Some(p)
        }
        Err(e) => {
            log::warn!("tunnel: {e:#}");
            None
        }
    }
}

/// Connects the stream to our listener, registering the local end first so
/// the listener sees where it really comes from.
fn attach(a: Accepted, target: SocketAddr, ctl: &Control) -> anyhow::Result<()> {
    let tcp = match connect_as(target, a.peer, ctl) {
        Ok(t) => t,
        Err(e) => {
            a.conn.close();
            return Err(e);
        }
    };
    log::info!("tunnel {}: tablet at {} bridged in", a.conn.id(), a.peer);
    bridge(a.conn, a.incoming, tcp, ())?;
    Ok(())
}

/// A TCP connection to our own listener that the listener treats as coming
/// from `peer` on the internet (see `Control::tunnels`): login with a
/// device key only, never pairing.
pub(crate) fn connect_as(
    target: SocketAddr,
    peer: SocketAddr,
    ctl: &Control,
) -> anyhow::Result<TcpStream> {
    use socket2::{Domain, Socket, Type};
    let s = Socket::new(Domain::for_address(target), Type::STREAM, None)?;
    s.bind(&SocketAddr::new(target.ip(), 0).into())?;
    // A small buffer on our side of the bridge: when the tunnel is slow the
    // host's sends block within a fraction of a second, and its adaptive
    // quality lowers the bitrate, instead of seconds of video queuing here.
    let _ = s.set_recv_buffer_size(64 * 1024);
    let local = s
        .local_addr()?
        .as_socket()
        .ok_or_else(|| anyhow::anyhow!("no local address"))?;
    ctl.tunnels.lock().unwrap().insert(local, peer);
    if let Err(e) = s.connect_timeout(&target.into(), Duration::from_secs(3)) {
        ctl.tunnels.lock().unwrap().remove(&local);
        return Err(e.into());
    }
    Ok(s.into())
}
