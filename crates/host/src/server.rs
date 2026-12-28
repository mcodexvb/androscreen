//! Accepts one phone at a time and streams video to it.

use crate::approve::Approver;
use crate::capture;
use crate::convert::{bgra_to_yuv, fit_size};
use crate::encoder::H264Encoder;
use crate::extend::VirtualMonitor;
use crate::identity::{Identity, PairedDevices};
use crate::input;
use crate::service::{Control, Event, LogObserver, Service};
use crate::{share, tls, Args};
use androscreen_protocol::h264::split_parameter_sets;
use androscreen_protocol::{
    pairing, read_message, read_message_max, write_message, Hello, Message, PairResult,
    StreamConfig, VideoPacket, PROTOCOL_VERSION, PURPOSE_FILES,
};
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Re-send the last picture at least this often, so the phone can tell a
/// still screen from a dead connection.
const IDLE_REFRESH: Duration = Duration::from_secs(1);
/// How often the app in front is checked.
const APP_CHECK: Duration = Duration::from_millis(500);

/// Kernel send buffer per connection; see `serve`.
const SEND_BUFFER: usize = 160 * 1024;

/// File bytes sent per frame interval (about 15 MB/s at 30 fps).
const FILE_BUDGET: usize = 512 * 1024;

/// Long-lived state shared by all sessions.
pub struct Host {
    pub identity: Identity,
    pub paired: Arc<PairedDevices>,
    pub tls: Arc<rustls::ServerConfig>,
    pub approver: Arc<dyn Approver>,
}

/// Runs the host in the foreground until the process is stopped.
pub fn run(args: &Args, host: Host) -> Result<()> {
    Service::start(args.clone(), host, Arc::new(LogObserver))?.wait();
    Ok(())
}

/// Connections handled at once: the streaming session, a tablet waiting for
/// it to end, and phones logging in or pairing. More are closed right away.
const MAX_CONNECTIONS: usize = 16;
/// Connections at once from one local address, so a stranger opening many
/// connections can't crowd out the paired tablet.
/// Four: the screen, a file link, and one of each still closing.
const MAX_PER_ADDRESS: usize = 4;
/// Per internet address: two, so a reachability check that hasn't closed
/// yet doesn't lock out the real connection right behind it.
const MAX_PER_INTERNET_ADDRESS: usize = 2;
/// With internet access on: at most this many of the slots go to peers
/// outside the local network, one per address, so a botnet can't take them
/// all and the tablet at home can always get in.
const MAX_NON_LOCAL: usize = 8;
/// Largest message accepted before the phone has proved who it is.
const PRE_AUTH_MAX: usize = 64 * 1024;

/// Accepts phones. Each connection gets its own thread for the TLS
/// handshake, login and pairing, so someone who connects and stalls (or
/// keeps a pairing prompt open) can't keep a paired tablet out. Streaming
/// itself is one session at a time; a second logged-in phone waits its turn.
pub(crate) fn accept_loop(listener: TcpListener, args: &Args, host: &Host, ctl: &Control) {
    let per_address: Mutex<HashMap<IpAddr, usize>> = Mutex::new(HashMap::new());
    let session = Mutex::new(());
    std::thread::scope(|scope| {
        for conn in listener.incoming() {
            if ctl.stopping() {
                break;
            }
            let stream = match conn {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("accept failed: {e}");
                    continue;
                }
            };
            let Ok(peer) = stream.peer_addr() else {
                continue;
            };
            // A tablet coming through a punched tunnel arrives from this PC
            // (see tunnel.rs); it counts as the internet address behind it.
            let via = peer;
            let (peer, tunneled) = through_tunnel(peer, &ctl.tunnels.lock().unwrap());
            let tunneled = tunneled.then_some(peer);
            {
                let gateways = if args.internet {
                    crate::internet::gateways()
                } else {
                    Vec::new()
                };
                let is_local = |ip: IpAddr| {
                    let ip = ip.to_canonical();
                    !(tunneled.is_some() && ip == peer.ip())
                        && crate::internet::is_local(ip)
                        && !gateways.contains(&ip)
                };
                if !admit(&mut per_address.lock().unwrap(), peer.ip(), is_local) {
                    log::warn!("too many connections; closing the one from {peer}");
                    ctl.tunnels.lock().unwrap().remove(&via);
                    continue;
                }
            }
            // The router's own address counts as the internet only while it
            // forwards our port (UPnP): then internet peers can show up from
            // it. A phone hosting the PC's hotspot is the PC's router too, and
            // must be able to pair.
            let local = tunneled.is_none()
                && crate::internet::is_local_peer(
                    peer.ip(),
                    args.internet && ctl.upnp_mapped.load(Ordering::SeqCst),
                );
            if tunneled.is_some() {
                log::info!("connection from {peer} (through a tunnel)");
            } else {
                log::info!("connection from {peer}");
            }
            let (per_address, session) = (&per_address, &session);
            let spawned = std::thread::Builder::new()
                .name("connection".into())
                .spawn_scoped(scope, move || {
                    handle(stream, peer, local, args, host, ctl, session);
                    ctl.tunnels.lock().unwrap().remove(&via);
                    let mut counts = per_address.lock().unwrap();
                    if let Some(n) = counts.get_mut(&peer.ip()) {
                        *n -= 1;
                        if *n == 0 {
                            counts.remove(&peer.ip());
                        }
                    }
                });
            if let Err(e) = spawned {
                log::warn!("could not start a connection thread: {e}");
                let mut counts = per_address.lock().unwrap();
                if let Some(n) = counts.get_mut(&peer.ip()) {
                    *n -= 1;
                }
            }
        }
        // Leaving the scope waits for every connection thread; they notice
        // the stop within a quarter second (see tls::Guard).
    });
    log::info!("host stopped");
}

/// The address a connection really comes from: a connection from one of our
/// tunnel bridges (see tunnel.rs) stands for the tablet's internet address.
/// The flag says it came through a tunnel, so it never counts as local.
fn through_tunnel(
    peer: std::net::SocketAddr,
    tunnels: &HashMap<std::net::SocketAddr, std::net::SocketAddr>,
) -> (std::net::SocketAddr, bool) {
    match tunnels.get(&peer) {
        Some(real) => (*real, true),
        None => (peer, false),
    }
}

/// The stream's largest side: the user's limit, and half the screen while
/// the network is slow.
fn stream_max_size(source: (u32, u32), max_size: u32, half: bool) -> u32 {
    if !half {
        return max_size;
    }
    let half_side = source.0.max(source.1) / 2;
    if max_size > 0 {
        max_size.min(half_side)
    } else {
        half_side
    }
}

/// When to switch to a half-size picture and back, with some patience so
/// a short dip doesn't flip the size (each switch costs a keyframe).
struct SizePolicy {
    since: Option<Instant>,
}

impl SizePolicy {
    /// Below this the full-size picture turns to mush and lags.
    const LOW_KBPS: u32 = 1200;
    /// Back to full size once the half-size stream has this much room.
    const HIGH_KBPS: u32 = 3500;

    fn update(&mut self, kbps: u32, half: bool, now: Instant) -> bool {
        let (crossing, hold) = if half {
            (kbps >= Self::HIGH_KBPS, Duration::from_secs(10))
        } else {
            (kbps <= Self::LOW_KBPS, Duration::from_secs(3))
        };
        if !crossing {
            self.since = None;
            return half;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) >= hold {
            self.since = None;
            !half
        } else {
            half
        }
    }
}

/// Takes a connection slot for `ip` if the limits allow it.
fn admit(
    counts: &mut HashMap<IpAddr, usize>,
    ip: IpAddr,
    is_local: impl Fn(IpAddr) -> bool,
) -> bool {
    let total: usize = counts.values().sum();
    let non_local: usize = counts
        .iter()
        .filter(|(ip, _)| !is_local(**ip))
        .map(|(_, n)| n)
        .sum();
    let mine = counts.get(&ip).copied().unwrap_or(0);
    let ok = if is_local(ip) {
        total < MAX_CONNECTIONS && mine < MAX_PER_ADDRESS
    } else {
        non_local < MAX_NON_LOCAL && mine < MAX_PER_INTERNET_ADDRESS
    };
    if ok {
        *counts.entry(ip).or_insert(0) += 1;
    }
    ok
}

