//! The shared memory that carries the tablet's camera picture from the
//! AndroScreen app to its Windows virtual camera (which Windows runs inside
//! its camera service, a different process and session).
//!
//! Layout: a 64-byte [`Header`], then one NV12 picture of `WIDTH` x `HEIGHT`.
//! The writer bumps `seq` to an odd number, writes the picture, then bumps it
//! to the next even number (a seqlock); readers retry if it changed while
//! they copied.

use std::sync::atomic::{AtomicU64, Ordering};

pub const MAGIC: u32 = u32::from_le_bytes(*b"ASCM");
pub const VERSION: u32 = 1;
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
pub const FPS: u32 = 30;
pub const HEADER_SIZE: usize = 64;
pub const FRAME_SIZE: usize = (WIDTH * HEIGHT * 3 / 2) as usize;
pub const TOTAL_SIZE: usize = HEADER_SIZE + FRAME_SIZE;
/// CLSID of the virtual camera's media source (crates/vcam), as text.
pub const CLSID: &str = "{D4DA8CD2-7536-423B-99C5-459D19737171}";
/// CLSID of the DirectShow camera filter (crates/vcam, for Windows 10 and
/// desktop apps that use DirectShow), as text.
pub const CLSID_DSHOW: &str = "{773F820F-2866-4804-B570-DCA9FC3E30F2}";
/// Name the camera has in apps.
pub const FRIENDLY_NAME: &str = "AndroScreen Camera";
/// Base name of the file mapping; see [`names`].
pub const NAME: &str = "AndroScreenCamera";
/// A picture older than this counts as "no camera" (the virtual camera shows
/// its placeholder instead of a frozen frame).
pub const STALE_MS: u64 = 2000;

#[repr(C)]
pub struct Header {
    pub magic: u32,
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub seq: AtomicU64,
    /// Milliseconds since the Unix epoch when the last picture was written.
    pub written_ms: AtomicU64,
    _pad: [u8; HEADER_SIZE - 32],
}

const _: () = assert!(std::mem::size_of::<Header>() == HEADER_SIZE);

/// Mapping names to try, most preferred first: the global namespace (only
/// creatable with admin rights), then the user's session.
pub fn names(session: u32) -> [String; 2] {
    [
        format!("Global\\{NAME}"),
        format!("Session\\{session}\\{NAME}"),
    ]
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Writes pictures into a mapped region of [`TOTAL_SIZE`] bytes.
pub struct Writer {
    base: *mut u8,
}

// The region is shared memory; the seqlock makes concurrent reads safe.
unsafe impl Send for Writer {}

impl Writer {
    /// # Safety
    /// `base` must point to at least [`TOTAL_SIZE`] writable bytes, 8-byte
    /// aligned, that stay mapped while this writer lives.
    pub unsafe fn new(base: *mut u8) -> Self {
        let h = &mut *(base as *mut Header);
        h.magic = MAGIC;
        h.version = VERSION;
        h.width = WIDTH;
        h.height = HEIGHT;
        Self { base }
    }

    fn header(&self) -> &Header {
        unsafe { &*(self.base as *const Header) }
    }

    /// Publishes one NV12 picture of [`FRAME_SIZE`] bytes.
    pub fn write(&mut self, nv12: &[u8]) {
        let n = nv12.len().min(FRAME_SIZE);
        let h = self.header();
        let s = h.seq.load(Ordering::Relaxed);
        h.seq.store(s | 1, Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        unsafe { std::ptr::copy_nonoverlapping(nv12.as_ptr(), self.base.add(HEADER_SIZE), n) };
        std::sync::atomic::fence(Ordering::Release);
        h.written_ms.store(now_ms(), Ordering::Release);
        h.seq.store((s | 1) + 1, Ordering::Release);
    }

    /// Marks the picture as gone (the tablet stopped its camera).
    pub fn clear(&mut self) {
        self.header().written_ms.store(0, Ordering::Release);
    }
}

/// What [`read`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Got {
    /// `out` now holds the latest picture.
    Picture,
    /// The writer was busy with the next picture; `out` may be half
    /// overwritten, so the caller should show its previous picture.
    Busy,
    /// There is no fresh picture (the camera is off or stalled).
    Nothing,
}

/// Copies the latest picture into `out` ([`FRAME_SIZE`] bytes).
///
/// # Safety
/// `base` must point to a mapped region of at least [`TOTAL_SIZE`] bytes.
pub unsafe fn read(base: *const u8, out: &mut [u8]) -> Got {
    let h = &*(base as *const Header);
    if h.magic != MAGIC || h.version != VERSION || h.width != WIDTH || h.height != HEIGHT {
        return Got::Nothing;
    }
    // A picture takes well under a millisecond to write, so wait a little
    // for the writer instead of giving up at once.
    for attempt in 0..20 {
        let s1 = h.seq.load(Ordering::Acquire);
        if s1 & 1 == 1 {
            if attempt < 10 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            continue;
        }
        let written = h.written_ms.load(Ordering::Acquire);
        if written == 0 || now_ms().saturating_sub(written) > STALE_MS {
            return Got::Nothing;
        }
        let n = out.len().min(FRAME_SIZE);
        std::ptr::copy_nonoverlapping(base.add(HEADER_SIZE), out.as_mut_ptr(), n);
        std::sync::atomic::fence(Ordering::Acquire);
        if h.seq.load(Ordering::Acquire) == s1 {
            return Got::Picture;
        }
    }
    Got::Busy
}

/// A neutral dark picture for when the tablet's camera is off.
pub fn placeholder(out: &mut [u8]) {
    let y = (WIDTH * HEIGHT) as usize;
    out[..y].fill(32);
    out[y..].fill(128);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read() {
        let mut mem = vec![0u64; TOTAL_SIZE / 8 + 1];
        let base = mem.as_mut_ptr() as *mut u8;
        let mut w = unsafe { Writer::new(base) };
        let mut out = vec![0u8; FRAME_SIZE];
        assert_eq!(unsafe { read(base, &mut out) }, Got::Nothing);
        let frame = vec![77u8; FRAME_SIZE];
        w.write(&frame);
        assert_eq!(unsafe { read(base, &mut out) }, Got::Picture);
        assert_eq!(out, frame);
        w.clear();
        assert_eq!(unsafe { read(base, &mut out) }, Got::Nothing);
    }

    #[test]
    fn a_busy_writer_is_not_reported_as_no_picture() {
        let mut mem = vec![0u64; TOTAL_SIZE / 8 + 1];
        let base = mem.as_mut_ptr() as *mut u8;
        let mut w = unsafe { Writer::new(base) };
        w.write(&vec![1u8; FRAME_SIZE]);
        // The writer is half way through the next picture.
        let h = w.header();
        h.seq
            .store(h.seq.load(Ordering::Relaxed) | 1, Ordering::Release);
        let mut out = vec![0u8; FRAME_SIZE];
        assert_eq!(unsafe { read(base, &mut out) }, Got::Busy);
    }
}
