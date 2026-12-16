//! Talking to the Virtual Display Driver on Windows.

use super::settings::add_resolution;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{SetDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_EXTEND};
use windows::Win32::Foundation::POINTL;
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_NORESET, CDS_TYPE,
    CDS_UPDATEREGISTRY, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICE_PRIMARY_DEVICE, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT,
    DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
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
    /// Creates (or reuses) a VDD monitor, makes sure it extends the desktop,
    /// and sets it to `width`x`height`. With `keep`, the monitor stays after
    /// the session ends.
    ///
    /// Only displays driven by the Virtual Display Driver are ever touched;
    /// the PC's own monitors keep their modes.
    pub fn create(width: u32, height: u32, keep: bool) -> Result<Self> {
        let settings = settings_path();
        if !driver_installed() {
            bail!(
                "Second screen needs the Virtual Display Driver, which isn't installed. \
                 Use Install in AndroScreen on the PC. If you installed it with winget and \
                 this still shows, open the \"Virtual Driver Control\" app it added and \
                 click Install there, then connect again."
            );
        }
        // Without its settings file the driver uses its built-in modes; the
        // closest one is used then.
        // Both ways round, so the tablet can turn later without restarting
        // the driver.
        let settings_changed = settings.exists()
            && (ensure_resolution(&settings, width, height)
                | ensure_resolution(&settings, height, width));
        if !settings.exists() {
            log::warn!(
                "{} not found; the virtual monitor uses the driver's built-in resolutions",
                settings.display()
            );
        }

        // SETDISPLAYCOUNT restarts the driver, which also makes it reload its
        // settings. Skip it when the monitor is already there and nothing changed,
        // so an existing setup isn't disturbed.
        if settings_changed || classify(&list_adapters()) == Vdd::Missing {
            send_command("SETDISPLAYCOUNT 1")?;
            // The old monitor (if any) disappears and comes back; don't pick it
            // up before the restart.
            std::thread::sleep(Duration::from_millis(2000));
        }
        let device_name = wait_for_extended(width, height)?;
        log::info!("virtual monitor {device_name} extends the desktop");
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
        // Only take it off the desktop. The driver (v25.7) crashes when its
        // monitor count is set to 0, and Windows disables it after a few
        // crashes, so the monitor stays in the driver, detached and unused.
        detach_all();
        // Windows may re-attach it while settling; catch that for a moment.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(500));
            detach_all();
        }
        match classify(&list_adapters()) {
            Vdd::Ready(name) => log::warn!(
                "the virtual monitor {name} is still part of the desktop; press Win+P and \
                 choose \"PC screen only\" to remove it"
            ),
            Vdd::Cloned => log::warn!(
                "Windows is duplicating a screen onto the unused virtual monitor; press Win+P \
                 and choose \"PC screen only\" to stop it"
            ),
            _ => log::info!("virtual monitor taken off the desktop"),
        }
    }
}

/// Called while no phone is connected: an attached VDD monitor is then an
/// invisible screen that the mouse and new windows can wander into.
pub fn tidy() {
    if matches!(classify(&list_adapters()), Vdd::Ready(_)) {
        log::info!("taking the unused virtual monitor off the desktop");
        detach_all();
    }
}

/// Takes every Virtual Display Driver display off the desktop. Other
/// displays are not touched.
fn detach_all() {
    let attached: Vec<String> = list_adapters()
        .into_iter()
        .filter(|a| a.attached && is_vdd_adapter(a))
        .map(|a| a.name)
        .collect();
    if attached.is_empty() {
        return;
    }
    for device in &attached {
        log::info!("taking the virtual monitor {device} off the desktop");
        let name = wide(device);
        // A 0x0 mode at the origin is how Windows detaches a display.
        let dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            dmFields: DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT,
            ..Default::default()
        };
        let r = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(name.as_ptr()),
                Some(&dm),
                None,
                CDS_UPDATEREGISTRY | CDS_NORESET,
                None,
            )
        };
        if r != DISP_CHANGE_SUCCESSFUL {
            log::debug!("detaching {device} failed (code {})", r.0);
        }
    }
    unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
}

/// Where the driver reads its settings: the folder in the registry value
/// HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver\VDDPATH (set by its
/// installers), else C:\VirtualDisplayDriver, as the driver itself does.
fn settings_path() -> PathBuf {
    if let Some(p) = std::env::var_os("ANDROSCREEN_VDD_SETTINGS") {
        return PathBuf::from(p);
    }
    match registry_folder() {
        Some(dir) => PathBuf::from(dir).join("vdd_settings.xml"),
        None => PathBuf::from(DEFAULT_SETTINGS),
    }
}

