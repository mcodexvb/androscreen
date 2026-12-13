//! Talking to the Virtual Display Driver on Windows.

use super::settings::add_resolution;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY,
    DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_DISPLAY_SETTINGS_MODE,
};

const PIPE: &str = r"\\.\pipe\MTTVirtualDisplayPipe";
/// PnP ID of VDD's monitors ("MTT", product 0x1337), from its EDID.
const MONITOR_ID: &str = "MTT1337";
const DEFAULT_SETTINGS: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";

pub struct VirtualMonitor {
    device_name: String,
    keep: bool,
}

impl VirtualMonitor {
    /// Creates (or reuses) a VDD monitor and sets it to `width`x`height`.
    /// With `keep`, the monitor stays after the session ends.
    pub fn create(width: u32, height: u32, keep: bool) -> Result<Self> {
        let settings = settings_path();
        if !settings.exists() {
            bail!(
                "extend mode needs the Virtual Display Driver, which isn't installed \
                 ({} not found). Install it with:\n  winget install --id=VirtualDrivers.Virtual-Display-Driver -e",
                settings.display()
            );
        }
        ensure_resolution(&settings, width, height);

        // SETDISPLAYCOUNT also makes the driver reload its settings.
        send_command("SETDISPLAYCOUNT 1")?;
        let device_name = wait_for_monitor(Duration::from_secs(15))?;
        log::info!("virtual monitor {device_name} is up");
        set_mode(&device_name, width, height)?;
        // Give Windows a moment to finish the mode switch before capturing.
        std::thread::sleep(Duration::from_millis(800));
        Ok(Self { device_name, keep })
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }
}

impl Drop for VirtualMonitor {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        match send_command("SETDISPLAYCOUNT 0") {
            Ok(()) => log::info!("virtual monitor removed"),
            Err(e) => log::warn!("could not remove the virtual monitor: {e:#}"),
        }
    }
}

fn settings_path() -> PathBuf {
    std::env::var_os("ANDROSCREEN_VDD_SETTINGS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SETTINGS))
}

/// Adds the phone's resolution to VDD's list if needed. Writing there needs
/// administrator rights; without them we fall back to the closest mode VDD
/// already offers.
fn ensure_resolution(path: &PathBuf, width: u32, height: u32) {
    let xml = match std::fs::read_to_string(path) {
        Ok(x) => x,
        Err(e) => {
            log::warn!("could not read {}: {e}", path.display());
            return;
        }
    };
    let Some(updated) = add_resolution(&xml, width, height, 60) else {
        return;
    };
    match std::fs::write(path, updated) {
        Ok(()) => log::info!("added {width}x{height} to the virtual display's resolutions"),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => log::warn!(
            "can't add {width}x{height} to {} without administrator rights; using the closest \
             available size instead. Run AndroScreen once as administrator to get an exact fit.",
            path.display()
        ),
        Err(e) => log::warn!("could not update {}: {e}", path.display()),
    }
}

fn send_command(cmd: &str) -> Result<()> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE)
        .context("connecting to the Virtual Display Driver (is it installed and enabled in Device Manager?)")?;
    let bytes: Vec<u8> = cmd.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    pipe.write_all(&bytes)
        .with_context(|| format!("sending {cmd} to the Virtual Display Driver"))?;
    log::debug!("sent {cmd} to the Virtual Display Driver");
    Ok(())
}

fn wide_to_string(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// Finds an active display whose monitor is a VDD monitor.
fn find_vdd_display() -> Option<String> {
    unsafe {
        let mut i = 0;
        loop {
            let mut adapter = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut adapter, 0).as_bool() {
                return None;
            }
            i += 1;
            if (adapter.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 == 0 {
                continue;
            }
            let mut monitor = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if EnumDisplayDevicesW(PCWSTR(adapter.DeviceName.as_ptr()), 0, &mut monitor, 0)
                .as_bool()
                && wide_to_string(&monitor.DeviceID).contains(MONITOR_ID)
            {
                return Some(wide_to_string(&adapter.DeviceName));
            }
        }
    }
}

fn wait_for_monitor(timeout: Duration) -> Result<String> {
    let start = Instant::now();
    loop {
        if let Some(name) = find_vdd_display() {
            return Ok(name);
        }
        if start.elapsed() > timeout {
            bail!(
                "the virtual monitor did not appear within {}s",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Sets the exact size if offered, otherwise the largest mode that fits the
/// phone, preferring the phone's aspect ratio.
fn set_mode(device: &str, width: u32, height: u32) -> Result<()> {
    let name = wide(device);
    let mut modes = Vec::new();
    unsafe {
        let mut i = 0;
        loop {
            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if !EnumDisplaySettingsW(
                PCWSTR(name.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(i),
                &mut dm,
            )
            .as_bool()
            {
                break;
            }
            modes.push((dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency));
            i += 1;
        }
    }
    let (w, h, hz) = pick_mode(&modes, width, height)
        .with_context(|| format!("the virtual monitor offers no display modes ({device})"))?;
    if (w, h) != (width, height) {
        log::warn!("{width}x{height} isn't available on the virtual monitor; using {w}x{h}");
    }
    let dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY,
        dmPelsWidth: w,
        dmPelsHeight: h,
        dmDisplayFrequency: hz,
        ..Default::default()
    };
    let r = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(name.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    if r != DISP_CHANGE_SUCCESSFUL {
        bail!(
            "Windows refused to set {w}x{h} on the virtual monitor (code {})",
            r.0
        );
    }
    log::info!("virtual monitor set to {w}x{h} @ {hz} Hz");
    Ok(())
}

/// Exact size at 60 Hz (or the highest rate) if present; otherwise the largest
/// area that fits, with the closest aspect ratio as tie-breaker.
fn pick_mode(modes: &[(u32, u32, u32)], width: u32, height: u32) -> Option<(u32, u32, u32)> {
    let exact = modes.iter().filter(|m| m.0 == width && m.1 == height);
    if let Some(m) = exact
        .clone()
        .find(|m| m.2 == 60)
        .or_else(|| exact.max_by_key(|m| m.2))
    {
        return Some(*m);
    }
    let aspect = width as f64 / height.max(1) as f64;
    modes
        .iter()
        .filter(|m| m.0 <= width && m.1 <= height)
        .max_by(|a, b| {
            let area = |m: &(u32, u32, u32)| (m.0 as u64) * (m.1 as u64);
            let skew = |m: &(u32, u32, u32)| ((m.0 as f64 / m.1.max(1) as f64) - aspect).abs();
            area(a)
                .cmp(&area(b))
                .then(
                    skew(b)
                        .partial_cmp(&skew(a))
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then((a.2 == 60).cmp(&(b.2 == 60)))
        })
        .copied()
}

#[cfg(test)]
mod tests {
    use super::pick_mode;

    #[test]
    fn picks_exact_or_best_fit() {
        let modes = [
            (1920, 1080, 60),
            (1920, 1080, 120),
            (2560, 1440, 60),
            (1600, 1200, 60),
            (1280, 800, 60),
        ];
        assert_eq!(pick_mode(&modes, 1920, 1080), Some((1920, 1080, 60)));
        // 2000x1200 tablet: biggest that fits is 1920x1080 (2.07 MP) over 1600x1200 (1.92 MP).
        assert_eq!(pick_mode(&modes, 2000, 1200), Some((1920, 1080, 60)));
        assert_eq!(pick_mode(&modes, 800, 600), None);
    }
}
