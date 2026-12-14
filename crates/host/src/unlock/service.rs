//! The unlock service: runs as LocalSystem, checks the tablet's proof and
//! starts the lock-screen helper. See `super` for the design.

use super::*;
use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ALL_ACCESS,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, CreatePipe, GetNamedPipeClientSessionId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSSessionInfoEx,
    WTSINFOEXW, WTS_SESSIONSTATE_LOCK,
};
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess, CREATE_NO_WINDOW,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

/// What the user's app may do on the pipe: FILE_GENERIC_READ | FILE_WRITE_DATA.
pub const CLIENT_ACCESS: u32 = 0x0012_008B;

/// Unlock sessions last at most this long.
const MAX_SESSION: Duration = Duration::from_secs(600);
/// Wrong proofs allowed per ten minutes before the service refuses all.
const MAX_FAILURES: usize = 5;

static STOP: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<Option<isize>> = Mutex::new(None);
static FAILURES: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
/// One unlock session at a time.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Where the allowed tablet keys are kept (admin-only folder).
pub fn keys_path() -> PathBuf {
    let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
    PathBuf::from(base)
        .join("AndroScreen")
        .join("unlock-keys.json")
}

/// Runs under the Service Control Manager. Returns when the service stops.
pub fn run() -> Result<()> {
    let name = HSTRING::from(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_ptr() as *mut u16),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .context("not started by the Service Control Manager")?;
    Ok(())
}

fn set_state(state: SERVICE_STATUS_CURRENT_STATE) {
    let Some(h) = *STATUS.lock().unwrap() else {
        return;
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(h as _), &status) };
}

unsafe extern "system" fn handler(
    control: u32,
    _event: u32,
    _data: *mut core::ffi::c_void,
    _ctx: *mut core::ffi::c_void,
) -> u32 {
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::SeqCst);
        set_state(SERVICE_STOP_PENDING);
        // Wake the blocked ConnectNamedPipe.
        use std::os::windows::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .access_mode(CLIENT_ACCESS)
            .open(PIPE_NAME);
    }
    0
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = HSTRING::from(SERVICE_NAME);
    let Ok(h) = (unsafe { RegisterServiceCtrlHandlerExW(&name, Some(handler), None) }) else {
        return;
    };
    *STATUS.lock().unwrap() = Some(h.0 as isize);
    set_state(SERVICE_RUNNING);
    if let Err(e) = serve() {
        log::error!("unlock service: {e:#}");
    }
    set_state(SERVICE_STOPPED);
}

/// Accepts the user's AndroScreen on the pipe, one connection per thread.
fn serve() -> Result<()> {
    // SYSTEM full access; interactive users may connect (read/write).
    // Interactive users get FILE_GENERIC_READ | FILE_WRITE_DATA only: not
    // FILE_CREATE_PIPE_INSTANCE (part of GENERIC_WRITE), so they can't add
    // instances of this pipe.
    let sd = security_descriptor(&format!("D:P(A;;GA;;;SY)(A;;{CLIENT_ACCESS:#x};;;IU)"))?;
    let mut first = true;
    while !STOP.load(Ordering::SeqCst) {
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let mut mode: FILE_FLAGS_AND_ATTRIBUTES = PIPE_ACCESS_DUPLEX;
        if first {
            // Fails if someone else created the pipe first (squatting).
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(PIPE_NAME),
                mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                16,
                1 << 20,
                1 << 16,
                0,
                Some(&attrs),
            )
        };
        if pipe.is_invalid() {
            let e = windows::core::Error::from_thread();
            if first {
                // Someone else owns the name: never serve next to them.
                bail!("could not create the pipe: {e}");
            }
            // Too many connections open right now; try again shortly.
            log::info!("pipe instance: {e}");
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        first = false;
        if let Err(e) = unsafe { ConnectNamedPipe(pipe, None) } {
            // ERROR_PIPE_CONNECTED: the client came before we waited.
            if e.code() != windows::Win32::Foundation::ERROR_PIPE_CONNECTED.to_hresult() {
                unsafe {
                    let _ = CloseHandle(pipe);
                }
                continue;
            }
        }
        if STOP.load(Ordering::SeqCst) {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            break;
        }
        let raw = pipe.0 as isize;
        std::thread::spawn(move || {
            let pipe = HANDLE(raw as _);
            let mut session = 0u32;
            let session = unsafe { GetNamedPipeClientSessionId(pipe, &mut session) }
                .ok()
                .map(|()| session);
            let file = unsafe { File::from_raw_handle(raw as _) };
            if let Err(e) = client_session(file, session) {
                log::info!("unlock refused: {e:#}");
            }
        });
    }
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    Ok(())
}

