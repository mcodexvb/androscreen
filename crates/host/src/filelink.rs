//! File links: connections that carry only files.
//!
//! A paired phone opens one next to the screen connection, or without any
//! screen at all, and files then go both ways as fast as the network
//! allows: no frame clock paces them and video doesn't wait behind them.
//! The phone is always the one that connects (it can be behind Android's
//! battery and network rules, and the PC already has an open port); when
//! the PC has files for a phone that is showing its screen, it asks for a
//! link with OPEN_FILE_LINK.
//!
//! The reading side never waits for the writing side. Answers go through a
//! queue to the writer thread, so files moving in both directions at once
//! can't block each other.

use crate::service::Control;
use crate::share::{self, FileReceiver};
use crate::tls::{Guard, TlsWriter};
use androscreen_protocol::{
    msg_type, read_message, write_message, FileOffer, FileStatus, FilesReady, Malformed, Message,
    FILE_LINK_CHUNK,
};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

/// Room for a fast network's data in flight. (The screen connection keeps
/// this small on purpose; here only speed matters.)
const SEND_BUFFER: usize = 4 * 1024 * 1024;
/// The phone pings every few seconds, so this much silence means it's gone.
const SILENCE: Duration = Duration::from_secs(20);

/// An open file link, as the rest of the host sees it.
pub(crate) struct Link {
    pub id: u64,
    pub device: String,
    /// The phone's access token: a phone that reconnects replaces its old
    /// link, which may not have noticed yet that it is dead.
    token: String,
    tx: Sender<Cmd>,
    sock: TcpStream,
}

impl Link {
    /// Queues a file (already listed in `Control::transfers` as `transfer`).
    pub fn send(&self, transfer: u64, path: PathBuf) -> bool {
        self.tx.send(Cmd::Send { transfer, path }).is_ok()
    }

    pub fn close(&self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

/// What the writer thread is asked to do.
enum Cmd {
    Send {
        transfer: u64,
        path: PathBuf,
    },
    /// Answer the phone.
    Say(Message),
    /// The phone's answer about a file we sent.
    Ack {
        id: u32,
        status: FileStatus,
        reason: String,
    },
    Close,
}

/// Runs a file link until either side ends it. The phone has already proved
/// that it is paired.
#[allow(clippy::too_many_arguments)]
pub(crate) fn serve<R: Read>(
    reader: &mut R,
    mut writer: TlsWriter,
    sock: &TcpStream,
    guard: &Guard,
    ctl: &Control,
    device: &str,
    token: &str,
    host_name: &str,
) -> Result<()> {
    if let Err(e) = socket2::SockRef::from(sock).set_send_buffer_size(SEND_BUFFER) {
        log::debug!("could not size the send buffer: {e}");
    }
    // A write that makes no progress for this long means the phone is gone.
    sock.set_write_timeout(Some(SILENCE))?;
    guard.set_timeout(Some(SILENCE));
    write_message(
        &mut writer,
        &Message::FilesReady(FilesReady {
            host_name: host_name.into(),
        }),
    )?;
    writer.flush()?;

    let (tx, rx) = mpsc::channel();
    let id = register(ctl, device, token, tx.clone(), sock)?;
    log::info!("\"{device}\" is ready for files");
    let result = std::thread::scope(|s| {
        let sending = s.spawn(move || {
            let r = write_loop(&mut writer, rx, ctl);
            // Also ends the reader, if it was the writer that failed.
            writer.close();
            r
        });
        let received = read_loop(reader, &tx, ctl, device);
        unregister(ctl, id);
        let _ = tx.send(Cmd::Close);
        if received.is_err() {
            // Don't let the writer wait on a dead connection.
            let _ = sock.shutdown(std::net::Shutdown::Both);
        }
        let sent = sending
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the file sender crashed")));
        received.and(sent)
    });
    log::info!("file link with \"{device}\" closed");
    result
}

fn register(
    ctl: &Control,
    device: &str,
    token: &str,
    tx: Sender<Cmd>,
    sock: &TcpStream,
) -> Result<u64> {
    let mut links = ctl.links.lock().unwrap();
    links.retain(|l| {
        let same = l.token == token;
        if same {
            l.close();
        }
        !same
    });
    // Never reused, so "send to that tablet" can't mean another one.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    links.push(Link {
        id,
        device: device.into(),
        token: token.into(),
        tx,
        sock: sock.try_clone()?,
    });
    drop(links);
    ctl.emit(crate::service::Event::Transfers);
    Ok(id)
}

fn unregister(ctl: &Control, id: u64) {
    ctl.links.lock().unwrap().retain(|l| l.id != id);
    ctl.emit(crate::service::Event::Transfers);
}

