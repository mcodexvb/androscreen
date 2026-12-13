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
    Ok(Box::new(dxgi::DesktopDuplication::new(target)?))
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
