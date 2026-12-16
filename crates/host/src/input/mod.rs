//! Turns touch events from the phone into OS input on the mirrored monitor.
//!
//! The trackers here are platform-independent: they keep the state of every
//! finger and the pen, and produce complete input frames. A platform
//! [`Injector`] then hands those frames to the OS (Windows: synthetic pointer
//! devices, see `windows.rs`).

use androscreen_protocol::{Key, KeyCombo, MouseEvent, MouseKind, Tool, TouchAction, TouchEvent};
use anyhow::Result;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

#[cfg(windows)]
mod windows;

/// Windows supports at most 10 simultaneous injected touch contacts... per
/// device we create; phones rarely report more.
pub const MAX_CONTACTS: usize = 10;

/// Held contacts are re-sent this often so the OS doesn't time them out
/// while a finger rests without moving.
const KEEPALIVE: Duration = Duration::from_millis(100);
/// Ink over the screen is redrawn at most this often.
const INK_FRAME: Duration = Duration::from_millis(16);

/// A monitor's rectangle in desktop pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// Maps normalized 0..=1 coordinates onto a pixel inside this rectangle.
    pub fn map(&self, x: f32, y: f32) -> (i32, i32) {
        let cx = x.clamp(0.0, 1.0) * (self.width - 1).max(0) as f32;
        let cy = y.clamp(0.0, 1.0) * (self.height - 1).max(0) as f32;
        (self.left + cx.round() as i32, self.top + cy.round() as i32)
    }
}

/// Pointer state flags for one contact in one frame. Mirrors the Windows
/// POINTER_FLAG_* set, which is also a sensible model for other OSes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    pub down: bool,
    pub update: bool,
    pub up: bool,
    pub in_range: bool,
    pub in_contact: bool,
    pub canceled: bool,
}

