//! Windows input injection through synthetic pointer devices
//! (`CreateSyntheticPointerDevice` + `InjectSyntheticPointerInput`, Windows
//! 10 1809+). Unlike mouse emulation, apps see real touch and pen input:
//! multi-finger gestures, pen pressure, hover and the barrel button.

use super::{Flags, Injector, MouseAction, PenSample, TouchContact, MAX_CONTACTS};
use androscreen_protocol::{mods, ComboAction, ComboKey, Key, KeyCombo, MouseButton};
use anyhow::{Context, Result};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12,
    VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_LEFT, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
    VK_VOLUME_UP,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, PEN_FLAG_BARREL, PEN_FLAG_ERASER,
    PEN_FLAG_INVERTED, PEN_FLAG_NONE, PEN_MASK_PRESSURE, PT_PEN, PT_TOUCH, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_FLAG_NONE,
    TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE,
};

/// Half the side of the reported finger contact area, in pixels.
const CONTACT_RADIUS: i32 = 4;

pub struct WindowsInjector {
    touch: HSYNTHETICPOINTERDEVICE,
    pen: HSYNTHETICPOINTERDEVICE,
    /// Mouse buttons pressed by the phone and not yet released.
    held: Vec<MouseButton>,
    /// Keys pressed by a held shortcut (`ComboAction::Down`), in press order.
    held_keys: Vec<(VIRTUAL_KEY, bool)>,
}

// The handles are plain kernel handles, usable from the input thread.
unsafe impl Send for WindowsInjector {}

impl WindowsInjector {
    pub fn new() -> Result<Self> {
        unsafe {
            let touch = CreateSyntheticPointerDevice(
                PT_TOUCH,
                MAX_CONTACTS as u32,
                POINTER_FEEDBACK_DEFAULT,
            )
            .context("creating synthetic touch device (needs Windows 10 1809 or later)")?;
            let pen = match CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) {
                Ok(p) => p,
                Err(e) => {
                    DestroySyntheticPointerDevice(touch);
                    return Err(anyhow::Error::new(e).context("creating synthetic pen device"));
                }
            };
            log::info!("touch and pen injection ready");
            Ok(Self {
                touch,
                pen,
                held: Vec::new(),
                held_keys: Vec::new(),
            })
        }
    }
}

impl Drop for WindowsInjector {
    fn drop(&mut self) {
        unsafe {
            DestroySyntheticPointerDevice(self.touch);
            DestroySyntheticPointerDevice(self.pen);
        }
    }
}

fn pointer_flags(f: Flags) -> POINTER_FLAGS {
    let mut out = POINTER_FLAG_NONE;
    for (on, flag) in [
        (f.down, POINTER_FLAG_DOWN),
        (f.update, POINTER_FLAG_UPDATE),
        (f.up, POINTER_FLAG_UP),
        (f.in_range, POINTER_FLAG_INRANGE),
        (f.in_contact, POINTER_FLAG_INCONTACT),
        (f.canceled, POINTER_FLAG_CANCELED),
    ] {
        if on {
            out |= flag;
        }
    }
    out
}

/// Windows pressure is 0..=1024.
fn pressure(p: f32, in_contact: bool) -> u32 {
    let v = (p.clamp(0.0, 1.0) * 1024.0).round() as u32;
    if in_contact {
        v.max(1)
    } else {
        0
    }
}

impl Injector for WindowsInjector {
    fn touch(&mut self, frame: &[TouchContact]) -> Result<()> {
        let infos: Vec<POINTER_TYPE_INFO> = frame
            .iter()
            .map(|c| POINTER_TYPE_INFO {
                r#type: PT_TOUCH,
                Anonymous: POINTER_TYPE_INFO_0 {
                    touchInfo: POINTER_TOUCH_INFO {
                        pointerInfo: POINTER_INFO {
                            pointerType: PT_TOUCH,
                            pointerId: c.slot,
                            pointerFlags: pointer_flags(c.flags),
                            ptPixelLocation: POINT { x: c.x, y: c.y },
                            ..Default::default()
                        },
                        touchFlags: TOUCH_FLAG_NONE,
                        touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE,
                        rcContact: RECT {
                            left: c.x - CONTACT_RADIUS,
                            top: c.y - CONTACT_RADIUS,
                            right: c.x + CONTACT_RADIUS,
                            bottom: c.y + CONTACT_RADIUS,
                        },
                        pressure: pressure(c.pressure, c.flags.in_contact),
                        ..Default::default()
                    },
                },
            })
            .collect();
        unsafe { InjectSyntheticPointerInput(self.touch, &infos) }.context("injecting touch")
    }

