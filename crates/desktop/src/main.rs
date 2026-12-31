//! AndroScreen desktop app: runs the host in the background with a tray
//! icon, a settings window, and a pairing dialog.

// No console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod approver;
mod logger;
mod qr;
mod settings;

use androscreen_host::approve::Approver;
use androscreen_host::identity::{config_dir, Identity, PairedDevices};
use androscreen_host::server::Host;
use androscreen_host::service::{Event, FileTarget, Observer, Service};
use androscreen_host::transfers::Transfer;
use androscreen_host::{adb, list_displays, server_config, Args, TlsServerConfig};
use approver::{GuiApprover, PairingRequest};
use clap::Parser;
use serde::Serialize;
use settings::Settings;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, Wry};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

/// Live status shown in the window and the tray.
#[derive(Debug, Clone, Default, Serialize)]
struct Status {
    /// The person turned sharing on.
    sharing: bool,
    /// The host is listening for phones.
    listening: bool,
    port: u16,
    /// Connected phone, if any.
    device: Option<String>,
    width: u32,
    height: u32,
    extend: bool,
    fps: f64,
    kbps: f64,
    /// Why sharing stopped or the last session failed.
    error: Option<String>,
    /// A warning about the current session (e.g. mirroring instead of extending).
    notice: Option<String>,
    /// USB (adb reverse) state: None = off, Some(Ok) / Some(Err(message)).
    usb: Option<Result<(), String>>,
    /// Addresses a paired tablet can use from the internet.
    internet: Vec<String>,
    /// The router opened a port for us (UPnP).
    upnp: bool,
    /// Why the internet way in may not work, if we know.
    internet_note: String,
}

struct App {
    dir: PathBuf,
    identity: Identity,
    tls: Arc<TlsServerConfig>,
    paired: Arc<PairedDevices>,
    approver: Arc<GuiApprover>,
    settings: Mutex<Settings>,
    service: Mutex<Option<Service>>,
    status: Mutex<Status>,
    toggle_item: Mutex<Option<MenuItem<Wry>>>,
    /// The tablet picked on the Files page (None: the first one ready).
    file_target: Mutex<Option<u64>>,
}

#[derive(Serialize)]
struct PairedView {
    name: String,
    paired_at: u64,
}

#[derive(Serialize)]
struct Snapshot {
    version: &'static str,
    pc_name: String,
    fingerprint: String,
    windows: bool,
    settings: Settings,
    status: Status,
    paired: Vec<PairedView>,
    displays: Vec<String>,
    autostart: bool,
    pairing: Option<PairingRequest>,
    log: Vec<String>,
    /// "Scan to connect" QR code (SVG), or empty without a network address.
    qr_svg: String,
    /// The virtual camera is installed.
    camera_ready: bool,
    /// The "unlock from the tablet" service is installed and running.
    unlock_ready: bool,
    /// Which of the free drivers some features need are installed.
    drivers: androscreen_host::drivers::Drivers,
}

/// Checks the drivers at most every ten seconds (listing audio devices
/// takes a moment), so one installed meanwhile shows up by itself.
fn drivers() -> androscreen_host::drivers::Drivers {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, androscreen_host::drivers::Drivers)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    match *cache {
        Some((at, d)) if at.elapsed() < Duration::from_secs(10) => d,
        _ => {
            let d = androscreen_host::drivers::check();
            *cache = Some((Instant::now(), d));
            d
        }
    }
}

/// Installs the Virtual Display Driver with winget, in a console window the
/// person can watch (winget and Windows ask there for their OK). Without
/// winget, opens the download page instead.
#[tauri::command]
fn install_display_driver() -> Result<String, String> {
    #[cfg(windows)]
    {
        let winget = std::process::Command::new("winget")
            .arg("--version")
            .creation_flags_no_window()
            .output()
            .is_ok_and(|o| o.status.success());
        if !winget {
            open_download("display".into())?;
            return Ok("winget isn't available, so the download page opened instead.".into());
        }
        std::process::Command::new("cmd.exe")
            .args([
                "/c",
                "start",
                "Install Virtual Display Driver",
                "cmd.exe",
                "/k",
                androscreen_host::drivers::DISPLAY_DRIVER_WINGET,
            ])
            .spawn()
            .map_err(|e| format!("could not start winget: {e}"))?;
        Ok("Follow the window that opened. If it added an app called Virtual Driver Control, open it and click Install. Then connect the tablet again.".into())
    }
    #[cfg(not(windows))]
    Err("The Virtual Display Driver is for Windows.".into())
}