impl Flags {
    const DOWN: Flags = Flags {
        down: true,
        update: false,
        up: false,
        in_range: true,
        in_contact: true,
        canceled: false,
    };
    const HELD: Flags = Flags {
        down: false,
        update: true,
        up: false,
        in_range: true,
        in_contact: true,
        canceled: false,
    };
    const UP: Flags = Flags {
        down: false,
        update: false,
        up: true,
        in_range: false,
        in_contact: false,
        canceled: false,
    };
    const HOVER: Flags = Flags {
        down: false,
        update: true,
        up: false,
        in_range: true,
        in_contact: false,
        canceled: false,
    };
    const OUT: Flags = Flags {
        down: false,
        update: true,
        up: false,
        in_range: false,
        in_contact: false,
        canceled: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchContact {
    /// 0..MAX_CONTACTS, stable for the life of the contact.
    pub slot: u32,
    pub x: i32,
    pub y: i32,
    pub pressure: f32,
    pub flags: Flags,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PenSample {
    pub x: i32,
    pub y: i32,
    pub pressure: f32,
    pub flags: Flags,
    pub barrel: bool,
    pub eraser: bool,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    id: u8,
    x: i32,
    y: i32,
    pressure: f32,
}

/// Multi-touch state. Every frame it returns contains *all* active contacts,
/// which is what Windows expects from a touch injection.
#[derive(Default)]
pub struct TouchTracker {
    slots: [Option<Slot>; MAX_CONTACTS],
}

impl TouchTracker {
    pub fn active(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    fn find(&self, id: u8) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.is_some_and(|s| s.id == id))
    }

    fn frame(&self, changed: usize, changed_flags: Flags) -> Vec<TouchContact> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                s.map(|s| TouchContact {
                    slot: i as u32,
                    x: s.x,
                    y: s.y,
                    pressure: s.pressure,
                    flags: if i == changed {
                        changed_flags
                    } else {
                        Flags::HELD
                    },
                })
            })
            .collect()
    }

    /// Applies one event. Returns the frame to inject, if any.
    pub fn handle(
        &mut self,
        action: TouchAction,
        id: u8,
        (x, y): (i32, i32),
        pressure: f32,
    ) -> Option<Vec<TouchContact>> {
        match action {
            TouchAction::Down | TouchAction::Move => {
                let (index, flags) = match self.find(id) {
                    Some(i) => (i, Flags::HELD),
                    // A Move for an unknown finger means we missed its Down; start it.
                    None => (self.slots.iter().position(Option::is_none)?, Flags::DOWN),
                };
                self.slots[index] = Some(Slot { id, x, y, pressure });
                Some(self.frame(index, flags))
            }
            TouchAction::Up => {
                let index = self.find(id)?;
                if let Some(s) = self.slots[index].as_mut() {
                    s.x = x;
                    s.y = y;
                }
                let frame = self.frame(index, Flags::UP);
                self.slots[index] = None;
                Some(frame)
            }
            TouchAction::Cancel => self.cancel_all(),
            TouchAction::HoverMove | TouchAction::HoverExit => None,
        }
    }

    /// Lifts every finger, marking the gesture as cancelled.
    pub fn cancel_all(&mut self) -> Option<Vec<TouchContact>> {
        if self.active() == 0 {
            return None;
        }
        let mut frame = self.frame(usize::MAX, Flags::HELD);
        for c in &mut frame {
            c.flags = Flags {
                canceled: true,
                ..Flags::UP
            };
        }
        self.slots = Default::default();
        Some(frame)
    }

    /// The current contacts, unchanged, for the keep-alive.
    pub fn refresh(&self) -> Option<Vec<TouchContact>> {
        (self.active() > 0).then(|| self.frame(usize::MAX, Flags::HELD))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PenState {
    Away,
    Hovering,
    Touching,
}

/// Single-pen state machine: away -> hovering -> touching and back.
pub struct PenTracker {
    state: PenState,
    last: Option<PenSample>,
}

impl Default for PenTracker {
    fn default() -> Self {
        Self {
            state: PenState::Away,
            last: None,
        }
    }
}

impl PenTracker {
    /// Applies one event. Returns the samples to inject, in order.
    pub fn handle(&mut self, ev: &TouchEvent, (x, y): (i32, i32)) -> Vec<PenSample> {
        let mut out = Vec::with_capacity(2);
        let sample = |flags: Flags| PenSample {
            x,
            y,
            pressure: ev.pressure,
            flags,
            barrel: ev.buttons & TouchEvent::BUTTON_BARREL != 0,
            eraser: ev.tool == Tool::Eraser,
        };
        let lift = |flags: Flags| PenSample {
            flags,
            pressure: 0.0,
            ..sample(flags)
        };
        match ev.action {
            TouchAction::Down => {
                out.push(sample(Flags::DOWN));
                self.state = PenState::Touching;
            }
            TouchAction::Move => {
                let flags = if self.state == PenState::Touching {
                    Flags::HELD
                } else {
                    Flags::DOWN
                };
                out.push(sample(flags));
                self.state = PenState::Touching;
            }
            TouchAction::Up => {
                if self.state == PenState::Touching {
                    out.push(lift(Flags {
                        in_range: true,
                        ..Flags::UP
                    }));
                }
                self.state = PenState::Hovering;
            }
            TouchAction::HoverMove => {
                if self.state == PenState::Touching {
                    out.push(lift(Flags {
                        in_range: true,
                        ..Flags::UP
                    }));
                }
                out.push(lift(Flags::HOVER));
                self.state = PenState::Hovering;
            }
            TouchAction::HoverExit => {
                if self.state == PenState::Touching {
                    out.push(lift(Flags {
                        in_range: true,
                        ..Flags::UP
                    }));
                }
                if self.state != PenState::Away {
                    out.push(lift(Flags::OUT));
                }
                self.state = PenState::Away;
            }
            TouchAction::Cancel => out.extend(self.cancel()),
        }
        if let Some(s) = out.last() {
            self.last = Some(*s);
        }
        out
    }

    pub fn cancel(&mut self) -> Option<PenSample> {
        let last = self.last?;
        let s = match self.state {
            PenState::Touching => PenSample {
                flags: Flags {
                    canceled: true,
                    ..Flags::UP
                },
                pressure: 0.0,
                ..last
            },
            PenState::Hovering => PenSample {
                flags: Flags::OUT,
                pressure: 0.0,
                ..last
            },
            PenState::Away => return None,
        };
        self.state = PenState::Away;
        Some(s)
    }

    /// Re-send a held pen contact so it doesn't time out.
    pub fn refresh(&self) -> Option<PenSample> {
        match (self.state, self.last) {
            (PenState::Touching, Some(s)) => Some(PenSample {
                flags: Flags::HELD,
                ..s
            }),
            _ => None,
        }
    }
}

/// Everything the phone can send as input.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Touch(TouchEvent),
    Mouse(MouseEvent),
    Text(String),
    Key(Key),
    Combo(KeyCombo),
    Ink(androscreen_protocol::InkEvent),
}