fn registry_folder() -> Option<String> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let mut buf = [0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\MikeTheTech\\VirtualDisplayDriver"),
            w!("VDDPATH"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    let s = s.trim_end_matches('\0').trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Signs that Windows has the driver, whichever installer was used and
/// wherever it keeps its settings.
fn driver_file_present() -> bool {
    let windir =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()));
    // The file the driver's INF copies in.
    if windir.join("System32\\drivers\\UMDF\\MttVDD.dll").exists() {
        return true;
    }
    // The driver package in the driver store (pnputil /add-driver).
    let in_store = std::fs::read_dir(windir.join("System32\\DriverStore\\FileRepository"))
        .map(|dir| {
            dir.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("mttvdd.inf_")
            })
        })
        .unwrap_or(false);
    in_store || umdf_service_registered() || pipe_open()
}

/// The UMDF host registers the driver's service here when it is installed.
fn umdf_service_registered() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    };
    let mut key = HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\WUDF\\Services\\MttVDD"),
            Some(0),
            KEY_READ,
            &mut key,
        )
    }
    .is_ok();
    if ok {
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    ok
}

/// The running driver's control pipe.
fn pipe_open() -> bool {
    std::fs::read_dir(r"\\.\pipe\")
        .map(|dir| {
            dir.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("MTTVirtualDisplayPipe")
            })
        })
        .unwrap_or(false)
}

/// Adds the phone's resolution to VDD's list if needed. Returns true if the
/// file changed. If it can't be written we fall back to the closest mode VDD
/// already offers.
fn ensure_resolution(path: &PathBuf, width: u32, height: u32) -> bool {
    let xml = match std::fs::read_to_string(path) {
        Ok(x) => x,
        Err(e) => {
            log::warn!("could not read {}: {e}", path.display());
            return false;
        }
    };
    let Some(updated) = add_resolution(&xml, width, height, 60) else {
        return false;
    };
    match std::fs::write(path, updated) {
        Ok(()) => {
            log::info!("added {width}x{height} to the virtual display's resolutions");
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            log::warn!(
                "can't add {width}x{height} to {} without administrator rights; using the closest \
                 available size instead. Run AndroScreen once as administrator to get an exact fit.",
                path.display()
            );
            false
        }
        Err(e) => {
            log::warn!("could not update {}: {e}", path.display());
            false
        }
    }
}

fn send_command(cmd: &str) -> Result<()> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE)
        .map_err(|e| {
            log::debug!("opening {PIPE}: {e}");
            anyhow::anyhow!(
                "The display driver has stopped. Restart it in Device Manager > Display \
                 adapters > Virtual Display Driver (Disable device, then Enable device), or \
                 restart the PC."
            )
        })?;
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

/// A display source (`\\.\DISPLAYn`) and the monitors Windows lists on it.
#[derive(Debug, Clone)]
struct Adapter {
    name: String,
    description: String,
    attached: bool,
    primary: bool,
    monitor_ids: Vec<String>,
}

fn list_adapters() -> Vec<Adapter> {
    let mut out = Vec::new();
    unsafe {
        let mut i = 0;
        loop {
            let mut adapter = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut adapter, 0).as_bool() {
                break;
            }
            i += 1;
            let mut monitor_ids = Vec::new();
            let mut j = 0;
            loop {
                let mut monitor = DISPLAY_DEVICEW {
                    cb: size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR(adapter.DeviceName.as_ptr()), j, &mut monitor, 0)
                    .as_bool()
                {
                    break;
                }
                j += 1;
                monitor_ids.push(wide_to_string(&monitor.DeviceID));
            }
            out.push(Adapter {
                name: wide_to_string(&adapter.DeviceName),
                description: wide_to_string(&adapter.DeviceString),
                attached: (adapter.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 != 0,
                primary: (adapter.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE).0 != 0,
                monitor_ids,
            });
        }
    }
    out
}

