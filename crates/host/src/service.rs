//! Running the host in the background with start/stop and status events,
//! for the desktop app (the command-line tool uses it too).

use crate::server::{self, Host};
use crate::{discovery, Args};
use anyhow::{Context, Result};
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// What the host is doing, for a status display.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// Waiting for phones.
    Listening {
        name: String,
        port: u16,
        fingerprint: String,
    },
    /// A phone that isn't paired yet is asking to pair.
    Pairing { device: String },
    /// A phone is connected and the picture is streaming.
    Connected {
        device: String,
        width: u32,
        height: u32,
        extend: bool,
    },
    /// Something the person should know about the current session, e.g. that
    /// the second screen fell back to mirroring.
    Notice { message: String },
    /// Streaming statistics, every few seconds.
    Stats { fps: f64, kbps: f64 },
    /// The phone went away; `error` says why if it wasn't a clean disconnect.
    Disconnected {
        device: Option<String>,
        error: Option<String>,
    },
    /// Where a paired tablet can reach this PC from the internet
    /// (`ip:port`), whether the router opened the port, and a hint if not.
    Internet {
        addresses: Vec<String>,
        upnp: bool,
        note: String,
    },
    /// The host stopped listening.
    Stopped,
}

pub trait Observer: Send + Sync {
    fn event(&self, event: Event);
}

/// Logs events; used by the command-line tool.
pub struct LogObserver;

impl Observer for LogObserver {
    fn event(&self, _event: Event) {}
}

/// Shared between the service handle and the server threads.
/// What a connected tablet may do. Changes apply at once, also during a
/// session (the PC app's switches).
#[derive(Debug)]
pub struct Permissions {
    /// Touch, pen, mouse and keyboard from the tablet control the PC.
    pub control: AtomicBool,
    pub clipboard: AtomicBool,
    /// The tablet may send files to the PC.
    pub files: AtomicBool,
    /// The PC's sound may be sent to the tablet.
    pub sound: AtomicBool,
}

impl Permissions {
    pub fn from_args(args: &crate::Args) -> Self {
        Self {
            control: AtomicBool::new(!args.no_input),
            clipboard: AtomicBool::new(!args.no_clipboard),
            files: AtomicBool::new(!args.no_files),
            sound: AtomicBool::new(!args.no_sound),
        }
    }

    pub fn control(&self) -> bool {
        self.control.load(Ordering::Relaxed)
    }
    pub fn clipboard(&self) -> bool {
        self.clipboard.load(Ordering::Relaxed)
    }
    pub fn files(&self) -> bool {
        self.files.load(Ordering::Relaxed)
    }
    pub fn sound(&self) -> bool {
        self.sound.load(Ordering::Relaxed)
    }
}

pub(crate) struct Control {
    pub perms: Arc<Permissions>,
    pub stop: Arc<AtomicBool>,
    /// The connection being served, so `stop` can cut it off.
    pub active: Mutex<Option<TcpStream>>,
    pub observer: Arc<dyn Observer>,
    /// Files the PC app asked to send to the connected phone.
    pub outbox: Mutex<Vec<std::path::PathBuf>>,
    /// A phone is streaming, so files can be sent.
    pub streaming: AtomicBool,
    /// Held while a new phone pairs; there is only one pairing at a time.
    pub pairing: Mutex<()>,
    /// Connections from punched tunnels: our local end -> the tablet's
    /// internet address.
    pub tunnels: Mutex<std::collections::HashMap<SocketAddr, SocketAddr>>,
    /// The router forwards our port (UPnP), so internet peers may appear to
    /// come from the router's own address.
    pub upnp_mapped: AtomicBool,
}

impl Control {
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn emit(&self, event: Event) {
        self.observer.event(event);
    }
}

/// A running host. Dropping it stops the host.
pub struct Service {
    control: Arc<Control>,
    wake_addr: SocketAddr,
    thread: Option<JoinHandle<()>>,
    discovery: Option<JoinHandle<()>>,
    internet: Option<JoinHandle<()>>,
    tunnel: Option<androscreen_punch::PcPunch>,
    relay: Option<JoinHandle<()>>,
}

