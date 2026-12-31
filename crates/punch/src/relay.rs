//! The last resort: a relay in the cloud (see relay/ in the repository)
//! passes the bytes when the PC and tablet can't reach each other directly
//! or by hole punching. It carries the same TLS session as every other path,
//! so the relay only ever sees encrypted bytes and a room name derived from
//! the pairing.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use tungstenite::{Message, WebSocket};

type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;
pub type Socket = WebSocket<Tls>;

/// The TCP socket under a relay stream (for read timeouts).
pub trait Tcp: Read + Write {
    fn tcp(&self) -> &TcpStream;
}
impl Tcp for Tls {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
}
impl Tcp for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

/// The room for a pairing, from its token hash (see `keys::token_hash`).
pub fn room(token_hash: &str) -> String {
    Sha256::new()
        .chain_update(b"androscreen-relay-v1\0")
        .chain_update(token_hash.as_bytes())
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[allow(deprecated)] // ring: see host tls.rs
fn tls_config() -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
}

/// Opens the relay WebSocket for `room` as `role` ("pc" or "tablet").
/// `base` is the relay's https:// address.
pub fn open(base: &str, room: &str, role: &str) -> Result<Socket> {
    let base = base.trim().trim_end_matches('/');
    let host_part = base
        .strip_prefix("https://")
        .ok_or_else(|| anyhow!("the relay address must start with https://"))?;
    let host = host_part.split('/').next().unwrap_or(host_part);
    if host.is_empty() || host.contains(':') || host.contains('@') {
        bail!("bad relay address {base}");
    }
    let addr = (host, 443)
        .to_socket_addrs()
        .with_context(|| format!("looking up {host}"))?
        .next()
        .ok_or_else(|| anyhow!("no address for {host}"))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
        .with_context(|| format!("connecting to the relay {host}"))?;
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(Duration::from_secs(10)))?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string())?;
    let conn = rustls::ClientConnection::new(tls_config(), name)?;
    let tls = rustls::StreamOwned::new(conn, tcp);
    let url = format!("wss://{host}/r/{room}?role={role}");
    let (ws, resp) =
        tungstenite::client(url.as_str(), tls).map_err(|e| anyhow!("relay handshake: {e}"))?;
    if resp.status().as_u16() != 101 {
        bail!("the relay answered {}", resp.status());
    }
    Ok(ws)
}

/// The tablet's side: joins the pairing's room. Fails with the relay's
/// reason when the PC isn't waiting there.
pub fn join(base: &str, access_token: &str) -> Result<Socket> {
    let room = room(&crate::keys::token_hash(access_token));
    let mut ws = open(base, &room, "tablet")?;
    // The relay closes at once when the PC isn't there; otherwise nothing
    // arrives until we speak (the TLS hello), so a short wait tells.
    ws.get_mut()
        .sock
        .set_read_timeout(Some(Duration::from_millis(1500)))?;
    match ws.read() {
        Ok(Message::Close(f)) => bail!(
            "{}",
            f.map(|f| f.reason.to_string())
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "the relay closed the connection".into())
        ),
        Err(tungstenite::Error::Io(e))
            if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
        {
            Ok(ws)
        }
        Ok(_) => Ok(ws),
        Err(tungstenite::Error::ConnectionClosed) => bail!("the PC is not connected to the relay"),
        Err(e) => Err(anyhow!("relay: {e}")),
    }
}

/// Waits (up to `timeout`) for the relay's "start": a tablet joined.
/// Pings now and then so the idle connection stays open.
pub fn wait_start<S: Tcp>(ws: &mut WebSocket<S>, stop: &dyn Fn() -> bool) -> Result<()> {
    ws.get_ref()
        .tcp()
        .set_read_timeout(Some(Duration::from_millis(500)))?;
    let mut last_ping = Instant::now();
    loop {
        if stop() {
            bail!("stopped");
        }
        match ws.read() {
            Ok(Message::Text(t)) if t.as_str() == "start" => return Ok(()),
            Ok(Message::Close(_)) => bail!("the relay closed the connection"),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(anyhow!("relay: {e}")),
        }
        if last_ping.elapsed() > Duration::from_secs(30) {
            last_ping = Instant::now();
            ws.send(Message::Ping(Vec::new().into()))
                .map_err(|e| anyhow!("relay: {e}"))?;
        }
    }
}

/// Copies between the relay WebSocket and a TCP socket until either ends.
/// Blocks; run it on its own thread.
pub fn bridge<S: Tcp>(mut ws: WebSocket<S>, tcp: TcpStream) {
    let _ = tcp.set_nodelay(true);
    let _ = ws
        .get_ref()
        .tcp()
        .set_read_timeout(Some(Duration::from_millis(2)));
    // Bounded, so a slow relay holds the TCP side back (and with it the
    // PC's video, which then lowers its quality).
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(32);
    let mut up = match tcp.try_clone() {
        Ok(t) => t,
        Err(_) => return,
    };
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match up.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut down = tcp;
    let mut last_ping = Instant::now();
    'outer: loop {
        match ws.read() {
            Ok(Message::Binary(b)) => {
                if down.write_all(&b).is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
        loop {
            match rx.try_recv() {
                Ok(chunk) => {
                    if ws.send(Message::Binary(chunk.into())).is_err() {
                        break 'outer;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'outer,
            }
        }
        if last_ping.elapsed() > Duration::from_secs(20) {
            last_ping = Instant::now();
            if ws.send(Message::Ping(Vec::new().into())).is_err() {
                break;
            }
        }
    }
    let _ = ws.close(None);
    let _ = ws.flush();
    let _ = down.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms_are_private_to_the_pairing() {
        let a = room("abc");
        assert_eq!(a.len(), 64);
        assert_eq!(a, room("abc"));
        assert_ne!(a, room("abd"));
        // Not the token hash itself, nor the DHT keys.
        assert_ne!(a, "abc");
    }

    /// Against a local relay: `npx wrangler dev --port 8787` in relay/, then
    /// `ANDROSCREEN_RELAY_TEST=1 cargo test -p androscreen-punch relay -- --ignored`.
    #[test]
    #[ignore]
    fn bridges_through_a_local_relay() {
        use std::net::TcpListener;
        let room = room("local-test");
        let url = |role: &str| format!("ws://127.0.0.1:8787/r/{room}?role={role}");
        let plain = |role: &str| {
            let tcp = TcpStream::connect("127.0.0.1:8787").unwrap();
            tungstenite::client(url(role).as_str(), tcp).unwrap().0
        };
        let mut pc = plain("pc");
        let tablet = plain("tablet");
        wait_start(&mut pc, &|| false).unwrap();
        // PC side: bridge to an echo server; tablet side: bridge to a client.
        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let ea = echo.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = echo.accept().unwrap();
            let mut r = s.try_clone().unwrap();
            std::io::copy(&mut r, &mut s).unwrap();
        });
        let to_echo = TcpStream::connect(ea).unwrap();
        std::thread::spawn(move || bridge(pc, to_echo));
        let local = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(local.local_addr().unwrap()).unwrap();
        let (srv, _) = local.accept().unwrap();
        std::thread::spawn(move || bridge(tablet, srv));
        let data: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut w = client.try_clone().unwrap();
        let send = data.clone();
        std::thread::spawn(move || w.write_all(&send).unwrap());
        let mut got = vec![0u8; data.len()];
        client
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        client.read_exact(&mut got).unwrap();
        assert!(got == data);
    }

    #[test]
    fn only_https_relays() {
        assert!(open("http://example.com", &room("x"), "pc").is_err());
        assert!(open("https://user@example.com", &room("x"), "pc").is_err());
    }
}