/// True only for a display source that belongs to the Virtual Display
/// Driver: never the primary display, never one that also drives a real
/// monitor (as happens when Windows duplicates the screen).
fn is_vdd_adapter(a: &Adapter) -> bool {
    let is_vdd_monitor = |id: &String| is_vdd_monitor(id);
    let vdd_description = a
        .description
        .to_ascii_lowercase()
        .contains("virtual display");
    !a.primary
        && a.monitor_ids.iter().all(is_vdd_monitor)
        && (vdd_description || a.monitor_ids.iter().any(is_vdd_monitor))
}

/// Where the virtual monitor stands.
#[derive(Debug, Clone, PartialEq)]
enum Vdd {
    /// No virtual monitor yet.
    Missing,
    /// It extends the desktop as this display.
    Ready(String),
    /// It exists but isn't part of the desktop (this display source).
    Detached(String),
    /// Windows shows the same picture on it as on a real screen ("Duplicate").
    Cloned,
}

fn is_vdd_monitor(id: &str) -> bool {
    id.to_ascii_uppercase().contains(MONITOR_ID)
}

fn classify(adapters: &[Adapter]) -> Vdd {
    if let Some(a) = adapters
        .iter()
        .find(|a| a.attached && is_vdd_adapter(a) && !a.monitor_ids.is_empty())
    {
        return Vdd::Ready(a.name.clone());
    }
    if adapters
        .iter()
        .any(|a| a.attached && a.monitor_ids.iter().any(|m| is_vdd_monitor(m)))
    {
        return Vdd::Cloned;
    }
    match adapters.iter().find(|a| !a.attached && is_vdd_adapter(a)) {
        Some(a) => Vdd::Detached(a.name.clone()),
        None => Vdd::Missing,
    }
}

fn current_state() -> Vdd {
    let adapters = list_adapters();
    for a in &adapters {
        log::debug!(
            "display {} \"{}\" attached={} primary={} monitors={:?}",
            a.name,
            a.description,
            a.attached,
            a.primary,
            a.monitor_ids
        );
    }
    let state = classify(&adapters);
    log::debug!("virtual monitor state: {state:?}");
    state
}

