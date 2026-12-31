//! WASAPI loopback recording and Media Foundation's AAC encoder.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use androscreen_protocol::{AudioConfig, Message};
use anyhow::{anyhow, bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use super::{audio_specific_config, to_stereo_i16, Resampler, Sender, KBPS};

pub struct Capture {
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Capture {
    pub fn start(send: Sender) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let thread = {
            let (stop, running) = (stop.clone(), running.clone());
            std::thread::Builder::new()
                .name("pc-audio".into())
                .spawn(move || {
                    if let Err(e) = run(&send, &stop) {
                        log::warn!("PC sound: {e:#}");
                        send(Message::Notice(format!(
                            "The PC's sound could not be sent: {e:#}"
                        )));
                    }
                    running.store(false, Ordering::SeqCst);
                })
                .ok()
        };
        Self {
            stop,
            running,
            thread,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Records what the default speakers play, as 16-bit stereo at 44.1 or
/// 48 kHz (the rates AAC encoders take). Returns the stream (keep it alive),
/// the rate, and the samples.
fn open_loopback() -> Result<(cpal::Stream, u32, Receiver<Vec<i16>>)> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("this PC has no speakers or headphones to record from"))?;
    let supported = device
        .default_output_config()
        .context("reading the speakers' format")?;
    let config = supported.config();
    let channels = config.channels.max(1) as usize;
    let device_rate = config.sample_rate;
    let rate = if device_rate == 44_100 {
        44_100
    } else {
        48_000
    };
    let (tx, rx) = mpsc::sync_channel::<Vec<i16>>(64);
    let mut resampler = (device_rate != rate).then(|| Resampler::new(device_rate, rate));
    let mut push = move |stereo: Vec<i16>| {
        let out = match &mut resampler {
            Some(r) => {
                let mut v = Vec::with_capacity(stereo.len());
                r.run(&stereo, &mut v);
                v
            }
            None => stereo,
        };
        // The encoder is behind: drop rather than build up delay.
        let _ = tx.try_send(out);
    };
    let err = |e| log::warn!("recording the PC's sound: {e}");
    // On an output device, cpal records in WASAPI loopback mode.
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
            config,
            move |data: &[f32], _| {
                let mut v = Vec::with_capacity(data.len() / channels * 2);
                to_stereo_i16(data, channels, &mut v);
                push(v);
            },
            err,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
            config,
            move |data: &[i16], _| {
                let f: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                let mut v = Vec::with_capacity(f.len() / channels * 2);
                to_stereo_i16(&f, channels, &mut v);
                push(v);
            },
            err,
            None,
        ),
        other => bail!("the speakers use an unsupported format ({other:?})"),
    }
    .context("recording the PC's sound")?;
    stream.play().context("recording the PC's sound")?;
    Ok((stream, rate, rx))
}

fn run(send: &Sender, stop: &AtomicBool) -> Result<()> {
    crate::hwenc::startup()?;
    let (_stream, rate, rx) = open_loopback()?;
    let mut enc = AacEncoder::new(rate, 2)?;
    if !send(Message::PcAudioConfig(AudioConfig {
        codec: "aac".into(),
        sample_rate: rate,
        channels: 2,
        asc: audio_specific_config(rate, 2),
    })) {
        return Ok(());
    }
    log::info!("sending the PC's sound ({rate} Hz stereo, AAC {KBPS} kbit/s)");
    let mut frames = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        let pcm = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(p) => p,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => bail!("the recording stopped"),
        };
        enc.encode(&pcm, &mut frames)?;
        for (pts_us, data) in frames.drain(..) {
            if !send(Message::PcAudio { pts_us, data }) {
                return Ok(());
            }
        }
    }
    log::info!("stopped sending the PC's sound");
    Ok(())
}

struct AacEncoder {
    mft: IMFTransform,
    rate: u32,
    channels: u32,
    /// Stereo frames fed so far (for timestamps).
    fed: u64,
    out_size: u32,
}

impl AacEncoder {
    fn new(rate: u32, channels: u32) -> Result<Self> {
        let mft = find_encoder()?;
        unsafe {
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels * 2)?;
            input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * channels * 2)?;
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, KBPS * 1000 / 8)?;
            // Raw AAC frames, no ADTS headers.
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            // Encoders differ in which type they want first.
            let first = mft
                .SetOutputType(0, &output, 0)
                .and_then(|_| mft.SetInputType(0, &input, 0));
            if first.is_err() {
                mft.SetInputType(0, &input, 0)
                    .context("the AAC encoder refused the PC's sound format")?;
                mft.SetOutputType(0, &output, 0)
                    .context("the AAC encoder refused the output format")?;
            }
            let info = mft.GetOutputStreamInfo(0)?;
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Ok(Self {
                mft,
                rate,
                channels,
                fed: 0,
                out_size: info.cbSize.max(8192),
            })
        }
    }

    /// Feeds interleaved 16-bit samples; appends finished (pts µs, frame).
    fn encode(&mut self, pcm: &[i16], out: &mut Vec<(u64, Vec<u8>)>) -> Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }
        let bytes = pcm.len() * 2;
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), ptr, bytes);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let frames = (pcm.len() / self.channels as usize) as u64;
            sample.SetSampleTime((self.fed * 10_000_000 / self.rate as u64) as i64)?;
            sample.SetSampleDuration((frames * 10_000_000 / self.rate as u64) as i64)?;
            self.fed += frames;
            self.mft
                .ProcessInput(0, &sample, 0)
                .context("AAC ProcessInput")?;
            loop {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(s)),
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
                    Err(e) => return Err(e).context("AAC ProcessOutput"),
                }
                let Some(sample) = sample else { return Ok(()) };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0;
                buffer.Lock(&mut ptr, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                let _ = buffer.Unlock();
                let pts = sample.GetSampleTime().unwrap_or(0).max(0) as u64 / 10;
                if !data.is_empty() {
                    out.push((pts, data));
                }
            }
        }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        }
    }
}

/// Windows' own AAC encoder (missing only on "N" editions without the
/// Media Feature Pack).
fn find_encoder() -> Result<IMFTransform> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_PCM,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_AAC,
        };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
        .context("looking for an AAC encoder")?;
        let activates: Vec<Option<IMFActivate>> = (0..count as usize)
            .map(|i| std::ptr::read(list.add(i)))
            .collect();
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        for a in activates.into_iter().flatten() {
            if let Ok(t) = a.ActivateObject::<IMFTransform>() {
                return Ok(t);
            }
        }
        bail!(
            "Windows has no AAC encoder here (on an \"N\" edition, install the Media Feature Pack)"
        )
    }
}
