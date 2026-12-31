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
use anyhow::{anyhow, Context, Result};
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_MAP_READ_WRITE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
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
    /// The main monitor (where Windows shows the lock screen).
    Primary,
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
    /// Whether the device was made for video work (GPU conversion and the
    /// hardware encoder reading textures).
    video: bool,
    gpu: Option<Gpu>,
    /// The input desktop is the lock screen (or another secure desktop).
    locked: bool,
}

/// The picture kept on the GPU when the encoder reads textures.
struct Gpu {
    /// The desktop without the pointer.
    clean: ID3D11Texture2D,
    /// `clean` with the pointer; what gets converted.
    canvas: ID3D11Texture2D,
    /// Small CPU-visible copy of the area under the pointer.
    patch: Option<(ID3D11Texture2D, u32, u32)>,
    convert: Option<crate::gpu::Converter>,
    /// `clean` holds a picture.
    valid: bool,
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
            Target::Primary => outputs
                .into_iter()
                .find(|o| {
                    let r = o.desc.DesktopCoordinates;
                    r.left == 0 && r.top == 0
                })
                .ok_or_else(|| anyhow!("no main monitor"))?,
        };
        log::info!("capturing {}", describe(&info.desc));

        // A device made for video lets the GPU convert and the hardware
        // encoder read the picture in place; some drivers refuse that flag,
        // and then the CPU path is used.
        let create = |flags| unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &info.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map(|()| (device.unwrap(), context.unwrap()))
        };
        let (device, context, video) =
            match create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT) {
                Ok((d, c)) => (d, c, true),
                Err(e) => {
                    log::info!("no video device on this GPU ({e}); converting on the CPU");
                    let (d, c) =
                        create(D3D11_CREATE_DEVICE_BGRA_SUPPORT).context("D3D11CreateDevice")?;
                    (d, c, false)
                }
            };
        // The encoder uses the device from its own threads.
        let video = video
            && device
                .cast::<ID3D11Multithread>()
                .map(|m| unsafe { m.SetMultithreadProtected(true) })
                .is_ok();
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
            video,
            gpu: None,
            locked: false,
        })
    }

    /// Desktop Duplication is lost on mode changes, UAC prompts, lock screen,
    /// etc. Re-open the same output when that happens. A new resolution is
    /// fine: frames are scaled to the stream size, and the touch area follows
    /// `desktop_rect`.
    fn reopen(&mut self) -> Result<()> {
        const MAX_LOST_STREAK: u32 = 12;
        // Locked (Win+L) or on another secure screen: a normal app can't
        // capture that. Keep the session and wait for the unlock instead of
        // giving up, so the picture comes back by itself.
        let on_secure = super::ON_SECURE_DESKTOP.load(std::sync::atomic::Ordering::Relaxed);
        if !on_secure && pc_locked() {
            self.mark_locked("the PC is locked");
            return Ok(());
        }
        if self.locked {
            // Windows says it's unlocked; the capture agrees only once the
            // lock screen is really gone (on Windows 10 the input desktop
            // and session state can say "unlocked" a little early).
            attach_input_desktop();
            match Self::new(self.target.clone()) {
                Ok(fresh) => {
                    log::info!("the PC is unlocked again");
                    self.locked = false;
                    self.adopt(fresh, 0);
                    return Ok(());
                }
                Err(e) if !on_secure && refused_by_secure_desktop(&e) => {
                    std::thread::sleep(Duration::from_millis(500));
                    return Ok(());
                }
                Err(e) => {
                    log::info!("the PC is unlocked again ({e:#})");
                    self.locked = false;
                }
            }
        }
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
            return Err(anyhow::Error::new(super::CaptureLost)).context(
                "screen capture keeps failing (secure desktop or display change); restarting the session",
            );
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
                    self.adopt(fresh, streak);
                    return Ok(());
                }
                // Access denied: the lock screen (or UAC) has the screen;
                // wait for it like for a lock instead of giving up.
                Err(e) if !on_secure && refused_by_secure_desktop(&e) => {
                    self.mark_locked("the screen is on the lock screen or a secure prompt");
                    return Ok(());
                }
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
        Err(last_err.unwrap())
            .context(super::CaptureLost)
            .context("the monitor did not come back after a display change")
    }

    /// Waits a moment while the PC is locked; logs the change once.
    fn mark_locked(&mut self, why: &str) {
        if !self.locked {
            log::info!("{why}; waiting for it to be unlocked");
            self.locked = true;
        }
        self.lost_streak = 0;
        self.last_lost = None;
        std::thread::sleep(Duration::from_millis(500));
    }

    /// Switches to a freshly opened capture of the same output.
    fn adopt(&mut self, fresh: Self, streak: u32) {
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

impl DesktopDuplication {
    /// GPU path: keeps the desktop in `gpu.clean`, draws the pointer into
    /// `gpu.canvas` and returns the next NV12 texture of `dst` size.
    fn texture(&mut self, timeout: Duration, dst: (u32, u32)) -> Result<Option<ID3D11Texture2D>> {
        if self.gpu.is_none() {
            let size = (self.width, self.height);
            self.gpu = Some(Gpu {
                clean: crate::gpu::bgra_texture(&self.device, size)?,
                canvas: crate::gpu::bgra_texture(&self.device, size)?,
                patch: None,
                convert: None,
                valid: false,
            });
        }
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
        let gpu = self.gpu.as_mut().unwrap();
        let changed = info.LastPresentTime != 0 || !gpu.valid;
        let copied = match (&resource, changed) {
            (Some(res), true) => res
                .cast::<ID3D11Texture2D>()
                .map(|tex| unsafe { self.context.CopyResource(&gpu.clean, &tex) })
                .map_err(anyhow::Error::from),
            _ => Ok(()),
        };
        drop(resource);
        let pointer_changed = self.update_pointer(&info);
        unsafe {
            let _ = self.dup.ReleaseFrame();
        }
        copied?;
        let gpu = self.gpu.as_mut().unwrap();
        if changed {
            gpu.valid = true;
            // The CPU copy is now out of date; it starts over if used again.
            self.has_frame = false;
        }
        if !gpu.valid || !(changed || pointer_changed) {
            return Ok(None);
        }
        self.draw_pointer_gpu()?;
        let gpu = self.gpu.as_mut().unwrap();
        if gpu.convert.as_ref().map(|c| c.dst) != Some(dst) {
            gpu.convert = None;
            gpu.convert = Some(crate::gpu::Converter::new(
                &self.device,
                &self.context,
                &gpu.canvas,
                dst,
            )?);
        }
        gpu.convert.as_mut().unwrap().convert().map(Some)
    }

    /// `canvas` = `clean` plus the pointer. Only the small area under the
    /// pointer goes through the CPU, where `cursor::draw` handles every
    /// kind of pointer (including the ones that invert what is below).
    fn draw_pointer_gpu(&mut self) -> Result<()> {
        let gpu = self.gpu.as_mut().unwrap();
        unsafe { self.context.CopyResource(&gpu.canvas, &gpu.clean) };
        let (Some(shape), Some((x, y))) = (&self.pointer_shape, self.pointer_at) else {
            return Ok(());
        };
        let (w, h) = (self.width as i32, self.height as i32);
        let (x0, y0) = (x.clamp(0, w), y.clamp(0, h));
        let x1 = (x + shape.width as i32).clamp(0, w);
        let y1 = (y + shape.visible_height() as i32).clamp(0, h);
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        let (pw, ph) = ((x1 - x0) as u32, (y1 - y0) as u32);
        if gpu.patch.as_ref().is_none_or(|p| p.1 < pw || p.2 < ph) {
            let size = (pw.max(64), ph.max(64));
            gpu.patch = Some((
                crate::gpu::staging_texture(&self.device, size, true)?,
                size.0,
                size.1,
            ));
        }
        let patch = &gpu.patch.as_ref().unwrap().0;
        let area = D3D11_BOX {
            left: x0 as u32,
            top: y0 as u32,
            front: 0,
            right: x1 as u32,
            bottom: y1 as u32,
            back: 1,
        };
        unsafe {
            self.context
                .CopySubresourceRegion(patch, 0, 0, 0, 0, &gpu.clean, 0, Some(&area));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(patch, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let row = pw as usize * 4;
            let base = mapped.pData as *mut u8;
            let mut pixels = vec![0u8; row * ph as usize];
            for r in 0..ph as usize {
                std::ptr::copy_nonoverlapping(
                    base.add(r * pitch),
                    pixels[r * row..].as_mut_ptr(),
                    row,
                );
            }
            cursor::draw(shape, x - x0, y - y0, &mut pixels, pw, ph);
            for r in 0..ph as usize {
                std::ptr::copy_nonoverlapping(pixels[r * row..].as_ptr(), base.add(r * pitch), row);
            }
            self.context.Unmap(patch, 0);
            let from = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: pw,
                bottom: ph,
                back: 1,
            };
            self.context.CopySubresourceRegion(
                &gpu.canvas,
                0,
                x0 as u32,
                y0 as u32,
                0,
                patch,
                0,
                Some(&from),
            );
        }
        Ok(())
    }

    /// The desktop picture read back from the GPU, for screenshots.
    fn gpu_snapshot(&self) -> Option<Vec<u8>> {
        let gpu = self.gpu.as_ref().filter(|g| g.valid)?;
        let staging =
            crate::gpu::staging_texture(&self.device, (self.width, self.height), false).ok()?;
        unsafe {
            self.context.CopyResource(&staging, &gpu.clean);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;
            let row = self.width as usize * 4;
            let pitch = mapped.RowPitch as usize;
            let src =
                std::slice::from_raw_parts(mapped.pData as *const u8, pitch * self.height as usize);
            let mut out = vec![0u8; row * self.height as usize];
            for y in 0..self.height as usize {
                out[y * row..(y + 1) * row].copy_from_slice(&src[y * pitch..y * pitch + row]);
            }
            self.context.Unmap(&staging, 0);
            Some(out)
        }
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
        if self.has_frame {
            return Some((self.buf.clone(), self.width, self.height));
        }
        self.gpu_snapshot()
            .map(|pixels| (pixels, self.width, self.height))
    }

    fn locked(&self) -> bool {
        self.locked
    }

    fn d3d_device(&self) -> Option<ID3D11Device> {
        self.video.then(|| self.device.clone())
    }

    fn next_texture(
        &mut self,
        timeout: Duration,
        dst: (u32, u32),
    ) -> Result<Option<ID3D11Texture2D>> {
        self.texture(timeout, dst)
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

/// Whether the desktop that gets input is the lock screen (or UAC's secure
/// desktop): a normal process can't open it, or it isn't called "Default".
/// Whether Desktop Duplication was refused with "access denied", which is
/// what it says while the lock screen or a UAC prompt has the screen.
pub fn refused_by_secure_desktop(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<windows::core::Error>()
            .is_some_and(|w| w.code() == windows::Win32::Foundation::E_ACCESSDENIED)
    })
}

/// Whether this PC's session is locked (Win+L) or on another secure
/// desktop. Windows' own session state is the reliable part: on Windows 10
/// the input desktop can look like the normal one again a moment after
/// locking, while capture is still refused.
pub fn pc_locked() -> bool {
    if input_desktop_is_secure() {
        return true;
    }
    let mut session = 0u32;
    let ok = unsafe {
        windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(
            std::process::id(),
            &mut session,
        )
    }
    .is_ok();
    ok && crate::unlock::service::session_locked(session)
}

pub fn input_desktop_is_secure() -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
        DESKTOP_READOBJECTS, UOI_NAME,
    };
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return true;
        };
        let mut name = [0u16; 64];
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            (name.len() * 2) as u32,
            None,
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        let name = String::from_utf16_lossy(&name);
        ok && !name.trim_end_matches('\0').eq_ignore_ascii_case("Default")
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
