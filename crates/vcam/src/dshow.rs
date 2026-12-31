//! "AndroScreen Camera" as a DirectShow video capture filter, for Windows 10
//! and for desktop apps that look for cameras through DirectShow (Zoom,
//! Teams, Chrome, Edge, OBS). It runs inside the app that opens it.
//!
//! One output pin, YUY2 1280x720 at 30 fps. A worker thread copies the latest
//! tablet picture from shared memory (or the placeholder) into each sample.
//! Every entry point is wrapped so that a bug returns an error to the app
//! instead of crashing it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use androscreen_camshare as camshare;
use windows::core::{implement, Interface, Ref, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, RECT, SIZE, S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::IReferenceClock;
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AMPROPSETID_Pin, CLSID_MemoryAllocator, FORMAT_VideoInfo, MEDIATYPE_Video, AM_MEDIA_TYPE,
    MEDIASUBTYPE_YUY2, PIN_CATEGORY_CAPTURE, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IPersist_Impl,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows_core::IUnknownImpl;

use crate::source::{guard, Frames};

pub const CLSID_ANDROSCREEN_DSHOW: GUID = GUID::from_u128(0x773f820f_2866_4804_b570_dca9fc3e30f2);

const W: i32 = camshare::WIDTH as i32;
const H: i32 = camshare::HEIGHT as i32;
const SAMPLE_SIZE: u32 = (W * H * 2) as u32;
const FRAME_100NS: i64 = 10_000_000 / camshare::FPS as i64;
const PIN_NAME: &str = "Capture";
const KSPROPERTY_SUPPORT_GET: u32 = 1;
/// HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND) and (ERROR_NOT_FOUND).
const E_PROP_SET_UNSUPPORTED: HRESULT = HRESULT(0x8007_0492_u32 as i32);
const E_PROP_ID_UNSUPPORTED: HRESULT = HRESULT(0x8007_0490_u32 as i32);

// ---------- media types ----------

fn video_info() -> VIDEOINFOHEADER {
    VIDEOINFOHEADER {
        rcSource: RECT::default(),
        rcTarget: RECT::default(),
        dwBitRate: SAMPLE_SIZE * 8 * camshare::FPS,
        dwBitErrorRate: 0,
        AvgTimePerFrame: FRAME_100NS,
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: W,
            biHeight: H,
            biPlanes: 1,
            biBitCount: 16,
            biCompression: u32::from_le_bytes(*b"YUY2"),
            biSizeImage: SAMPLE_SIZE,
            ..Default::default()
        },
    }
}

/// Fills `mt` with our one format. The format block is allocated with
/// CoTaskMemAlloc, as DirectShow expects; the caller frees it.
unsafe fn fill_media_type(mt: *mut AM_MEDIA_TYPE) -> Result<()> {
    if mt.is_null() {
        return Err(E_POINTER.into());
    }
    let fmt = CoTaskMemAlloc(std::mem::size_of::<VIDEOINFOHEADER>()) as *mut VIDEOINFOHEADER;
    if fmt.is_null() {
        return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
    }
    fmt.write(video_info());
    std::ptr::write(
        mt,
        AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Video,
            subtype: MEDIASUBTYPE_YUY2,
            bFixedSizeSamples: true.into(),
            bTemporalCompression: false.into(),
            lSampleSize: SAMPLE_SIZE,
            formattype: FORMAT_VideoInfo,
            pUnk: std::mem::ManuallyDrop::new(None),
            cbFormat: std::mem::size_of::<VIDEOINFOHEADER>() as u32,
            pbFormat: fmt as *mut u8,
        },
    );
    Ok(())
}

/// A whole AM_MEDIA_TYPE on the COM heap (for enumerators and GetFormat).
unsafe fn new_media_type() -> Result<*mut AM_MEDIA_TYPE> {
    let mt = CoTaskMemAlloc(std::mem::size_of::<AM_MEDIA_TYPE>()) as *mut AM_MEDIA_TYPE;
    if mt.is_null() {
        return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
    }
    if let Err(e) = fill_media_type(mt) {
        CoTaskMemFree(Some(mt as *const c_void));
        return Err(e);
    }
    Ok(mt)
}

