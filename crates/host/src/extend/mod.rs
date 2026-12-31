//! Extend mode: the phone becomes a real extra monitor.
//!
//! Windows only creates monitors through display drivers, so this uses the
//! open-source Virtual Display Driver (VDD, MIT licence,
//! <https://github.com/VirtualDrivers/Virtual-Display-Driver>), which must be
//! installed once (`winget install --id=VirtualDrivers.Virtual-Display-Driver -e`).
//!
//! For each session we make sure VDD offers the phone's exact resolution,
//! ask it for one monitor, set that monitor to the phone's size, and stream
//! it. When the phone disconnects the virtual monitor is removed again, so
//! windows move back to the real screens.

pub mod settings;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use self::windows::{driver_installed, resize, tidy, VirtualMonitor};

/// Takes an unused virtual monitor off the desktop (the driver attaches one
/// by itself when it starts). Nothing to do on other platforms.
#[cfg(not(windows))]
pub fn tidy() {}

/// Nothing to turn on other platforms.
#[cfg(not(windows))]
pub fn resize(_device: &str, _width: u32, _height: u32) -> anyhow::Result<()> {
    Ok(())
}

/// Stub so the rest of the code compiles on other platforms.
#[cfg(not(windows))]
pub struct VirtualMonitor;

#[cfg(not(windows))]
impl VirtualMonitor {
    pub fn create(_width: u32, _height: u32, _keep: bool) -> anyhow::Result<Self> {
        anyhow::bail!("extend mode needs Windows and the Virtual Display Driver")
    }

    pub fn device_name(&self) -> &str {
        ""
    }
}

#[cfg(not(windows))]
impl Drop for VirtualMonitor {
    fn drop(&mut self) {}
}
