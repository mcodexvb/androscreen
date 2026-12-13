//! Ink drawn on the phone, shown over the PC's screen for presentations.
//!
//! [`Canvas`] keeps the strokes and paints them into a premultiplied BGRA
//! buffer the size of the shared monitor. On Windows that buffer is shown by
//! a transparent, click-through, always-on-top window (`overlay`), so the
//! ink sits over any app, is captured into the video, and never steals input.

use androscreen_protocol::{InkEvent, InkKind};

use crate::input::Rect;

struct Stroke {
    /// Premultiplied B, G, R, A.
    color: [u8; 4],
    radius: f32,
    points: Vec<(f32, f32)>,
}

pub struct Canvas {
    pub width: usize,
    pub height: usize,
    /// Premultiplied BGRA, top-down rows.
    pub pixels: Vec<u8>,
    strokes: Vec<Stroke>,
    drawing: bool,
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width * height * 4],
            strokes: Vec::new(),
            drawing: false,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }

    /// Applies one event. Returns true if the picture changed.
    pub fn handle(&mut self, ev: &InkEvent) -> bool {
        let (x, y) = (
            ev.x.clamp(0.0, 1.0) * self.width as f32,
            ev.y.clamp(0.0, 1.0) * self.height as f32,
        );
        match ev.kind {
            InkKind::Begin => {
                let [r, g, b, a] = ev.color;
                let pm = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
                let radius = (ev.width.clamp(0.0005, 0.05) * self.width as f32 / 2.0).max(1.0);
                self.strokes.push(Stroke {
                    color: [pm(b), pm(g), pm(r), a],
                    radius,
                    points: vec![(x, y)],
                });
                self.drawing = true;
                let s = self.strokes.len() - 1;
                self.paint_segment(s, (x, y), (x, y));
                true
            }
            InkKind::Point => {
                if !self.drawing {
                    return false;
                }
                let s = self.strokes.len() - 1;
                let last = *self.strokes[s].points.last().unwrap();
                self.strokes[s].points.push((x, y));
                self.paint_segment(s, last, (x, y));
                true
            }
            InkKind::End => {
                self.drawing = false;
                false
            }
            InkKind::Undo => {
                self.drawing = false;
                if self.strokes.pop().is_none() {
                    return false;
                }
                self.repaint();
                true
            }
            InkKind::Clear => {
                self.drawing = false;
                let had = !self.strokes.is_empty();
                self.strokes.clear();
                self.pixels.fill(0);
                had
            }
        }
    }

    fn repaint(&mut self) {
        self.pixels.fill(0);
        for s in 0..self.strokes.len() {
            let pts = self.strokes[s].points.clone();
            let mut prev = pts[0];
            self.paint_segment(s, prev, prev);
            for p in pts.into_iter().skip(1) {
                self.paint_segment(s, prev, p);
                prev = p;
            }
        }
    }

    /// Paints a round-capped line from `a` to `b` with stroke `s`'s colour,
    /// with a one-pixel soft edge.
    fn paint_segment(&mut self, s: usize, a: (f32, f32), b: (f32, f32)) {
        let color = self.strokes[s].color;
        let r = self.strokes[s].radius;
        let x0 = ((a.0.min(b.0) - r - 1.0).floor().max(0.0)) as usize;
        let y0 = ((a.1.min(b.1) - r - 1.0).floor().max(0.0)) as usize;
        let x1 = ((a.0.max(b.0) + r + 1.0).ceil() as usize).min(self.width);
        let y1 = ((a.1.max(b.1) + r + 1.0).ceil() as usize).min(self.height);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        for py in y0..y1 {
            for px in x0..x1 {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let t = if len2 > 0.0 {
                    (((cx - a.0) * dx + (cy - a.1) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let (qx, qy) = (a.0 + t * dx - cx, a.1 + t * dy - cy);
                let d = (qx * qx + qy * qy).sqrt();
                let cover = (r + 0.5 - d).clamp(0.0, 1.0);
                if cover <= 0.0 {
                    continue;
                }
                let i = (py * self.width + px) * 4;
                let sa = (f32::from(color[3]) * cover) as u8;
                // Within and across strokes the more opaque paint wins, so a
                // see-through highlighter doesn't darken where it overlaps itself.
                if sa >= self.pixels[i + 3] && sa > 0 {
                    for (dst, &src) in self.pixels[i..i + 4].iter_mut().zip(&color) {
                        *dst = (f32::from(src) * cover) as u8;
                    }
                }
            }
        }
    }
}

/// The ink for one session: a canvas over the shared monitor and, on
/// Windows, the window that shows it.
#[derive(Default)]
pub struct Ink {
    canvas: Option<(Rect, Canvas)>,
    dirty: bool,
    #[cfg(windows)]
    window: Option<overlay::Overlay>,
}

impl Ink {
    pub fn handle(&mut self, ev: &InkEvent, rect: Rect) {
        let fresh = !matches!(&self.canvas, Some((r, _)) if *r == rect);
        if fresh {
            if matches!(ev.kind, InkKind::Undo | InkKind::Clear | InkKind::End) {
                return;
            }
            // First ink, or the shared monitor moved or changed size: start over.
            self.close();
            let (w, h) = (rect.width.max(1) as usize, rect.height.max(1) as usize);
            self.canvas = Some((rect, Canvas::new(w, h)));
        }
        if let Some((_, c)) = &mut self.canvas {
            self.dirty |= c.handle(ev);
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Shows the latest picture. Call at most about once a frame.
    pub fn present(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        #[cfg(windows)]
        if let Some((rect, c)) = &self.canvas {
            if c.is_empty() {
                if let Some(w) = &self.window {
                    w.hide();
                }
                return;
            }
            if self.window.is_none() {
                match overlay::Overlay::new(*rect) {
                    Ok(w) => self.window = Some(w),
                    Err(e) => {
                        log::warn!("can't show ink over the screen: {e:#}");
                        return;
                    }
                }
            }
            if let Some(w) = &self.window {
                if let Err(e) = w.show(c) {
                    log::warn!("drawing ink failed: {e:#}");
                }
            }
        }
    }

    /// Handles the overlay window's messages so Windows doesn't treat it as hung.
    pub fn pump(&self) {
        #[cfg(windows)]
        overlay::pump();
    }

    /// Removes the ink and its window.
    pub fn close(&mut self) {
        self.canvas = None;
        self.dirty = false;
        #[cfg(windows)]
        {
            self.window = None;
        }
    }
}

#[cfg(windows)]
mod overlay {
    use super::Canvas;
    use crate::input::Rect;
    use anyhow::{Context, Result};
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
        RegisterClassW, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG, PM_REMOVE, SW_HIDE,
        SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(h, m, w, l)
    }

    pub fn pump() {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub struct Overlay {
        hwnd: HWND,
        rect: Rect,
        dc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        bits: *mut u8,
    }

    impl Overlay {
        pub fn new(rect: Rect) -> Result<Self> {
            unsafe {
                let instance = GetModuleHandleW(None).context("module handle")?;
                let class = w!("AndroScreenInk");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: instance.into(),
                    lpszClassName: class,
                    ..Default::default()
                };
                // Fails harmlessly if the class is already registered.
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_NOACTIVATE,
                    class,
                    w!("AndroScreen ink"),
                    WS_POPUP,
                    rect.left,
                    rect.top,
                    rect.width,
                    rect.height,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
                .context("creating the ink window")?;
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                ReleaseDC(None, screen);
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: rect.width,
                        biHeight: -rect.height,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let bitmap =
                    match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                        Ok(b) => b,
                        Err(e) => {
                            let _ = DeleteDC(dc);
                            let _ = DestroyWindow(hwnd);
                            return Err(e).context("creating the ink bitmap");
                        }
                    };
                let old = SelectObject(dc, bitmap.into());
                Ok(Self {
                    hwnd,
                    rect,
                    dc,
                    bitmap,
                    old,
                    bits: bits.cast(),
                })
            }
        }

        pub fn show(&self, c: &Canvas) -> Result<()> {
            let n = (self.rect.width as usize * self.rect.height as usize * 4).min(c.pixels.len());
            unsafe {
                std::ptr::copy_nonoverlapping(c.pixels.as_ptr(), self.bits, n);
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let pos = POINT {
                    x: self.rect.left,
                    y: self.rect.top,
                };
                let size = SIZE {
                    cx: self.rect.width,
                    cy: self.rect.height,
                };
                let src = POINT { x: 0, y: 0 };
                UpdateLayeredWindow(
                    self.hwnd,
                    None,
                    Some(&pos),
                    Some(&size),
                    Some(self.dc),
                    Some(&src),
                    Default::default(),
                    Some(&blend),
                    ULW_ALPHA,
                )
                .context("updating the ink window")?;
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            Ok(())
        }

        pub fn hide(&self) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.dc);
                let _ = DestroyWindow(self.hwnd);
            }
            pump();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: InkKind, x: f32, y: f32) -> InkEvent {
        InkEvent {
            kind,
            color: [255, 0, 0, 255],
            width: 0.04,
            x,
            y,
        }
    }

    fn alpha(c: &Canvas, x: usize, y: usize) -> u8 {
        c.pixels[(y * c.width + x) * 4 + 3]
    }

    #[test]
    fn strokes_paint_undo_and_clear() {
        let mut c = Canvas::new(100, 50);
        assert!(c.handle(&ev(InkKind::Begin, 0.1, 0.5)));
        assert!(c.handle(&ev(InkKind::Point, 0.9, 0.5)));
        c.handle(&ev(InkKind::End, 0.9, 0.5));
        // On the line: opaque red (premultiplied BGRA); far away: empty.
        let i = (25 * 100 + 50) * 4;
        assert_eq!(&c.pixels[i..i + 4], &[0, 0, 255, 255]);
        assert_eq!(alpha(&c, 50, 2), 0);
        // A point after End doesn't draw.
        assert!(!c.handle(&ev(InkKind::Point, 0.5, 0.1)));
        assert!(c.handle(&ev(InkKind::Undo, 0.0, 0.0)));
        assert_eq!(alpha(&c, 50, 25), 0);
        assert!(c.is_empty());
        c.handle(&ev(InkKind::Begin, 0.5, 0.5));
        assert!(alpha(&c, 50, 25) > 0);
        assert!(c.handle(&ev(InkKind::Clear, 0.0, 0.0)));
        assert!(c.pixels.iter().all(|&p| p == 0));
    }

    #[test]
    fn undo_repaints_earlier_strokes() {
        let mut c = Canvas::new(100, 50);
        c.handle(&ev(InkKind::Begin, 0.1, 0.2));
        c.handle(&ev(InkKind::Point, 0.9, 0.2));
        c.handle(&ev(InkKind::End, 0.9, 0.2));
        c.handle(&ev(InkKind::Begin, 0.1, 0.8));
        c.handle(&ev(InkKind::Point, 0.9, 0.8));
        c.handle(&ev(InkKind::Undo, 0.0, 0.0));
        assert_eq!(alpha(&c, 50, 10), 255);
        assert_eq!(alpha(&c, 50, 40), 0);
    }
}
