//! Windows capture with the DXGI Desktop Duplication API.
//!
//! Works for physical monitors and for virtual monitors created by an Indirect
//! Display driver (which is how extend mode will work in milestone 3).
//!
//! The mouse pointer is drawn into the picture (see `cursor`). Known gap:
//! rotated (portrait) monitors are sent unrotated.

use super::cursor::{self, Shape, ShapeKind};
use super::FrameSource;
use crate::convert::BgraFrame;
use crate::input::Rect;
use anyhow::{anyhow, bail, Context, Result};
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
    DXGI_OUTPUT_DESC,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

struct OutputInfo {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput,
    desc: DXGI_OUTPUT_DESC,
}

fn enumerate_outputs() -> Result<Vec<OutputInfo>> {
    let mut found = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let mut a = 0;
        loop {
            let adapter = match factory.EnumAdapters1(a) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            let mut o = 0;
            loop {
                let output = match adapter.EnumOutputs(o) {
                    Ok(output) => output,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = output.GetDesc()?;
                if desc.AttachedToDesktop.as_bool() {
                    found.push(OutputInfo {
                        adapter: adapter.clone(),
                        output,
                        desc,
                    });
                }
                o += 1;
            }
            a += 1;
        }
    }
    Ok(found)
}

fn describe(desc: &DXGI_OUTPUT_DESC) -> String {
    let name = String::from_utf16_lossy(&desc.DeviceName);
    let r = desc.DesktopCoordinates;
    format!(
        "{} {}x{} at ({}, {})",
        name.trim_end_matches('\0'),
        r.right - r.left,
        r.bottom - r.top,
        r.left,
        r.top
    )
}

pub fn list_displays() -> Result<Vec<String>> {
    set_dpi_awareness();
    Ok(enumerate_outputs()?
        .iter()
        .map(|o| describe(&o.desc))
        .collect())
}