#[cfg(windows)]
trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl NoWindow for std::process::Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(0x0800_0000)
    }
}

/// Opens a driver's official download page in the browser. Only the
/// known pages: the window can't make this open any other address.
#[tauri::command]
fn open_download(driver: String) -> Result<(), String> {
    let url = androscreen_host::drivers::download_page(&driver).ok_or("unknown driver")?;
    #[cfg(windows)]
    std::process::Command::new("explorer.exe")
        .arg(url)
        .spawn()
        .map_err(|e| format!("could not open the browser: {e}"))?;
    #[cfg(not(windows))]
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map_err(|e| format!("could not open the browser: {e}"))?;
    Ok(())
}

fn changed(app: &AppHandle) {
    let _ = app.emit("changed", ());
    refresh_tray(app);
}

fn refresh_tray(app: &AppHandle) {
    let state = app.state::<App>();
    let status = state.status.lock().unwrap().clone();
    let tip = match (&status.device, status.sharing, status.listening) {
        (Some(d), _, _) => format!("AndroScreen: connected to {d}"),
        (None, true, true) => "AndroScreen: waiting for a phone".to_string(),
        (None, true, false) => "AndroScreen: not running (see the window)".to_string(),
        (None, false, _) => "AndroScreen: sharing is off".to_string(),
    };
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(&tip));
    }
    if let Some(item) = state.toggle_item.lock().unwrap().as_ref() {
        let _ = item.set_text(if status.sharing {
            "Stop sharing"
        } else {
            "Start sharing"
        });
    };
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Feeds host events into the status.
struct StatusObserver(AppHandle);

impl Observer for StatusObserver {
    fn event(&self, event: Event) {
        let app = &self.0;
        if event == Event::Transfers {
            // Several times a second while files move, and sometimes from
            // inside `Service::send_files`: only tell the window, which
            // fetches the list with `get_files`.
            let _ = app.emit("transfers", ());
            return;
        }
        let state = app.state::<App>();
        {
            let mut s = state.status.lock().unwrap();
            match event {
                Event::Listening { port, .. } => {
                    s.listening = true;
                    s.port = port;
                }
                Event::Pairing { .. } | Event::Transfers => {}
                Event::Connected {
                    device,
                    width,
                    height,
                    extend,
                } => {
                    if extend {
                        s.notice = None;
                    }
                    s.device = Some(device);
                    s.width = width;
                    s.height = height;
                    s.extend = extend;
                    s.fps = 0.0;
                    s.kbps = 0.0;
                    s.error = None;
                }
                Event::Notice { message } => s.notice = Some(message),
                Event::Stats { fps, kbps } => {
                    s.fps = fps;
                    s.kbps = kbps;
                }
                Event::Disconnected { error, .. } => {
                    s.device = None;
                    s.fps = 0.0;
                    s.kbps = 0.0;
                    if error.is_some() {
                        s.error = error;
                    }
                }
                Event::Internet {
                    addresses,
                    upnp,
                    note,
                } => {
                    s.internet = addresses;
                    s.upnp = upnp;
                    s.internet_note = note;
                }
                Event::Stopped => {
                    s.listening = false;
                    s.internet.clear();
                }
            }
        }
        changed(app);
    }
}

fn start_sharing(app: &AppHandle) {
    let state = app.state::<App>();
    let settings = state.settings.lock().unwrap().clone();
    let mut service = state.service.lock().unwrap();
    if let Some(old) = service.take() {
        old.stop();
    }
    {
        let mut s = state.status.lock().unwrap();
        *s = Status {
            sharing: true,
            ..Status::default()
        };
    }
    let result = Args::try_parse_from(settings.host_args())
        .map_err(anyhow::Error::from)
        .and_then(|args| {
            let host = Host {
                identity: state.identity.clone(),
                paired: state.paired.clone(),
                tls: state.tls.clone(),
                approver: state.approver.clone() as Arc<dyn Approver>,
            };
            Service::start(args, host, Arc::new(StatusObserver(app.clone())))
        });
    match result {
        Ok(s) => *service = Some(s),
        Err(e) => {
            log::error!("could not start sharing: {e:#}");
            state.status.lock().unwrap().error = Some(format!("{e:#}"));
        }
    }
    drop(service);
    if settings.usb {
        let app = app.clone();
        std::thread::spawn(move || check_usb(&app));
    }
    changed(app);
}

