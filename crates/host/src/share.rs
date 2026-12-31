//! Sharing between the PC and the phone: clipboard, files and screenshots.

use crate::transfers::Transfers;
use androscreen_protocol::{FileOffer, Message, FILE_CHUNK};
use anyhow::{Context, Result};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where files from the phone go: Downloads\AndroScreen.
pub fn download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("AndroScreen")
}

/// Where screenshots go: Pictures\AndroScreen.
pub fn picture_dir() -> PathBuf {
    dirs::picture_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("AndroScreen")
}

/// Makes a name from the other device safe to use as a file name here.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    // Windows ignores trailing spaces before the extension, so "CON .txt"
    // is the console device too.
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.chars().count() == 4
        && stem
            .chars()
            .nth(3)
            .is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c)));
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || reserved {
        format!("file-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"))
    } else {
        cleaned.chars().take(200).collect()
    }
}

/// `dir/name`, or `dir/name (2)` and so on if that exists.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

struct Incoming {
    file: File,
    path: PathBuf,
    name: String,
    size: u64,
    received: u64,
}

/// Files from the phone that may be arriving at once. More are refused, so
/// a misbehaving phone can't exhaust the PC's file handles.
const MAX_INCOMING: usize = 8;

/// Files arriving from the phone.
pub struct FileReceiver {
    dir: PathBuf,
    files: HashMap<u32, Incoming>,
}

impl FileReceiver {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            files: HashMap::new(),
        }
    }

    pub fn offer(&mut self, o: FileOffer) -> Result<()> {
        if self.files.len() >= MAX_INCOMING && !self.files.contains_key(&o.id) {
            anyhow::bail!("too many files at once; send fewer");
        }
        if let Some(old) = self.files.remove(&o.id) {
            // Same id offered again: drop the half-written first one.
            drop(old.file);
            let _ = std::fs::remove_file(&old.path);
        }
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let name = safe_file_name(&o.name);
        let path = unique_path(&self.dir, &name);
        // create_new: never overwrite a file that appeared since unique_path looked.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        // Reserve the space now, so a full disk shows before the transfer.
        if let Err(e) = file.set_len(o.size) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(e).context("not enough room for the file");
        }
        mark_from_internet(&path);
        log::info!("receiving \"{name}\" ({} bytes)", o.size);
        self.files.insert(
            o.id,
            Incoming {
                file,
                path,
                name,
                size: o.size,
                received: 0,
            },
        );
        Ok(())
    }

    pub fn data(&mut self, id: u32, data: &[u8]) -> Result<()> {
        let Some(f) = self.files.get_mut(&id) else {
            return Ok(());
        };
        f.received += data.len() as u64;
        if f.received > f.size {
            let f = self.files.remove(&id).unwrap();
            drop(f.file);
            let _ = std::fs::remove_file(&f.path);
            anyhow::bail!("\"{}\" was bigger than announced", f.name);
        }
        f.file.write_all(data).context("writing the file")
    }

    /// Returns a message for the user once a file is complete.
    pub fn end(&mut self, id: u32, complete: bool) -> Option<String> {
        self.finish(id, complete)
            .map(|p| format!("Saved {} on the PC", p.display()))
    }

    /// Ends a file and returns where it was saved. One that is cancelled or
    /// not complete is deleted.
    pub fn finish(&mut self, id: u32, complete: bool) -> Option<PathBuf> {
        let f = self.files.remove(&id)?;
        drop(f.file);
        if complete && f.received == f.size {
            log::info!("saved {}", f.path.display());
            Some(f.path)
        } else {
            let _ = std::fs::remove_file(&f.path);
            log::info!("\"{}\" was cancelled", f.name);
            None
        }
    }
}

impl Drop for FileReceiver {
    fn drop(&mut self) {
        // Half-received files are useless; don't leave them behind.
        for (_, f) in self.files.drain() {
            drop(f.file);
            let _ = std::fs::remove_file(&f.path);
        }
    }
}

struct Outgoing {
    id: u32,
    /// Its entry in the transfer list.
    transfer: u64,
    file: File,
    announced: bool,
    name: String,
    size: u64,
}

