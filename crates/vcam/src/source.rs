use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use androscreen_camshare as camshare;
use windows::core::{implement, ComObject, Interface, Ref, Result, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SET_NOT_FOUND, E_INVALIDARG, E_POINTER, HANDLE, HINSTANCE, HMODULE, S_FALSE,
    S_OK,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

use windows_core::IUnknown;

pub const CLSID_ANDROSCREEN_CAMERA: GUID = GUID::from_u128(0xd4da8cd2_7536_423b_99c5_459d19737171);

static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static OBJECTS: AtomicU32 = AtomicU32::new(0);

const FRAME_100NS: i64 = 10_000_000 / camshare::FPS as i64;

fn hr_set_not_found() -> windows::core::Error {
    HRESULT::from_win32(ERROR_SET_NOT_FOUND.0).into()
}

/// Turns a panic into an error instead of unwinding into Windows.
pub(crate) fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(windows::Win32::Foundation::E_UNEXPECTED.into()))
}

// ---------- shared memory reader ----------

struct Shared {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

unsafe impl Send for Shared {}

impl Shared {
    fn open() -> Option<Self> {
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        // Local\ first: inside an app (DirectShow) that is this user's session.
        let names =
            std::iter::once(format!("Local\\{}", camshare::NAME)).chain(camshare::names(session));
        for name in names {
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let handle =
                match unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr())) } {
                    Ok(h) => h,
                    Err(_) => continue,
                };
            let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, camshare::TOTAL_SIZE) };
            if view.Value.is_null() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                continue;
            }
            return Some(Self { handle, view });
        }
        None
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Fills `out` with the latest tablet picture, or the placeholder.
///
/// `out` must be the same buffer on every call: when the writer is busy, or a
/// picture is late, the previous picture is shown again instead of flashing
/// the placeholder.
#[derive(Default)]
pub(crate) struct Frames {
    shared: Option<Shared>,
    last_try: Option<Instant>,
    /// `out` holds a good picture from an earlier call.
    have: bool,
    /// A stored copy of the last good picture, for a read that tore `out`.
    last: Vec<u8>,
}

impl Frames {
    pub(crate) fn fill(&mut self, out: &mut [u8]) {
        if self.shared.is_none() && self.last_try.is_none_or(|t| t.elapsed().as_millis() > 1000) {
            self.last_try = Some(Instant::now());
            self.shared = Shared::open();
        }
        let got = match &self.shared {
            Some(s) => unsafe { camshare::read(s.view.Value as *const u8, out) },
            None => camshare::Got::Nothing,
        };
        match got {
            camshare::Got::Picture => {
                self.have = true;
                self.last.clear();
                self.last.extend_from_slice(out);
            }
            camshare::Got::Busy if self.have => out.copy_from_slice(&self.last),
            _ => {
                self.have = false;
                camshare::placeholder(out);
            }
        }
    }
}

// ---------- media type and descriptors ----------

fn pack(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn media_type() -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(camshare::WIDTH, camshare::HEIGHT))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(camshare::FPS, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, camshare::WIDTH)?;
        t.SetUINT32(&MF_MT_SAMPLE_SIZE, camshare::FRAME_SIZE as u32)?;
        Ok(t)
    }
}

// ---------- the stream ----------

struct StreamState {
    state: MF_STREAM_STATE,
    source: Option<IMFMediaSource>,
    frames: Frames,
    buf: Vec<u8>,
    started: Option<Instant>,
}

#[implement(IMFMediaStream2, IKsControl)]
struct Stream {
    queue: IMFMediaEventQueue,
    descriptor: IMFStreamDescriptor,
    inner: Mutex<StreamState>,
}

impl Stream {
    fn new(source: IMFMediaSource, descriptor: IMFStreamDescriptor) -> Result<Self> {
        Ok(Self {
            queue: unsafe { MFCreateEventQueue()? },
            descriptor,
            inner: Mutex::new(StreamState {
                state: MF_STREAM_STATE_STOPPED,
                source: Some(source),
                frames: Frames::default(),
                buf: vec![0; camshare::FRAME_SIZE],
                started: None,
            }),
        })
    }

