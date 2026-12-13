//! Hardware H.264 encoding through Media Foundation: the GPU's own encoder
//! (AMD AMF, Intel Quick Sync, NVIDIA NVENC) as Windows exposes it, with
//! nothing extra to install. Much less CPU than OpenH264 and better quality
//! per bit; it is tuned for low latency (no B-frames, no lookahead, CBR).
//!
//! Hardware encoders are asynchronous MFTs: they announce when they want
//! input and when output is ready through events. `encode` feeds one frame
//! and collects whatever output is ready, waiting briefly so the frame
//! normally comes back in the same call.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

/// How long `encode` waits for the encoder to take a frame or return one.
const WAIT: Duration = Duration::from_millis(40);

pub struct HwEncoder {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: Option<ICodecAPI>,
    width: u32,
    height: u32,
    fps: u32,
    /// Input requests the encoder made that we haven't served yet.
    need_input: u32,
    frame: u64,
    provides_samples: bool,
    out_size: u32,
    /// SPS/PPS, prepended to keyframes that come without them.
    sequence_header: Vec<u8>,
    pub name: String,
    started: bool,
}

// The MFT is only used from the thread that streams.
unsafe impl Send for HwEncoder {}

fn startup() -> Result<()> {
    use std::sync::Once;
    static INIT: Once = Once::new();
    static mut RESULT: Option<windows::core::HRESULT> = None;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    INIT.call_once(|| unsafe {
        RESULT = MFStartup(MF_VERSION, MFSTARTUP_FULL)
            .err()
            .map(|e| e.code());
    });
    #[allow(static_mut_refs)]
    match unsafe { RESULT } {
        Some(hr) => bail!("Media Foundation did not start ({hr})"),
        None => Ok(()),
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

impl HwEncoder {
    /// Tries every hardware H.264 encoder Windows lists (a laptop may have
    /// both an Intel and an NVIDIA or AMD one) and keeps the first that
    /// accepts the settings and passes a test frame.
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
        startup()?;
        let mut last = anyhow!("this PC has no hardware H.264 encoder");
        for (activate, name) in list_encoders()? {
            let mft = match unsafe { activate.ActivateObject::<IMFTransform>() } {
                Ok(t) => t,
                Err(e) => {
                    log::info!("hardware encoder {name}: {e}");
                    last = anyhow!("{name}: {e}");
                    continue;
                }
            };
            let tried = Self::configure(mft, name.clone(), width, height, fps, bitrate_kbps)
                .and_then(|mut enc| enc.self_test().map(|()| enc));
            match tried {
                Ok(enc) => return Ok(enc),
                Err(e) => {
                    log::info!("hardware encoder {name} not usable: {e:#}");
                    let _ = unsafe { activate.ShutdownObject() };
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// Encodes a few plain frames and checks a keyframe comes out, so a
    /// driver that accepts the settings but produces nothing is skipped.
    fn self_test(&mut self) -> Result<()> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut frame = vec![128u8; w * h * 3 / 2];
        frame[..w * h].fill(60);
        let mut got = Vec::new();
        for _ in 0..6 {
            got.extend(self.encode(&frame)?);
            if has_idr(&got) {
                // Drop any test output still on its way, then start the
                // real stream with a fresh keyframe.
                let until = Instant::now() + Duration::from_millis(30);
                while Instant::now() < until {
                    self.pump(&mut Vec::new())?;
                    std::thread::sleep(Duration::from_millis(2));
                }
                self.force_keyframe();
                return Ok(());
            }
        }
        bail!("no picture came out of the encoder")
    }

    fn configure(
        mft: IMFTransform,
        name: String,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self> {
        unsafe {
            let attrs = mft.GetAttributes().context("encoder attributes")?;
            // Hardware MFTs are async and refuse to work until unlocked.
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                bail!("{name} is not an asynchronous encoder");
            }
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let codec = mft.cast::<ICodecAPI>().ok();
            let set = |api: &GUID, v: VARIANT| {
                if let Some(c) = &codec {
                    if let Err(e) = c.SetValue(api, &v) {
                        log::debug!("{name}: codec setting {api:?} refused: {e}");
                    }
                }
            };
            set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set(
                &CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
            );
            set(
                &CODECAPI_AVEncCommonMeanBitRate,
                VARIANT::from(bitrate_kbps * 1000),
            );
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            // A keyframe every ~4 s so a lost packet heals on its own.
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps * 4));

            // Output type first, then input, as encoders require.
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps * 1000)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            mft.SetOutputType(0, &out, 0)
                .with_context(|| format!("{name}: H.264 {width}x{height} output"))?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // Rows are packed (stride = width); chroma follows the last luma row.
            inp.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
            mft.SetInputType(0, &inp, 0)
                .with_context(|| format!("{name}: NV12 {width}x{height} input"))?;

            let info = mft.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;
            let sequence_header = mft
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|t| blob(&t, &MF_MT_MPEG_SEQUENCE_HEADER))
                .unwrap_or_default();

            let events: IMFMediaEventGenerator = mft.cast()?;
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            log::info!(
                "hardware encoder: {name}, {width}x{height} {fps} fps {bitrate_kbps} kbit/s"
            );
            Ok(Self {
                mft,
                events,
                codec,
                width,
                height,
                fps,
                need_input: 0,
                frame: 0,
                provides_samples,
                out_size: info.cbSize.max(width * height),
                sequence_header,
                name,
                started: true,
            })
        }
    }

    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        let c = self
            .codec
            .as_ref()
            .ok_or_else(|| anyhow!("no codec settings"))?;
        unsafe {
            c.SetValue(
                &CODECAPI_AVEncCommonMeanBitRate,
                &VARIANT::from(kbps * 1000),
            )?
        };
        Ok(())
    }

    pub fn force_keyframe(&mut self) {
        if let Some(c) = &self.codec {
            let _ = unsafe { c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) };
        }
    }

    /// Takes every pending event; returns finished access units.
    fn pump(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            let ev = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e).context("encoder event"),
            };
            let kind = unsafe { ev.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                self.need_input += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                self.take_output(out)?;
            } else if kind == MEError.0 as u32 {
                let hr = unsafe { ev.GetStatus() }.unwrap_or_default();
                bail!("{} failed ({hr:?})", self.name);
            }
        }
    }

    fn take_output(&mut self, out: &mut Vec<u8>) -> Result<()> {
        unsafe {
            let sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut buf, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut buf[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut buf[0].pEvents));
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder picked new output details; accept them.
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    if let Some(h) = blob(&t, &MF_MT_MPEG_SEQUENCE_HEADER) {
                        self.sequence_header = h;
                    }
                    return Ok(());
                }
                Err(e) => return Err(e).context("ProcessOutput"),
            }
            let Some(sample) = sample else { return Ok(()) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            let _ = buffer.Unlock();
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            if key && !has_sps(&data) && !self.sequence_header.is_empty() {
                out.extend_from_slice(&self.sequence_header);
            }
            out.extend_from_slice(&data);
        }
        Ok(())
    }

    /// Encodes one I420 frame; returns Annex-B data (possibly empty while
    /// the encoder is still working on it; it then comes with the next call).
    pub fn encode(&mut self, i420: &[u8]) -> Result<Vec<u8>> {
        if !self.started {
            bail!("encoder stopped");
        }
        let mut out = Vec::new();
        let deadline = Instant::now() + WAIT;
        // Wait until the encoder wants a frame.
        loop {
            self.pump(&mut out)?;
            if self.need_input > 0 {
                break;
            }
            if Instant::now() > deadline {
                // Busy: drop this frame rather than queue it (stays live).
                return Ok(out);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.need_input -= 1;
        let nv12 = i420_to_nv12(i420, self.width as usize, self.height as usize);
        unsafe {
            let buffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let t = self.frame as i64 * 10_000_000 / self.fps.max(1) as i64;
            sample.SetSampleTime(t)?;
            sample.SetSampleDuration(10_000_000 / self.fps.max(1) as i64)?;
            self.frame += 1;
            self.mft
                .ProcessInput(0, &sample, 0)
                .context("ProcessInput")?;
        }
        // Collect the result, normally a few milliseconds later.
        let deadline = Instant::now() + WAIT;
        while out.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
            self.pump(&mut out)?;
        }
        Ok(out)
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
        self.started = false;
    }
}

