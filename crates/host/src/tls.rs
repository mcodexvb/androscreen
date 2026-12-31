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
use std::sync::{Arc, Mutex};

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

/// Runs the TLS handshake on `sock`.
pub fn accept(
    config: Arc<ServerConfig>,
    mut sock: TcpStream,
) -> Result<(ServerConnection, TcpStream)> {
    let mut conn = ServerConnection::new(config)?;
    // Video frames can be larger than the default send buffer.
    conn.set_buffer_limit(None);
    while conn.is_handshaking() {
        conn.complete_io(&mut sock).context("TLS handshake")?;
    }
    Ok((conn, sock))
}

pub struct TlsReader {
    conn: Arc<Mutex<ServerConnection>>,
    sock: TcpStream,
}

pub struct TlsWriter {
    conn: Arc<Mutex<ServerConnection>>,
    sock: TcpStream,
}

pub fn split(conn: ServerConnection, sock: TcpStream) -> io::Result<(TlsReader, TlsWriter)> {
    let conn = Arc::new(Mutex::new(conn));
    Ok((
        TlsReader {
            conn: conn.clone(),
            sock: sock.try_clone()?,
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
        let mut raw = [0u8; 16 * 1024];
        loop {
            {
                let mut conn = self.conn.lock().unwrap();
                match conn.reader().read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
            }
            // Block on the socket without holding the lock.
            let n = self.sock.read(&mut raw)?;
            let mut conn = self.conn.lock().unwrap();
            if n == 0 {
                // Peer closed without close_notify: report end of stream.
                return Ok(0);
            }
            let mut rest = &raw[..n];
            while !rest.is_empty() {
                conn.read_tls(&mut rest)?;
                conn.process_new_packets()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            }
            flush_tls(&mut conn, &self.sock)?;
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