/// Whether a proposed type is (compatible with) ours. GUID_NULL fields are wildcards.
unsafe fn accepts(mt: *const AM_MEDIA_TYPE) -> bool {
    let Some(mt) = mt.as_ref() else { return true };
    let wild = GUID::zeroed();
    if mt.majortype != wild && mt.majortype != MEDIATYPE_Video {
        return false;
    }
    if mt.subtype != wild && mt.subtype != MEDIASUBTYPE_YUY2 {
        return false;
    }
    if mt.formattype != wild && mt.formattype != FORMAT_VideoInfo {
        return false;
    }
    if mt.formattype == FORMAT_VideoInfo
        && !mt.pbFormat.is_null()
        && mt.cbFormat as usize >= std::mem::size_of::<VIDEOINFOHEADER>()
    {
        let vi = &*(mt.pbFormat as *const VIDEOINFOHEADER);
        if vi.bmiHeader.biWidth != W || vi.bmiHeader.biHeight.abs() != H {
            return false;
        }
    }
    true
}

fn co_string(s: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let p = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if p.is_null() {
            return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        Ok(PWSTR(p))
    }
}

fn copy_name(dst: &mut [u16; 128], s: &str) {
    dst.fill(0);
    for (d, c) in dst.iter_mut().take(127).zip(s.encode_utf16()) {
        *d = c;
    }
}

/// NV12 (Y plane, then interleaved UV at half size) to YUY2.
pub fn nv12_to_yuy2(nv12: &[u8], out: &mut [u8], w: usize, h: usize) {
    let (y, uv) = nv12.split_at(w * h);
    for row in 0..h {
        let yr = &y[row * w..(row + 1) * w];
        let uvr = &uv[(row / 2) * w..(row / 2 + 1) * w];
        let o = &mut out[row * w * 2..(row + 1) * w * 2];
        for x in (0..w).step_by(2) {
            let i = x * 2;
            o[i] = yr[x];
            o[i + 1] = uvr[x];
            o[i + 2] = yr[x + 1];
            o[i + 3] = uvr[x + 1];
        }
    }
}

// ---------- filter ----------

#[derive(Default)]
struct Shared {
    state: FilterState,
    start: i64,
    clock: Option<IReferenceClock>,
    /// The graph that holds us, without a reference (it owns us).
    graph: Option<usize>,
    name: String,
}

// The clock is free-threaded (DirectShow requires it); all access is under the mutex.
unsafe impl Send for Shared {}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct FilterState(i32);

const STOPPED: FilterState = FilterState(0);
const PAUSED: FilterState = FilterState(1);
const RUNNING: FilterState = FilterState(2);

#[implement(IBaseFilter, IAMFilterMiscFlags)]
pub struct Filter {
    shared: Arc<Mutex<Shared>>,
    pin: IPin,
    pin_obj: windows::core::ComObject<Pin>,
}

impl Filter {
    pub fn create() -> Result<IBaseFilter> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let pin_obj = windows::core::ComObject::new(Pin {
            shared: shared.clone(),
            filter: Mutex::new(None),
            conn: Mutex::new(Conn::default()),
        });
        let pin: IPin = pin_obj.to_interface();
        let filter: IBaseFilter = Filter {
            shared,
            pin,
            pin_obj: pin_obj.clone(),
        }
        .into();
        // The pin points back without a reference (the filter owns the pin);
        // the filter clears it when it goes away.
        *pin_obj.filter.lock().unwrap() = Some(filter.as_raw() as usize);
        Ok(filter)
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        self.pin_obj.stop_streaming();
        if let Ok(mut f) = self.pin_obj.filter.lock() {
            *f = None;
        }
    }
}