fn blob(t: &IMFMediaType, key: &GUID) -> Option<Vec<u8>> {
    unsafe {
        let n = t.GetBlobSize(key).ok()?;
        let mut v = vec![0u8; n as usize];
        t.GetBlob(key, &mut v, None).ok()?;
        Some(v)
    }
}

/// Whether an Annex-B access unit contains an SPS.
/// Whether an Annex-B access unit contains an IDR slice.
fn has_idr(au: &[u8]) -> bool {
    au.windows(4)
        .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1f == 5)
}

fn has_sps(au: &[u8]) -> bool {
    au.windows(4)
        .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1f == 7)
}

pub fn i420_to_nv12(i420: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (y, uv) = i420.split_at(w * h);
    let (u, v) = uv.split_at(w * h / 4);
    let mut out = Vec::with_capacity(w * h * 3 / 2);
    out.extend_from_slice(y);
    for (a, b) in u.iter().zip(v) {
        out.push(*a);
        out.push(*b);
    }
    out
}

/// The hardware H.264 encoders Windows offers, best first.
fn list_encoders() -> Result<Vec<(IMFActivate, String)>> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
        .context("looking for a hardware encoder")?;
        let activates: Vec<Option<IMFActivate>> = (0..count as usize)
            .map(|i| std::ptr::read(list.add(i)))
            .collect();
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        Ok(activates
            .into_iter()
            .flatten()
            .map(|a| {
                let name = friendly_name(&a).unwrap_or_else(|| "hardware encoder".into());
                (a, name)
            })
            .collect())
    }
}

fn friendly_name(a: &IMFActivate) -> Option<String> {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut n = 0;
        a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n)
            .ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_interleaves_chroma() {
        let (w, h) = (4, 2);
        let mut i420 = vec![1u8; w * h];
        i420.extend([2, 3]);
        i420.extend([4, 5]);
        assert_eq!(i420_to_nv12(&i420, w, h)[8..], [2, 4, 3, 5]);
    }

    #[test]
    fn finds_sps() {
        assert!(has_sps(&[0, 0, 0, 1, 0x67, 1, 2]));
        assert!(has_sps(&[0, 0, 1, 0x27, 1]));
        assert!(!has_sps(&[0, 0, 0, 1, 0x65, 1, 2]));
    }
}