/// A mouse action resolved to desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseAction {
    MoveTo(i32, i32),
    /// Relative move in whole pixels.
    MoveBy(i32, i32),
    Button(androscreen_protocol::MouseButton, bool),
    /// Wheel in 1/120 notch units (Windows WHEEL_DELTA); positive = up/right.
    Wheel {
        delta: i32,
        horizontal: bool,
    },
}

/// Turns phone mouse events into [`MouseAction`]s. Keeps the sub-pixel and
/// sub-notch remainders so slow trackpad moves and scrolls aren't lost.
#[derive(Default)]
pub struct MouseTracker {
    rem_x: f32,
    rem_y: f32,
    rem_wheel: f32,
    rem_hwheel: f32,
}

impl MouseTracker {
    pub fn handle(&mut self, ev: &MouseEvent, rect: Rect) -> Option<MouseAction> {
        match ev.kind {
            MouseKind::MoveAbsolute => {
                let (x, y) = rect.map(ev.x, ev.y);
                Some(MouseAction::MoveTo(x, y))
            }
            MouseKind::MoveRelative => {
                let fx = self.rem_x + ev.x;
                let fy = self.rem_y + ev.y;
                let (dx, dy) = (fx.trunc(), fy.trunc());
                self.rem_x = fx - dx;
                self.rem_y = fy - dy;
                (dx != 0.0 || dy != 0.0).then_some(MouseAction::MoveBy(dx as i32, dy as i32))
            }
            MouseKind::ButtonDown | MouseKind::ButtonUp => ev
                .button
                .map(|b| MouseAction::Button(b, ev.kind == MouseKind::ButtonDown)),
            MouseKind::Wheel | MouseKind::HWheel => {
                let horizontal = ev.kind == MouseKind::HWheel;
                let rem = if horizontal {
                    &mut self.rem_hwheel
                } else {
                    &mut self.rem_wheel
                };
                let total = *rem + ev.amount * 120.0;
                let delta = total.trunc();
                *rem = total - delta;
                (delta != 0.0).then_some(MouseAction::Wheel {
                    delta: delta as i32,
                    horizontal,
                })
            }
        }
    }
}