fn lock(s: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

impl IPersist_Impl for Filter_Impl {
    fn GetClassID(&self) -> Result<GUID> {
        Ok(CLSID_ANDROSCREEN_DSHOW)
    }
}

impl IMediaFilter_Impl for Filter_Impl {
    fn Stop(&self) -> Result<()> {
        guard(|| {
            self.pin_obj.stop_streaming();
            lock(&self.shared).state = STOPPED;
            Ok(())
        })
    }
    fn Pause(&self) -> Result<()> {
        guard(|| {
            let was = lock(&self.shared).state;
            if was == STOPPED {
                self.pin_obj.start_streaming()?;
            }
            lock(&self.shared).state = PAUSED;
            Ok(())
        })
    }
    fn Run(&self, tstart: i64) -> Result<()> {
        guard(|| {
            let was = lock(&self.shared).state;
            if was == STOPPED {
                self.pin_obj.start_streaming()?;
            }
            let mut s = lock(&self.shared);
            s.start = tstart;
            s.state = RUNNING;
            Ok(())
        })
    }
    fn GetState(&self, _timeout: u32) -> Result<FILTER_STATE> {
        // (A live source would ideally answer VFW_S_CANT_CUE while paused,
        // but this binding can't return a success code together with the state.)
        Ok(FILTER_STATE(lock(&self.shared).state.0))
    }
    fn SetSyncSource(&self, clock: Ref<IReferenceClock>) -> Result<()> {
        lock(&self.shared).clock = clock.cloned();
        Ok(())
    }
    fn GetSyncSource(&self) -> Result<IReferenceClock> {
        lock(&self.shared)
            .clock
            .clone()
            .ok_or_else(|| windows::core::Error::from_hresult(S_FALSE))
    }
}

impl IBaseFilter_Impl for Filter_Impl {
    fn EnumPins(&self) -> Result<IEnumPins> {
        Ok(PinEnum {
            pin: self.pin.clone(),
            pos: Mutex::new(0),
        }
        .into())
    }
    fn FindPin(&self, id: &PCWSTR) -> Result<IPin> {
        if id.is_null() {
            return Err(E_POINTER.into());
        }
        let id = unsafe { id.to_string() }.unwrap_or_default();
        if id == PIN_NAME {
            Ok(self.pin.clone())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }
    fn QueryFilterInfo(&self, info: *mut FILTER_INFO) -> Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let s = lock(&self.shared);
        let mut fi = FILTER_INFO::default();
        copy_name(&mut fi.achName, &s.name);
        let graph = s.graph.and_then(|raw| {
            unsafe { IFilterGraph::from_raw_borrowed(&(raw as *mut c_void)) }.cloned()
        });
        fi.pGraph = std::mem::ManuallyDrop::new(graph);
        unsafe { info.write(fi) };
        Ok(())
    }
    fn JoinFilterGraph(&self, graph: Ref<IFilterGraph>, name: &PCWSTR) -> Result<()> {
        let mut s = lock(&self.shared);
        // The graph owns us; don't hold a reference back (it would never be freed).
        s.graph = graph.as_ref().map(|g| g.as_raw() as usize);
        s.name = if name.is_null() {
            String::new()
        } else {
            unsafe { name.to_string() }.unwrap_or_default()
        };
        Ok(())
    }
    fn QueryVendorInfo(&self) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}

impl IAMFilterMiscFlags_Impl for Filter_Impl {
    fn GetMiscFlags(&self) -> u32 {
        AM_FILTER_MISC_FLAGS_IS_SOURCE.0 as u32
    }
}

// ---------- pin ----------

#[derive(Default)]
struct Conn {
    peer: Option<IPin>,
    input: Option<IMemInputPin>,
    allocator: Option<IMemAllocator>,
    worker: Option<JoinHandle<()>>,
    stop: Option<Arc<AtomicBool>>,
}

#[implement(IPin, IAMStreamConfig, IKsPropertySet)]
struct Pin {
    shared: Arc<Mutex<Shared>>,
    /// Raw IBaseFilter pointer, no reference held; None once the filter is gone.
    filter: Mutex<Option<usize>>,
    conn: Mutex<Conn>,
}

impl Pin {
    fn conn(&self) -> std::sync::MutexGuard<'_, Conn> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn start_streaming(&self) -> Result<()> {
        let mut c = self.conn();
        if c.worker.is_some() {
            return Ok(());
        }
        let (Some(input), Some(alloc)) = (c.input.clone(), c.allocator.clone()) else {
            // Not connected: nothing to stream.
            return Ok(());
        };
        unsafe { alloc.Commit()? };
        let stop = Arc::new(AtomicBool::new(false));
        let shared = self.shared.clone();
        let worker = {
            let stop = stop.clone();
            // COM pointers move to the worker as raw values and are rebuilt there.
            let input_raw = input.into_raw() as usize;
            let alloc_raw = alloc.clone().into_raw() as usize;
            std::thread::Builder::new()
                .name("androscreen-camera".into())
                .spawn(move || {
                    let input = unsafe { IMemInputPin::from_raw(input_raw as *mut c_void) };
                    let alloc = unsafe { IMemAllocator::from_raw(alloc_raw as *mut c_void) };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        stream(&input, &alloc, &shared, &stop)
                    }));
                })
                .map_err(|_| windows::core::Error::from(E_FAIL))?
        };
        c.worker = Some(worker);
        c.stop = Some(stop);
        Ok(())
    }

    fn stop_streaming(&self) {
        let (worker, alloc) = {
            let mut c = self.conn();
            if let Some(s) = c.stop.take() {
                s.store(true, Ordering::SeqCst);
            }
            (c.worker.take(), c.allocator.clone())
        };
        // Decommit wakes a worker blocked waiting for a buffer.
        if let Some(a) = &alloc {
            let _ = unsafe { a.Decommit() };
        }
        if let Some(w) = worker {
            let _ = w.join();
        }
    }
}