fn dual_stack_listener(port: u16) -> Result<TcpListener> {
    use socket2::{Domain, Socket, Type};
    let s = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    s.set_only_v6(false)?;
    #[cfg(not(windows))]
    s.set_reuse_address(true)?;
    s.bind(&std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
    s.listen(16)?;
    Ok(s.into())
}

impl Service {
    /// Starts listening in the background. Fails right away if the port
    /// can't be opened.
    pub fn start(args: Args, host: Host, observer: Arc<dyn Observer>) -> Result<Self> {
        let listener = if args.internet && args.bind == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
            // One socket for IPv4 and IPv6, so IPv6 tablets can reach us too.
            dual_stack_listener(args.port)
        } else {
            TcpListener::bind((args.bind, args.port)).map_err(Into::into)
        }
        .with_context(|| format!("listening on {}:{}", args.bind, args.port))?;
        let port = listener.local_addr()?.port();
        if args.extend && !args.keep_display {
            crate::extend::tidy();
        }
        let control = Arc::new(Control {
            perms: Arc::new(Permissions::from_args(&args)),
            stop: Arc::new(AtomicBool::new(false)),
            active: Mutex::new(None),
            observer,
            outbox: Mutex::new(Vec::new()),
            streaming: AtomicBool::new(false),
            pairing: Mutex::new(()),
            tunnels: Mutex::new(std::collections::HashMap::new()),
            upnp_mapped: AtomicBool::new(false),
        });
        let discovery = if !args.no_discovery && !args.bind.is_loopback() {
            discovery::spawn(
                host.identity.name.clone(),
                port,
                host.identity.fingerprint_hex(),
                control.clone(),
            )
        } else {
            None
        };
        let internet = (args.internet && !args.bind.is_loopback())
            .then(|| crate::internet::spawn(port, control.clone()))
            .flatten();
        // Hole punching for tablets behind routers that let nothing in.
        let relay = match (&args.relay, args.internet && !args.bind.is_loopback()) {
            (Some(url), true) if url.starts_with("https://") => crate::relay::spawn(
                url.clone(),
                SocketAddr::new(
                    if args.bind.is_unspecified() {
                        IpAddr::V4(Ipv4Addr::LOCALHOST)
                    } else {
                        args.bind
                    },
                    port,
                ),
                control.clone(),
                host.paired.clone(),
            ),
            _ => None,
        };
        let tunnel = (args.internet && !args.bind.is_loopback())
            .then(|| {
                crate::tunnel::spawn(
                    SocketAddr::new(
                        if args.bind.is_unspecified() {
                            IpAddr::V4(Ipv4Addr::LOCALHOST)
                        } else {
                            args.bind
                        },
                        port,
                    ),
                    control.clone(),
                    host.paired.clone(),
                )
            })
            .flatten();
        log::info!(
            "\"{}\" waiting for a phone on {}:{port} (certificate {})",
            host.identity.name,
            args.bind,
            &host.identity.fingerprint_hex()[..16]
        );
        control.emit(Event::Listening {
            name: host.identity.name.clone(),
            port,
            fingerprint: host.identity.fingerprint_hex(),
        });
        let wake_ip = if args.bind.is_unspecified() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            args.bind
        };
        let thread = {
            let control = control.clone();
            std::thread::Builder::new()
                .name("server".into())
                .spawn(move || {
                    server::accept_loop(listener, &args, &host, &control);
                    control.emit(Event::Stopped);
                })?
        };
        Ok(Self {
            control,
            wake_addr: SocketAddr::new(wake_ip, port),
            thread: Some(thread),
            discovery,
            internet,
            tunnel,
            relay,
        })
    }

    /// Changes what the tablet may do, right away.
    pub fn set_permissions(&self, control: bool, clipboard: bool, files: bool, sound: bool) {
        let p = &self.control.perms;
        p.control.store(control, Ordering::Relaxed);
        p.clipboard.store(clipboard, Ordering::Relaxed);
        p.files.store(files, Ordering::Relaxed);
        p.sound.store(sound, Ordering::Relaxed);
        log::info!(
            "tablet may now: control {control}, clipboard {clipboard}, files {files}, sound {sound}"
        );
    }

    /// Queues files for the connected phone. Fails if no phone is connected.
    pub fn send_files(&self, paths: Vec<std::path::PathBuf>) -> Result<()> {
        if !self.control.streaming.load(Ordering::SeqCst) {
            anyhow::bail!("No phone is connected.");
        }
        self.control.outbox.lock().unwrap().extend(paths);
        Ok(())
    }

    /// Ends the current session (if any) and stops listening.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Blocks until the service stops (for the command-line tool).
    pub fn wait(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    fn shutdown(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        self.control.stop.store(true, Ordering::SeqCst);
        self.tunnel.take();
        if let Some(s) = self.control.active.lock().unwrap().as_ref() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        // Wake the blocking accept().
        let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_secs(1));
        let _ = thread.join();
        if let Some(d) = self.discovery.take() {
            let _ = d.join();
        }
        // Closes the router port again.
        if let Some(i) = self.internet.take() {
            let _ = i.join();
        }
        if let Some(r) = self.relay.take() {
            let _ = r.join();
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approve::Approver;
    use crate::identity::{Identity, PairedDevices};
    use clap::Parser;
    use std::sync::mpsc;

    struct Collect(Mutex<mpsc::Sender<Event>>);
    impl Observer for Collect {
        fn event(&self, e: Event) {
            let _ = self.0.lock().unwrap().send(e);
        }
    }
    struct Never;
    impl Approver for Never {
        fn approve(&self, _: &str, _: &str, _: Duration, _: &AtomicBool) -> bool {
            false
        }
    }

    #[test]
    fn starts_and_stops_cleanly_even_with_a_client_connected() {
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "androscreen-svc-{}",
            androscreen_protocol::pairing::to_hex(&raw)
        ));
        let identity = Identity::load_or_create(&dir).unwrap();
        let host = Host {
            tls: crate::tls::server_config(&identity).unwrap(),
            identity,
            paired: Arc::new(PairedDevices::load(&dir).unwrap()),
            approver: Arc::new(Never),
        };
        let args = Args::parse_from([
            "androscreen",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--source",
            "test-pattern",
        ]);
        let (tx, rx) = mpsc::channel();
        let svc = Service::start(args, host, Arc::new(Collect(Mutex::new(tx)))).unwrap();
        let port = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::Listening { port, .. } => port,
            other => panic!("unexpected {other:?}"),
        };
        // A client that connects and then says nothing (stuck in the TLS handshake).
        let _idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let t = std::time::Instant::now();
        svc.stop();
        assert!(t.elapsed() < Duration::from_secs(5), "stop took too long");
        let rest: Vec<Event> = rx.try_iter().collect();
        assert_eq!(rest.last(), Some(&Event::Stopped));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The tablet sends a big burst (camera video) while the PC reads in
    /// small pieces: the PC must not take more TLS records than it has
    /// read out ("received plaintext buffer full" ended sessions).
    #[test]
    fn tls_reader_survives_a_burst() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("androscreen-burst-{}", std::process::id()));
        let identity = Identity::load_or_create(&dir).unwrap();
        let config = crate::tls::server_config(&identity).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        const TOTAL: usize = 2 << 20;
        let pc = std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let guard = crate::tls::Guard::new(&sock, stop, Some(Duration::from_secs(10))).unwrap();
            let (conn, sock) = crate::tls::accept(config, sock, &guard).unwrap();
            let (mut reader, _writer) = crate::tls::split(conn, sock, guard).unwrap();
            // Let the burst pile up in the socket first.
            std::thread::sleep(Duration::from_millis(300));
            let mut got = 0usize;
            let mut sum = 0u64;
            let mut buf = [0u8; 100];
            while got < TOTAL {
                let n = reader.read(&mut buf).unwrap();
                assert!(n > 0, "ended early at {got}");
                sum += buf[..n].iter().map(|&b| b as u64).sum::<u64>();
                got += n;
            }
            sum
        });
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
            .with_no_client_auth();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(Arc::new(config), "androscreen".try_into().unwrap())
                .unwrap();
        let mut tls = rustls::StreamOwned::new(conn, sock);
        let data: Vec<u8> = (0..TOTAL).map(|i| (i * 7 % 251) as u8).collect();
        let want: u64 = data.iter().map(|&b| b as u64).sum();
        // Big records (keyframes) followed by small ones, like camera video.
        let mut at = 0;
        let mut i = 0;
        while at < TOTAL {
            let n = if i % 6 == 0 { 16 * 1024 } else { 700 }.min(TOTAL - at);
            tls.write_all(&data[at..at + n]).unwrap();
            at += n;
            i += 1;
        }
        tls.flush().unwrap();
        assert_eq!(pc.join().unwrap(), want);
    }

    /// Accepts any certificate: the test only checks that the host answers.
    #[derive(Debug)]
    struct AnyCert(Arc<rustls::crypto::CryptoProvider>);
    impl rustls::client::danger::ServerCertVerifier for AnyCert {
        fn verify_server_cert(
            &self,
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &[rustls::pki_types::CertificateDer<'_>],
            _: &rustls::pki_types::ServerName<'_>,
            _: &[u8],
            _: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    #[test]
    fn a_stalled_stranger_does_not_block_others() {
        use androscreen_protocol::{read_message, write_message, Hello, Message, PROTOCOL_VERSION};
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "androscreen-par-{}",
            androscreen_protocol::pairing::to_hex(&raw)
        ));
        let identity = Identity::load_or_create(&dir).unwrap();
        let host = Host {
            tls: crate::tls::server_config(&identity).unwrap(),
            identity,
            paired: Arc::new(PairedDevices::load(&dir).unwrap()),
            approver: Arc::new(Never),
        };
        let args = Args::parse_from([
            "androscreen",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--source",
            "test-pattern",
        ]);
        let (tx, rx) = mpsc::channel();
        let svc = Service::start(args, host, Arc::new(Collect(Mutex::new(tx)))).unwrap();
        let port = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::Listening { port, .. } => port,
            other => panic!("unexpected {other:?}"),
        };
        // Connects and says nothing; before, everyone else waited for its
        // 10-second handshake timeout.
        let _stalled = TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
            .with_no_client_auth();
        let started = std::time::Instant::now();
        let sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn =
            rustls::ClientConnection::new(Arc::new(config), "androscreen".try_into().unwrap())
                .unwrap();
        let mut tls = rustls::StreamOwned::new(conn, sock);
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: "Tab".into(),
            screen_width: 100,
            screen_height: 100,
            density_dpi: 160,
            token: None,
            pair: true,
            max_bitrate_kbps: None,
            max_fps: None,
            device_key: None,
        };
        write_message(&mut tls, &Message::Hello(hello)).unwrap();
        std::io::Write::flush(&mut tls).unwrap();
        match read_message(&mut tls).unwrap() {
            Some(Message::PairCommit(_)) => {}
            other => panic!("expected pairing to start, got {other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(tls);
        svc.stop();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