fn handle(
    stream: TcpStream,
    peer: std::net::SocketAddr,
    local: bool,
    args: &Args,
    host: &Host,
    ctl: &Control,
    session: &Mutex<()>,
) {
    let mut device = None;
    let result = serve(stream, local, args, host, ctl, session, &mut device);
    let error = match result {
        Ok(()) => {
            log::info!("phone {peer} disconnected");
            None
        }
        Err(e) if ctl.stopping() => {
            log::debug!("session ended by stop: {e:#}");
            None
        }
        Err(e) => {
            log::error!("connection from {peer} ended: {e:#}");
            Some(format!("{e:#}"))
        }
    };
    // A failed login or pairing while another tablet is streaming must not
    // make the app think that tablet went away.
    if device.is_some() || !ctl.streaming.load(Ordering::SeqCst) {
        ctl.emit(Event::Disconnected { device, error });
    }
}

/// Clears `Control::active` when the streaming session ends.
struct ActiveSession<'a>(&'a Control);

impl Drop for ActiveSession<'_> {
    fn drop(&mut self) {
        *self.0.active.lock().unwrap() = None;
    }
}

/// Events from the reader thread to the streaming loop.
enum Incoming {
    Ping(u64),
    /// The PC's sound for the tablet; the counter is how many are queued.
    Audio(Message, Arc<std::sync::atomic::AtomicUsize>),
    KeyframeRequest,
    Pause(bool),
    /// The tablet turned: its screen is now this size.
    ScreenSize(u32, u32),
    Screenshot,
    SelectDisplay(usize),
    /// Tell the phone something (a file arrived, a screenshot was saved).
    Notice(String),
    /// The tablet's user tapped Unlock.
    UnlockRequest,
    /// The tablet's signature over the unlock challenge.
    UnlockProof(Vec<u8>),
    /// From the unlock service.
    #[cfg_attr(not(windows), allow(dead_code))]
    Unlock(crate::unlock::Event),
}

fn serve(
    stream: TcpStream,
    local: bool,
    args: &Args,
    host: &Host,
    ctl: &Control,
    session: &Mutex<()>,
    device_out: &mut Option<String>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    // Tablets reaching the PC from the internet (`local` false) may only log
    // in, never pair.
    // A small send buffer: when the network is slow, sending blocks within
    // a fraction of a second instead of seconds of video piling up, and the
    // adaptive quality (adapt.rs) sees it and backs off.
    if let Err(e) = socket2::SockRef::from(&stream).set_send_buffer_size(SEND_BUFFER) {
        log::debug!("could not size the send buffer: {e}");
    }
    let guard = tls::Guard::new(&stream, ctl.stop.clone(), Some(Duration::from_secs(10)))?;
    let sock = stream.try_clone()?;
    let (conn, tls_sock) = tls::accept(host.tls.clone(), stream, &guard)?;
    let (tls_reader, tls_writer) = tls::split(conn, tls_sock, guard.clone())?;
    let mut reader = BufReader::new(tls_reader);
    let mut writer = BufWriter::new(tls_writer);

    let hello = match read_message_max(&mut reader, PRE_AUTH_MAX)? {
        Some(Message::Hello(mut h)) => {
            // Shown in the pairing dialog and stored in paired.json.
            h.device_name = crate::identity::clean_device_name(&h.device_name);
            h
        }
        Some(other) => bail!("expected Hello, got {other:?}"),
        None => return Ok(()),
    };
    if let Err(e) = check_hello(&hello) {
        send_error(&mut writer, &format!("{e:#}"));
        return Err(e);
    }
    if hello.purpose.as_deref() == Some(PURPOSE_FILES) {
        return serve_files(&hello, &mut reader, writer, &sock, &guard, host, ctl, local);
    }
    guard.set_timeout(Some(PAIRING_TIMEOUT));
    let password = args.pair_password.as_deref().filter(|p| !p.is_empty());
    let device = authorize(&hello, &mut reader, &mut writer, host, ctl, password, local)?;
    guard.set_timeout(None);
    // One streaming session at a time: wait for the current one to end.
    let _session = session.lock().unwrap_or_else(|p| p.into_inner());
    if ctl.stopping() {
        return Ok(());
    }
    *ctl.active.lock().unwrap() = sock.try_clone().ok();
    let _active = ActiveSession(ctl);
    *device_out = Some(device.clone());
    log::info!(
        "device: {device} ({}x{} @ {} dpi)",
        hello.screen_width,
        hello.screen_height,
        hello.density_dpi
    );
    guard.set_timeout(None);

    // In extend mode the virtual monitor lives as long as this session.
    let virtual_monitor = if args.extend && args.source == crate::SourceKind::Screen {
        let (w, h) = (hello.screen_width & !1, hello.screen_height & !1);
        log::info!("extend mode: creating a {w}x{h} monitor for the phone");
        match VirtualMonitor::create(w, h, args.keep_display) {
            Ok(v) => Some(v),
            Err(e) => {
                // Better a mirrored screen than none at all.
                log::error!("second screen unavailable, mirroring instead: {e:#}");
                ctl.emit(Event::Notice {
                    message: format!(
                        "Second screen unavailable, so the tablet mirrors your main screen. {e:#}"
                    ),
                });
                None
            }
        }
    } else {
        None
    };
    // The phone may ask for less data than the PC's setting allows.
    let mut eff = args.clone();
    if let Some(b) = hello.max_bitrate_kbps.filter(|b| *b >= 300) {
        eff.bitrate_kbps = eff.bitrate_kbps.min(b);
    }
    if let Some(f) = hello.max_fps.filter(|f| *f >= 5) {
        eff.fps = eff.fps.min(f);
    }
    let args = &eff;
    let mut source = match capture::open(args, virtual_monitor.as_ref().map(|v| v.device_name())) {
        Ok(s) => s,
        Err(e) => {
            send_error(
                &mut writer,
                &format!("The PC could not capture the screen: {e:#}"),
            );
            return Err(e);
        }
    };
    let (width, height) = fit_size(
        source.size(),
        (hello.screen_width, hello.screen_height),
        args.max_size,
    );
    log::info!(
        "streaming {}x{} -> {width}x{height} at up to {} fps, {} kbit/s",
        source.size().0,
        source.size().1,
        args.fps,
        args.bitrate_kbps
    );

    write_message(
        &mut writer,
        &Message::StreamConfig(StreamConfig {
            protocol_version: PROTOCOL_VERSION,
            codec: "h264".into(),
            width,
            height,
        }),
    )?;
    writer.flush()?;
    ctl.emit(Event::Connected {
        device: device.clone(),
        width,
        height,
        extend: virtual_monitor.is_some(),
    });

    let mut encoder = make_encoder(
        args,
        source.as_ref(),
        (width, height),
        args.fps,
        args.bitrate_kbps,
        true,
    )?;
    log::info!("video encoder: {}", encoder.describe());
    let (tx, rx) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let touch_area: input::SharedRect = Arc::new(std::sync::Mutex::new(source.desktop_rect()));
    // Both run always; `ctl.perms` decides, live, what gets through.
    let touches = input::spawn(touch_area.clone(), true);
    let clipboard: share::SharedClipboard = Some(Arc::new(share::ClipboardSync::new()));
    let notices = tx.clone();
    let unlock_sink: UnlockSink = Arc::new(Mutex::new(None));
    let reader_thread = {
        let closed = closed.clone();
        let clipboard = clipboard.clone();
        let perms = ctl.perms.clone();
        let download_dir = ctl.download_dir.clone();
        let unlock_sink = unlock_sink.clone();
        std::thread::spawn(move || {
            read_loop(
                reader,
                tx,
                touches,
                clipboard,
                perms,
                unlock_sink,
                download_dir,
            );
            closed.store(true, Ordering::SeqCst);
        })
    };
    *ctl.streaming_device.lock().unwrap() = device.clone();
    ctl.streaming.store(true, Ordering::SeqCst);
    // So the tablet can wake this PC later (Wake-on-LAN).
    // And where the relay is, for when it can't reach this PC otherwise.
    let macs = crate::wake::macs();
    let relay = if args.internet {
        args.relay.clone().unwrap_or_default()
    } else {
        String::new()
    };
    if !macs.is_empty() || !relay.is_empty() {
        write_message(
            &mut writer,
            &Message::WakeInfo(androscreen_protocol::WakeInfo { macs, relay }),
        )?;
    }
    let can_switch = virtual_monitor.is_none() && args.source == crate::SourceKind::Screen;
    if can_switch {
        if let Ok(names) = capture::list_displays() {
            if names.len() > 1 {
                write_message(
                    &mut writer,
                    &Message::Displays(androscreen_protocol::Displays {
                        names,
                        current: args.display as u32,
                    }),
                )?;
                writer.flush()?;
            }
        }
    }
    // The key this tablet proves itself with; it also signs unlocks.
    let device_key = hello
        .token
        .as_deref()
        .and_then(|t| host.paired.find(t))
        .and_then(|d| d.device_key)
        .or_else(|| hello.device_key.clone())
        .filter(|k| !k.is_empty());
    let mut extras = Extras {
        can_switch,
        display: args.display,
        notices,
        clipboard,
        files: share::FileSender::default(),
        // Through a tunnel there is only this one connection.
        file_link: hello.file_link && local,
        link_asked: None,
        device_key,
        unlock_sink,
        monitor: virtual_monitor
            .as_ref()
            .map(|v| v.device_name().to_string()),
    };

    let result = stream_loop(
        &mut source,
        &mut encoder,
        &mut writer,
        &rx,
        &closed,
        args,
        (hello.screen_width, hello.screen_height),
        &touch_area,
        ctl,
        &mut extras,
    );
    ctl.streaming.store(false, Ordering::SeqCst);
    extras.files.abandon(&ctl.transfers);
    for (transfer, _) in ctl.outbox.lock().unwrap().drain(..) {
        ctl.transfers.failed(transfer, "The connection ended.");
    }
    // Tell the phone why the session ends, so it can say so instead of a
    // bare "disconnected".
    let reason = match &result {
        Err(e) => Some(format!("{e:#}")),
        Ok(()) if ctl.stopping() => Some("Sharing was stopped on the PC.".to_string()),
        Ok(()) => None,
    };
    if let Some(reason) = reason {
        send_error(&mut writer, &reason);
    }
    if let Ok(mut w) = writer.into_inner() {
        w.close();
    }
    let _ = sock.shutdown(std::net::Shutdown::Both);
    let _ = reader_thread.join();
    // Stop capturing before the virtual monitor goes away.
    drop(source);
    drop(virtual_monitor);
    result
}

