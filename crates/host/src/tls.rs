//! TLS for the phone connection (rustls, TLS 1.2/1.3).
//!
//! The PC presents its self-signed identity; the phone pins the certificate
//! fingerprint after pairing. Phones authenticate with an access token inside
//! the encrypted channel, so no client certificate is needed.
//!
//! A TLS connection is one state machine, but we read on one thread and write
//! on another. [`split`] shares the state behind a mutex and does raw socket
//! reads without holding it, so a blocked read never stalls video writes.

use crate::identity::Identity;
use anyhow::{Context, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>> {
    // ring keeps cross-compiling simple (aws-lc-rs needs CMake/NASM). Its
    // only gap is post-quantum key exchange, which the phone side (Android's
    // TLS stack) doesn't offer yet anyway.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .context("loading TLS identity")?;
    Ok(Arc::new(config))
}

/// How often a blocked read wakes up to check for a stop. Shutting a socket
/// down from another thread doesn't wake a blocked read on Windows.
const POLL: Duration = Duration::from_millis(250);

/// Makes reads on a socket stoppable and gives them a timeout that can be
/// changed while another thread is reading.
#[derive(Clone)]
pub struct Guard {
    stop: Arc<AtomicBool>,
    timeout: Arc<Mutex<Option<Duration>>>,
}

impl Guard {
    /// Also sets `sock`'s OS read timeout to the polling interval.
    pub fn new(
        sock: &TcpStream,
        stop: Arc<AtomicBool>,
        timeout: Option<Duration>,
    ) -> io::Result<Self> {
        sock.set_read_timeout(Some(POLL))?;
        Ok(Self {
            stop,
            timeout: Arc::new(Mutex::new(timeout)),
        })
    }

    /// How long one read may wait for data (None: forever).
    pub fn set_timeout(&self, t: Option<Duration>) {
        *self.timeout.lock().unwrap() = t;
    }

    fn read(&self, mut sock: &TcpStream, buf: &mut [u8]) -> io::Result<usize> {
        let start = Instant::now();
        loop {
            match sock.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if self.stop.load(Ordering::SeqCst) {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "host stopped",
                        ));
                    }
                    if let Some(t) = *self.timeout.lock().unwrap() {
                        if start.elapsed() >= t {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "the phone stopped answering",
                            ));
                        }
                    }
                }
                r => return r,
            }
        }
    }
}

struct Guarded<'a> {
    sock: &'a TcpStream,
    guard: &'a Guard,
}

impl Read for Guarded<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.guard.read(self.sock, buf)
    }
}

impl Write for Guarded<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.sock).write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        (&*self.sock).flush()
    }
}

/// Runs the TLS handshake on `sock`.
pub fn accept(
    config: Arc<ServerConfig>,
    sock: TcpStream,
    guard: &Guard,
) -> Result<(ServerConnection, TcpStream)> {
    let mut conn = ServerConnection::new(config)?;
    // Video frames can be larger than the default send buffer.
    conn.set_buffer_limit(None);
    while conn.is_handshaking() {
        conn.complete_io(&mut Guarded { sock: &sock, guard })
            .context("TLS handshake")?;
    }
    Ok((conn, sock))
}

pub struct TlsReader {
    conn: Arc<Mutex<ServerConnection>>,
    sock: TcpStream,
    guard: Guard,
    /// Bytes from the socket that rustls hasn't taken yet.
    pending: Vec<u8>,
    taken: usize,
}

pub struct TlsWriter {
    conn: Arc<Mutex<ServerConnection>>,
    sock: TcpStream,
}

pub fn split(
    conn: ServerConnection,
    sock: TcpStream,
    guard: Guard,
) -> io::Result<(TlsReader, TlsWriter)> {
    let conn = Arc::new(Mutex::new(conn));
    Ok((
        TlsReader {
            conn: conn.clone(),
            sock: sock.try_clone()?,
            guard,
            pending: Vec::new(),
            taken: 0,
        },
        TlsWriter { conn, sock },
    ))
}

fn flush_tls(conn: &mut ServerConnection, mut sock: &TcpStream) -> io::Result<()> {
    while conn.wants_write() {
        conn.write_tls(&mut sock)?;
    }
    Ok(())
}

impl Read for TlsReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut conn = self.conn.lock().unwrap();
            // Hand out what's already decrypted first: rustls holds only
            // so much plaintext, and refuses more records ("received
            // plaintext buffer full") until it has been read. Feeding it a
            // whole socket read at once broke big bursts from the tablet
            // (camera video) and ended the session.
            match conn.reader().read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            if self.taken < self.pending.len() {
                let mut rest = &self.pending[self.taken..];
                let before = rest.len();
                conn.read_tls(&mut rest)?;
                if rest.len() == before {
                    return Err(io::Error::other("TLS: the connection took no more data"));
                }
                self.taken += before - rest.len();
                conn.process_new_packets()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                flush_tls(&mut conn, &self.sock)?;
                continue;
            }
            drop(conn);
            // Block on the socket without holding the lock.
            self.pending.resize(16 * 1024, 0);
            self.taken = 0;
            let n = match self.guard.read(&self.sock, &mut self.pending) {
                Ok(n) => n,
                Err(e) => {
                    self.pending.clear();
                    return Err(e);
                }
            };
            self.pending.truncate(n);
            if n == 0 {
                // Peer closed without close_notify: report end of stream.
                return Ok(0);
            }
        }
    }
}

impl Write for TlsWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let n = conn.writer().write(buf)?;
        flush_tls(&mut conn, &self.sock)?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut conn = self.conn.lock().unwrap();
        conn.writer().flush()?;
        flush_tls(&mut conn, &self.sock)
    }
}

impl TlsWriter {
    /// Sends close_notify and shuts the socket down.
    pub fn close(&mut self) {
        if let Ok(mut conn) = self.conn.lock() {
            conn.send_close_notify();
            let _ = flush_tls(&mut conn, &self.sock);
        }
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}
