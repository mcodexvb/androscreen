//! Screen capture sources.

use crate::convert::BgraFrame;
use crate::input::Rect;
use crate::{Args, SourceKind};
use anyhow::Result;
use std::time::Duration;

#[cfg_attr(not(windows), allow(dead_code))]
mod cursor;
#[cfg(windows)]
mod dxgi;
mod test_pattern;

/// Marks an error where the screen itself can't be captured any more (as
/// opposed to a GPU step failing): the session restarts instead of falling
/// back to CPU conversion.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct CaptureLost;

impl std::fmt::Display for CaptureLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("screen capture lost")
    }
}

impl std::error::Error for CaptureLost {}

pub trait FrameSource {
    /// Size of the frames this source produces.
    fn size(&self) -> (u32, u32);

    /// Waits up to `timeout` for a new frame. `Ok(None)` means nothing changed
    /// on screen in that time.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<BgraFrame<'_>>>;

    /// Where the captured monitor sits on the desktop, for mapping touches.
    /// `None` for sources that aren't a real monitor.
    fn desktop_rect(&self) -> Option<Rect> {
        None
    }

    /// The latest full-size picture (tightly packed BGRA, without the
    /// pointer), for screenshots.
    fn snapshot(&self) -> Option<(Vec<u8>, u32, u32)> {
        None
    }

    /// Whether the PC is locked (Win+L), so there is no picture to send
    /// until it is unlocked.
    fn locked(&self) -> bool {
        false
    }

    /// The GPU device the pictures live on, when it can do video work
    /// (GPU conversion and a hardware encoder that reads textures).
    #[cfg(windows)]
    fn d3d_device(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        None
    }

    /// Like `next_frame`, but the picture stays on the GPU: scaled and
    /// converted to an NV12 texture of `dst` size (pointer included).
    /// Only for sources that have a `d3d_device`.
    #[cfg(windows)]
    fn next_texture(
        &mut self,
        _timeout: Duration,
        _dst: (u32, u32),
    ) -> Result<Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>> {
        anyhow::bail!("this source has no GPU pictures")
    }
}

/// Opens the source picked on the command line. `device` overrides the
/// monitor (used for the virtual monitor in extend mode).
pub fn open(args: &Args, device: Option<&str>) -> Result<Box<dyn FrameSource>> {
    match args.source {
        SourceKind::TestPattern => Ok(Box::new(test_pattern::TestPattern::new(
            1920, 1080, args.fps,
        ))),
        SourceKind::Screen => open_screen(args.display, device),
    }
}

#[cfg(windows)]
fn open_screen(display: usize, device: Option<&str>) -> Result<Box<dyn FrameSource>> {
    let target = match device {
        Some(d) => dxgi::Target::Device(d.to_string()),
        None => dxgi::Target::Index(display),
    };
    match dxgi::DesktopDuplication::new(target.clone()) {
        Ok(d) => Ok(Box::new(d)),
        // Connected while the PC is locked: nothing can be captured until
        // the unlock, so wait for it (and offer unlocking from the tablet)
        // instead of failing the connection.
        Err(e) if dxgi::pc_locked() || dxgi::refused_by_secure_desktop(&e) => {
            log::info!("the PC is locked; the picture starts after the unlock ({e:#})");
            Ok(Box::new(WhenUnlocked {
                target,
                inner: None,
            }))
        }
        Err(e) => Err(e),
    }
}

/// A screen that couldn't be opened because the PC is locked; opens it once
/// the PC is unlocked and then behaves exactly like it.
#[cfg(windows)]
struct WhenUnlocked {
    target: dxgi::Target,
    inner: Option<dxgi::DesktopDuplication>,
}

#[cfg(windows)]
impl WhenUnlocked {
    fn ready(&mut self, timeout: Duration) -> Option<&mut dxgi::DesktopDuplication> {
        if self.inner.is_none() {
            if dxgi::pc_locked() {
                std::thread::sleep(timeout.min(Duration::from_millis(500)));
                return None;
            }
            match dxgi::DesktopDuplication::new(self.target.clone()) {
                Ok(d) => {
                    log::info!("the PC is unlocked; starting the picture");
                    self.inner = Some(d);
                }
                Err(e) => {
                    log::debug!("capture not ready yet: {e:#}");
                    std::thread::sleep(timeout.min(Duration::from_millis(500)));
                    return None;
                }
            }
        }
        self.inner.as_mut()
    }
}

#[cfg(windows)]
impl FrameSource for WhenUnlocked {
    fn size(&self) -> (u32, u32) {
        self.inner.as_ref().map_or((1920, 1080), |d| d.size())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<BgraFrame<'_>>> {
        match self.ready(timeout) {
            Some(d) => d.next_frame(timeout),
            None => Ok(None),
        }
    }

    fn desktop_rect(&self) -> Option<Rect> {
        self.inner.as_ref().and_then(|d| d.desktop_rect())
    }

    fn snapshot(&self) -> Option<(Vec<u8>, u32, u32)> {
        self.inner.as_ref().and_then(|d| d.snapshot())
    }

    fn locked(&self) -> bool {
        self.inner.as_ref().is_none_or(|d| d.locked())
    }

    fn d3d_device(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        self.inner.as_ref().and_then(|d| d.d3d_device())
    }

    fn next_texture(
        &mut self,
        timeout: Duration,
        dst: (u32, u32),
    ) -> Result<Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>> {
        match self.ready(timeout) {
            Some(d) => d.next_texture(timeout, dst),
            None => Ok(None),
        }
    }
}

/// Set in the lock-screen helper, which runs on the secure desktop on
/// purpose: there a secure input desktop isn't a reason to wait.
#[cfg(windows)]
pub static ON_SECURE_DESKTOP: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
pub fn on_secure_desktop() {
    ON_SECURE_DESKTOP.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The main monitor (the lock screen shows there).
#[cfg(windows)]
pub fn open_primary() -> Result<Box<dyn FrameSource>> {
    Ok(Box::new(dxgi::DesktopDuplication::new(
        dxgi::Target::Primary,
    )?))
}

/// Whether the desktop getting input is the lock screen or another secure
/// desktop (UAC).
#[cfg(windows)]
pub fn input_desktop_is_secure() -> bool {
    dxgi::input_desktop_is_secure()
}

#[cfg(not(windows))]
fn open_screen(_display: usize, _device: Option<&str>) -> Result<Box<dyn FrameSource>> {
    anyhow::bail!("screen capture is only implemented on Windows so far; use --source test-pattern")
}

/// Human-readable list of monitors, in `--display` index order.
pub fn list_displays() -> Result<Vec<String>> {
    #[cfg(windows)]
    {
        dxgi::list_displays()
    }
    #[cfg(not(windows))]
    {
        Ok(vec![
            "(screen capture is Windows-only for now; use --source test-pattern)".into(),
        ])
    }
}