/// A connection that carries only files (see filelink.rs). It runs next to
/// the screen session and doesn't wait for it.
#[allow(clippy::too_many_arguments)]
fn serve_files(
    hello: &Hello,
    reader: &mut BufReader<tls::TlsReader>,
    mut writer: BufWriter<tls::TlsWriter>,
    sock: &TcpStream,
    guard: &tls::Guard,
    host: &Host,
    ctl: &Control,
    local: bool,
) -> Result<()> {
    // Only for paired phones: never let this path start a pairing.
    let token = hello.token.as_deref().unwrap_or_default();
    if hello.pair || host.paired.find(token).is_none() {
        send_error(
            &mut writer,
            "This PC doesn't know this device. Connect to it once to pair, then send files.",
        );
        // Not an error for the PC's window: nothing was going on there.
        log::warn!("refused a file link from an unpaired device");
        return Ok(());
    }
    let result = authorize(hello, reader, &mut writer, host, ctl, None, local).and_then(|device| {
        let writer = writer
            .into_inner()
            .map_err(|e| anyhow::anyhow!("{}", e.error()))?;
        crate::filelink::serve(
            reader,
            writer,
            sock,
            guard,
            ctl,
            &device,
            token,
            &host.identity.name,
        )
    });
    // A phone that walks out of range is no news for the PC's window
    // either; files that didn't make it say so in the transfer list.
    if let Err(e) = result {
        log::info!("file link ended: {e:#}");
    }
    Ok(())
}

/// How long each side has to answer during pairing.
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);

/// Lets a paired phone in, or runs pairing (see `androscreen_protocol::pairing`).
/// Returns the device name.
fn authorize<R: Read, W: Write>(
    hello: &Hello,
    reader: &mut R,
    writer: &mut W,
    host: &Host,
    ctl: &Control,
    password: Option<&str>,
    local: bool,
) -> Result<String> {
    if let Some(device) = hello.token.as_deref().and_then(|t| host.paired.find(t)) {
        if !hello.pair {
            if let Some(key) = &device.device_key {
                prove_device(key, reader, writer, host)?;
            } else if !local {
                send_error(
                    writer,
                    "Pair this tablet again on the same network before connecting over the internet.",
                );
                bail!(
                    "\"{}\" has no device key; refused over the internet",
                    device.name
                );
            } else {
                log::info!(
                    "\"{}\" was paired by an older app without a device key; pair it again for \
                     stronger protection",
                    device.name
                );
            }
            if let Some(token) = hello.token.as_deref() {
                host.paired.mark_used(token);
            }
            return Ok(device.name);
        }
    }
    if !local {
        send_error(
            writer,
            "New tablets can only pair on the same network as this PC.",
        );
        bail!("pairing refused: the tablet is not on the local network");
    }
    // One pairing at a time. Paired tablets never wait for this, so a
    // stranger keeping a pairing open can only block other new pairings.
    let _pairing = match ctl.pairing.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            send_error(
                writer,
                "Another device is pairing with this PC right now. Try again in a minute.",
            );
            bail!("pairing refused: another pairing is in progress");
        }
    };
    let device_key = hello.device_key.as_deref().filter(|k| !k.is_empty());
    if device_key.is_some_and(|k| crate::identity::p256_point(k).is_none()) {
        send_error(writer, "The tablet sent an unusable device key.");
        bail!("pairing: invalid device key");
    }
    log::info!(
        "\"{}\" is not paired yet; starting pairing",
        hello.device_name
    );
    if password.is_some() && password_locked() {
        send_error(
            writer,
            "Too many wrong passwords. Try again in a few minutes.",
        );
        bail!("pairing refused: too many wrong passwords recently");
    }
    if password.is_none() {
        // With a password, the PC is asked only once the phone has proved it.
        ctl.emit(Event::Pairing {
            device: hello.device_name.clone(),
        });
    }

    let mut host_nonce = [0u8; 32];
    getrandom::fill(&mut host_nonce).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    let commitment = pairing::commitment(&host_nonce);
    write_message(
        writer,
        &if password.is_some() {
            Message::PairCommitPassword(commitment)
        } else {
            Message::PairCommit(commitment)
        },
    )?;
    writer.flush()?;
    let phone_nonce = match read_message_max(reader, PRE_AUTH_MAX)? {
        Some(Message::PairNonce(n)) => n,
        other => bail!("pairing: expected the phone's nonce, got {other:?}"),
    };
    write_message(writer, &Message::PairReveal(host_nonce))?;
    writer.flush()?;
    let code = pairing::format_code(pairing::code(
        &host.identity.fingerprint,
        &host_nonce,
        &phone_nonce,
    ));

    // Ask at the PC while the phone's user confirms on their side; with a
    // password, only after the phone has proved it knows it, so strangers
    // can't make the PC pop up prompts.
    let cancel = Arc::new(AtomicBool::new(false));
    let ask_pc = || {
        let (tx, rx) = mpsc::channel();
        let (approver, name, code, cancel) = (
            host.approver.clone(),
            hello.device_name.clone(),
            code.clone(),
            cancel.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(approver.approve(&name, &code, PAIRING_TIMEOUT, &cancel));
        });
        rx
    };
    let mut host_answer = password.is_none().then(ask_pc);
    let reject = |writer: &mut W| -> Result<()> {
        write_message(
            writer,
            &Message::PairResult(PairResult {
                accepted: false,
                token: None,
                host_name: host.identity.name.clone(),
            }),
        )?;
        Ok(writer.flush()?)
    };
    let (phone_ok, proof) = match read_message_max(reader, PRE_AUTH_MAX) {
        Ok(Some(Message::PairConfirm(ok))) => (ok, None),
        Ok(Some(Message::PairConfirmPassword(p))) => (true, Some(p)),
        other => {
            cancel.store(true, Ordering::SeqCst);
            bail!("pairing: phone went away ({other:?})");
        }
    };
    if !phone_ok {
        cancel.store(true, Ordering::SeqCst);
        reject(writer)?;
        bail!("pairing declined on the phone");
    }
    if let Some(password) = password {
        let fp = &host.identity.fingerprint;
        let expected = pairing::password_proof(
            &pairing::password_key(password, fp),
            fp,
            &host_nonce,
            &phone_nonce,
        );
        if !proof.is_some_and(|p| pairing::same(&p, &expected)) {
            record_wrong_password();
            send_error(
                writer,
                "Wrong PC password. It is set in AndroScreen on the PC, under Connection.",
            );
            bail!("pairing refused: wrong or missing password");
        }
        ctl.emit(Event::Pairing {
            device: hello.device_name.clone(),
        });
        host_answer = Some(ask_pc());
    }
    let pc_ok = host_answer
        .take()
        .is_some_and(|rx| rx.recv().unwrap_or(false));
    if !pc_ok {
        reject(writer)?;
        bail!("pairing declined on the PC");
    }
    let token = host.paired.add(&hello.device_name, device_key)?;
    write_message(
        writer,
        &Message::PairResult(PairResult {
            accepted: true,
            token: Some(token),
            host_name: host.identity.name.clone(),
        }),
    )?;
    writer.flush()?;
    log::info!("paired with \"{}\"", hello.device_name);
    Ok(hello.device_name.clone())
}