/// Tags a received file with the "Mark of the Web", as browsers do for
/// downloads, so Windows SmartScreen and Office Protected View check it
/// before it is opened. Without it, a program or shortcut sent from the
/// phone would run without any warning. Best effort (needs NTFS).
fn mark_from_internet(path: &Path) {
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        if let Err(e) = std::fs::write(&ads, b"[ZoneTransfer]\r\nZoneId=3\r\n") {
            log::debug!("could not mark {} as downloaded: {e}", path.display());
        }
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Files going to the phone, sent a few chunks at a time between video
/// frames so the picture stays smooth.
#[derive(Default)]
pub struct FileSender {
    queue: VecDeque<Outgoing>,
    next_id: u32,
}

impl FileSender {
    pub fn add(&mut self, transfer: u64, path: &Path) -> Result<()> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            anyhow::bail!("{} is not a file", path.display());
        }
        self.next_id = self.next_id.wrapping_add(1);
        self.queue.push_back(Outgoing {
            id: self.next_id,
            transfer,
            file,
            announced: false,
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into()),
            size: meta.len(),
        });
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The connection ended: nothing more goes out.
    pub fn abandon(&mut self, transfers: &Transfers) {
        for f in self.queue.drain(..) {
            transfers.failed(f.transfer, "The connection ended.");
        }
    }

    /// The next messages to send, up to about `budget` bytes of file data.
    pub fn next(&mut self, budget: usize, transfers: &Transfers) -> Vec<Message> {
        let mut out = Vec::new();
        let mut left = budget;
        while left > 0 {
            let Some(f) = self.queue.front_mut() else {
                break;
            };
            if !f.announced && !transfers.start(f.transfer) {
                // Cancelled while it waited.
                self.queue.pop_front();
                continue;
            }
            if !f.announced {
                f.announced = true;
                log::info!("sending \"{}\" ({} bytes) to the phone", f.name, f.size);
                out.push(Message::FileOffer(FileOffer {
                    id: f.id,
                    name: f.name.clone(),
                    size: f.size,
                }));
            }
            let mut buf = vec![0u8; FILE_CHUNK.min(left)];
            match f.file.read(&mut buf) {
                Ok(0) => {
                    out.push(Message::FileEnd {
                        id: f.id,
                        complete: true,
                    });
                    transfers.done(f.transfer, None);
                    self.queue.pop_front();
                }
                Ok(n) => {
                    buf.truncate(n);
                    left = left.saturating_sub(n);
                    out.push(Message::FileData {
                        id: f.id,
                        data: buf,
                    });
                    if !transfers.progress(f.transfer, n as u64) {
                        out.push(Message::FileEnd {
                            id: f.id,
                            complete: false,
                        });
                        self.queue.pop_front();
                    }
                }
                Err(e) => {
                    log::warn!("reading \"{}\": {e}", f.name);
                    transfers.failed(f.transfer, &format!("Could not read the file: {e}"));
                    out.push(Message::FileEnd {
                        id: f.id,
                        complete: false,
                    });
                    self.queue.pop_front();
                }
            }
        }
        out
    }
}

/// Keeps the PC's and the phone's clipboards in step (text only).
pub struct ClipboardSync {
    /// The text both sides had last, so a change from one side isn't echoed back.
    last: Mutex<String>,
    next_poll: Mutex<Instant>,
}

impl Default for ClipboardSync {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardSync {
    const POLL: Duration = Duration::from_millis(500);
    /// Big clipboards aren't worth sending over a phone link.
    const MAX: usize = 1024 * 1024;

    pub fn new() -> Self {
        let current = read_clipboard().unwrap_or_default();
        Self {
            last: Mutex::new(current),
            next_poll: Mutex::new(Instant::now()),
        }
    }

    /// Text copied on the PC since the last call, checked at most twice a second.
    pub fn poll(&self) -> Option<String> {
        {
            let mut next = self.next_poll.lock().unwrap();
            if Instant::now() < *next {
                return None;
            }
            *next = Instant::now() + Self::POLL;
        }
        if marked_private() {
            return None;
        }
        let text = read_clipboard()?;
        let mut last = self.last.lock().unwrap();
        if text == *last || text.is_empty() || text.len() > Self::MAX {
            return None;
        }
        *last = text.clone();
        Some(text)
    }