fn stop_sharing(app: &AppHandle) {
    let state = app.state::<App>();
    if let Some(s) = state.service.lock().unwrap().take() {
        s.stop();
    }
    *state.status.lock().unwrap() = Status::default();
    changed(app);
}

/// Sets up `adb reverse` if a phone is plugged in. Cheap enough to repeat
/// every few seconds, so plugging the cable in later just works.
fn check_usb(app: &AppHandle) {
    let state = app.state::<App>();
    let settings = state.settings.lock().unwrap().clone();
    let (sharing, connected) = {
        let s = state.status.lock().unwrap();
        (s.sharing && s.listening, s.device.is_some())
    };
    if !sharing || !settings.usb || connected {
        return;
    }
    let result = adb::reverse(&settings.adb_path, settings.port).map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("could not run") {
            "adb was not found. Install Android platform-tools or set its path.".to_string()
        } else {
            "No phone on USB (plug it in and allow USB debugging).".to_string()
        }
    });
    let mut s = state.status.lock().unwrap();
    if s.usb != Some(result.clone()) {
        if result.is_ok() {
            log::info!("phone found on USB; it can connect now");
        }
        s.usb = Some(result);
        drop(s);
        changed(app);
    }
}

#[tauri::command]
// Async so it runs off the window's thread: listing monitors and network
// addresses takes a moment, and the window refreshes every two seconds.
async fn get_state(app: AppHandle, state: State<'_, App>) -> Result<Snapshot, String> {
    let fp = state.identity.fingerprint_hex().to_uppercase();
    let fingerprint = fp
        .as_bytes()
        .chunks(4)
        .take(8)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    // Before building the snapshot: its fields hold the settings lock until
    // the end of the statement, so locking it again in there would deadlock.
    let qr_svg = {
        let addrs = qr::local_addresses();
        if addrs.is_empty() {
            String::new()
        } else {
            let port = state.settings.lock().unwrap().port;
            let internet = state.status.lock().unwrap().internet.clone();
            let link = qr::link(
                &addrs,
                &internet,
                port,
                &state.identity.name,
                &state.identity.fingerprint_hex(),
            );
            qr::svg(&link).unwrap_or_default()
        }
    };
    Ok(Snapshot {
        version: env!("CARGO_PKG_VERSION"),
        pc_name: state.identity.name.clone(),
        fingerprint,
        windows: cfg!(windows),
        settings: state.settings.lock().unwrap().clone(),
        status: state.status.lock().unwrap().clone(),
        paired: state
            .paired
            .list()
            .into_iter()
            .map(|d| PairedView {
                name: d.name,
                paired_at: d.paired_at,
            })
            .collect(),
        displays: list_displays().unwrap_or_default(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        pairing: state.approver.pending(),
        log: logger::recent(),
        qr_svg,
        camera_ready: camera::is_set_up(),
        unlock_ready: unlock::is_set_up(),
        drivers: drivers(),
    })
}

#[tauri::command]
fn save_settings(app: AppHandle, state: State<'_, App>, settings: Settings) -> Result<(), String> {
    settings.save(&state.dir).map_err(|e| format!("{e:#}"))?;
    let restart = {
        let mut current = state.settings.lock().unwrap();
        let differs = current.without_permissions() != settings.without_permissions();
        if let Some(service) = state.service.lock().unwrap().as_ref() {
            service.set_permissions(
                settings.allow_input,
                settings.share_clipboard,
                settings.allow_files,
                settings.allow_sound,
            );
        }
        *current = settings;
        differs && state.status.lock().unwrap().sharing
    };
    if restart {
        log::info!("settings changed; restarting sharing");
        // Commands run on the UI thread, and stopping waits for the server
        // thread, which itself needs the UI thread (tray updates). Do it elsewhere.
        std::thread::spawn(move || start_sharing(&app));
    } else {
        changed(&app);
    }
    Ok(())
}

#[tauri::command]
fn set_sharing(app: AppHandle, on: bool) {
    // Not on the UI thread: see save_settings.
    std::thread::spawn(move || {
        if on {
            start_sharing(&app);
        } else {
            stop_sharing(&app);
        }
    });
}

#[tauri::command]
fn remove_paired(app: AppHandle, state: State<'_, App>, index: usize) -> Result<(), String> {
    if let Some(name) = state.paired.remove(index).map_err(|e| format!("{e:#}"))? {
        log::info!("unpaired \"{name}\"");
    }
    changed(&app);
    Ok(())
}

#[tauri::command]
fn answer_pairing(state: State<'_, App>, id: u64, accept: bool) {
    state.approver.answer(id, accept);
}

#[tauri::command]
fn set_autostart(app: AppHandle, on: bool) -> Result<(), String> {
    let al = app.autolaunch();
    let r = if on { al.enable() } else { al.disable() };
    r.map_err(|e| e.to_string())?;
    changed(&app);
    Ok(())
}

/// What the Files page shows.
#[derive(Serialize)]
struct FilesView {
    /// Tablets that can take files now; the first is the default.
    targets: Vec<FileTarget>,
    /// The one files go to.
    target: Option<u64>,
    /// Newest first.
    transfers: Vec<Transfer>,
}

// Async like get_state: sending holds the service for a moment.
#[tauri::command]
async fn get_files(state: State<'_, App>) -> Result<FilesView, String> {
    let (targets, mut transfers) = match state.service.lock().unwrap().as_ref() {
        Some(s) => (s.file_targets(), s.transfers().list()),
        None => Default::default(),
    };
    transfers.reverse();
    let mut chosen = state.file_target.lock().unwrap();
    if chosen.is_some_and(|c| !targets.iter().any(|t| t.id == c)) {
        *chosen = None;
    }
    Ok(FilesView {
        target: chosen.or(targets.first().map(|t| t.id)),
        targets,
        transfers,
    })
}

#[tauri::command]
fn choose_file_target(state: State<'_, App>, id: u64) {
    *state.file_target.lock().unwrap() = Some(id);
}

/// Cancels one file, or all of them.
#[tauri::command]
async fn cancel_transfer(state: State<'_, App>, id: Option<u64>) -> Result<(), String> {
    let transfers = state
        .service
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.transfers());
    if let Some(t) = transfers {
        match id {
            Some(id) => t.cancel(id),
            None => t.cancel_all(),
        }
    }
    Ok(())
}