fn stream(input: &IMemInputPin, alloc: &IMemAllocator, shared: &Mutex<Shared>, stop: &AtomicBool) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut frames = Frames::default();
    let mut nv12 = vec![0u8; camshare::FRAME_SIZE];
    let began = Instant::now();
    let mut n: u64 = 0;
    let mut discontinuity = true;
    while !stop.load(Ordering::SeqCst) {
        // Pace to 30 fps.
        let due = began + Duration::from_nanos(n * 1_000_000_000 / camshare::FPS as u64);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        } else if Instant::now() - due > Duration::from_millis(500) {
            // Far behind (the app was busy): skip ahead instead of bursting.
            n = (began.elapsed().as_nanos() * camshare::FPS as u128 / 1_000_000_000) as u64;
        }
        n += 1;
        let (state, clock, start) = {
            let s = lock(shared);
            (s.state, s.clock.clone(), s.start)
        };
        if state != RUNNING {
            continue;
        }
        let mut sample = None;
        if unsafe { alloc.GetBuffer(&mut sample, None, None, 0) }.is_err() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let Some(sample) = sample else { continue };
        unsafe {
            let size = sample.GetSize();
            let Ok(ptr) = sample.GetPointer() else {
                continue;
            };
            if ptr.is_null() || (size as u32) < SAMPLE_SIZE {
                continue;
            }
            frames.fill(&mut nv12);
            let out = std::slice::from_raw_parts_mut(ptr, SAMPLE_SIZE as usize);
            nv12_to_yuy2(&nv12, out, W as usize, H as usize);
            let _ = sample.SetActualDataLength(SAMPLE_SIZE as i32);
            let t0 = match clock.as_ref().and_then(|c| c.GetTime().ok()) {
                Some(now) => (now - start).max(0),
                None => n as i64 * FRAME_100NS,
            };
            let t1 = t0 + FRAME_100NS;
            let _ = sample.SetTime(Some(&t0), Some(&t1));
            let _ = sample.SetSyncPoint(true);
            let _ = sample.SetDiscontinuity(discontinuity);
            discontinuity = false;
            if input.Receive(&sample).is_err() {
                // The downstream filter is gone or failed; stop quietly.
                break;
            }
        }
    }
    unsafe { CoUninitialize() };
}

