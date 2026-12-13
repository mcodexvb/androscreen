//! Windows capture with the DXGI Desktop Duplication API.
//!
//! Works for physical monitors and for virtual monitors created by an Indirect
//! Display driver (which is how extend mode will work in milestone 3).
//!
//! Known gaps for milestone 1: the mouse cursor is not drawn into the frame,
//! and rotated (portrait) monitors are sent unrotated.

use super::FrameSource;
use crate::convert::BgraFrame;
use crate::input::Rect;
use anyhow::{anyhow, bail, Context, Result};
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC,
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
    buf: Vec<u8>,
    has_frame: bool,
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
            has_frame: false,
        })
    }

    /// Desktop Duplication is lost on mode changes, UAC prompts, lock screen,
    /// etc. Re-open the same output when that happens.
    fn reopen(&mut self) -> Result<()> {
        log::warn!("desktop duplication lost (mode change, lock screen or UAC); reopening");
        let fresh = Self::new(self.target.clone())?;
        if (fresh.width, fresh.height) != (self.width, self.height) {
            bail!("monitor resolution changed; reconnect the phone to restart the stream");
        }
        *self = fresh;
        Ok(())
    }

    fn copy_out(&mut self, tex: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            if self.staging.is_none() {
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
            self.context.CopyResource(staging, tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row = self.width as usize * 4;
            let pitch = mapped.RowPitch as usize;
            let src =
                std::slice::from_raw_parts(mapped.pData as *const u8, pitch * self.height as usize);
            for y in 0..self.height as usize {
                self.buf[y * row..(y + 1) * row].copy_from_slice(&src[y * pitch..y * pitch + row]);
            }
            self.context.Unmap(staging, 0);
        }
        Ok(())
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

        // LastPresentTime == 0 means only the mouse moved; the image is unchanged.
        let changed = info.LastPresentTime != 0 || !self.has_frame;
        let result = if changed {
            match resource {
                Some(res) => res
                    .cast::<ID3D11Texture2D>()
                    .map_err(anyhow::Error::from)
                    .and_then(|tex| self.copy_out(&tex)),
                None => Ok(()),
            }
        } else {
            Ok(())
        };
        unsafe {
            let _ = self.dup.ReleaseFrame();
        }
        result?;
        if !changed {
            return Ok(None);
        }
        self.has_frame = true;
        Ok(Some(BgraFrame {
            data: &self.buf,
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
        }))
    }
}