fn set_dpi_awareness() {
    // Desktop Duplication reports physical pixels only for DPI-aware processes.
    // Failure just means it was already set, which is fine.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Which monitor to capture.
#[derive(Clone)]
pub enum Target {
    /// Position in `--list-displays` order.
    Index(usize),
    /// GDI device name such as `\\.\DISPLAY3` (used for the virtual monitor).
    Device(String),
}

pub struct DesktopDuplication {
    target: Target,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    rect: Rect,
    /// The desktop picture without the pointer.
    buf: Vec<u8>,
    /// `buf` with the pointer drawn on top; what gets sent.
    out: Vec<u8>,
    has_frame: bool,
    pointer_shape: Option<Shape>,
    /// Top-left of the pointer image on this monitor, if it is on this monitor.
    pointer_at: Option<(i32, i32)>,
    /// Rows the pointer covered in the last picture sent.
    pointer_rows: Option<(u32, u32)>,
    /// Back-to-back losses (e.g. while Windows shows the lock screen, where
    /// duplication reopens fine but is lost again at once), and when the
    /// last one happened.
    lost_streak: u32,
    last_lost: Option<std::time::Instant>,
}

impl DesktopDuplication {
    pub fn new(target: Target) -> Result<Self> {
        set_dpi_awareness();
        let outputs = enumerate_outputs()?;
        let info = match &target {
            Target::Index(i) => outputs
                .into_iter()
                .nth(*i)
                .ok_or_else(|| anyhow!("no monitor with index {i}; run with --list-displays"))?,
            Target::Device(name) => outputs
                .into_iter()
                .find(|o| {
                    String::from_utf16_lossy(&o.desc.DeviceName).trim_end_matches('\0') == name
                })
                .ok_or_else(|| anyhow!("monitor {name} not found"))?,
        };
        log::info!("capturing {}", describe(&info.desc));

        let (device, context) = unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &info.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;
            (device.unwrap(), context.unwrap())
        };
        let dup = duplicate(&info.output, &device)?;
        let r = info.desc.DesktopCoordinates;
        let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
        Ok(Self {
            target,
            device,
            context,
            dup,
            staging: None,
            width,
            height,
            rect: Rect {
                left: r.left,
                top: r.top,
                width: width as i32,
                height: height as i32,
            },
            buf: vec![0; (width * height * 4) as usize],
            out: vec![0; (width * height * 4) as usize],
            has_frame: false,
            pointer_shape: None,
            pointer_at: None,
            pointer_rows: None,
            lost_streak: 0,
            last_lost: None,
        })
    }

    /// Desktop Duplication is lost on mode changes, UAC prompts, lock screen,
    /// etc. Re-open the same output when that happens. A new resolution is
    /// fine: frames are scaled to the stream size, and the touch area follows
    /// `desktop_rect`.
    fn reopen(&mut self) -> Result<()> {
        const MAX_LOST_STREAK: u32 = 12;
        let quick = self
            .last_lost
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        let streak = if quick { self.lost_streak + 1 } else { 0 };
        if streak == 0 || streak.is_power_of_two() {
            log::warn!(
                "desktop duplication lost (mode change, lock screen or UAC); reopening{}",
                if streak > 0 {
                    format!(" ({streak} times in a row)")
                } else {
                    String::new()
                }
            );
        }
        // Still lost after about eight seconds: give up on this capture so
        // the session ends and the tablet reconnects with a fresh one (it
        // does that by itself), instead of showing a frozen picture.
        if streak >= MAX_LOST_STREAK {
            bail!("screen capture keeps failing (secure desktop or display change); restarting the session");
        }
        // Lost again right away: wait a little longer each time (up to a
        // second) instead of spinning while the screen is locked.
        if streak > 0 {
            std::thread::sleep(Duration::from_millis(u64::from(streak.min(10)) * 100));
        }
        // After a UAC prompt or the lock screen, duplication only works from
        // the desktop that now has the input: move this thread to it.
        if streak >= 2 {
            attach_input_desktop();
        }
        // Right after a mode change the output can refuse duplication for a moment.
        let mut last_err = None;
        for _ in 0..40 {
            match Self::new(self.target.clone()) {
                Ok(fresh) => {
                    if (fresh.width, fresh.height) != (self.width, self.height) {
                        log::info!(
                            "monitor is now {}x{} (was {}x{}); scaling it to the stream size. \
                             Reconnect the phone for a pixel-exact picture",
                            fresh.width,
                            fresh.height,
                            self.width,
                            self.height
                        );
                    }
                    let (shape, at) = (self.pointer_shape.take(), self.pointer_at);
                    *self = fresh;
                    self.pointer_shape = shape;
                    self.pointer_at = at;
                    self.lost_streak = streak;
                    self.last_lost = Some(std::time::Instant::now());
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
        Err(last_err.unwrap()).context("the monitor did not come back after a display change")
    }

    /// The rectangles that changed in the frame just acquired: where areas
    /// moved to, and dirty areas.
    /// `None` if Windows didn't say.
    fn changed_rects(&self, info: &DXGI_OUTDUPL_FRAME_INFO) -> Option<Vec<RECT>> {
        let total = info.TotalMetadataBufferSize as usize;
        if total == 0 {
            return None;
        }
        let mut rects = Vec::new();
        unsafe {
            let size = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
            let mut moves = vec![DXGI_OUTDUPL_MOVE_RECT::default(); total / size + 1];
            let mut needed = 0u32;
            self.dup
                .GetFrameMoveRects((moves.len() * size) as u32, moves.as_mut_ptr(), &mut needed)
                .ok()?;
            moves.truncate(needed as usize / size);
            rects.extend(moves.iter().map(|m| m.DestinationRect));
            let size = std::mem::size_of::<RECT>();
            let mut dirty = vec![RECT::default(); total / size + 1];
            self.dup
                .GetFrameDirtyRects((dirty.len() * size) as u32, dirty.as_mut_ptr(), &mut needed)
                .ok()?;
            dirty.truncate(needed as usize / size);
            rects.extend(dirty);
        }
        Some(rects)
    }

    /// Copies the changed parts of `tex` into `buf` (everything when `rects`
    /// is `None`) and returns the rows that changed.
    fn copy_out(
        &mut self,
        tex: &ID3D11Texture2D,
        rects: Option<Vec<RECT>>,
    ) -> Result<Vec<(u32, u32)>> {
        let (w, h) = (self.width as i32, self.height as i32);
        unsafe {
            let fresh = self.staging.is_none();
            if fresh {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                desc.MipLevels = 1;
                desc.ArraySize = 1;
                let mut staging = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))?;
                self.staging = staging;
            }
            let staging = self.staging.as_ref().unwrap();
            // Clip to the monitor; drop empty ones.
            let rects: Option<Vec<RECT>> = rects.filter(|_| !fresh && self.has_frame).map(|v| {
                v.into_iter()
                    .map(|r| RECT {
                        left: r.left.clamp(0, w),
                        top: r.top.clamp(0, h),
                        right: r.right.clamp(0, w),
                        bottom: r.bottom.clamp(0, h),
                    })
                    .filter(|r| r.right > r.left && r.bottom > r.top)
                    .collect()
            });
            match &rects {
                Some(list) => {
                    for r in list {
                        let b = D3D11_BOX {
                            left: r.left as u32,
                            top: r.top as u32,
                            front: 0,
                            right: r.right as u32,
                            bottom: r.bottom as u32,
                            back: 1,
                        };
                        self.context.CopySubresourceRegion(
                            staging,
                            0,
                            r.left as u32,
                            r.top as u32,
                            0,
                            tex,
                            0,
                            Some(&b),
                        );
                    }
                }
                None => self.context.CopyResource(staging, tex),
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row = self.width as usize * 4;
            let pitch = mapped.RowPitch as usize;
            let src =
                std::slice::from_raw_parts(mapped.pData as *const u8, pitch * self.height as usize);
            let bands = match &rects {
                Some(list) => {
                    for r in list {
                        let (x0, x1) = (r.left as usize * 4, r.right as usize * 4);
                        for y in r.top as usize..r.bottom as usize {
                            self.buf[y * row + x0..y * row + x1]
                                .copy_from_slice(&src[y * pitch + x0..y * pitch + x1]);
                        }
                    }
                    merge_bands(
                        list.iter()
                            .map(|r| (r.top as u32, r.bottom as u32))
                            .collect(),
                    )
                }
                None => {
                    for y in 0..self.height as usize {
                        self.buf[y * row..(y + 1) * row]
                            .copy_from_slice(&src[y * pitch..y * pitch + row]);
                    }
                    vec![(0, self.height)]
                }
            };
            self.context.Unmap(staging, 0);
            Ok(bands)
        }
    }
}

impl DesktopDuplication {
    /// Picks up a new pointer position and shape from this frame. Returns
    /// true if anything about the pointer changed.
    fn update_pointer(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
        let mut changed = false;
        if info.LastMouseUpdateTime != 0 {
            let p = info.PointerPosition;
            let at = p.Visible.as_bool().then_some((p.Position.x, p.Position.y));
            changed |= at != self.pointer_at;
            self.pointer_at = at;
        }
        if info.PointerShapeBufferSize > 0 {
            let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
            let mut needed = 0u32;
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let got = unsafe {
                self.dup.GetFramePointerShape(
                    data.len() as u32,
                    data.as_mut_ptr().cast(),
                    &mut needed,
                    &mut shape,
                )
            };
            let kind = match shape.Type as i32 {
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 => {
                    Some(ShapeKind::Monochrome)
                }
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 => Some(ShapeKind::Color),
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 => {
                    Some(ShapeKind::MaskedColor)
                }
                _ => None,
            };
            match (got, kind) {
                (Ok(()), Some(kind)) => {
                    self.pointer_shape = Some(Shape {
                        kind,
                        width: shape.Width,
                        height: shape.Height,
                        pitch: shape.Pitch,
                        data,
                    });
                    changed = true;
                }
                (Err(e), _) => log::debug!("GetFramePointerShape: {e}"),
                (Ok(()), None) => log::debug!("unknown pointer shape type {}", shape.Type),
            }
        }
        changed
    }

    /// Builds `out` from the clean picture plus the pointer.
    /// Updates `out` (the picture with the pointer) in the rows that
    /// changed, plus where the pointer was and is. Returns all those rows.
    fn compose(&mut self, mut bands: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
        let rows = match (&self.pointer_shape, self.pointer_at) {
            (Some(shape), Some((_, y))) => {
                let top = y.clamp(0, self.height as i32) as u32;
                let bottom =
                    (y + shape.visible_height() as i32).clamp(0, self.height as i32) as u32;
                (bottom > top).then_some((top, bottom))
            }
            _ => None,
        };
        bands.extend(self.pointer_rows);
        bands.extend(rows);
        self.pointer_rows = rows;
        let bands = merge_bands(bands);
        let row = self.width as usize * 4;
        for &(a, b) in &bands {
            let r = a as usize * row..b as usize * row;
            self.out[r.clone()].copy_from_slice(&self.buf[r]);
        }
        if let (Some(shape), Some((x, y))) = (&self.pointer_shape, self.pointer_at) {
            cursor::draw(shape, x, y, &mut self.out, self.width, self.height);
        }
        bands
    }
}

fn duplicate(output: &IDXGIOutput, device: &ID3D11Device) -> Result<IDXGIOutputDuplication> {
    unsafe {
        let output1: IDXGIOutput1 = output.cast()?;
        output1.DuplicateOutput(device).context(
            "DuplicateOutput failed; another app may be capturing, or this GPU/driver \
             does not support Desktop Duplication",
        )
    }
}

impl FrameSource for DesktopDuplication {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn snapshot(&self) -> Option<(Vec<u8>, u32, u32)> {
        self.has_frame
            .then(|| (self.buf.clone(), self.width, self.height))
    }

    fn desktop_rect(&self) -> Option<Rect> {
        Some(self.rect)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<BgraFrame<'_>>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let acquired = unsafe {
            self.dup
                .AcquireNextFrame(timeout.as_millis() as u32, &mut info, &mut resource)
        };
        match acquired {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.reopen()?;
                return Ok(None);
            }
            Err(e) => return Err(anyhow::Error::new(e).context("AcquireNextFrame")),
        }

        // LastPresentTime == 0 means the picture itself didn't change.
        let changed = info.LastPresentTime != 0 || !self.has_frame;
        let pointer_changed = self.update_pointer(&info);
        let result = if changed {
            let rects = self.changed_rects(&info);
            match resource {
                Some(res) => res
                    .cast::<ID3D11Texture2D>()
                    .map_err(anyhow::Error::from)
                    .and_then(|tex| self.copy_out(&tex, rects)),
                None => Ok(Vec::new()),
            }
        } else {
            Ok(Vec::new())
        };
        unsafe {
            let _ = self.dup.ReleaseFrame();
        }
        let bands = result?;
        if changed {
            self.has_frame = true;
        }
        if !self.has_frame || !(changed || pointer_changed) {
            return Ok(None);
        }
        let dirty = self.compose(bands);
        Ok(Some(BgraFrame {
            data: &self.out,
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            dirty: Some(dirty),
        }))
    }
}

/// Switches the calling thread to the desktop that receives input (after a
/// secure desktop such as UAC or the lock screen goes away). Best effort.
fn attach_input_desktop() {
    use windows::Win32::System::StationsAndDesktops::{
        OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
    };
    const GENERIC_ALL: u32 = 0x1000_0000;
    unsafe {
        match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(GENERIC_ALL),
        ) {
            // The handle stays open while the thread uses the desktop.
            Ok(desk) => {
                if let Err(e) = SetThreadDesktop(desk) {
                    log::debug!("SetThreadDesktop: {e}");
                }
            }
            Err(e) => log::debug!("OpenInputDesktop: {e}"),
        }
    }
}

/// Sorts row ranges and joins overlapping or touching ones.
fn merge_bands(mut v: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    v.retain(|(a, b)| b > a);
    v.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(v.len());
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}