/// A paired phone proves it still holds the key that lives in its secure
/// hardware. A token copied off the phone (backup, root, another app) is
/// useless without it.
fn prove_device<R: Read, W: Write>(
    key: &str,
    reader: &mut R,
    writer: &mut W,
    host: &Host,
) -> Result<()> {
    let mut challenge = [0u8; 32];
    getrandom::fill(&mut challenge).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    write_message(writer, &Message::AuthChallenge(challenge))?;
    writer.flush()?;
    let signature = match read_message_max(reader, PRE_AUTH_MAX)? {
        Some(Message::AuthProof(s)) => s,
        other => bail!("expected the tablet's device proof, got {other:?}"),
    };
    let message = pairing::device_auth_message(&host.identity.fingerprint, &challenge);
    if !crate::identity::verify_device_signature(key, &message, &signature) {
        send_error(
            writer,
            "This tablet could not prove it is the one that paired. Remove it on the PC and pair again.",
        );
        bail!("device key check failed");
    }
    Ok(())
}

/// Wrong pairing passwords in the last `PASSWORD_WINDOW`. After
/// `MAX_WRONG_PASSWORDS`, pairing is refused until the oldest ages out, so
/// a password can't be guessed by trying many.
static WRONG_PASSWORDS: std::sync::Mutex<Vec<Instant>> = std::sync::Mutex::new(Vec::new());
const MAX_WRONG_PASSWORDS: usize = 5;
const PASSWORD_WINDOW: Duration = Duration::from_secs(10 * 60);

fn password_locked() -> bool {
    let mut w = WRONG_PASSWORDS.lock().unwrap();
    w.retain(|t| t.elapsed() < PASSWORD_WINDOW);
    w.len() >= MAX_WRONG_PASSWORDS
}

fn record_wrong_password() {
    WRONG_PASSWORDS.lock().unwrap().push(Instant::now());
}

/// Best effort: tells the phone why the PC is ending the session.
fn send_error<W: Write>(writer: &mut W, reason: &str) {
    if write_message(writer, &Message::Error(reason.to_string())).is_ok() {
        let _ = writer.flush();
    }
}

fn check_hello(h: &Hello) -> Result<()> {
    if h.protocol_version != PROTOCOL_VERSION {
        bail!(
            "phone app speaks protocol v{}, this host speaks v{}; update both to the same release",
            h.protocol_version,
            PROTOCOL_VERSION
        );
    }
    Ok(())
}

/// What the stream loop needs besides the video: notices to pass on, the
/// clipboard, and files on their way to the phone.
struct Extras {
    /// Mirror mode: the phone may switch monitors.
    can_switch: bool,
    display: usize,
    notices: mpsc::Sender<Incoming>,
    clipboard: share::SharedClipboard,
    files: share::FileSender,
    /// The phone can open a file link when asked.
    file_link: bool,
    /// When it was last asked.
    link_asked: Option<Instant>,
    #[cfg_attr(not(windows), allow(dead_code))]
    device_key: Option<String>,
    unlock_sink: UnlockSink,
    /// Extend mode: the virtual monitor, which turns with the tablet.
    #[cfg_attr(not(windows), allow(dead_code))]
    monitor: Option<String>,
}