impl IPin_Impl for Pin_Impl {
    fn Connect(&self, receive: Ref<IPin>, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        guard(|| unsafe {
            let receive = receive.ok()?;
            if self.conn().peer.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
            if lock(&self.shared).state != STOPPED {
                return Err(VFW_E_NOT_STOPPED.into());
            }
            if !accepts(pmt) {
                return Err(VFW_E_NO_ACCEPTABLE_TYPES.into());
            }
            let mut mt = AM_MEDIA_TYPE::default();
            fill_media_type(&mut mt)?;
            let me: IPin = self.to_interface();
            let r = receive.ReceiveConnection(&me, &mt);
            CoTaskMemFree(Some(mt.pbFormat as *const c_void));
            r.map_err(|_| windows::core::Error::from(VFW_E_NO_ACCEPTABLE_TYPES))?;
            // The peer may ask who it is connected to while we set up buffers.
            self.conn().peer = Some(receive.clone());
            match self.negotiate(receive) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let _ = receive.Disconnect();
                    let mut c = self.conn();
                    *c = Conn::default();
                    Err(e)
                }
            }
        })
    }
    fn ReceiveConnection(&self, _c: Ref<IPin>, _mt: *const AM_MEDIA_TYPE) -> Result<()> {
        // An output pin never receives connections.
        Err(windows::Win32::Foundation::E_UNEXPECTED.into())
    }
    fn Disconnect(&self) -> Result<()> {
        guard(|| {
            if lock(&self.shared).state != STOPPED {
                return Err(VFW_E_NOT_STOPPED.into());
            }
            let mut c = self.conn();
            if c.peer.is_none() {
                return Err(windows::core::Error::from_hresult(S_FALSE));
            }
            *c = Conn::default();
            Ok(())
        })
    }
    fn ConnectedTo(&self) -> Result<IPin> {
        self.conn()
            .peer
            .clone()
            .ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }
    fn ConnectionMediaType(&self, pmt: *mut AM_MEDIA_TYPE) -> Result<()> {
        if self.conn().peer.is_none() {
            if !pmt.is_null() {
                unsafe { pmt.write(AM_MEDIA_TYPE::default()) };
            }
            return Err(VFW_E_NOT_CONNECTED.into());
        }
        unsafe { fill_media_type(pmt) }
    }
    fn QueryPinInfo(&self, info: *mut PIN_INFO) -> Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let filter = self.filter.lock().ok().and_then(|f| *f).and_then(|raw| {
            unsafe { IBaseFilter::from_raw_borrowed(&(raw as *mut c_void)) }.cloned()
        });
        let mut pi = PIN_INFO {
            pFilter: std::mem::ManuallyDrop::new(filter),
            dir: PINDIR_OUTPUT,
            achName: [0; 128],
        };
        copy_name(&mut pi.achName, PIN_NAME);
        unsafe { info.write(pi) };
        Ok(())
    }
    fn QueryDirection(&self) -> Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }
    fn QueryId(&self) -> Result<PWSTR> {
        co_string(PIN_NAME)
    }
    fn QueryAccept(&self, pmt: *const AM_MEDIA_TYPE) -> HRESULT {
        if unsafe { accepts(pmt) } {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn EnumMediaTypes(&self) -> Result<IEnumMediaTypes> {
        Ok(TypeEnum { pos: Mutex::new(0) }.into())
    }
    fn QueryInternalConnections(
        &self,
        _pins: windows::core::OutRef<IPin>,
        _n: *mut u32,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EndOfStream(&self) -> Result<()> {
        Err(windows::Win32::Foundation::E_UNEXPECTED.into())
    }
    fn BeginFlush(&self) -> Result<()> {
        Err(windows::Win32::Foundation::E_UNEXPECTED.into())
    }
    fn EndFlush(&self) -> Result<()> {
        Err(windows::Win32::Foundation::E_UNEXPECTED.into())
    }
    fn NewSegment(&self, _a: i64, _b: i64, _r: f64) -> Result<()> {
        Ok(())
    }
}

impl Pin_Impl {
    /// After the peer accepted our type: agree on buffers.
    unsafe fn negotiate(&self, peer: &IPin) -> Result<()> {
        let input: IMemInputPin = peer.cast()?;
        let req = input.GetAllocatorRequirements().unwrap_or_default();
        let alloc = match input.GetAllocator() {
            Ok(a) => a,
            Err(_) => CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)?,
        };
        let want = ALLOCATOR_PROPERTIES {
            cBuffers: req.cBuffers.clamp(2, 8),
            cbBuffer: (SAMPLE_SIZE as i32).max(req.cbBuffer),
            cbAlign: req.cbAlign.max(1),
            cbPrefix: req.cbPrefix.max(0),
        };
        let got = alloc.SetProperties(&want)?;
        if got.cbBuffer < SAMPLE_SIZE as i32 {
            return Err(E_FAIL.into());
        }
        input.NotifyAllocator(&alloc, false)?;
        let mut c = self.conn();
        c.input = Some(input);
        c.allocator = Some(alloc);
        Ok(())
    }
}

impl IAMStreamConfig_Impl for Pin_Impl {
    fn SetFormat(&self, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        if unsafe { accepts(pmt) } {
            Ok(())
        } else {
            Err(VFW_E_TYPE_NOT_ACCEPTED.into())
        }
    }
    fn GetFormat(&self) -> Result<*mut AM_MEDIA_TYPE> {
        unsafe { new_media_type() }
    }
    fn GetNumberOfCapabilities(&self, count: *mut i32, size: *mut i32) -> Result<()> {
        if count.is_null() || size.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *count = 1;
            *size = std::mem::size_of::<VIDEO_STREAM_CONFIG_CAPS>() as i32;
        }
        Ok(())
    }
    fn GetStreamCaps(
        &self,
        index: i32,
        ppmt: *mut *mut AM_MEDIA_TYPE,
        caps: *mut u8,
    ) -> Result<()> {
        if index != 0 {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        }
        if ppmt.is_null() || caps.is_null() {
            return Err(E_POINTER.into());
        }
        let size = SIZE { cx: W, cy: H };
        let c = VIDEO_STREAM_CONFIG_CAPS {
            guid: FORMAT_VideoInfo,
            InputSize: size,
            MinCroppingSize: size,
            MaxCroppingSize: size,
            CropGranularityX: 1,
            CropGranularityY: 1,
            CropAlignX: 1,
            CropAlignY: 1,
            MinOutputSize: size,
            MaxOutputSize: size,
            OutputGranularityX: 1,
            OutputGranularityY: 1,
            MinFrameInterval: FRAME_100NS,
            MaxFrameInterval: FRAME_100NS,
            MinBitsPerSecond: (SAMPLE_SIZE * 8 * camshare::FPS) as i32,
            MaxBitsPerSecond: (SAMPLE_SIZE * 8 * camshare::FPS) as i32,
            ..Default::default()
        };
        unsafe {
            *ppmt = new_media_type()?;
            (caps as *mut VIDEO_STREAM_CONFIG_CAPS).write_unaligned(c);
        }
        Ok(())
    }
}