    fn start(&self, at: &PROPVARIANT) -> Result<()> {
        let mut s = self
            .inner
            .lock()
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        s.state = MF_STREAM_STATE_RUNNING;
        s.started = Some(Instant::now());
        drop(s);
        unsafe {
            self.queue
                .QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, at)
        }
    }

    fn stop(&self) -> Result<()> {
        let mut s = self
            .inner
            .lock()
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        s.state = MF_STREAM_STATE_STOPPED;
        drop(s);
        unsafe {
            self.queue.QueueEventParamVar(
                MEStreamStopped.0 as u32,
                &GUID::zeroed(),
                S_OK,
                &PROPVARIANT::default(),
            )
        }
    }

    fn shutdown(&self) {
        if let Ok(mut s) = self.inner.lock() {
            s.state = MF_STREAM_STATE_STOPPED;
            s.source = None;
            s.frames.shared = None;
        }
        unsafe {
            let _ = self.queue.Shutdown();
        }
    }
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue.BeginGetEvent(callback.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue.EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(
        &self,
        met: u32,
        ext: *const GUID,
        hr: HRESULT,
        value: *const PROPVARIANT,
    ) -> Result<()> {
        unsafe { self.queue.QueueEventParamVar(met, ext, hr, value) }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        let s = self
            .inner
            .lock()
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        s.source.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.descriptor.clone())
    }

    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        guard(|| unsafe {
            let mut s = self
                .inner
                .lock()
                .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
            if s.source.is_none() {
                return Err(MF_E_SHUTDOWN.into());
            }
            if s.state != MF_STREAM_STATE_RUNNING {
                return Err(MF_E_INVALIDREQUEST.into());
            }
            let st = &mut *s;
            st.frames.fill(&mut st.buf);
            let buffer = MFCreateMemoryBuffer(camshare::FRAME_SIZE as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(st.buf.as_ptr(), ptr, camshare::FRAME_SIZE);
            buffer.Unlock()?;
            buffer.SetCurrentLength(camshare::FRAME_SIZE as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(FRAME_100NS)?;
            if let Some(t) = token.as_ref() {
                sample.SetUnknown(&MFSampleExtension_Token, t)?;
            }
            drop(s);
            self.queue
                .QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)
        })
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        let mut s = self
            .inner
            .lock()
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        s.state = value;
        Ok(())
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        let s = self
            .inner
            .lock()
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        Ok(s.state)
    }
}

impl IKsControl_Impl for Stream_Impl {
    fn KsProperty(
        &self,
        _p: *const KSIDENTIFIER,
        _pl: u32,
        _d: *mut c_void,
        _dl: u32,
        _r: *mut u32,
    ) -> Result<()> {
        Err(hr_set_not_found())
    }
    fn KsMethod(
        &self,
        _p: *const KSIDENTIFIER,
        _pl: u32,
        _d: *mut c_void,
        _dl: u32,
        _r: *mut u32,
    ) -> Result<()> {
        Err(hr_set_not_found())
    }
    fn KsEvent(
        &self,
        _p: *const KSIDENTIFIER,
        _pl: u32,
        _d: *mut c_void,
        _dl: u32,
        _r: *mut u32,
    ) -> Result<()> {
        Err(hr_set_not_found())
    }
}

// ---------- the source ----------