/// Receives files and passes the phone's answers on to the writer.
fn read_loop<R: Read>(reader: &mut R, tx: &Sender<Cmd>, ctl: &Control, device: &str) -> Result<()> {
    let mut files = FileReceiver::new(ctl.download_dir.clone());
    // The phone's file ids -> ours, for the files arriving now.
    let mut arriving: HashMap<u32, u64> = HashMap::new();
    let result = receive(reader, tx, ctl, device, &mut files, &mut arriving);
    for transfer in arriving.into_values() {
        ctl.transfers.failed(transfer, "The connection ended.");
    }
    result
}

fn receive<R: Read>(
    reader: &mut R,
    tx: &Sender<Cmd>,
    ctl: &Control,
    device: &str,
    files: &mut FileReceiver,
    arriving: &mut HashMap<u32, u64>,
) -> Result<()> {
    const REFUSED: &str = "This PC doesn't accept files from the tablet right now.";
    let ack = |id: u32, status: FileStatus, reason: &str| {
        let _ = tx.send(Cmd::Say(Message::FileAck {
            id,
            status,
            reason: reason.into(),
        }));
    };
    loop {
        let msg = match read_message(reader) {
            Ok(Some(m)) => m,
            Ok(None) => return Ok(()),
            Err(e) if Malformed::of(&e).is_some() => {
                log::warn!("ignoring a message on the file link: {e}");
                continue;
            }
            Err(e) => return Err(e).context("reading from the file link"),
        };
        match msg {
            Message::Ping(t) => {
                let _ = tx.send(Cmd::Say(Message::Pong(t)));
            }
            Message::FileAck { id, status, reason } => {
                let _ = tx.send(Cmd::Ack { id, status, reason });
            }
            Message::FileOffer(o) => {
                let id = o.id;
                if let Some(old) = arriving.remove(&id) {
                    files.finish(id, false);
                    ctl.transfers
                        .failed(old, "The tablet started another file.");
                }
                let name = share::safe_file_name(&o.name);
                if !ctl.perms.files() {
                    log::info!("refused \"{name}\" from the tablet: files are off");
                    ack(id, FileStatus::Failed, REFUSED);
                    continue;
                }
                let transfer = ctl.transfers.add(device, &name, true, o.size);
                ctl.transfers.start(transfer);
                match files.offer(o) {
                    Ok(()) => {
                        arriving.insert(id, transfer);
                    }
                    Err(e) => {
                        let why = format!("{e:#}");
                        log::warn!("receiving \"{name}\": {why}");
                        ctl.transfers.failed(transfer, &why);
                        ack(id, FileStatus::Failed, &why);
                    }
                }
            }
            Message::FileData { id, data } => {
                // Data of a file we refused is still on its way; skip it.
                let Some(&transfer) = arriving.get(&id) else {
                    continue;
                };
                let stop = if !ctl.perms.files() {
                    Some((FileStatus::Failed, REFUSED.to_string()))
                } else if let Err(e) = files.data(id, &data) {
                    Some((FileStatus::Failed, format!("{e:#}")))
                } else if !ctl.transfers.progress(transfer, data.len() as u64) {
                    Some((FileStatus::Cancelled, String::new()))
                } else {
                    None
                };
                if let Some((status, why)) = stop {
                    arriving.remove(&id);
                    files.finish(id, false);
                    ctl.transfers.failed(transfer, &why);
                    ack(id, status, &why);
                }
            }
            Message::FileEnd { id, complete } => {
                let Some(transfer) = arriving.remove(&id) else {
                    continue;
                };
                match files.finish(id, complete) {
                    Some(path) => {
                        ctl.transfers.done(transfer, Some(&path));
                        ack(id, FileStatus::Saved, "");
                    }
                    None if complete => {
                        let why = "The file arrived incomplete.";
                        ctl.transfers.failed(transfer, why);
                        ack(id, FileStatus::Failed, why);
                    }
                    None => ctl.transfers.cancel(transfer),
                }
            }
            other => log::debug!("ignoring {other:?} on the file link"),
        }
    }
}

/// Files on their way to the phone.
struct Outbox<'a> {
    ctl: &'a Control,
    waiting: std::collections::VecDeque<(u64, PathBuf)>,
    /// Sent (or being sent) but not confirmed: the id on the wire -> ours.
    unconfirmed: HashMap<u32, u64>,
    next_id: u32,
}