#[tauri::command]
async fn clear_transfers(state: State<'_, App>) -> Result<(), String> {
    let transfers = state
        .service
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.transfers());
    if let Some(t) = transfers {
        t.clear_finished();
    }
    Ok(())
}

/// Opens the folder where files from the tablet are saved. Never opens a
/// received file itself.
#[tauri::command]
async fn open_received_folder() -> Result<(), String> {
    let dir = androscreen_host::share::download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let opener = if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(&dir)
        .spawn()
        .map_err(|e| format!("could not open {}: {e}", dir.display()))?;
    Ok(())
}

/// Sends files to the tablet chosen on the Files page.
fn send_files(app: &AppHandle, paths: Vec<PathBuf>) -> Result<String, String> {
    if paths.is_empty() {
        return Ok(String::new());
    }
    let state = app.state::<App>();
    let service = state.service.lock().unwrap();
    let Some(s) = service.as_ref() else {
        return Err("Sharing is off.".into());
    };
    let n = paths.len();
    let target = *state.file_target.lock().unwrap();
    let device = s.send_files(paths, target).map_err(|e| e.to_string())?;
    Ok(if n == 1 {
        format!("Sending 1 file to {device}. It goes to Downloads/AndroScreen there.")
    } else {
        format!("Sending {n} files to {device}. They go to Downloads/AndroScreen there.")
    })
}

/// Lets the person pick files, then sends them to the phone.
#[tauri::command]
async fn pick_and_send_files(app: AppHandle) -> Result<String, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Send files to the phone")
        .pick_files()
        .await;
    let paths: Vec<PathBuf> = picked
        .unwrap_or_default()
        .into_iter()
        .map(|f| f.path().to_path_buf())
        .collect();
    send_files(&app, paths)
}

/// Adds a Windows Firewall rule that lets AndroScreen accept phones on every
/// network type. Hotspots usually count as "public", where the rule Windows
/// creates on first run (private only) doesn't apply. Asks for admin rights.
#[tauri::command]
async fn allow_all_networks() -> Result<String, String> {
    firewall::allow_all_networks()
}