    fn pen(&mut self, s: &PenSample) -> Result<()> {
        let mut pen_flags = PEN_FLAG_NONE;
        if s.barrel {
            pen_flags |= PEN_FLAG_BARREL;
        }
        if s.eraser {
            pen_flags |= PEN_FLAG_INVERTED | PEN_FLAG_ERASER;
        }
        let info = POINTER_TYPE_INFO {
            r#type: PT_PEN,
            Anonymous: POINTER_TYPE_INFO_0 {
                penInfo: POINTER_PEN_INFO {
                    pointerInfo: POINTER_INFO {
                        pointerType: PT_PEN,
                        pointerId: 0,
                        pointerFlags: pointer_flags(s.flags),
                        ptPixelLocation: POINT { x: s.x, y: s.y },
                        ..Default::default()
                    },
                    penFlags: pen_flags,
                    penMask: PEN_MASK_PRESSURE,
                    pressure: pressure(s.pressure, s.flags.in_contact),
                    ..Default::default()
                },
            },
        };
        unsafe { InjectSyntheticPointerInput(self.pen, &[info]) }.context("injecting pen")?;
        if !s.flags.in_range {
            // Windows hides the mouse pointer while a pen is in use and only
            // shows it again on mouse input. Once the pen leaves, put the
            // pointer where the pen was and show it.
            show_pointer_at(s.x, s.y)?;
        }
        Ok(())
    }

    fn mouse(&mut self, a: MouseAction) -> Result<()> {
        self.mouse_action(a)
    }

    fn text(&mut self, text: &str) -> Result<()> {
        let mut inputs = Vec::new();
        for unit in text.encode_utf16() {
            if unit == u16::from(b'\n') {
                inputs.push(key_input(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0)));
                inputs.push(key_input(VK_RETURN, 0, KEYEVENTF_KEYUP));
                continue;
            }
            inputs.push(key_input(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE));
            inputs.push(key_input(
                VIRTUAL_KEY(0),
                unit,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
            ));
        }
        if inputs.is_empty() {
            return Ok(());
        }
        send(&inputs)
    }

    fn key(&mut self, key: Key) -> Result<()> {
        let (code, extended) = vk(key);
        let ext = if extended {
            KEYEVENTF_EXTENDEDKEY
        } else {
            KEYBD_EVENT_FLAGS(0)
        };
        send(&[
            key_input(code, 0, ext),
            key_input(code, 0, ext | KEYEVENTF_KEYUP),
        ])
    }

    fn combo(&mut self, c: KeyCombo) -> Result<()> {
        let keys = combo_keys(&c);
        let mut inputs = Vec::new();
        match c.action {
            ComboAction::Tap => {
                inputs.extend(keys.iter().map(|&(k, e)| key_event(k, e, false)));
                inputs.extend(keys.iter().rev().map(|&(k, e)| key_event(k, e, true)));
            }
            ComboAction::Down => {
                for k in keys {
                    if !self.held_keys.contains(&k) {
                        inputs.push(key_event(k.0, k.1, false));
                        self.held_keys.push(k);
                    }
                }
            }
            ComboAction::Up => {
                for k in keys.iter().rev() {
                    if let Some(i) = self.held_keys.iter().position(|h| h == k) {
                        self.held_keys.remove(i);
                        inputs.push(key_event(k.0, k.1, true));
                    }
                }
            }
        }
        if inputs.is_empty() {
            return Ok(());
        }
        send(&inputs)
    }

    fn release_buttons(&mut self) -> Result<()> {
        let keys = std::mem::take(&mut self.held_keys);
        if !keys.is_empty() {
            let ups: Vec<INPUT> = keys
                .iter()
                .rev()
                .map(|&(k, e)| key_event(k, e, true))
                .collect();
            send(&ups)?;
        }
        let held = std::mem::take(&mut self.held);
        let inputs: Vec<INPUT> = held
            .into_iter()
            .map(|b| mouse_input(button_flags(b, false), 0, 0, 0))
            .collect();
        if inputs.is_empty() {
            return Ok(());
        }
        send(&inputs)
    }
}

fn send(inputs: &[INPUT]) -> Result<()> {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(anyhow::Error::new(windows::core::Error::from_thread())
            .context("SendInput was blocked"));
    }
    Ok(())
}