impl Outbox<'_> {
    /// Handles one request. False when the link should close.
    fn handle<W: Write>(&mut self, cmd: Cmd, writer: &mut W) -> Result<bool> {
        match cmd {
            Cmd::Send { transfer, path } => self.waiting.push_back((transfer, path)),
            Cmd::Say(m) => {
                write_message(writer, &m)?;
                writer.flush()?;
            }
            Cmd::Ack { id, status, reason } => {
                if let Some(transfer) = self.unconfirmed.remove(&id) {
                    match status {
                        FileStatus::Saved => self.ctl.transfers.done(transfer, None),
                        FileStatus::Cancelled => self.ctl.transfers.cancel(transfer),
                        FileStatus::Failed => self.ctl.transfers.failed(transfer, &reason),
                    }
                }
            }
            Cmd::Close => return Ok(false),
        }
        Ok(true)
    }
}

fn write_loop<W: Write>(writer: &mut W, rx: Receiver<Cmd>, ctl: &Control) -> Result<()> {
    let mut out = Outbox {
        ctl,
        waiting: Default::default(),
        unconfirmed: HashMap::new(),
        next_id: 0,
    };
    let result = send_files(writer, &rx, &mut out);
    let lost = out
        .waiting
        .iter()
        .map(|(t, _)| *t)
        .chain(out.unconfirmed.values().copied())
        // Queued after we stopped looking.
        .chain(rx.try_iter().filter_map(|c| match c {
            Cmd::Send { transfer, .. } => Some(transfer),
            _ => None,
        }));
    for transfer in lost {
        ctl.transfers.failed(transfer, "The connection ended.");
    }
    result
}

fn send_files<W: Write>(writer: &mut W, rx: &Receiver<Cmd>, out: &mut Outbox) -> Result<()> {
    loop {
        // Everything asked for meanwhile, then the next file.
        while let Ok(cmd) = rx.try_recv() {
            if !out.handle(cmd, writer)? {
                return Ok(());
            }
        }
        if let Some((transfer, path)) = out.waiting.pop_front() {
            if !send_file(writer, rx, out, transfer, &path)? {
                return Ok(());
            }
            continue;
        }
        let Ok(cmd) = rx.recv() else { return Ok(()) };
        if !out.handle(cmd, writer)? {
            return Ok(());
        }
    }
}

/// Sends one file. An error means the connection broke; a file that can't
/// be read only fails that file. False when the link should close.
fn send_file<W: Write>(
    writer: &mut W,
    rx: &Receiver<Cmd>,
    out: &mut Outbox,
    transfer: u64,
    path: &Path,
) -> Result<bool> {
    let transfers = &out.ctl.transfers;
    if !transfers.start(transfer) {
        return Ok(true);
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let opened = File::open(path).and_then(|f| Ok((f.metadata()?.len(), f)));
    let (size, mut file) = match opened {
        Ok(o) => o,
        Err(e) => {
            transfers.failed(transfer, &format!("Could not open the file: {e}"));
            return Ok(true);
        }
    };
    out.next_id = out.next_id.wrapping_add(1);
    let id = out.next_id;
    log::info!("sending \"{name}\" ({size} bytes)");
    out.unconfirmed.insert(id, transfer);
    write_message(writer, &Message::FileOffer(FileOffer { id, name, size }))?;

    // One buffer holds a whole FILE_DATA message: header, id, data.
    const HEAD: usize = 9;
    let mut buf = vec![0u8; HEAD + FILE_LINK_CHUNK];
    buf[0] = msg_type::FILE_DATA;
    buf[5..9].copy_from_slice(&id.to_be_bytes());
    let mut left = size;
    let mut problem = None;
    while left > 0 {
        while let Ok(cmd) = rx.try_recv() {
            if !out.handle(cmd, writer)? {
                transfers.failed(transfer, "The connection ended.");
                return Ok(false);
            }
        }
        // The phone refused it or its user cancelled.
        if !out.unconfirmed.contains_key(&id) {
            break;
        }
        let want = left.min(FILE_LINK_CHUNK as u64) as usize;
        let n = match file.read(&mut buf[HEAD..HEAD + want]) {
            Ok(0) => {
                problem = Some("The file got shorter while it was being sent.".to_string());
                break;
            }
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                problem = Some(format!("Could not read the file: {e}"));
                break;
            }
        };
        buf[1..5].copy_from_slice(&((n + 4) as u32).to_be_bytes());
        writer.write_all(&buf[..HEAD + n])?;
        left -= n as u64;
        if !transfers.progress(transfer, n as u64) {
            break;
        }
    }
    let complete = left == 0;
    if !complete {
        out.unconfirmed.remove(&id);
        if let Some(p) = problem {
            log::warn!("{}: {p}", path.display());
            transfers.failed(transfer, &p);
        }
    }
    write_message(writer, &Message::FileEnd { id, complete })?;
    writer.flush()?;
    Ok(true)
}