/// Installs the virtual camera (copies its DLL where only admins can change
/// it, then registers it). Asks for admin rights.
#[tauri::command]
async fn setup_camera(app: AppHandle) -> Result<String, String> {
    use tauri::Manager;
    let dll = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join(camera::DLL);
    camera::setup(&dll)
}

#[tauri::command]
async fn remove_camera() -> Result<String, String> {
    camera::remove()
}

/// Installs the service that lets paired tablets unlock this PC's lock
/// screen, allowing the tablets paired now. Asks for admin rights.
#[tauri::command]
async fn setup_unlock(app: AppHandle) -> Result<String, String> {
    use tauri::Manager;
    let state = app.state::<App>();
    let keys: Vec<String> = state
        .paired
        .list()
        .into_iter()
        .filter_map(|d| d.device_key)
        .collect();
    let exe = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join(unlock::EXE);
    unlock::setup(&exe, &keys)
}

#[tauri::command]
async fn remove_unlock() -> Result<String, String> {
    unlock::remove()
}

/// Runs a batch script with admin rights (one Windows prompt) and returns its
/// exit code; 1223 means the prompt was declined.
#[cfg(windows)]
mod elevated {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Runs a batch script as administrator (one UAC prompt). Returns the
    /// script's exit code, or 1223 if the prompt was declined.
    ///
    /// The script never sits in a folder this user can write to: it travels
    /// inside the elevated PowerShell's encoded command, which writes it into
    /// a fresh folder under Windows\Temp that only administrators can open,
    /// runs it and deletes it. Before, it went through %TEMP%, where another
    /// program running as this user could swap it between writing and the
    /// UAC prompt.
    pub fn run(name: &str, script: &str) -> Result<Option<i32>, String> {
        let inner = format!(
            "$ErrorActionPreference = 'Stop'\n\
             $d = Join-Path $env:SystemRoot ('Temp\\androscreen-' + [guid]::NewGuid())\n\
             New-Item -ItemType Directory -Path $d | Out-Null\n\
             & icacls.exe $d /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' | Out-Null\n\
             if ($LASTEXITCODE -ne 0) {{ exit 5 }}\n\
             $f = Join-Path $d '{name}.cmd'\n\
             [IO.File]::WriteAllBytes($f, [Convert]::FromBase64String('{script}'))\n\
             & cmd.exe /d /c $f\n\
             $code = $LASTEXITCODE\n\
             Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue\n\
             exit $code\n",
            name = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>(),
            script = base64(script.as_bytes()),
        );
        let encoded: Vec<u8> = inner.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let ps = format!(
            "try {{ $p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -Wait -PassThru \
             -ArgumentList '-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand','{}'; \
             exit $p.ExitCode }} catch {{ exit 1223 }}",
            base64(&encoded)
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| e.to_string())?;
        Ok(status.code())
    }