/// Moves the pointer to (x, y) in physical desktop pixels and makes sure it
/// is visible. SetCursorPos alone doesn't count as mouse input, so after the
/// pen or touch Windows would keep the pointer hidden; a real (injected)
/// mouse move shows it. SetCursorPos afterwards lands on the exact pixel,
/// which the 0..65535 scale of an absolute move can miss by one.
fn show_pointer_at(x: i32, y: i32) -> Result<()> {
    let (left, top, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
        )
    };
    let nx = (i64::from(x - left) * 65535 / i64::from(w - 1)).clamp(0, 65535) as i32;
    let ny = (i64::from(y - top) * 65535 / i64::from(h - 1)).clamp(0, 65535) as i32;
    send(&[mouse_input(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        nx,
        ny,
        0,
    )])?;
    unsafe { SetCursorPos(x, y) }.context("moving the pointer")
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flags(b: MouseButton, down: bool) -> MOUSE_EVENT_FLAGS {
    match (b, down) {
        (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
        (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
        (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
    }
}

/// Returns the virtual key and whether it is an "extended" key (arrows and
/// the navigation block need KEYEVENTF_EXTENDEDKEY).
fn vk(key: Key) -> (VIRTUAL_KEY, bool) {
    match key {
        Key::Backspace => (VK_BACK, false),
        Key::Enter => (VK_RETURN, false),
        Key::Tab => (VK_TAB, false),
        Key::Escape => (VK_ESCAPE, false),
        Key::Left => (VK_LEFT, true),
        Key::Right => (VK_RIGHT, true),
        Key::Up => (VK_UP, true),
        Key::Down => (VK_DOWN, true),
        Key::Delete => (VK_DELETE, true),
        Key::Home => (VK_HOME, true),
        Key::End => (VK_END, true),
        Key::PageUp => (VK_PRIOR, true),
        Key::PageDown => (VK_NEXT, true),
        Key::F1 => (VK_F1, false),
        Key::F2 => (VK_F2, false),
        Key::F3 => (VK_F3, false),
        Key::F4 => (VK_F4, false),
        Key::F5 => (VK_F5, false),
        Key::F6 => (VK_F6, false),
        Key::F7 => (VK_F7, false),
        Key::F8 => (VK_F8, false),
        Key::F9 => (VK_F9, false),
        Key::F10 => (VK_F10, false),
        Key::F11 => (VK_F11, false),
        Key::F12 => (VK_F12, false),
        Key::Space => (VK_SPACE, false),
        Key::VolumeUp => (VK_VOLUME_UP, true),
        Key::VolumeDown => (VK_VOLUME_DOWN, true),
        Key::VolumeMute => (VK_VOLUME_MUTE, true),
        Key::PlayPause => (VK_MEDIA_PLAY_PAUSE, true),
        Key::NextTrack => (VK_MEDIA_NEXT_TRACK, true),
        Key::PrevTrack => (VK_MEDIA_PREV_TRACK, true),
    }
}

/// The keys of a shortcut in press order: modifiers first, then the key.
fn combo_keys(c: &KeyCombo) -> Vec<(VIRTUAL_KEY, bool)> {
    let mut keys = Vec::new();
    if c.mods & mods::CTRL != 0 {
        keys.push((VK_CONTROL, false));
    }
    if c.mods & mods::ALT != 0 {
        keys.push((VK_MENU, false));
    }
    if c.mods & mods::SHIFT != 0 {
        keys.push((VK_SHIFT, false));
    }
    if c.mods & mods::WIN != 0 {
        keys.push((VK_LWIN, true));
    }
    match c.key {
        ComboKey::None => {}
        ComboKey::Named(k) => keys.push(vk(k)),
        // Virtual-key codes for letters and digits are their ASCII codes.
        ComboKey::Char(ch) => keys.push((VIRTUAL_KEY(ch as u16), false)),
    }
    keys
}

fn key_event(code: VIRTUAL_KEY, extended: bool, up: bool) -> INPUT {
    let mut flags = if extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(code, 0, flags)
}

impl WindowsInjector {
    fn mouse_action(&mut self, a: MouseAction) -> Result<()> {
        match a {
            // The process is per-monitor DPI aware, so these are physical
            // desktop pixels, the same space the capture reports.
            MouseAction::MoveTo(x, y) => show_pointer_at(x, y),
            MouseAction::MoveBy(dx, dy) => {
                let mut p = POINT::default();
                unsafe { GetCursorPos(&mut p) }.context("reading the pointer position")?;
                show_pointer_at(p.x + dx, p.y + dy)
            }
            MouseAction::Button(b, down) => {
                if down {
                    if !self.held.contains(&b) {
                        self.held.push(b);
                    }
                } else {
                    self.held.retain(|h| *h != b);
                }
                send(&[mouse_input(button_flags(b, down), 0, 0, 0)])
            }
            MouseAction::Wheel { delta, horizontal } => {
                let flags = if horizontal {
                    MOUSEEVENTF_HWHEEL
                } else {
                    MOUSEEVENTF_WHEEL
                };
                send(&[mouse_input(flags, 0, 0, delta)])
            }
        }
    }
}