impl IKsPropertySet_Impl for Pin_Impl {
    fn Set(
        &self,
        _set: *const GUID,
        _id: u32,
        _inst: *const c_void,
        _ninst: u32,
        _data: *const c_void,
        _ndata: u32,
    ) -> Result<()> {
        Err(E_PROP_SET_UNSUPPORTED.into())
    }
    fn Get(
        &self,
        set: *const GUID,
        id: u32,
        _inst: *const c_void,
        _ninst: u32,
        data: *mut c_void,
        ndata: u32,
        returned: *mut u32,
    ) -> Result<()> {
        unsafe {
            if set.is_null() || *set != AMPropSetIdPin() {
                return Err(E_PROP_SET_UNSUPPORTED.into());
            }
            if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
                return Err(E_PROP_ID_UNSUPPORTED.into());
            }
            if !returned.is_null() {
                *returned = std::mem::size_of::<GUID>() as u32;
            }
            if data.is_null() {
                return Ok(());
            }
            if (ndata as usize) < std::mem::size_of::<GUID>() {
                return Err(E_INVALIDARG.into());
            }
            (data as *mut GUID).write_unaligned(PIN_CATEGORY_CAPTURE);
        }
        Ok(())
    }
    fn QuerySupported(&self, set: *const GUID, id: u32) -> Result<u32> {
        unsafe {
            if set.is_null() || *set != AMPropSetIdPin() {
                return Err(E_PROP_SET_UNSUPPORTED.into());
            }
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        Ok(KSPROPERTY_SUPPORT_GET)
    }
}

#[allow(non_snake_case)]
fn AMPropSetIdPin() -> GUID {
    AMPROPSETID_Pin
}

// ---------- enumerators ----------

#[implement(IEnumPins)]
struct PinEnum {
    pin: IPin,
    pos: Mutex<u32>,
}