fn security_descriptor(sddl: &str) -> Result<PSECURITY_DESCRIPTOR> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .context("security descriptor")?;
    Ok(sd)
}

fn end(pipe: &mut File, why: &str) {
    let _ = write_frame(pipe, END, why.as_bytes());
}

fn client_session(mut pipe: File, session: Option<u32>) -> Result<()> {
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    if session != Some(console) {
        end(
            &mut pipe,
            "Only the PC's own screen can be unlocked from the tablet.",
        );
        bail!("client is not in the console session ({session:?} vs {console})");
    }
    let hello: Hello = match read_frame(&mut pipe)? {
        Some((HELLO, p)) => serde_json::from_slice(&p)?,
        other => bail!("expected hello, got {:?}", other.map(|f| f.0)),
    };
    if locked_out() {
        end(
            &mut pipe,
            "Too many failed unlock attempts. Try again in a few minutes.",
        );
        bail!("locked out after failed attempts");
    }
    let mut challenge = [0u8; 32];
    getrandom::fill(&mut challenge).map_err(|e| anyhow!("random: {e}"))?;
    write_frame(&mut pipe, CHALLENGE, &challenge)?;
    let proof: Proof = match read_frame(&mut pipe)? {
        Some((PROOF, p)) => serde_json::from_slice(&p)?,
        other => bail!("expected proof, got {:?}", other.map(|f| f.0)),
    };
    let allowed: AllowedKeys = std::fs::read(keys_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let key_ok = allowed
        .keys
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&proof.key));
    let message = androscreen_protocol::pairing::unlock_message(&challenge);
    let sig_ok = from_hex(&proof.signature)
        .is_some_and(|s| crate::identity::verify_device_signature(&proof.key, &message, &s));
    if !key_ok || !sig_ok {
        FAILURES.lock().unwrap().push(Instant::now());
        end(
            &mut pipe,
            if key_ok {
                "The tablet's unlock proof was wrong."
            } else {
                "This tablet isn't allowed to unlock the PC. On the PC, open AndroScreen > Settings and set up unlocking again."
            },
        );
        bail!("proof rejected (key known: {key_ok})");
    }
    if !session_locked(console) {
        end(&mut pipe, "The PC isn't locked.");
        bail!("session {console} is not locked");
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        end(&mut pipe, "Another unlock is already running.");
        bail!("busy");
    }
    log::info!("unlock: starting the lock-screen helper in session {console}");
    let result = run_helper(pipe, console, &hello);
    BUSY.store(false, Ordering::SeqCst);
    result
}

fn locked_out() -> bool {
    let mut f = FAILURES.lock().unwrap();
    f.retain(|t| t.elapsed() < Duration::from_secs(600));
    f.len() >= MAX_FAILURES
}

/// Whether Windows reports the session as locked. A UAC prompt is a secure
/// desktop too but not a locked session.
pub fn session_locked(session: u32) -> bool {
    unsafe {
        let mut buf = PWSTR::null();
        let mut len = 0u32;
        if WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut buf, &mut len).is_err()
            || buf.is_null()
        {
            return false;
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let locked = info.Level == 1
            && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK;
        WTSFreeMemory(buf.0 as _);
        locked
    }
}

struct Child {
    process: HANDLE,
}

impl Drop for Child {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.process, 0);
            let _ = CloseHandle(self.process);
        }
    }
}