struct SourceState {
    stream: Option<ComObject<Stream>>,
    shut_down: bool,
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
struct Source {
    queue: IMFMediaEventQueue,
    attributes: IMFAttributes,
    presentation: IMFPresentationDescriptor,
    stream_attributes: IMFAttributes,
    inner: Mutex<SourceState>,
}

impl Source {
    fn create() -> Result<IMFMediaSource> {
        unsafe {
            let mt = media_type()?;
            let sd = MFCreateStreamDescriptor(0, &[Some(mt.clone())])?;
            let handler = sd.GetMediaTypeHandler()?;
            handler.SetCurrentMediaType(&mt)?;
            // Stream attributes the camera service needs.
            let sa: IMFAttributes = sd.cast()?;
            sa.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            sa.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
            sa.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            sa.SetUINT32(
                &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
                MFFrameSourceTypes_Color.0 as u32,
            )?;
            let pd = MFCreatePresentationDescriptor(Some(&[Some(sd.clone())]))?;
            pd.SelectStream(0)?;
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes.ok_or(E_POINTER)?;
            let source = ComObject::new(Source {
                queue: MFCreateEventQueue()?,
                attributes,
                presentation: pd,
                stream_attributes: sa,
                inner: Mutex::new(SourceState {
                    stream: None,
                    shut_down: false,
                }),
            });
            let iface: IMFMediaSource = source.to_interface::<IMFMediaSourceEx>().cast()?;
            let stream = ComObject::new(Stream::new(iface.clone(), sd)?);
            source
                .inner
                .lock()
                .map_err(|_| windows::Win32::Foundation::E_FAIL)?
                .stream = Some(stream);
            Ok(iface)
        }
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue.BeginGetEvent(callback.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue.EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(
        &self,
        met: u32,
        ext: *const GUID,
        hr: HRESULT,
        value: *const PROPVARIANT,
    ) -> Result<()> {
        unsafe { self.queue.QueueEventParamVar(met, ext, hr, value) }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        unsafe { self.presentation.Clone() }
    }

    fn Start(
        &self,
        pd: Ref<IMFPresentationDescriptor>,
        _format: *const GUID,
        start: *const PROPVARIANT,
    ) -> Result<()> {
        guard(|| unsafe {
            let pd = pd.as_ref().ok_or(E_INVALIDARG)?;
            let s = self
                .inner
                .lock()
                .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
            if s.shut_down {
                return Err(MF_E_SHUTDOWN.into());
            }
            let stream = s.stream.clone().ok_or(MF_E_SHUTDOWN)?;
            let stream_if: IMFMediaStream = stream.to_interface::<IMFMediaStream2>().cast()?;
            drop(s);
            let mut selected = windows::core::BOOL::default();
            let mut sd = None;
            pd.GetStreamDescriptorByIndex(0, &mut selected, &mut sd)?;
            let empty = PROPVARIANT::default();
            let at = if start.is_null() { &empty } else { &*start };
            if selected.as_bool() {
                self.queue.QueueEventParamUnk(
                    MENewStream.0 as u32,
                    &GUID::zeroed(),
                    S_OK,
                    &stream_if,
                )?;
                stream.start(at)?;
            }
            self.queue
                .QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, at)
        })
    }

    fn Stop(&self) -> Result<()> {
        guard(|| unsafe {
            let s = self
                .inner
                .lock()
                .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
            if s.shut_down {
                return Err(MF_E_SHUTDOWN.into());
            }
            if let Some(stream) = &s.stream {
                stream.stop()?;
            }
            drop(s);
            self.queue.QueueEventParamVar(
                MESourceStopped.0 as u32,
                &GUID::zeroed(),
                S_OK,
                &PROPVARIANT::default(),
            )
        })
    }

    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        let mut s = self
            .inner
            .lock()
            .map_err(|_| windows::Win32::Foundation::E_FAIL)?;
        if s.shut_down {
            return Ok(());
        }
        s.shut_down = true;
        if let Some(stream) = s.stream.take() {
            stream.shutdown();
        }
        drop(s);
        unsafe {
            let _ = self.queue.Shutdown();
        }
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        Ok(self.attributes.clone())
    }
    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        if id == 0 {
            Ok(self.stream_attributes.clone())
        } else {
            Err(MF_E_INVALIDSTREAMNUMBER.into())
        }
    }
    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        // System-memory frames only.
        Ok(())
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(
        &self,
        _service: *const GUID,
        _riid: *const GUID,
        _out: *mut *mut c_void,
    ) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(
        &self,
        _p: *const KSIDENTIFIER,
        _pl: u32,
        _d: *mut c_void,
        _dl: u32,
        _r: *mut u32,
    ) -> Result<()> {
        Err(hr_set_not_found())
    }
    fn KsMethod(
        &self,
        _p: *const KSIDENTIFIER,
        _pl: u32,
        _d: *mut c_void,
        _dl: u32,
        _r: *mut u32,
    ) -> Result<()> {
        Err(hr_set_not_found())
    }
    fn KsEvent(
        &self,
        _p: *const KSIDENTIFIER,
        _pl: u32,
        _d: *mut c_void,
        _dl: u32,
        _r: *mut u32,
    ) -> Result<()> {
        Err(hr_set_not_found())
    }
}

