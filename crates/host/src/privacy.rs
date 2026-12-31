//! Privacy mode: the PC's own monitors go black while the tablet keeps
//! showing and controlling the desktop.
//!
//! Each monitor gets a black, click-through, always-on-top window that is
//! excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`, Windows 10 2004
//! and later), so Desktop Duplication still sees what is underneath. It ends
//! when the tablet turns it off, the session ends, or someone at the PC
//! presses Ctrl+Alt+P.

/// Blanks the PC's monitors while it exists.
pub struct Privacy {
    #[cfg(windows)]
    inner: imp::Blank,
}

impl Privacy {
    #[cfg(windows)]
    pub fn start() -> Result<Self, String> {
        Ok(Self {
            inner: imp::Blank::start()?,
        })
    }

    #[cfg(not(windows))]
    pub fn start() -> Result<Self, String> {
        Err("Privacy mode works with Windows PCs only.".into())
    }

    /// False once someone at the PC ended it with Ctrl+Alt+P.
    pub fn is_on(&self) -> bool {
        #[cfg(windows)]
        return self.inner.is_on();
        #[cfg(not(windows))]
        false
    }
}

#[cfg(windows)]
impl Drop for Privacy {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::mpsc;
    use windows::core::{w, BOOL};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, DrawTextW, EndPaint, EnumDisplayMonitors, GetMonitorInfoW, GetStockObject,
        SetBkMode, SetTextColor, BLACK_BRUSH, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC,
        HMONITOR, MONITORINFO, PAINTSTRUCT, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, PostThreadMessageW, RegisterClassW, SetLayeredWindowAttributes, SetTimer,
        SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, HWND_TOPMOST,
        LWA_ALPHA, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE,
        WDA_EXCLUDEFROMCAPTURE, WM_HOTKEY, WM_PAINT, WM_QUIT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    pub struct Blank {
        thread_id: u32,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Blank {
        pub fn start() -> Result<Self, String> {
            let (tx, rx) = mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("privacy".into())
                .spawn(move || run(tx))
                .map_err(|e| e.to_string())?;
            match rx.recv() {
                Ok(Ok(thread_id)) => Ok(Self {
                    thread_id,
                    thread: Some(thread),
                }),
                Ok(Err(e)) => {
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => Err("privacy mode could not start".into()),
            }
        }

        pub fn is_on(&self) -> bool {
            self.thread.as_ref().is_some_and(|t| !t.is_finished())
        }

        pub fn stop(&mut self) {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match m {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc: HDC = BeginPaint(h, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x0050_5050));
                let mut text: Vec<u16> =
                    "AndroScreen privacy mode: this PC is used from a tablet. Ctrl+Alt+P shows the screen."
                        .encode_utf16()
                        .collect();
                DrawTextW(
                    dc,
                    &mut text,
                    &mut r,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            WM_TIMER => {
                // Stay above windows that make themselves topmost later.
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, wp, lp),
        }
    }

    unsafe extern "system" fn add_monitor(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<RECT>);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(m, &mut info).as_bool() {
            list.push(info.rcMonitor);
        }
        BOOL(1)
    }

    fn run(ready: mpsc::Sender<Result<u32, String>>) {
        let mut windows = Vec::new();
        let result = unsafe { open(&mut windows) };
        let failed = result.is_err();
        let _ = ready.send(result.map(|_| unsafe { GetCurrentThreadId() }));
        if !failed {
            log::info!("privacy mode on ({} monitors blanked)", windows.len());
            // The way back for someone sitting at the PC.
            unsafe {
                let _ = RegisterHotKey(None, 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'P' as u32);
            }
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_HOTKEY {
                        log::info!("privacy mode ended at the PC (Ctrl+Alt+P)");
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            unsafe {
                let _ = UnregisterHotKey(None, 1);
            }
            log::info!("privacy mode off");
        }
        for h in windows {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }

    unsafe fn open(windows: &mut Vec<HWND>) -> Result<(), String> {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = w!("AndroScreenPrivacy");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        // Fails harmlessly if already registered.
        RegisterClassW(&wc);
        let mut monitors: Vec<RECT> = Vec::new();
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(add_monitor),
            LPARAM(&mut monitors as *mut _ as isize),
        );
        for r in monitors {
            let h = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                class,
                w!("AndroScreen privacy"),
                WS_POPUP,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| format!("creating the privacy window: {e}"))?;
            windows.push(h);
            // A layered window is only drawn (and only accepts a display
            // affinity) once its attributes are set, so set them first.
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            // Without this the window would black out the tablet's picture too.
            if let Err(e) = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) {
                log::warn!("privacy mode: SetWindowDisplayAffinity failed: {e}");
                return Err(format!(
                    "Windows refused to hide the black screen from the capture ({e}). \
                     It needs Windows 10 version 2004 or newer."
                ));
            }
            SetTimer(Some(h), 1, 500, None);
        }
        if windows.is_empty() {
            return Err("no monitor to blank".into());
        }
        Ok(())
    }
}
