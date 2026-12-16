//! Windows sinks: the "AndroScreen Camera" virtual camera and the VB-CABLE
//! microphone output.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use windows::core::Interface;
use windows::core::{s, w, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE};
use windows::Win32::Media::MediaFoundation::{
    IMFVirtualCamera, MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};

use super::{CameraSink, MicSink, MAX_AUDIO_MS, PREBUFFER_MS};

const SETUP_HINT: &str = "The PC needs a one-time camera setup: open AndroScreen on the PC, go to Display and click \"Set up camera\".";
const REGDB_E_CLASSNOTREG: HRESULT = HRESULT(0x8004_0154_u32 as i32);

/// Shared memory the virtual camera reads from.
struct Mapping {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    writer: camshare::Writer,
}

impl Mapping {
    fn create() -> Result<Self, String> {
        // Windows' camera service runs as LocalService, in another session:
        // let it (and SYSTEM) read; only this user may write.
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w!("D:P(A;;GA;;;SY)(A;;GA;;;OW)(A;;GR;;;LS)"),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(|e| format!("camera memory permissions: {e}"))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        // The global name needs admin rights; the session-local one is what
        // the camera service finds as Session\<n>\AndroScreenCamera.
        let mut result = Err("no name".to_string());
        for name in [
            format!("Global\\{}", camshare::NAME),
            format!("Local\\{}", camshare::NAME),
        ] {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            match unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    Some(&sa),
                    PAGE_READWRITE,
                    0,
                    camshare::TOTAL_SIZE as u32,
                    PCWSTR(wide.as_ptr()),
                )
            } {
                Ok(h) => {
                    result = Ok(h);
                    break;
                }
                Err(e) => result = Err(format!("{name}: {e}")),
            }
        }
        unsafe { LocalFree(Some(HLOCAL(sd.0))) };
        let handle = result.map_err(|e| format!("camera memory: {e}"))?;
        let view =
            unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, camshare::TOTAL_SIZE) };
        if view.Value.is_null() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err("camera memory: could not map it".into());
        }
        let writer = unsafe { camshare::Writer::new(view.Value as *mut u8) };
        Ok(Self {
            handle,
            view,
            writer,
        })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        self.writer.clear();
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

type CreateVirtualCamera = unsafe extern "system" fn(
    i32,
    i32,
    i32,
    PCWSTR,
    PCWSTR,
    *const GUID,
    u32,
    *mut *mut c_void,
) -> HRESULT;

/// Registers "AndroScreen Camera" for this user until the connection ends.
/// Looked up at run time: the function only exists on Windows 11.
/// Returns Ok(None) on Windows 10, where apps find the camera through its
/// DirectShow registration instead.
fn create_virtual_camera() -> Result<Option<IMFVirtualCamera>, String> {
    let Some(f) = (unsafe { LoadLibraryW(w!("mfsensorgroup.dll")) })
        .ok()
        .and_then(|lib| unsafe { GetProcAddress(lib, s!("MFCreateVirtualCamera")) })
    else {
        return if directshow_registered() {
            Ok(None)
        } else {
            Err(SETUP_HINT.into())
        };
    };
    let create: CreateVirtualCamera = unsafe { std::mem::transmute(f) };
    let name: Vec<u16> = camshare::FRIENDLY_NAME.encode_utf16().chain([0]).collect();
    let clsid: Vec<u16> = camshare::CLSID.encode_utf16().chain([0]).collect();
    let mut raw = std::ptr::null_mut();
    // SoftwareCameraSource, Session lifetime (gone when we exit), current user.
    let hr = unsafe {
        create(
            0,
            0,
            0,
            PCWSTR(name.as_ptr()),
            PCWSTR(clsid.as_ptr()),
            std::ptr::null(),
            0,
            &mut raw,
        )
    };
    if hr == REGDB_E_CLASSNOTREG {
        return Err(SETUP_HINT.into());
    }
    hr.ok()
        .map_err(|e| format!("Could not add the AndroScreen camera: {e}"))?;
    let cam = unsafe { IMFVirtualCamera::from_raw(raw) };
    match unsafe { cam.Start(None) } {
        Ok(()) => Ok(Some(cam)),
        Err(e) if e.code() == REGDB_E_CLASSNOTREG => Err(SETUP_HINT.into()),
        Err(e) => {
            unsafe {
                let _ = cam.Shutdown();
            }
            Err(format!("Could not start the AndroScreen camera: {e}"))
        }
    }
}

/// The camera's DirectShow filter is registered (the one-time setup ran).
fn directshow_registered() -> bool {
    let path: Vec<u16> = format!(
        "SOFTWARE\\Classes\\CLSID\\{}\\InprocServer32",
        camshare::CLSID_DSHOW
    )
    .encode_utf16()
    .chain([0])
    .collect();
    let mut key = HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        )
    }
    .is_ok();
    if ok {
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    ok
}