    /// The phone copied something: put it on the PC's clipboard.
    pub fn apply(&self, text: String) {
        if text.len() > Self::MAX {
            return;
        }
        *self.last.lock().unwrap() = text.clone();
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
            Ok(()) => log::debug!("clipboard set from the phone"),
            Err(e) => log::warn!("could not set the clipboard: {e}"),
        }
    }
}

/// True when the app that copied asked clipboard tools to leave the content
/// alone, as password managers do for passwords. Windows' own cloud
/// clipboard honours these markers; sending a password to the phone would be
/// the same kind of sync, so we skip it too.
fn marked_private() -> bool {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::System::DataExchange::{
            IsClipboardFormatAvailable, RegisterClipboardFormatW,
        };
        let markers = [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("CanUploadToCloudClipboard"),
            w!("Clipboard Viewer Ignore"),
        ];
        markers.into_iter().any(|m| unsafe {
            let format = RegisterClipboardFormatW(m);
            format != 0 && IsClipboardFormatAvailable(format).is_ok()
        })
    }
    #[cfg(not(windows))]
    false
}

fn read_clipboard() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

/// Saves a tightly packed BGRA picture as a PNG in Pictures\AndroScreen.
pub fn save_screenshot(bgra: &[u8], width: u32, height: u32) -> Result<PathBuf> {
    let dir = picture_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = format!(
        "Screenshot {}.png",
        chrono::Local::now().format("%Y-%m-%d %H%M%S")
    );
    let path = unique_path(&dir, &name);
    let mut rgba = Vec::with_capacity(bgra.len());
    for i in (0..bgra.len() / 4).map(|p| p * 4) {
        rgba.extend_from_slice(&[bgra[i + 2], bgra[i + 1], bgra[i], 255]);
    }
    let file = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header()?.write_image_data(&rgba)?;
    Ok(path)
}

/// Shared handle used by the reader thread and the stream loop.
pub type SharedClipboard = Option<Arc<ClipboardSync>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\Windows\\x.dll"), "x.dll");
        assert_eq!(safe_file_name("a<b>:c?.txt"), "a_b__c_.txt");
        assert!(safe_file_name("CON.txt").starts_with("file-"));
        assert!(safe_file_name("..").starts_with("file-"));
        assert_eq!(safe_file_name("photo.jpg. "), "photo.jpg");
        assert!(safe_file_name("con .txt").starts_with("file-"));
        assert!(safe_file_name("CONOUT$").starts_with("file-"));
        assert!(safe_file_name("com¹.log").starts_with("file-"));
        assert_eq!(safe_file_name("COM10.txt"), "COM10.txt");
    }

    #[test]
    fn files_round_trip_through_sender_and_receiver() {
        let dir = std::env::temp_dir().join(format!("androscreen-test-{}", std::process::id()));
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("data.bin");
        let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &content).unwrap();

        let mut tx = FileSender::default();
        let list = Transfers::new(|| {});
        tx.add(list.add("Tab", "data.bin", false, 300_000), &src)
            .unwrap();
        let mut rx = FileReceiver::new(dir.join("dst"));
        let mut saved = None;
        while !tx.is_empty() {
            for m in tx.next(100_000, &list) {
                match m {
                    Message::FileOffer(o) => rx.offer(o).unwrap(),
                    Message::FileData { id, data } => rx.data(id, &data).unwrap(),
                    Message::FileEnd { id, complete } => saved = rx.end(id, complete),
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
        assert!(saved.is_some());
        assert_eq!(list.list()[0].state, crate::transfers::State::Done);
        assert_eq!(list.list()[0].done, 300_000);
        assert_eq!(
            std::fs::read(dir.join("dst").join("data.bin")).unwrap(),
            content
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn too_many_files_at_once_are_refused() {
        let dir = std::env::temp_dir().join(format!("androscreen-many-{}", std::process::id()));
        let mut rx = FileReceiver::new(dir.clone());
        for id in 0..MAX_INCOMING as u32 {
            let name = format!("f{id}.txt");
            rx.offer(FileOffer { id, name, size: 1 }).unwrap();
        }
        let extra = FileOffer {
            id: 99,
            name: "x.txt".into(),
            size: 1,
        };
        assert!(rx.offer(extra).is_err());
        drop(rx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_paths_number_duplicates() {
        let dir = std::env::temp_dir().join(format!("androscreen-uniq-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "a.txt"), dir.join("a (2).txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
