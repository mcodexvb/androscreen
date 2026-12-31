//! AndroScreen's virtual camera for Windows 11.
//!
//! Windows loads this DLL into its camera service (Frame Server) when an app
//! opens the "AndroScreen Camera" that the AndroScreen app registers with
//! `MFCreateVirtualCamera`. It is a Media Foundation media source with one
//! NV12 1280x720 stream, and it copies each picture from the shared memory
//! the app writes (see `androscreen-camshare`). With no picture (tablet
//! camera off) it shows a plain dark frame.
//!
//! Everything here must fail softly: an error is returned as an HRESULT, never
//! a panic, because a crash would take down Windows' camera service.

#[cfg(windows)]
mod dshow;
#[cfg(windows)]
mod source;

#[cfg(windows)]
pub use source::CLSID_ANDROSCREEN_CAMERA;

/// The CLSID as text, as `MFCreateVirtualCamera` wants it.
pub const CLSID_STRING: &str = androscreen_camshare::CLSID;

/// Whether this Windows has `MFCreateVirtualCamera` (Windows 11 and later).
#[cfg(windows)]
pub fn has_virtual_camera_api() -> bool {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        match LoadLibraryW(w!("mfsensorgroup.dll")) {
            Ok(lib) => GetProcAddress(lib, s!("MFCreateVirtualCamera")).is_some(),
            Err(_) => false,
        }
    }
}