fn wait_for(timeout: Duration, mut done: impl FnMut(&Vdd) -> bool) -> Vdd {
    let start = Instant::now();
    loop {
        let state = current_state();
        if done(&state) || start.elapsed() > timeout {
            return state;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Waits for the virtual monitor and makes it extend the desktop. Returns its
/// display name.
fn wait_for_extended(width: u32, height: u32) -> Result<String> {
    let state = wait_for(Duration::from_secs(15), |s| *s != Vdd::Missing);
    match state {
        Vdd::Ready(name) => return Ok(name),
        Vdd::Missing => bail!(
            "the virtual monitor did not appear within 15s (check that \"Virtual Display \
             Driver\" is enabled in Device Manager)"
        ),
        Vdd::Detached(name) => {
            attach(&name, width, height);
            if let Vdd::Ready(name) =
                wait_for(Duration::from_secs(5), |s| matches!(s, Vdd::Ready(_)))
            {
                return Ok(name);
            }
        }
        Vdd::Cloned => log::info!("Windows is duplicating a screen onto the virtual monitor"),
    }
    // A whole-topology switch to "Extend": stops duplication and gives every
    // screen its own picture. Removing the virtual monitor later lets Windows
    // go back to the PC's usual layout.
    log::info!("switching Windows to \"Extend these displays\"");
    let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
    if r != 0 {
        log::warn!("SetDisplayConfig(EXTEND) returned {r}");
    }
    match wait_for(Duration::from_secs(10), |s| matches!(s, Vdd::Ready(_))) {
        Vdd::Ready(name) => Ok(name),
        other => bail!(
            "Windows did not extend the desktop onto the virtual monitor ({other:?}). Press \
             Win+P, choose Extend, then connect again"
        ),
    }
}

/// Right edge of the current desktop, from the displays attached to it.
fn desktop_right_edge() -> i32 {
    let mut right = 0;
    for a in list_adapters().iter().filter(|a| a.attached) {
        if let Some(dm) = current_mode(&a.name) {
            let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
            right = right.max(pos.x + dm.dmPelsWidth as i32);
        }
    }
    right
}

fn current_mode(device: &str) -> Option<DEVMODEW> {
    let name = wide(device);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
        .as_bool()
        .then_some(dm)
}

/// Asks Windows to add a detached virtual monitor to the desktop, to the
/// right of the existing screens, touching no other display.
fn attach(device: &str, width: u32, height: u32) {
    let x = desktop_right_edge();
    log::info!("attaching the virtual monitor {device} to the desktop at x={x}");
    let name = wide(device);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmFields: DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT,
        dmPelsWidth: width,
        dmPelsHeight: height,
        ..Default::default()
    };
    dm.Anonymous1.Anonymous2.dmPosition = POINTL { x, y: 0 };
    let staged = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(name.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        )
    };
    if staged == DISP_CHANGE_SUCCESSFUL {
        // Apply the staged change (only the virtual monitor's entry changed).
        unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    } else {
        log::debug!("staging the virtual monitor failed (code {})", staged.0);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Sets the exact size if offered, otherwise the largest mode that fits the
/// phone, preferring the phone's aspect ratio.
fn set_mode(device: &str, width: u32, height: u32) -> Result<()> {
    // Never change the mode of a real monitor.
    if !list_adapters()
        .iter()
        .any(|a| a.name == device && is_vdd_adapter(a))
    {
        bail!("refusing to change {device}: it is not a Virtual Display Driver monitor");
    }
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

/// Whether the Virtual Display Driver is installed: its settings file is
/// there (the installer puts it there) or Windows lists its display.
pub fn driver_installed() -> bool {
    settings_path().exists() || driver_file_present() || list_adapters().iter().any(is_vdd_adapter)
}

/// Turns the virtual monitor `device` (portrait or landscape) to
/// `width`x`height`.
pub fn resize(device: &str, width: u32, height: u32) -> Result<()> {
    set_mode(device, width, height)?;
    // Give Windows a moment to finish the mode switch before capturing.
    std::thread::sleep(Duration::from_millis(500));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{classify, is_vdd_adapter, pick_mode, Adapter, Vdd};

    fn adapter(desc: &str, primary: bool, monitors: &[&str]) -> Adapter {
        Adapter {
            name: r"\\.\DISPLAY1".into(),
            description: desc.into(),
            attached: true,
            primary,
            monitor_ids: monitors.iter().map(|m| m.to_string()).collect(),
        }
    }

    fn named(name: &str, desc: &str, attached: bool, primary: bool, monitors: &[&str]) -> Adapter {
        Adapter {
            name: name.into(),
            attached,
            ..adapter(desc, primary, monitors)
        }
    }

    #[test]
    fn classifies_the_layouts_seen_on_the_test_laptop() {
        let vdd = r"MONITOR\MTT1337\{4d36e96e}\0001";
        let panel = r"MONITOR\BOE07F6\{4d36e96e}\0000";
        let amd = "AMD Radeon(TM) Graphics";
        let drv = "Virtual Display Driver";
        // Duplicate: the virtual monitor hangs off the panel's source.
        let cloned = [
            named("D1", amd, true, true, &[vdd, panel]),
            named("D6", drv, false, false, &[]),
        ];
        assert_eq!(classify(&cloned), Vdd::Cloned);
        let detached = [
            named("D1", amd, true, true, &[panel]),
            named("D6", drv, false, false, &[vdd]),
        ];
        assert_eq!(classify(&detached), Vdd::Detached("D6".into()));
        let extended = [
            named("D1", amd, true, true, &[panel]),
            named("D6", drv, true, false, &[vdd]),
        ];
        assert_eq!(classify(&extended), Vdd::Ready("D6".into()));
        let missing = [named("D1", amd, true, true, &[panel])];
        assert_eq!(classify(&missing), Vdd::Missing);
    }

    #[test]
    fn only_virtual_display_sources_are_picked() {
        let vdd = r"MONITOR\MTT1337\{4d36e96e}\0001";
        let laptop = r"MONITOR\BOE0B7A\{4d36e96e}\0000";
        assert!(is_vdd_adapter(&adapter(
            "Virtual Display Driver",
            false,
            &[vdd]
        )));
        // The laptop panel, even while it duplicates onto the virtual monitor.
        assert!(!is_vdd_adapter(&adapter(
            "AMD Radeon(TM) Graphics",
            true,
            &[vdd, laptop]
        )));
        assert!(!is_vdd_adapter(&adapter(
            "AMD Radeon(TM) Graphics",
            true,
            &[vdd]
        )));
        assert!(!is_vdd_adapter(&adapter(
            "AMD Radeon(TM) Graphics",
            false,
            &[laptop]
        )));
        assert!(!is_vdd_adapter(&adapter(
            "AMD Radeon(TM) Graphics",
            false,
            &[]
        )));
    }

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