fn read_loop(
    mut reader: BufReader<tls::TlsReader>,
    tx: mpsc::Sender<Incoming>,
    touches: mpsc::Sender<input::InputEvent>,
    clipboard: share::SharedClipboard,
    perms: Arc<crate::service::Permissions>,
    unlock_sink: UnlockSink,
    download_dir: std::path::PathBuf,
) {
    let mut files = share::FileReceiver::new(download_dir);
    // Started on first use; the tablet only sends camera or microphone data
    // after its user turned them on there.
    let mut media: Option<crate::media::Media> = None;
    let media_notices = tx.clone();
    let mut media = move |ev: crate::media::MediaEvent| {
        media
            .get_or_insert_with(|| {
                let n = std::sync::Mutex::new(media_notices.clone());
                crate::media::Media::spawn(move |t| {
                    if let Ok(n) = n.lock() {
                        let _ = n.send(Incoming::Notice(t));
                    }
                })
            })
            .send(ev)
    };
    // The PC's monitors blanked, while the tablet wants it.
    let mut privacy: Option<crate::privacy::Privacy> = None;
    // The PC's sound, while the tablet wants it.
    let mut pc_audio: Option<crate::pcaudio::PcAudio> = None;
    // The PC's speakers, muted while its sound plays only on the tablet.
    #[cfg(windows)]
    let mut muted: Option<crate::pcaudio::speakers::MutedSpeakers> = None;
    let audio_tx = std::sync::Mutex::new(tx.clone());
    let audio_tx = Arc::new(audio_tx);
    let mut skipped = 0u32;
    loop {
        let msg = match read_message(&mut reader) {
            Ok(Some(m)) => m,
            Ok(None) => {
                log::info!("the tablet closed the connection");
                return;
            }
            // A message that didn't make sense: skip it, the rest of the
            // stream is fine (a newer or buggy tablet app shouldn't end
            // the session).
            Err(e) if androscreen_protocol::Malformed::of(&e).is_some() => {
                skipped += 1;
                if skipped <= 20 {
                    log::warn!("ignoring a message from the tablet: {e}");
                }
                continue;
            }
            Err(e) => {
                log::warn!("reading from the tablet failed: {e}");
                return;
            }
        };
        // Turning control off on the PC ends privacy mode too: a view-only
        // tablet must not keep the PC's own screen black.
        if privacy.is_some() && !perms.control() {
            privacy = None;
            log::info!("privacy mode off: the tablet may no longer control this PC");
        }
        // On the lock screen, pointer and keys go to the unlock helper.
        if matches!(
            msg,
            Message::Touch(_)
                | Message::Mouse(_)
                | Message::Text(_)
                | Message::Key(_)
                | Message::KeyCombo(_)
        ) {
            if let Some(send) = unlock_sink.lock().unwrap().as_ref() {
                if perms.control() {
                    if let Ok((t, p)) = msg.type_and_payload() {
                        send(t, &p);
                    }
                }
                continue;
            }
        }
        let event = match msg {
            Message::Ping(t) => Incoming::Ping(t),
            Message::UnlockRequest => Incoming::UnlockRequest,
            Message::UnlockProof(sig) => Incoming::UnlockProof(sig),
            Message::RequestKeyframe => Incoming::KeyframeRequest,
            Message::VideoPause(p) => Incoming::Pause(p),
            Message::ScreenSize(w, h) if (100..=8192).contains(&w) && (100..=8192).contains(&h) => {
                Incoming::ScreenSize(w, h)
            }
            Message::Touch(t) => {
                if !perms.control() {
                    continue;
                }
                if touches.send(input::InputEvent::Touch(t)).is_err() {
                    return;
                }
                continue;
            }
            Message::Mouse(m) => {
                if !perms.control() {
                    continue;
                }
                if touches.send(input::InputEvent::Mouse(m)).is_err() {
                    return;
                }
                continue;
            }
            Message::Ink(e) => {
                if !perms.control() {
                    continue;
                }
                if touches.send(input::InputEvent::Ink(e)).is_err() {
                    return;
                }
                continue;
            }
            Message::Text(t) => {
                if !perms.control() {
                    continue;
                }
                if touches.send(input::InputEvent::Text(t)).is_err() {
                    return;
                }
                continue;
            }
            Message::Key(k) => {
                if !perms.control() {
                    continue;
                }
                if touches.send(input::InputEvent::Key(k)).is_err() {
                    return;
                }
                continue;
            }
            Message::KeyCombo(c) => {
                if !perms.control() {
                    continue;
                }
                if touches.send(input::InputEvent::Combo(c)).is_err() {
                    return;
                }
                continue;
            }
            Message::Clipboard(t) => {
                if !perms.clipboard() {
                    continue;
                }
                if let Some(c) = &clipboard {
                    c.apply(t);
                }
                continue;
            }
            Message::Screenshot => Incoming::Screenshot,
            Message::SelectDisplay(i) => Incoming::SelectDisplay(i as usize),
            Message::FileOffer(o) if !perms.files() => {
                log::info!("refused \"{}\" from the tablet: files are off", o.name);
                Incoming::Notice("This PC doesn't accept files from the tablet right now.".into())
            }
            Message::FileOffer(o) => {
                let name = o.name.clone();
                match files.offer(o) {
                    Ok(()) => continue,
                    Err(e) => {
                        log::warn!("receiving \"{name}\": {e:#}");
                        Incoming::Notice(format!("The PC could not save \"{name}\": {e:#}"))
                    }
                }
            }
            // Files turned off during a transfer: drop the partial file.
            Message::FileData { id, .. } if !perms.files() => match files.end(id, false) {
                Some(msg) => Incoming::Notice(msg),
                None => continue,
            },
            Message::FileData { id, data } => match files.data(id, &data) {
                Ok(()) => continue,
                Err(e) => {
                    log::warn!("{e:#}");
                    Incoming::Notice(format!("The PC could not save a file: {e:#}"))
                }
            },
            Message::FileEnd { id, complete } => match files.end(id, complete) {
                Some(msg) => Incoming::Notice(msg),
                None => continue,
            },
            Message::Pong(_) => continue,
            Message::CameraState(s) => {
                media(crate::media::MediaEvent::CameraState(s));
                continue;
            }
            Message::CameraVideo(p) => {
                media(crate::media::MediaEvent::CameraVideo(p));
                continue;
            }
            Message::MicState(s) => {
                media(crate::media::MediaEvent::MicState(s));
                continue;
            }
            Message::Privacy(false) => {
                privacy = None;
                continue;
            }
            Message::Privacy(true) if privacy.as_ref().is_some_and(|p| p.is_on()) => continue,
            Message::Privacy(true) if !perms.control() => {
                Incoming::Notice("This PC is view only, so privacy mode is off.".into())
            }
            Message::Privacy(true) => match crate::privacy::Privacy::start() {
                Ok(p) => {
                    privacy = Some(p);
                    Incoming::Notice(
                        "Privacy mode: the PC's own screen is black until you turn it off or disconnect."
                            .into(),
                    )
                }
                Err(e) => Incoming::Notice(format!("Privacy mode didn't start: {e}")),
            },
            Message::PcAudioState(s) => {
                #[cfg(windows)]
                if !(s.on && s.mute_pc && perms.sound()) {
                    muted = None;
                } else if muted.is_none() {
                    muted = match crate::pcaudio::speakers::MutedSpeakers::mute() {
                        Ok(m) => Some(m),
                        Err(e) => {
                            log::warn!("could not mute the PC speakers: {e:#}");
                            None
                        }
                    };
                }
                if s.on && !perms.sound() {
                    pc_audio = None;
                    if tx
                        .send(Incoming::Notice(
                            "This PC doesn't share its sound right now.".into(),
                        ))
                        .is_err()
                    {
                        return;
                    }
                } else if !s.on {
                    pc_audio = None;
                } else if !pc_audio.as_ref().is_some_and(|a| a.is_running()) {
                    // Stop a failed one first.
                    let _ = pc_audio.take();
                    let tx = audio_tx.clone();
                    let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    let perms = perms.clone();
                    pc_audio = Some(crate::pcaudio::PcAudio::start(Box::new(move |m| {
                        // Turned off on the PC: stop recording.
                        if !perms.sound() {
                            return false;
                        }
                        // About half a second of sound waiting on a slow
                        // network: drop frames instead of adding delay.
                        if matches!(m, Message::PcAudio { .. })
                            && queued.load(Ordering::Relaxed) > 24
                        {
                            return true;
                        }
                        queued.fetch_add(1, Ordering::Relaxed);
                        let Ok(tx) = tx.lock() else { return false };
                        tx.send(Incoming::Audio(m, queued.clone())).is_ok()
                    })));
                }
                continue;
            }
            Message::MicAudio { pcm, .. } => {
                // At most a second of 48 kHz stereo per packet.
                if pcm.len() <= 48_000 * 4 {
                    media(crate::media::MediaEvent::MicAudio(pcm));
                }
                continue;
            }
            other => {
                log::debug!("ignoring {other:?}");
                continue;
            }
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}

/// How long the phone gets to open a file link before files go through the
/// screen connection after all.
const LINK_WAIT: Duration = Duration::from_secs(8);

/// Hands files from the PC app to the phone's file link, asking for one if
/// there is none yet.
fn send_outbox<W: Write>(writer: &mut W, ctl: &Control, extras: &mut Extras) -> Result<()> {
    let mut outbox = ctl.outbox.lock().unwrap();
    if outbox.is_empty() {
        return Ok(());
    }
    if extras.file_link {
        let name = ctl.streaming_device.lock().unwrap().clone();
        let links = ctl.links.lock().unwrap();
        if let Some(link) = links.iter().rev().find(|l| l.device == name) {
            extras.link_asked = None;
            for (transfer, path) in outbox.drain(..) {
                if !link.send(transfer, path) {
                    ctl.transfers.failed(transfer, "The connection ended.");
                }
            }
            return Ok(());
        }
        drop(links);
        match extras.link_asked {
            None => {
                extras.link_asked = Some(Instant::now());
                write_message(writer, &Message::OpenFileLink)?;
                writer.flush()?;
                return Ok(());
            }
            Some(at) if at.elapsed() < LINK_WAIT => return Ok(()),
            Some(_) => {
                log::info!("the tablet opened no file link; sending through the screen connection");
                extras.link_asked = None;
            }
        }
    }
    for (transfer, path) in outbox.drain(..) {
        if let Err(e) = extras.files.add(transfer, &path) {
            ctl.transfers.failed(transfer, &format!("{e:#}"));
        }
    }
    Ok(())
}

/// Sends one H.264 access unit to the tablet; returns the picture's size.
fn send_au<W: Write>(writer: &mut W, au: &[u8], start: Instant) -> Result<usize> {
    let pts_us = start.elapsed().as_micros() as u64;
    let (params, frame, idr) = split_parameter_sets(au);
    if !params.is_empty() {
        write_message(
            writer,
            &Message::Video(VideoPacket {
                flags: VideoPacket::FLAG_CONFIG,
                pts_us,
                data: params,
            }),
        )?;
    }
    let len = frame.len();
    let flags = if idr { VideoPacket::FLAG_KEYFRAME } else { 0 };
    write_message(
        writer,
        &Message::Video(VideoPacket {
            flags,
            pts_us,
            data: frame,
        }),
    )?;
    writer.flush()?;
    Ok(len)
}

/// Where tablet pointer and keyboard input goes instead of this desktop
/// while the lock screen is shown (unlock from the tablet): gets the
/// protocol type and payload, false if that failed.
type UnlockSink = Arc<Mutex<Option<Box<dyn Fn(u8, &[u8]) -> bool + Send>>>>;

/// A new encoder for `size`. When `gpu` and the source keeps its pictures
/// on a GPU that can do video, frames stay on the GPU (converted there and
/// read by the hardware encoder); otherwise they go through the CPU.
fn make_encoder(
    args: &Args,
    source: &dyn capture::FrameSource,
    (w, h): (u32, u32),
    fps: u32,
    kbps: u32,
    gpu: bool,
) -> Result<H264Encoder> {
    #[cfg(windows)]
    if gpu && !args.cpu_convert {
        if let Some(device) = source.d3d_device() {
            return H264Encoder::new_gpu(&device, args.encoder, w, h, fps, kbps);
        }
    }
    let _ = (source, gpu);
    H264Encoder::new(args.encoder, w, h, fps, kbps)
}

/// Whether the capture now runs on another GPU device than the encoder
/// reads from (the capture reopened, or another monitor was picked).
#[cfg(windows)]
fn device_changed(source: &dyn capture::FrameSource, encoder: &H264Encoder) -> bool {
    use windows::core::Interface;
    encoder.takes_textures()
        && source.d3d_device().as_ref().map(|d| d.as_raw()) != encoder.device().map(|d| d.as_raw())
}

fn source_has_device(source: &dyn capture::FrameSource) -> bool {
    #[cfg(windows)]
    return source.d3d_device().is_some();
    #[cfg(not(windows))]
    {
        let _ = source;
        false
    }
}

#[cfg(not(windows))]
fn device_changed(_: &dyn capture::FrameSource, _: &H264Encoder) -> bool {
    false
}

#[allow(clippy::too_many_arguments)]
fn stream_loop<W: Write>(
    source: &mut Box<dyn capture::FrameSource>,
    encoder: &mut H264Encoder,
    writer: &mut W,
    rx: &mpsc::Receiver<Incoming>,
    closed: &AtomicBool,
    args: &Args,
    mut phone: (u32, u32),
    touch_area: &input::SharedRect,
    ctl: &Control,
    extras: &mut Extras,
) -> Result<()> {
    let (mut w, mut h) = encoder.size();
    // The picture being sent, in the encoder's layout. Only the rows that
    // changed are converted again; `full` forces a whole new picture.
    let mut yuv = vec![0u8; (w * h * 3 / 2) as usize];
    let mut layout = encoder.layout();
    let mut full = true;
    let mut source_size = source.size();
    let mut half_size = false;
    let mut refit = false;
    let mut size_policy = SizePolicy { since: None };
    let mut adapt = crate::adapt::Adapt::new(args.bitrate_kbps, args.fps);
    let mut interval = Duration::from_secs(1) / adapt.fps();
    let start = Instant::now();
    let mut have_picture = false;
    let mut paused = false;
    let mut last_sent = Instant::now();
    let mut sent_frames: u64 = 0;
    let mut sent_bytes: u64 = 0;
    // Time spent per stage since the last stats line, to see where a slow
    // PC loses frames: getting and converting the picture, encoding it.
    let mut grab_time = Duration::ZERO;
    let mut encode_time = Duration::ZERO;
    let mut last_stats = Instant::now();
    let mut app: Option<androscreen_protocol::AppContext> = None;
    let mut last_app_check = Instant::now() - APP_CHECK;
    // GPU path: the last NV12 texture (re-sent on a still screen), and
    // whether the GPU path failed (then the CPU path is used for good).
    #[cfg(windows)]
    let mut texture: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> = None;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut gpu_failed = false;
    let mut encoder_saw_device = source_has_device(source.as_ref());
    let mut locked = false;
    #[cfg(windows)]
    let mut unlock: Option<crate::unlock::client::Session> = None;
    let mut unlock_active = false;

    while !closed.load(Ordering::SeqCst) && !ctl.stopping() {
        let tick = Instant::now();

        let mut answered = false;
        for ev in rx.try_iter() {
            match ev {
                Incoming::Ping(t) => {
                    write_message(writer, &Message::Pong(t))?;
                    answered = true;
                }
                Incoming::KeyframeRequest => encoder.force_keyframe(),
                Incoming::Audio(m, queued) => {
                    queued.fetch_sub(1, Ordering::Relaxed);
                    write_message(writer, &m)?;
                    answered = true;
                }
                Incoming::Notice(t) => {
                    write_message(writer, &Message::Notice(t))?;
                    answered = true;
                }
                Incoming::Screenshot => {
                    answered = true;
                    match source.snapshot() {
                        Some((bgra, sw, sh)) => {
                            // PNG encoding takes a moment; keep the video going.
                            let notices = extras.notices.clone();
                            std::thread::spawn(move || {
                                let msg = match share::save_screenshot(&bgra, sw, sh) {
                                    Ok(p) => {
                                        log::info!("screenshot saved to {}", p.display());
                                        format!("Screenshot saved on the PC: {}", p.display())
                                    }
                                    Err(e) => {
                                        format!("The PC could not save the screenshot: {e:#}")
                                    }
                                };
                                let _ = notices.send(Incoming::Notice(msg));
                            });
                        }
                        None => write_message(
                            writer,
                            &Message::Notice("There is no picture to save yet.".into()),
                        )?,
                    }
                }
                Incoming::SelectDisplay(i) if extras.can_switch && i != extras.display => {
                    let mut a = args.clone();
                    a.display = i;
                    match capture::open(&a, None) {
                        Ok(s) => {
                            log::info!("the phone switched to monitor {}", i + 1);
                            *source = s;
                            extras.display = i;
                            encoder.force_keyframe();
                            last_sent = Instant::now() - IDLE_REFRESH;
                        }
                        Err(e) => {
                            write_message(
                                writer,
                                &Message::Notice(format!("Could not show that monitor: {e:#}")),
                            )?;
                            answered = true;
                        }
                    }
                }
                Incoming::SelectDisplay(_) => {}
                Incoming::UnlockRequest => {
                    answered = true;
                    #[cfg(windows)]
                    let problem = if !source.locked() {
                        Some("The PC isn't locked.".to_string())
                    } else if unlock.is_some() {
                        None
                    } else if extras.device_key.is_none() {
                        Some("Pair this tablet again to unlock the PC from it.".into())
                    } else if !ctl.perms.control() {
                        Some("This tablet may only view, so it can't unlock the PC.".into())
                    } else {
                        let events = extras.notices.clone();
                        match crate::unlock::client::Session::start(phone, move |ev| {
                            events.send(Incoming::Unlock(ev)).is_ok()
                        }) {
                            Ok(s) => {
                                unlock = Some(s);
                                None
                            }
                            Err(e) => Some(format!(
                                "Unlocking from the tablet isn't set up on this PC ({e:#}). \
                                 Set it up in AndroScreen's settings on the PC."
                            )),
                        }
                    };
                    #[cfg(not(windows))]
                    let problem = Some("This PC can't be unlocked from the tablet.".to_string());
                    if let Some(text) = problem {
                        write_message(writer, &Message::Notice(text))?;
                    }
                }
                Incoming::UnlockProof(sig) => {
                    #[cfg(windows)]
                    if let (Some(s), Some(key)) = (&unlock, &extras.device_key) {
                        if let Err(e) = s.prove(key, &sig) {
                            log::info!("unlock: {e:#}");
                        }
                    }
                    let _ = sig;
                }
                Incoming::Unlock(ev) => {
                    answered = true;
                    match ev {
                        crate::unlock::Event::Challenge(c) => {
                            write_message(writer, &Message::UnlockChallenge(c))?;
                        }
                        crate::unlock::Event::Config(uw, uh) => {
                            log::info!("showing the lock screen on the tablet ({uw}x{uh})");
                            unlock_active = true;
                            #[cfg(windows)]
                            if let Some(s) = &unlock {
                                let input = s.input();
                                *extras.unlock_sink.lock().unwrap() =
                                    Some(Box::new(move |t, p| input.send(t, p).is_ok()));
                            }
                            write_message(
                                writer,
                                &Message::StreamConfig(StreamConfig {
                                    protocol_version: PROTOCOL_VERSION,
                                    codec: "h264".into(),
                                    width: uw,
                                    height: uh,
                                }),
                            )?;
                        }
                        crate::unlock::Event::Video(au) => {
                            if unlock_active && !paused {
                                send_au(writer, &au, start)?;
                            }
                        }
                        crate::unlock::Event::Ended(reason) => {
                            #[cfg(windows)]
                            {
                                unlock = None;
                            }
                            *extras.unlock_sink.lock().unwrap() = None;
                            if unlock_active {
                                unlock_active = false;
                                log::info!("lock screen closed");
                                write_message(
                                    writer,
                                    &Message::StreamConfig(StreamConfig {
                                        protocol_version: PROTOCOL_VERSION,
                                        codec: "h264".into(),
                                        width: w,
                                        height: h,
                                    }),
                                )?;
                                encoder.force_keyframe();
                                last_sent = Instant::now() - IDLE_REFRESH;
                            }
                            if !reason.is_empty() {
                                write_message(writer, &Message::Notice(reason))?;
                            }
                            // Still locked (refused, or the tablet gave up):
                            // offer Unlock again.
                            if source.locked() {
                                write_message(
                                    writer,
                                    &Message::PcLocked {
                                        locked: true,
                                        can_unlock: true,
                                    },
                                )?;
                            }
                        }
                    }
                }
                Incoming::ScreenSize(pw, ph) => {
                    if (pw, ph) != phone {
                        log::info!("the tablet turned: {pw}x{ph}");
                        phone = (pw, ph);
                        // Extend mode: turn the virtual monitor too, so it
                        // fills the tablet upright or sideways.
                        if let Some(name) = &extras.monitor {
                            if let Err(e) = crate::extend::resize(name, pw & !1, ph & !1) {
                                log::warn!("could not turn the virtual monitor: {e:#}");
                            }
                        }
                        refit = true;
                        last_sent = Instant::now() - IDLE_REFRESH;
                    }
                }
                Incoming::Pause(p) => {
                    if p != paused {
                        log::info!(
                            "video {}",
                            if p {
                                "paused (app minimized)"
                            } else {
                                "resumed"
                            }
                        );
                    }
                    paused = p;
                    if !paused {
                        encoder.force_keyframe();
                        // Send a picture right away, even on a still screen.
                        last_sent = Instant::now() - IDLE_REFRESH;
                    }
                }
            }
        }
        // Send pongs right away. Without this they waited in the buffer for the
        // next video frame, which on a still screen is up to a second later.
        if answered {
            writer.flush()?;
        }

        // The monitor changed resolution (or the capture moved to another
        // GPU device): re-fit the stream so the phone shows the new shape
        // instead of stretching the old one.
        // Also when the capture gained a GPU device the encoder could use
        // (it started while the PC was locked, without one).
        let gained_device = !gpu_failed
            && !encoder_saw_device
            && !encoder.takes_textures()
            && source_has_device(source.as_ref());
        let new_device = device_changed(source.as_ref(), encoder) || gained_device;
        if source.size() != source_size || refit || new_device {
            refit = false;
            source_size = source.size();
            let max = stream_max_size(source_size, args.max_size, half_size);
            let (nw, nh) = fit_size(source_size, phone, max);
            if (nw, nh) != (w, h) || new_device {
                log::info!(
                    "screen is now {}x{}; streaming {nw}x{nh}{}",
                    source_size.0,
                    source_size.1,
                    if half_size {
                        " (half size for a slow network)"
                    } else {
                        ""
                    }
                );
                *encoder = make_encoder(
                    args,
                    source.as_ref(),
                    (nw, nh),
                    adapt.fps(),
                    adapt.kbps(),
                    !gpu_failed,
                )?;
                encoder_saw_device = source_has_device(source.as_ref());
                if (nw, nh) != (w, h) {
                    (w, h) = (nw, nh);
                    yuv = vec![0u8; (w * h * 3 / 2) as usize];
                    write_message(
                        writer,
                        &Message::StreamConfig(StreamConfig {
                            protocol_version: PROTOCOL_VERSION,
                            codec: "h264".into(),
                            width: w,
                            height: h,
                        }),
                    )?;
                }
                layout = encoder.layout();
                full = true;
                have_picture = false;
                #[cfg(windows)]
                {
                    texture = None;
                }
            }
        }

        // The lock screen is on the tablet: its pictures come from the
        // unlock helper (above), not from this desktop.
        if unlock_active {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let grab_started = Instant::now();
        let fresh = if encoder.takes_textures() {
            #[cfg(windows)]
            match source.next_texture(interval, (w, h)) {
                Ok(Some(t)) => {
                    texture = Some(t);
                    have_picture = true;
                    true
                }
                Ok(None) => false,
                Err(e) if e.chain().any(|c| c.is::<capture::CaptureLost>()) => return Err(e),
                Err(e) => {
                    // The GPU path doesn't work on this PC: go through the
                    // CPU from now on.
                    log::warn!("GPU conversion failed ({e:#}); converting on the CPU");
                    gpu_failed = true;
                    *encoder = make_encoder(
                        args,
                        source.as_ref(),
                        (w, h),
                        adapt.fps(),
                        adapt.kbps(),
                        false,
                    )?;
                    log::info!("video encoder: {}", encoder.describe());
                    layout = encoder.layout();
                    full = true;
                    have_picture = false;
                    texture = None;
                    false
                }
            }
            #[cfg(not(windows))]
            false
        } else {
            match source.next_frame(interval)? {
                Some(frame) => {
                    // The encoder may have switched to software mid-stream.
                    if encoder.layout() != layout {
                        layout = encoder.layout();
                        full = true;
                    }
                    bgra_to_yuv(&frame, w, h, &mut yuv, layout, full);
                    full = false;
                    have_picture = true;
                    true
                }
                None => false,
            }
        };
        // Tell the tablet when the PC locks, so a frozen picture isn't a
        // mystery; it comes back by itself after the unlock.
        if source.locked() != locked {
            locked = source.locked();
            #[cfg(windows)]
            let can_unlock = locked
                && extras.device_key.is_some()
                && ctl.perms.control()
                && crate::unlock::client::available();
            #[cfg(not(windows))]
            let can_unlock = false;
            write_message(writer, &Message::PcLocked { locked, can_unlock })?;
            let text = match (locked, can_unlock) {
                (true, true) => "The PC is locked. Tap Unlock to see the lock screen here.",
                (true, false) => "The PC is locked. The picture comes back when you unlock it.",
                (false, _) => "The PC is unlocked.",
            };
            write_message(writer, &Message::Notice(text.into()))?;
            writer.flush()?;
            if !locked {
                encoder.force_keyframe();
                last_sent = Instant::now() - IDLE_REFRESH;
            }
        }
        // The monitor may have moved or changed resolution.
        {
            let rect = source.desktop_rect();
            let mut area = touch_area.lock().unwrap();
            if *area != rect {
                log::info!("touch area is now {rect:?}");
                *area = rect;
            }
        }

        if fresh {
            // Waiting for the screen to change isn't work; count only frames.
            grab_time += grab_started.elapsed();
        }
        if have_picture && !paused && (fresh || last_sent.elapsed() >= IDLE_REFRESH) {
            let encode_started = Instant::now();
            let au = if encoder.takes_textures() {
                #[cfg(windows)]
                match &texture {
                    Some(t) => {
                        let au = encoder.encode_texture(t)?;
                        if !encoder.takes_textures() {
                            // Fell back to software: the next picture comes
                            // through the CPU, in full.
                            layout = encoder.layout();
                            full = true;
                            have_picture = false;
                            texture = None;
                        }
                        au
                    }
                    None => Vec::new(),
                }
                #[cfg(not(windows))]
                Vec::new()
            } else {
                encoder.encode(&yuv, layout)?
            };
            encode_time += encode_started.elapsed();
            if !au.is_empty() {
                let send_started = Instant::now();
                sent_bytes += send_au(writer, &au, start)? as u64;
                adapt.sent(send_started.elapsed());
                sent_frames += 1;
                last_sent = Instant::now();
            }
        }
        // Follow the network: lower quality when sending blocks, raise it
        // again when the network keeps up.
        if let Some((kbps, fps)) = adapt.tick(Instant::now()) {
            log::info!("network: now {kbps} kbit/s at up to {fps} fps");
            if let Err(e) = encoder.set_rate(kbps, fps) {
                log::warn!("{e:#}");
            }
            interval = Duration::from_secs(1) / fps;
        }
        // On a slow network a full-size picture can't get small enough per
        // frame (the encoder overshoots and delay builds up): send half
        // size, which the tablet scales up, until the network recovers.
        let want = size_policy.update(adapt.kbps(), half_size, Instant::now());
        if want != half_size {
            half_size = want;
            refit = true;
            // Make the next frame come even on a still screen.
            last_sent = Instant::now() - IDLE_REFRESH;
        }

        // Text copied on the PC goes to the phone.
        // (Polled even when sharing is off, so turning it on doesn't send
        // something copied earlier.)
        if let Some(text) = extras.clipboard.as_ref().and_then(|c| c.poll()) {
            if ctl.perms.clipboard() {
                write_message(writer, &Message::Clipboard(text))?;
                writer.flush()?;
            }
        }
        // Files from the PC app, a few chunks per frame so video keeps flowing.
        // Better: over the phone's own file link, if it can open one.
        send_outbox(writer, ctl, extras)?;
        if !extras.files.is_empty() {
            for m in extras.files.next(FILE_BUDGET, &ctl.transfers) {
                write_message(writer, &m)?;
            }
            writer.flush()?;
        }
        // Tell the phone which app is in front, so it can offer tools for it.
        if last_app_check.elapsed() >= APP_CHECK {
            last_app_check = Instant::now();
            if let Some(c) = crate::appctx::current() {
                if app.as_ref() != Some(&c) {
                    log::debug!("app in front: {} ({})", c.name, c.kind);
                    write_message(writer, &Message::AppContext(c.clone()))?;
                    writer.flush()?;
                    app = Some(c);
                }
            }
        }
        if last_stats.elapsed() >= Duration::from_secs(5) {
            let secs = last_stats.elapsed().as_secs_f64();
            let (fps, kbps) = (
                sent_frames as f64 / secs,
                sent_bytes as f64 * 8.0 / 1000.0 / secs,
            );
            let per = |t: Duration| t.as_secs_f64() * 1000.0 / sent_frames.max(1) as f64;
            log::info!(
                "{fps:.1} fps, {kbps:.0} kbit/s (per frame: capture {:.1} ms, encode {:.1} ms)",
                per(grab_time),
                per(encode_time)
            );
            grab_time = Duration::ZERO;
            encode_time = Duration::ZERO;
            ctl.emit(Event::Stats { fps, kbps });
            sent_frames = 0;
            sent_bytes = 0;
            last_stats = Instant::now();
        }

        if let Some(rest) = interval.checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approve::Approver;
    use crate::service::Observer;
    use std::net::TcpListener;

    struct Yes;
    impl Approver for Yes {
        fn approve(&self, _: &str, _: &str, _: Duration, _: &AtomicBool) -> bool {
            true
        }
    }
    struct Quiet;
    impl Observer for Quiet {
        fn event(&self, _: Event) {}
    }

    /// Runs `authorize` against a scripted phone that answers with `password`.
    fn pair_with(pc_password: &str, phone_password: &str) -> (Result<String>, Message) {
        let dir = std::env::temp_dir().join(format!(
            "androscreen-pw-{}-{}",
            std::process::id(),
            phone_password
        ));
        let identity = Identity::load_or_create(&dir).unwrap();
        let fp = identity.fingerprint;
        let host = Host {
            tls: crate::tls::server_config(&identity).unwrap(),
            identity,
            paired: Arc::new(PairedDevices::load(&dir).unwrap()),
            approver: Arc::new(Yes),
        };
        let ctl = Control::new(
            &<crate::Args as clap::Parser>::parse_from(["androscreen"]),
            Arc::new(Quiet),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let phone_password = phone_password.to_string();
        let phone = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            let commit = match read_message(&mut s).unwrap() {
                Some(Message::PairCommitPassword(c)) => c,
                other => panic!("expected a password commit, got {other:?}"),
            };
            let np = [7u8; 32];
            write_message(&mut s, &Message::PairNonce(np)).unwrap();
            let nh = match read_message(&mut s).unwrap() {
                Some(Message::PairReveal(n)) => n,
                other => panic!("{other:?}"),
            };
            assert_eq!(pairing::commitment(&nh), commit);
            let key = pairing::password_key(&phone_password, &fp);
            let proof = pairing::password_proof(&key, &fp, &nh, &np);
            write_message(&mut s, &Message::PairConfirmPassword(proof)).unwrap();
            read_message(&mut s).unwrap().unwrap()
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = sock.try_clone().unwrap();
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
            purpose: None,
            file_link: false,
        };
        let r = authorize(
            &hello,
            &mut reader,
            &mut sock,
            &host,
            &ctl,
            Some(pc_password),
            true,
        );
        let answer = phone.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        (r, answer)
    }

    #[test]
    fn slow_networks_get_a_half_size_picture() {
        let t0 = Instant::now();
        let mut p = SizePolicy { since: None };
        let at = |s: u64| t0 + Duration::from_secs(s);
        // A short dip doesn't switch.
        assert!(!p.update(500, false, at(0)));
        assert!(!p.update(4000, false, at(1)));
        assert!(!p.update(500, false, at(2)));
        assert!(!p.update(500, false, at(4)));
        assert!(p.update(500, false, at(5)), "slow for 3 s: half size");
        // Back up only after 10 s with room to spare.
        assert!(p.update(4000, true, at(6)));
        assert!(p.update(2000, true, at(10)));
        assert!(p.update(4000, true, at(11)));
        assert!(!p.update(4000, true, at(21)));
        assert_eq!(stream_max_size((2000, 1200), 0, true), 1000);
        assert_eq!(stream_max_size((2000, 1200), 800, true), 800);
        assert_eq!(stream_max_size((2000, 1200), 0, false), 0);
    }

    #[test]
    fn tunneled_connections_are_never_local() {
        let mut t = HashMap::new();
        let bridge: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
        // Even a tablet whose internet address looks private (carrier NAT).
        let far: std::net::SocketAddr = "100.70.1.2:40000".parse().unwrap();
        t.insert(bridge, far);
        assert_eq!(through_tunnel(bridge, &t), (far, true));
        let other: std::net::SocketAddr = "127.0.0.1:50001".parse().unwrap();
        assert_eq!(through_tunnel(other, &t), (other, false));
    }

    #[test]
    fn connection_slots_keep_room_for_local_tablets() {
        let local = |ip: IpAddr| crate::internet::is_local(ip);
        let mut c = HashMap::new();
        let lan: IpAddr = "192.168.1.20".parse().unwrap();
        for _ in 0..MAX_PER_ADDRESS {
            assert!(admit(&mut c, lan, local));
        }
        assert!(!admit(&mut c, lan, local), "per-address limit");
        let far = |i: u8| -> IpAddr { format!("203.0.113.{i}").parse().unwrap() };
        for _ in 0..MAX_PER_INTERNET_ADDRESS {
            assert!(admit(&mut c, far(1), local));
        }
        assert!(!admit(&mut c, far(1), local), "per internet address limit");
        for i in 2..=(MAX_NON_LOCAL - MAX_PER_INTERNET_ADDRESS + 1) as u8 {
            assert!(admit(&mut c, far(i), local));
        }
        assert!(!admit(&mut c, far(99), local), "internet peers capped");
        assert!(
            admit(&mut c, "192.168.1.21".parse().unwrap(), local),
            "a tablet at home still gets in"
        );
    }

    /// A paired tablet with a device key connects; `sign_with_other_key`
    /// plays a copied token on a device without the real key.
    fn reconnect(sign_with_other_key: bool) -> Result<String> {
        use ring::rand::SystemRandom;
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING as ALG};
        let rng = SystemRandom::new();
        let new_key = || {
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ALG, &rng).unwrap();
            EcdsaKeyPair::from_pkcs8(&ALG, pkcs8.as_ref(), &rng).unwrap()
        };
        let (real, other) = (new_key(), new_key());
        let spki = pairing::to_hex(
            &[
                &crate::identity::P256_SPKI_PREFIX[..],
                real.public_key().as_ref(),
            ]
            .concat(),
        );
        let dir = std::env::temp_dir().join(format!(
            "androscreen-dev-{}-{sign_with_other_key}",
            std::process::id()
        ));
        let identity = Identity::load_or_create(&dir).unwrap();
        let fp = identity.fingerprint;
        let host = Host {
            tls: crate::tls::server_config(&identity).unwrap(),
            identity,
            paired: Arc::new(PairedDevices::load(&dir).unwrap()),
            approver: Arc::new(Yes),
        };
        let token = host.paired.add("Tab", Some(&spki)).unwrap();
        let ctl = Control::new(
            &<crate::Args as clap::Parser>::parse_from(["androscreen"]),
            Arc::new(Quiet),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let signer = if sign_with_other_key { other } else { real };
        let phone = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            let challenge = match read_message(&mut s).unwrap() {
                Some(Message::AuthChallenge(c)) => c,
                other => panic!("expected a challenge, got {other:?}"),
            };
            let msg = pairing::device_auth_message(&fp, &challenge);
            let sig = signer.sign(&SystemRandom::new(), &msg).unwrap();
            write_message(&mut s, &Message::AuthProof(sig.as_ref().to_vec())).unwrap();
            let _ = read_message(&mut s);
        });
        let (mut sock, _) = listener.accept().unwrap();
        let mut reader = sock.try_clone().unwrap();
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: "Tab".into(),
            screen_width: 100,
            screen_height: 100,
            density_dpi: 160,
            token: Some(token),
            pair: false,
            max_bitrate_kbps: None,
            max_fps: None,
            device_key: None,
            purpose: None,
            file_link: false,
        };
        let r = authorize(&hello, &mut reader, &mut sock, &host, &ctl, None, true);
        drop(sock);
        drop(reader);
        phone.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        r
    }

    #[test]
    fn paired_tablets_prove_their_device_key() {
        assert_eq!(reconnect(false).unwrap(), "Tab");
        assert!(
            reconnect(true).is_err(),
            "a copied token alone must not get in"
        );
    }

    #[test]
    fn pairing_password_is_checked() {
        let (r, answer) = pair_with("open sesame", "open sesame");
        assert_eq!(r.unwrap(), "Tab");
        assert!(matches!(
            answer,
            Message::PairResult(PairResult { accepted: true, .. })
        ));

        let (r, answer) = pair_with("open sesame", "guess");
        assert!(r.is_err());
        assert!(matches!(answer, Message::Error(e) if e.contains("Wrong PC password")));
    }
}