/// Delivers frames to the OS.
pub trait Injector {
    fn touch(&mut self, frame: &[TouchContact]) -> Result<()>;
    fn pen(&mut self, sample: &PenSample) -> Result<()>;
    fn mouse(&mut self, _action: MouseAction) -> Result<()> {
        Ok(())
    }
    fn text(&mut self, _text: &str) -> Result<()> {
        Ok(())
    }
    fn key(&mut self, _key: Key) -> Result<()> {
        Ok(())
    }
    fn combo(&mut self, _combo: KeyCombo) -> Result<()> {
        Ok(())
    }
    /// Releases mouse buttons and keys still held when the session ends.
    fn release_buttons(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Used when injection is disabled or unsupported. Frames are still logged
/// by the input thread.
struct NullInjector;

impl Injector for NullInjector {
    fn touch(&mut self, _frame: &[TouchContact]) -> Result<()> {
        Ok(())
    }
    fn pen(&mut self, _sample: &PenSample) -> Result<()> {
        Ok(())
    }
}

/// Presses and lifts at debug level, keep-alives and moves at trace level.
fn log_touch(frame: &[TouchContact]) {
    if frame.iter().any(|c| c.flags.down || c.flags.up) {
        log::debug!("touch {frame:?}");
    } else {
        log::trace!("touch {frame:?}");
    }
}

fn log_pen(s: &PenSample) {
    if s.flags.down || s.flags.up || !s.flags.in_range {
        log::debug!("pen {s:?}");
    } else {
        log::trace!("pen {s:?}");
    }
}

fn make_injector(rect: Option<Rect>, enabled: bool) -> Box<dyn Injector> {
    if !enabled {
        log::info!("input from the phone is disabled (--no-input)");
        return Box::new(NullInjector);
    }
    if rect.is_none() {
        log::info!("this source has no monitor to touch; touches are only logged");
        return Box::new(NullInjector);
    }
    #[cfg(windows)]
    {
        match windows::WindowsInjector::new() {
            Ok(i) => return Box::new(i),
            Err(e) => log::warn!("touch injection unavailable, only logging touches: {e:#}"),
        }
    }
    #[cfg(not(windows))]
    log::info!("touch injection is Windows-only so far; touches are only logged");
    Box::new(NullInjector)
}

/// Starts the input thread for one session. Dropping the returned sender
/// releases any contacts still held and stops the thread.
/// Where touches land on the desktop. The capture side updates it when the
/// monitor moves or changes resolution.
pub type SharedRect = std::sync::Arc<std::sync::Mutex<Option<Rect>>>;

pub fn spawn(shared: SharedRect, enabled: bool) -> Sender<InputEvent> {
    let (tx, rx) = mpsc::channel::<InputEvent>();
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut injector = make_injector(*shared.lock().unwrap(), enabled);
            let mut touch = TouchTracker::default();
            let mut pen = PenTracker::default();
            let mut mouse = MouseTracker::default();
            let mut errors = ErrorLog::default();
            let mut ink = crate::ink::Ink::default();
            let mut last_ink = std::time::Instant::now();
            loop {
                ink.pump();
                if ink.is_dirty() && last_ink.elapsed() >= INK_FRAME {
                    ink.present();
                    last_ink = std::time::Instant::now();
                }
                let wait = if ink.is_dirty() { INK_FRAME } else { KEEPALIVE };
                match rx.recv_timeout(wait) {
                    Ok(InputEvent::Ink(ev)) => ink.handle(&ev, current_rect(&shared)),
                    Ok(InputEvent::Touch(ev)) => {
                        let point = current_rect(&shared).map(ev.x, ev.y);
                        match ev.tool {
                            Tool::Finger => {
                                if let Some(frame) =
                                    touch.handle(ev.action, ev.pointer_id, point, ev.pressure)
                                {
                                    log_touch(&frame);
                                    errors.check(injector.touch(&frame));
                                }
                            }
                            Tool::Pen | Tool::Eraser => {
                                for s in pen.handle(&ev, point) {
                                    log_pen(&s);
                                    errors.check(injector.pen(&s));
                                }
                            }
                        }
                    }
                    Ok(InputEvent::Mouse(ev)) => {
                        if let Some(a) = mouse.handle(&ev, current_rect(&shared)) {
                            log::trace!("mouse {a:?}");
                            errors.check(injector.mouse(a));
                        }
                    }
                    Ok(InputEvent::Text(t)) => {
                        log::debug!("text ({} chars)", t.chars().count());
                        errors.check(injector.text(&t));
                    }
                    Ok(InputEvent::Key(k)) => {
                        log::debug!("key {k:?}");
                        errors.check(injector.key(k));
                    }
                    Ok(InputEvent::Combo(c)) => {
                        log::debug!("shortcut {c:?}");
                        errors.check(injector.combo(c));
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some(frame) = touch.refresh() {
                            log_touch(&frame);
                            errors.check(injector.touch(&frame));
                        }
                        if let Some(s) = pen.refresh() {
                            log_pen(&s);
                            errors.check(injector.pen(&s));
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        if let Some(frame) = touch.cancel_all() {
                            log_touch(&frame);
                            errors.check(injector.touch(&frame));
                        }
                        if let Some(s) = pen.cancel() {
                            log_pen(&s);
                            errors.check(injector.pen(&s));
                        }
                        errors.check(injector.release_buttons());
                        ink.close();
                        return;
                    }
                }
            }
        })
        .expect("spawning input thread");
    tx
}

fn current_rect(shared: &SharedRect) -> Rect {
    shared.lock().unwrap().unwrap_or(Rect {
        left: 0,
        top: 0,
        width: 1,
        height: 1,
    })
}

/// Logs the first injection error and then only a count, so a stuck
/// condition (e.g. an elevated window in front) doesn't flood the log.
#[derive(Default)]
struct ErrorLog {
    count: u64,
}

impl ErrorLog {
    fn check(&mut self, r: Result<()>) {
        if let Err(e) = r {
            self.count += 1;
            if self.count == 1 || self.count.is_power_of_two() {
                log::warn!(
                    "input injection failed ({} so far): {e:#}. Windows blocks input into apps running as administrator unless AndroScreen runs as administrator too.",
                    self.count
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mev(kind: MouseKind, x: f32, y: f32, amount: f32) -> MouseEvent {
        MouseEvent {
            kind,
            button: Some(androscreen_protocol::MouseButton::Left),
            x,
            y,
            amount,
        }
    }

    #[test]
    fn mouse_relative_keeps_fractions() {
        let r = Rect {
            left: 0,
            top: 0,
            width: 100,
            height: 100,
        };
        let mut m = MouseTracker::default();
        assert_eq!(
            m.handle(&mev(MouseKind::MoveRelative, 0.6, -0.4, 0.0), r),
            None
        );
        assert_eq!(
            m.handle(&mev(MouseKind::MoveRelative, 0.6, -0.7, 0.0), r),
            Some(MouseAction::MoveBy(1, -1))
        );
    }

    #[test]
    fn mouse_wheel_and_absolute() {
        let r = Rect {
            left: 1920,
            top: 0,
            width: 2000,
            height: 1200,
        };
        let mut m = MouseTracker::default();
        assert_eq!(
            m.handle(&mev(MouseKind::MoveAbsolute, 1.0, 0.0, 0.0), r),
            Some(MouseAction::MoveTo(3919, 0))
        );
        assert_eq!(m.handle(&mev(MouseKind::Wheel, 0.0, 0.0, 0.004), r), None);
        assert_eq!(
            m.handle(&mev(MouseKind::Wheel, 0.0, 0.0, 1.0), r),
            Some(MouseAction::Wheel {
                delta: 120,
                horizontal: false
            })
        );
        assert_eq!(
            m.handle(&mev(MouseKind::ButtonUp, 0.0, 0.0, 0.0), r),
            Some(MouseAction::Button(
                androscreen_protocol::MouseButton::Left,
                false
            ))
        );
    }

    #[test]
    fn rect_maps_corners() {
        let r = Rect {
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(r.map(0.0, 0.0), (-1920, 0));
        assert_eq!(r.map(1.0, 1.0), (-1, 1079));
        assert_eq!(r.map(2.0, -1.0), (-1, 0));
    }

    #[test]
    fn two_finger_gesture_frames() {
        let mut t = TouchTracker::default();
        let f = t.handle(TouchAction::Down, 7, (10, 10), 1.0).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].slot, f[0].flags), (0, Flags::DOWN));

        let f = t.handle(TouchAction::Down, 9, (20, 20), 1.0).unwrap();
        assert_eq!(f.len(), 2, "every frame carries all contacts");
        assert_eq!(f[0].flags, Flags::HELD);
        assert_eq!((f[1].slot, f[1].flags), (1, Flags::DOWN));

        let f = t.handle(TouchAction::Up, 7, (11, 11), 1.0).unwrap();
        assert_eq!(f[0].flags, Flags::UP);
        assert_eq!((f[0].x, f[0].y), (11, 11));
        assert_eq!(f[1].flags, Flags::HELD);
        assert_eq!(t.active(), 1);

        // Slot 0 is free again and gets reused.
        let f = t.handle(TouchAction::Down, 3, (5, 5), 1.0).unwrap();
        assert_eq!(f.iter().find(|c| c.flags == Flags::DOWN).unwrap().slot, 0);

        let f = t.cancel_all().unwrap();
        assert!(f.iter().all(|c| c.flags.up && c.flags.canceled));
        assert_eq!(t.active(), 0);
        assert!(t.refresh().is_none());
    }

    #[test]
    fn move_without_down_starts_contact_and_unknown_up_is_ignored() {
        let mut t = TouchTracker::default();
        assert_eq!(
            t.handle(TouchAction::Move, 1, (0, 0), 1.0).unwrap()[0].flags,
            Flags::DOWN
        );
        assert!(t.handle(TouchAction::Up, 42, (0, 0), 1.0).is_none());
    }

    #[test]
    fn caps_at_max_contacts() {
        let mut t = TouchTracker::default();
        for id in 0..MAX_CONTACTS as u8 {
            assert!(t.handle(TouchAction::Down, id, (0, 0), 1.0).is_some());
        }
        assert!(t.handle(TouchAction::Down, 99, (0, 0), 1.0).is_none());
    }

    fn pen_ev(action: TouchAction) -> TouchEvent {
        TouchEvent {
            action,
            pointer_id: 0,
            tool: Tool::Pen,
            buttons: 0,
            x: 0.5,
            y: 0.5,
            pressure: 0.5,
        }
    }

    #[test]
    fn pen_hover_touch_lift_leave() {
        let mut p = PenTracker::default();
        let pt = (100, 100);
        assert_eq!(
            p.handle(&pen_ev(TouchAction::HoverMove), pt)[0].flags,
            Flags::HOVER
        );
        let s = p.handle(&pen_ev(TouchAction::Down), pt);
        assert_eq!((s[0].flags, s[0].pressure), (Flags::DOWN, 0.5));
        assert_eq!(p.refresh().unwrap().flags, Flags::HELD);
        let s = p.handle(&pen_ev(TouchAction::Up), pt);
        assert!(s[0].flags.up && s[0].flags.in_range);
        assert!(p.refresh().is_none());
        let s = p.handle(&pen_ev(TouchAction::HoverExit), pt);
        assert_eq!(s[0].flags, Flags::OUT);
        assert!(p.cancel().is_none());
    }

    #[test]
    fn pen_hover_exit_while_touching_lifts_first() {
        let mut p = PenTracker::default();
        p.handle(&pen_ev(TouchAction::Down), (0, 0));
        let s = p.handle(&pen_ev(TouchAction::HoverExit), (0, 0));
        assert_eq!(s.len(), 2);
        assert!(s[0].flags.up);
        assert_eq!(s[1].flags, Flags::OUT);
    }

    #[test]
    fn eraser_and_barrel_are_reported() {
        let mut p = PenTracker::default();
        let ev = TouchEvent {
            tool: Tool::Eraser,
            buttons: TouchEvent::BUTTON_BARREL,
            ..pen_ev(TouchAction::Down)
        };
        let s = p.handle(&ev, (0, 0));
        assert!(s[0].eraser && s[0].barrel);
    }
}