// ---------- COM plumbing ----------

#[implement(IClassFactory)]
struct Factory {
    dshow: bool,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        guard(|| unsafe {
            if out.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            *out = std::ptr::null_mut();
            if outer.is_some() {
                return Err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION.into());
            }
            OBJECTS.fetch_add(1, Ordering::SeqCst);
            if self.dshow {
                return crate::dshow::Filter::create()?.query(&*riid, out).ok();
            }
            let source = Source::create()?;
            source.query(&*riid, out).ok()
        })
    }
    fn LockServer(&self, _lock: windows::core::BOOL) -> Result<()> {
        Ok(())
    }
}

#[no_mangle]
pub extern "system" fn DllMain(
    module: HINSTANCE,
    reason: u32,
    _reserved: *mut c_void,
) -> windows::core::BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0, Ordering::SeqCst);
    }
    true.into()
}

/// # Safety
/// Called by COM with valid pointers.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if clsid.is_null() || riid.is_null() || out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    let dshow = *clsid == crate::dshow::CLSID_ANDROSCREEN_DSHOW;
    if *clsid != CLSID_ANDROSCREEN_CAMERA && !dshow {
        return windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory { dshow }.into();
    factory.query(&*riid, out)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    // Media Foundation keeps sources alive in ways we can't count; stay loaded.
    S_FALSE
}

fn clsid_key_for(clsid: &str) -> Vec<u16> {
    format!("SOFTWARE\\Classes\\CLSID\\{clsid}")
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

fn set_string(key: HKEY, name: Option<&str>, value: &str) -> Result<()> {
    let name_w: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain(Some(0)).collect());
    let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    unsafe {
        RegSetValueExW(
            key,
            name_w
                .as_ref()
                .map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            None,
            REG_SZ,
            Some(bytes),
        )
        .ok()
    }
}

fn create_key(path: &[u16]) -> Result<HKEY> {
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()?;
    }
    Ok(key)
}

/// Registers the camera source (needs administrator rights; `regsvr32`).
#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    let r = guard(|| unsafe {
        let mut path = [0u16; 1024];
        let n =
            GetModuleFileNameW(Some(HMODULE(MODULE.load(Ordering::SeqCst))), &mut path) as usize;
        if n == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let dll = String::from_utf16_lossy(&path[..n]);
        for clsid in [crate::CLSID_STRING, camshare::CLSID_DSHOW] {
            let base = clsid_key_for(clsid);
            let key = create_key(&base)?;
            set_string(key, None, camshare::FRIENDLY_NAME)?;
            let _ = windows::Win32::System::Registry::RegCloseKey(key);
            let mut inproc: Vec<u16> = base[..base.len() - 1].to_vec();
            inproc.extend("\\InprocServer32".encode_utf16());
            inproc.push(0);
            let key = create_key(&inproc)?;
            set_string(key, None, &dll)?;
            set_string(key, Some("ThreadingModel"), "Both")?;
            let _ = windows::Win32::System::Registry::RegCloseKey(key);
        }
        // On Windows 10 apps find the camera through DirectShow. Windows 11
        // already shows the Media Foundation virtual camera to DirectShow
        // apps, so registering both would list it twice.
        // (regsvr32 has COM initialised on this thread.)
        if !crate::has_virtual_camera_api() {
            crate::dshow::register()?;
        }
        Ok(())
    });
    match r {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    let _ = guard(|| {
        crate::dshow::unregister();
        Ok(())
    });
    let mut result = S_OK;
    for clsid in [crate::CLSID_STRING, camshare::CLSID_DSHOW] {
        let key = clsid_key_for(clsid);
        let r = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr())) };
        if !(r.is_ok() || r == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND) {
            result = r.to_hresult();
        }
    }
    result
}