impl IEnumPins_Impl for PinEnum_Impl {
    fn Next(&self, count: u32, pins: *mut Option<IPin>, fetched: *mut u32) -> HRESULT {
        if pins.is_null() || (count != 1 && fetched.is_null()) {
            return E_POINTER;
        }
        let mut pos = self.pos.lock().unwrap_or_else(|p| p.into_inner());
        let mut n = 0;
        if count > 0 && *pos == 0 {
            unsafe { pins.write(Some(self.pin.clone())) };
            *pos = 1;
            n = 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = n };
        }
        if n == count {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn Skip(&self, count: u32) -> Result<()> {
        let mut pos = self.pos.lock().unwrap_or_else(|p| p.into_inner());
        *pos = (*pos + count).min(1);
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        *self.pos.lock().unwrap_or_else(|p| p.into_inner()) = 0;
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumPins> {
        Ok(PinEnum {
            pin: self.pin.clone(),
            pos: Mutex::new(*self.pos.lock().unwrap_or_else(|p| p.into_inner())),
        }
        .into())
    }
}

#[implement(IEnumMediaTypes)]
struct TypeEnum {
    pos: Mutex<u32>,
}

impl IEnumMediaTypes_Impl for TypeEnum_Impl {
    fn Next(&self, count: u32, out: *mut *mut AM_MEDIA_TYPE, fetched: *mut u32) -> HRESULT {
        if out.is_null() || (count != 1 && fetched.is_null()) {
            return E_POINTER;
        }
        let mut pos = self.pos.lock().unwrap_or_else(|p| p.into_inner());
        let mut n = 0;
        if count > 0 && *pos == 0 {
            match unsafe { new_media_type() } {
                Ok(mt) => unsafe { *out = mt },
                Err(e) => return e.code(),
            }
            *pos = 1;
            n = 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = n };
        }
        if n == count {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn Skip(&self, count: u32) -> Result<()> {
        let mut pos = self.pos.lock().unwrap_or_else(|p| p.into_inner());
        *pos = (*pos + count).min(1);
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        *self.pos.lock().unwrap_or_else(|p| p.into_inner()) = 0;
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumMediaTypes> {
        Ok(TypeEnum {
            pos: Mutex::new(*self.pos.lock().unwrap_or_else(|p| p.into_inner())),
        }
        .into())
    }
}

// ---------- registration ----------

/// Lists the filter under "Video Capture Sources" so apps find it.
pub fn register() -> Result<()> {
    unsafe {
        let mapper: IFilterMapper2 =
            CoCreateInstance(&CLSID_FilterMapper2(), None, CLSCTX_INPROC_SERVER)?;
        let major = MEDIATYPE_Video;
        let minor = MEDIASUBTYPE_YUY2;
        let types = REGPINTYPES {
            clsMajorType: &major,
            clsMinorType: &minor,
        };
        let category = PIN_CATEGORY_CAPTURE;
        let pins = REGFILTERPINS2 {
            dwFlags: REG_PINFLAG_B_OUTPUT.0 as u32,
            cInstances: 1,
            nMediaTypes: 1,
            lpMediaType: &types,
            nMediums: 0,
            lpMedium: std::ptr::null(),
            clsPinCategory: &category,
        };
        let rf = REGFILTER2 {
            dwVersion: 2,
            dwMerit: MERIT_DO_NOT_USE.0 as u32,
            Anonymous: REGFILTER2_0 {
                Anonymous2: REGFILTER2_0_1 {
                    cPins2: 1,
                    rgPins2: &pins,
                },
            },
        };
        let name: Vec<u16> = camshare::FRIENDLY_NAME
            .encode_utf16()
            .chain(Some(0))
            .collect();
        mapper.RegisterFilter(
            &CLSID_ANDROSCREEN_DSHOW,
            PCWSTR(name.as_ptr()),
            None,
            &CLSID_VideoInputDeviceCategory(),
            PCWSTR(name.as_ptr()),
            &rf,
        )
    }
}

pub fn unregister() {
    unsafe {
        if let Ok(mapper) = CoCreateInstance::<_, IFilterMapper2>(
            &CLSID_FilterMapper2(),
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            let name: Vec<u16> = camshare::FRIENDLY_NAME
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let _ = mapper.UnregisterFilter(
                &CLSID_VideoInputDeviceCategory(),
                PCWSTR(name.as_ptr()),
                &CLSID_ANDROSCREEN_DSHOW,
            );
        }
    }
}

#[allow(non_snake_case)]
fn CLSID_FilterMapper2() -> GUID {
    windows::Win32::Media::MediaFoundation::CLSID_FilterMapper2
}

#[allow(non_snake_case)]
fn CLSID_VideoInputDeviceCategory() -> GUID {
    windows::Win32::Media::MediaFoundation::CLSID_VideoInputDeviceCategory
}