    fn base64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for c in data.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= c.len() {
                    out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[cfg(test)]
    #[test]
    fn base64_matches_rfc4648() {
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    /// Paths go into a batch script inside double quotes.
    pub fn safe_path(p: &str) -> Result<(), String> {
        if p.contains(['"', '\'', '%', '^', '&', '|', '<', '>', '!']) {
            Err(format!("unexpected path: {p}"))
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
mod camera {
    use std::path::{Path, PathBuf};

    pub const DLL: &str = "androscreen_vcam.dll";

    fn dir() -> PathBuf {
        let pf = std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into());
        PathBuf::from(pf).join("AndroScreen")
    }

    /// One file per version: an app that has the camera open keeps its DLL
    /// locked, so an update never overwrites the file in use.
    fn installed() -> PathBuf {
        dir().join(format!(
            "androscreen_vcam-{}.dll",
            env!("CARGO_PKG_VERSION")
        ))
    }

    fn all_installed() -> Vec<PathBuf> {
        std::fs::read_dir(dir())
            .map(|d| {
                d.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        n.starts_with("androscreen_vcam") && n.ends_with(".dll")
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_set_up() -> bool {
        !all_installed().is_empty()
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        match (std::fs::read(a), std::fs::read(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }

    pub fn setup(src: &Path) -> Result<String, String> {
        if !src.exists() {
            return Err(
                "The camera part is missing from this install. Reinstall AndroScreen.".into(),
            );
        }
        let dst_path = installed();
        let src = src.display().to_string();
        let dir = dir().display().to_string();
        let dst = dst_path.display().to_string();
        let name = dst_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(DLL)
            .to_string();
        super::elevated::safe_path(&src)?;
        super::elevated::safe_path(&dst)?;
        // Program Files, not the per-user install folder: Windows' camera
        // service and other apps load this DLL, so ordinary programs must not
        // be able to replace it.
        let copy = if same_file(Path::new(&src), &dst_path) {
            String::new()
        } else {
            format!("copy /y \"{src}\" \"{dst}\" >nul || exit /b 3\r\n")
        };
        // Older versions are unregistered by registering this one (same
        // CLSIDs); delete their files unless an app still has them open.
        let script = format!(
            "@echo off\r\n\
             if not exist \"{dir}\" mkdir \"{dir}\" || exit /b 2\r\n\
             {copy}\
             regsvr32 /s \"{dst}\" || exit /b 4\r\n\
             for %%f in (\"{dir}\\androscreen_vcam*.dll\") do if /i not \"%%~nxf\"==\"{name}\" del /f /q \"%%f\" >nul 2>&1\r\n\
             exit /b 0\r\n"
        );
        match super::elevated::run("camera", &script)? {
            Some(0) => {
                log::info!("camera: set up at {dst}");
                Ok("Done. Turn on \"Camera to PC\" on the tablet.".into())
            }
            Some(1223) => Err("Not changed: the Windows prompt was declined.".into()),
            Some(3) => Err("Could not copy the camera into Program Files.".into()),
            Some(4) => Err("Windows refused to register the camera.".into()),
            other => Err(format!("Could not set up the camera (code {other:?}).")),
        }
    }

    pub fn remove() -> Result<String, String> {
        let dir = dir().display().to_string();
        super::elevated::safe_path(&dir)?;
        let script = format!(
            "@echo off\r\n\
             for %%f in (\"{dir}\\androscreen_vcam*.dll\") do regsvr32 /u /s \"%%f\"\r\n\
             for %%f in (\"{dir}\\androscreen_vcam*.dll\") do del /f /q \"%%f\" >nul 2>&1\r\n\
             exit /b 0\r\n"
        );
        match super::elevated::run("camera", &script)? {
            Some(0) if is_set_up() => Ok("The camera was removed. Its file goes away once apps using it are closed and you click Remove again.".into()),
            Some(0) => Ok("The AndroScreen camera was removed.".into()),
            Some(1223) => Err("Not changed: the Windows prompt was declined.".into()),
            other => Err(format!("Could not remove the camera (code {other:?}).")),
        }
    }
}

#[cfg(windows)]
mod unlock {
    use std::path::{Path, PathBuf};

    pub const EXE: &str = "androscreen-unlock.exe";
    const SERVICE: &str = androscreen_host::unlock::SERVICE_NAME;

    fn installed() -> PathBuf {
        let pf = std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into());
        PathBuf::from(pf).join("AndroScreen").join(EXE)
    }

    pub fn is_set_up() -> bool {
        androscreen_host::unlock::service::running()
    }

    pub fn setup(src: &Path, keys: &[String]) -> Result<String, String> {
        if !src.exists() {
            return Err(
                "The unlock part is missing from this install. Reinstall AndroScreen.".into(),
            );
        }
        if keys.is_empty() {
            return Err(
                "Pair a tablet first (with this app version), then set up unlocking.".into(),
            );
        }
        // Keys are hex, so they are safe inside the script.
        if keys
            .iter()
            .any(|k| !k.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err("A paired tablet has an unexpected key; pair it again.".into());
        }
        let list = serde_json::to_string(&androscreen_host::unlock::AllowedKeys {
            keys: keys.to_vec(),
        })
        .map_err(|e| e.to_string())?;
        let src = src.display().to_string();
        let dst = installed().display().to_string();
        let keys_file = androscreen_host::unlock::service::keys_path();
        let data = keys_file.parent().unwrap().display().to_string();
        let keys_file = keys_file.display().to_string();
        for p in [&src, &dst, &data] {
            super::elevated::safe_path(p)?;
        }
        let dir = installed().parent().unwrap().display().to_string();
        // The program goes into Program Files and the key list into a
        // ProgramData folder only administrators and SYSTEM can change:
        // the service runs as SYSTEM, so nothing this user can write may
        // decide what it runs or whom it lets in.
        let script = format!(
            "@echo off\r\n\
             sc stop {SERVICE} >nul 2>&1\r\n\
             ping -n 3 127.0.0.1 >nul\r\n\
             if not exist \"{dir}\" mkdir \"{dir}\" || exit /b 2\r\n\
             copy /y \"{src}\" \"{dst}\" >nul || exit /b 3\r\n\
             if not exist \"{data}\" mkdir \"{data}\" || exit /b 2\r\n\
             icacls \"{data}\" /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F *S-1-5-32-545:(OI)(CI)RX >nul || exit /b 5\r\n\
             >\"{keys_file}\" echo {list}\r\n\
             sc query {SERVICE} >nul 2>&1\r\n\
             if errorlevel 1 (\r\n\
               sc create {SERVICE} binPath= \"\\\"{dst}\\\" --unlock-service\" start= auto obj= LocalSystem DisplayName= \"AndroScreen unlock from tablet\" >nul || exit /b 4\r\n\
             ) else (\r\n\
               sc config {SERVICE} binPath= \"\\\"{dst}\\\" --unlock-service\" start= auto obj= LocalSystem >nul || exit /b 4\r\n\
             )\r\n\
             sc description {SERVICE} \"Lets your paired AndroScreen tablets show and unlock this PC's lock screen.\" >nul\r\n\
             sc start {SERVICE} >nul || exit /b 6\r\n\
             exit /b 0\r\n"
        );
        match super::elevated::run("unlock", &script)? {
            Some(0) => {
                log::info!("unlock: service set up for {} tablet(s)", keys.len());
                Ok(format!(
                    "Done. {} paired tablet(s) can now unlock this PC: lock it, then tap Unlock on the tablet.",
                    keys.len()
                ))
            }
            Some(1223) => Err("Not changed: the Windows prompt was declined.".into()),
            Some(3) => Err("Could not copy the unlock service into Program Files.".into()),
            Some(4) => Err("Windows refused to create the unlock service.".into()),
            Some(6) => Err("The unlock service was installed but did not start.".into()),
            other => Err(format!("Could not set up unlocking (code {other:?}).")),
        }
    }

    pub fn remove() -> Result<String, String> {
        let dst = installed().display().to_string();
        let keys_file = androscreen_host::unlock::service::keys_path()
            .display()
            .to_string();
        super::elevated::safe_path(&dst)?;
        super::elevated::safe_path(&keys_file)?;
        let script = format!(
            "@echo off\r\n\
             sc stop {SERVICE} >nul 2>&1\r\n\
             ping -n 3 127.0.0.1 >nul\r\n\
             sc delete {SERVICE} >nul 2>&1\r\n\
             del /f /q \"{keys_file}\" >nul 2>&1\r\n\
             del /f /q \"{dst}\" >nul 2>&1\r\n\
             exit /b 0\r\n"
        );
        match super::elevated::run("unlock", &script)? {
            Some(0) => Ok("Unlocking from the tablet is turned off.".into()),
            Some(1223) => Err("Not changed: the Windows prompt was declined.".into()),
            other => Err(format!(
                "Could not remove the unlock service (code {other:?})."
            )),
        }
    }
}

#[cfg(not(windows))]
mod unlock {
    pub const EXE: &str = "androscreen-unlock.exe";
    pub fn is_set_up() -> bool {
        false
    }
    pub fn setup(_: &std::path::Path, _: &[String]) -> Result<String, String> {
        Err("Unlocking from the tablet is only available on Windows.".into())
    }
    pub fn remove() -> Result<String, String> {
        Ok("Nothing to do on this system.".into())
    }
}

#[cfg(not(windows))]
mod camera {
    pub const DLL: &str = "androscreen_vcam.dll";
    pub fn is_set_up() -> bool {
        false
    }
    pub fn setup(_: &std::path::Path) -> Result<String, String> {
        Err("The virtual camera is only available on Windows.".into())
    }
    pub fn remove() -> Result<String, String> {
        Ok("Nothing to do on this system.".into())
    }
}

#[cfg(windows)]
mod firewall {
    pub fn allow_all_networks() -> Result<String, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = exe.display().to_string();
        if exe.contains('"') || exe.contains('\'') {
            return Err("unexpected program path".into());
        }
        // Windows' own rules for this program may block public networks (if
        // the first-run prompt was cancelled), and block rules win, so replace them.
        let script = format!(
            "@echo off\r\n\
             netsh advfirewall firewall delete rule name=all program=\"{exe}\" >nul 2>&1\r\n\
             netsh advfirewall firewall add rule name=\"AndroScreen\" dir=in action=allow program=\"{exe}\" enable=yes profile=any >nul || exit /b 1\r\n"
        );
        match super::elevated::run("firewall", &script)? {
            Some(0) => {
                log::info!("firewall: AndroScreen allowed on all networks");
                Ok("Done. Phones can now connect on any network.".into())
            }
            Some(1223) => Err("Not changed: the Windows prompt was declined.".into()),
            other => Err(format!("Could not change the firewall (code {other:?}).")),
        }
    }
}

#[cfg(not(windows))]
mod firewall {
    pub fn allow_all_networks() -> Result<String, String> {
        Ok("Nothing to do on this system.".into())
    }
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open AndroScreen", true, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "toggle", "Stop sharing", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &toggle, &sep, &quit])?;
    *app.state::<App>().toggle_item.lock().unwrap() = Some(toggle);
    let mut builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("AndroScreen")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window(app),
            "toggle" => {
                let sharing = app.state::<App>().status.lock().unwrap().sharing;
                let app = app.clone();
                // Stopping can take a moment; keep the menu responsive.
                std::thread::spawn(move || {
                    if sharing {
                        stop_sharing(&app)
                    } else {
                        start_sharing(&app)
                    }
                });
            }
            "quit" => {
                let app = app.clone();
                std::thread::spawn(move || {
                    // Ends the session cleanly so the virtual monitor goes away.
                    stop_sharing(&app);
                    app.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn main() {
    let dir = match config_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("AndroScreen: {e:#}");
            std::process::exit(1);
        }
    };
    logger::init(&dir);
    log::info!("AndroScreen {} starting", env!("CARGO_PKG_VERSION"));
    let start_hidden = std::env::args().any(|a| a == "--minimized");

    let setup_dir = dir.clone();
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app)
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_settings,
            set_sharing,
            remove_paired,
            answer_pairing,
            set_autostart,
            allow_all_networks,
            setup_camera,
            remove_camera,
            setup_unlock,
            remove_unlock,
            open_download,
            install_display_driver,
            pick_and_send_files,
            get_files,
            choose_file_target,
            cancel_transfer,
            clear_transfers,
            open_received_folder
        ])
        .setup(move |app| {
            let dir = setup_dir;
            let identity = Identity::load_or_create(&dir)?;
            let tls = server_config(&identity)?;
            let paired = Arc::new(PairedDevices::load(&dir)?);
            let handle = app.handle().clone();
            let approver = Arc::new(GuiApprover::new(move |req| {
                if req.is_some() {
                    show_window(&handle);
                    if let Some(w) = handle.get_webview_window("main") {
                        let _ = w.request_user_attention(Some(tauri::UserAttentionType::Critical));
                    }
                }
                changed(&handle);
            }));
            let settings = Settings::load(&dir);
            let share_now = settings.start_sharing_on_launch;
            app.manage(App {
                dir,
                identity,
                tls,
                paired,
                approver,
                settings: Mutex::new(settings),
                service: Mutex::new(None),
                status: Mutex::new(Status::default()),
                toggle_item: Mutex::new(None),
                file_target: Mutex::new(None),
            });
            build_tray(app.handle())?;
            if share_now {
                start_sharing(app.handle());
            } else {
                refresh_tray(app.handle());
            }
            // Set the logo on the window explicitly, so the taskbar button
            // never falls back to a blank icon.
            if let (Some(w), Some(icon)) = (
                app.get_webview_window("main"),
                app.default_window_icon().cloned(),
            ) {
                let _ = w.set_icon(icon);
            }
            if start_hidden {
                // Started with Windows: on the taskbar, but out of the way.
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.minimize();
                    let _ = w.show();
                }
            } else {
                show_window(app.handle());
            }
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(5));
                check_usb(&handle);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps AndroScreen running: minimized, so it
            // stays on the taskbar (Windows often tucks new tray icons away
            // under the ^ arrow, where people don't find them). Quit is in
            // the tray menu.
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let _ = window.minimize();
                }
                // Files dropped on the window go to the phone.
                tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                    let result = send_files(window.app_handle(), paths.clone());
                    // The window switches to the Files page to show it.
                    let _ = window.emit("send-result", result.unwrap_or_else(|e| e));
                }
                _ => {}
            }
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        log::error!("AndroScreen failed: {e}");
        std::process::exit(1);
    }
}
