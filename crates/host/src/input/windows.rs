//! Windows input injection through synthetic pointer devices
//! (`CreateSyntheticPointerDevice` + `InjectSyntheticPointerInput`, Windows
//! 10 1809+). Unlike mouse emulation, apps see real touch and pen input:
//! multi-finger gestures, pen pressure, hover and the barrel button.

use super::{Flags, Injector, PenSample, TouchContact, MAX_CONTACTS};
use anyhow::{Context, Result};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_FLAG_NONE, PEN_MASK_PRESSURE, PT_PEN,
    PT_TOUCH, TOUCH_FLAG_NONE, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_PRESSURE,
};

/// Half the side of the reported finger contact area, in pixels.
const CONTACT_RADIUS: i32 = 4;

pub struct WindowsInjector {
    touch: HSYNTHETICPOINTERDEVICE,
    pen: HSYNTHETICPOINTERDEVICE,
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
            Ok(Self { touch, pen })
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
        unsafe { InjectSyntheticPointerInput(self.pen, &[info]) }.context("injecting pen")
    }
}