#[derive(Default)]
pub struct VirtualCamera {
    mf: bool,
    mapping: Option<Mapping>,
    camera: Option<IMFVirtualCamera>,
    /// Windows 10: apps open the DirectShow camera themselves.
    directshow: bool,
}

impl CameraSink for VirtualCamera {
    fn start(&mut self) -> Result<(), String> {
        if self.mapping.is_none() {
            self.mapping = Some(Mapping::create()?);
        }
        if self.camera.is_none() && !self.directshow {
            if !self.mf {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    MFStartup(MF_VERSION, MFSTARTUP_FULL)
                        .map_err(|e| format!("Media Foundation: {e}"))?;
                }
                self.mf = true;
            }
            match create_virtual_camera()? {
                Some(cam) => self.camera = Some(cam),
                None => self.directshow = true,
            }
        }
        Ok(())
    }

    fn frame(&mut self, nv12: &[u8]) {
        if let Some(m) = &mut self.mapping {
            m.writer.write(nv12);
        }
    }

    fn stop(&mut self) {
        // Keep the camera registered (apps in a call keep their device) and
        // let it show its placeholder.
        if let Some(m) = &mut self.mapping {
            m.writer.clear();
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        if let Some(cam) = self.camera.take() {
            unsafe {
                let _ = cam.Stop();
                let _ = cam.Shutdown();
            }
        }
        self.mapping = None;
        if self.mf {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

/// Mono samples waiting to be played.
struct Ring {
    q: VecDeque<f32>,
    cap: usize,
    prebuffer: usize,
    playing: bool,
}

impl Ring {
    fn pop(&mut self) -> f32 {
        if !self.playing {
            if self.q.len() < self.prebuffer {
                return 0.0;
            }
            self.playing = true;
        }
        match self.q.pop_front() {
            Some(s) => s,
            None => {
                // Ran dry: wait for a little audio again before resuming.
                self.playing = false;
                0.0
            }
        }
    }
}

#[derive(Default)]
pub struct CableOutput {
    stream: Option<cpal::Stream>,
    ring: Option<Arc<Mutex<Ring>>>,
}

pub(super) fn find_cable() -> Option<cpal::Device> {
    let host = cpal::default_host();
    host.output_devices().ok()?.find(|d| {
        d.description()
            .map(|n| n.name().to_ascii_lowercase().contains("cable input"))
            .unwrap_or(false)
    })
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    ring: Arc<Mutex<Ring>>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    device.build_output_stream::<T, _, _>(
        config,
        move |out: &mut [T], _| {
            let mut r = match ring.lock() {
                Ok(r) => r,
                Err(p) => p.into_inner(),
            };
            for frame in out.chunks_mut(channels) {
                let s = r.pop();
                for o in frame {
                    *o = T::from_sample(s);
                }
            }
        },
        |e| log::warn!("microphone output: {e}"),
        None,
    )
}

impl MicSink for CableOutput {
    fn start(&mut self) -> Result<u32, String> {
        self.stop();
        let device = find_cable().ok_or_else(|| {
            "To use the tablet as a microphone, install the free VB-CABLE driver (vb-audio.com/Cable), then turn the mic on again.".to_string()
        })?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("VB-CABLE: {e}"))?;
        let config = supported.config();
        let rate = config.sample_rate;
        let ring = Arc::new(Mutex::new(Ring {
            q: VecDeque::new(),
            cap: rate as usize * MAX_AUDIO_MS / 1000,
            prebuffer: rate as usize * PREBUFFER_MS / 1000,
            playing: false,
        }));
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, config, ring.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, config, ring.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, config, ring.clone()),
            other => return Err(format!("VB-CABLE uses an unsupported format ({other:?}).")),
        }
        .map_err(|e| format!("VB-CABLE: {e}"))?;
        stream.play().map_err(|e| format!("VB-CABLE: {e}"))?;
        self.stream = Some(stream);
        self.ring = Some(ring);
        Ok(rate)
    }

    fn push(&mut self, samples: &[f32]) {
        let Some(ring) = &self.ring else { return };
        let mut r = match ring.lock() {
            Ok(r) => r,
            Err(p) => p.into_inner(),
        };
        r.q.extend(samples.iter().copied());
        // Too far behind (the PC was busy): drop the oldest audio so the
        // voice stays close to live.
        let excess = r.q.len().saturating_sub(r.cap);
        if excess > 0 {
            let n = excess + r.prebuffer.min(r.q.len() - excess);
            r.q.drain(..n);
        }
    }

    fn stop(&mut self) {
        self.stream = None;
        self.ring = None;
    }
}