fn run_helper(mut pipe: File, session: u32, hello: &Hello) -> Result<()> {
    let exe = std::env::current_exe()?;
    // Pipes to the helper's stdin/stdout; only the child's ends inherit.
    let inherit = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let (mut in_r, mut in_w, mut out_r, mut out_w) = (
        HANDLE::default(),
        HANDLE::default(),
        HANDLE::default(),
        HANDLE::default(),
    );
    unsafe {
        CreatePipe(&mut in_r, &mut in_w, Some(&inherit), 1 << 16)?;
        CreatePipe(&mut out_r, &mut out_w, Some(&inherit), 1 << 20)?;
        use windows::Win32::Foundation::{SetHandleInformation, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
        SetHandleInformation(in_w, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        SetHandleInformation(out_r, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
    }
    let child = unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
        let mut token = HANDLE::default();
        let dup = DuplicateTokenEx(
            own,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        );
        let _ = CloseHandle(own);
        dup?;
        SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const _, 4)?;
        let desktop = HSTRING::from(r"winsta0\Winlogon");
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_ptr() as *mut u16),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: in_r,
            hStdOutput: out_w,
            hStdError: HANDLE::default(),
            ..Default::default()
        };
        let mut cmd: Vec<u16> = format!(
            "\"{}\" --unlock-helper {}x{}",
            exe.display(),
            hello.width.clamp(320, 4096),
            hello.height.clamp(240, 4096)
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let mut pi = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(token),
            &HSTRING::from(exe.as_os_str()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(token);
        let _ = CloseHandle(in_r);
        let _ = CloseHandle(out_w);
        if let Err(e) = created {
            let _ = CloseHandle(in_w);
            let _ = CloseHandle(out_r);
            end(&mut pipe, "The PC could not open its lock screen.");
            return Err(e).context("starting the lock-screen helper");
        }
        let _ = CloseHandle(pi.hThread);
        Child {
            process: pi.hProcess,
        }
    };
    let mut to_helper = unsafe { File::from_raw_handle(in_w.0 as _) };
    let mut from_helper = unsafe { File::from_raw_handle(out_r.0 as _) };

    // Helper -> app: only pictures go out.
    let mut to_app = pipe.try_clone()?;
    let pictures = std::thread::spawn(move || {
        while let Ok(Some((kind, payload))) = read_frame(&mut from_helper) {
            if !matches!(kind, CONFIG | VIDEO) {
                continue;
            }
            if write_frame(&mut to_app, kind, &payload).is_err() {
                break;
            }
        }
        let _ = write_frame(&mut to_app, END, b"");
    });
    // App -> helper: only pointer and keyboard input goes in.
    let started = Instant::now();
    let mut from_app = pipe;
    let inputs = std::thread::spawn(move || {
        while let Ok(Some((kind, payload))) = read_frame(&mut from_app) {
            if started.elapsed() > MAX_SESSION {
                break;
            }
            let ok = kind == INPUT
                && payload.first().is_some_and(|&t| input_allowed(t))
                && androscreen_protocol::Message::parse(payload[0], &payload[1..]).is_ok();
            if ok && write_frame(&mut to_helper, INPUT, &payload).is_err() {
                break;
            }
        }
    });
    let _ = pictures.join();
    drop(child);
    let _ = inputs.join();
    log::info!("unlock: lock-screen helper ended");
    Ok(())
}

/// Whether the unlock service is installed and running (for the app).
pub fn running() -> bool {
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let svc = OpenServiceW(scm, &HSTRING::from(SERVICE_NAME), SERVICE_QUERY_STATUS);
        let mut running = false;
        if let Ok(svc) = svc {
            let mut st = SERVICE_STATUS::default();
            running =
                QueryServiceStatus(svc, &mut st).is_ok() && st.dwCurrentState == SERVICE_RUNNING;
            let _ = CloseServiceHandle(svc);
        }
        let _ = CloseServiceHandle(scm);
        running
    }
}
