//! The tablet's camera and microphone, made available to every app on the PC.
//!
//! The camera arrives as H.264. It is decoded, turned upright, fitted into
//! 1280x720 and written into shared memory, where the AndroScreen virtual
//! camera (crates/vcam, run by Windows' camera service) picks it up.
//! The microphone arrives as 16-bit PCM and is played into the "CABLE Input"
//! device of the free VB-CABLE driver, so apps can choose "CABLE Output" as
//! their microphone.
//!
//! Everything runs on its own thread behind a small queue: if the PC falls
//! behind, camera and audio packets are dropped, never the connection, and a
//! failure here never takes the screen stream down with it.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};

use androscreen_protocol::{CaptureState, VideoPacket};

#[cfg(windows)]
mod windows;

/// Whether the VB-CABLE driver (for the tablet's microphone) is installed.
#[cfg(windows)]
pub fn cable_installed() -> bool {
    windows::find_cable().is_some()
}

pub const OUT_W: usize = camshare::WIDTH as usize;
pub const OUT_H: usize = camshare::HEIGHT as usize;
/// Largest camera picture accepted from the tablet, either side.
const MAX_SIDE: usize = 4096;
/// Most audio buffered for the PC, in milliseconds; more is dropped.
#[cfg_attr(not(windows), allow(dead_code))]
pub const MAX_AUDIO_MS: usize = 500;
/// Audio buffered before playback starts, in milliseconds.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PREBUFFER_MS: usize = 120;

pub enum MediaEvent {
    CameraState(CaptureState),
    CameraVideo(VideoPacket),
    MicState(CaptureState),
    MicAudio(Vec<u8>),
}

/// Where camera pictures go.
pub trait CameraSink {
    /// The camera started; make the virtual camera available.
    fn start(&mut self) -> Result<(), String>;
    /// One NV12 picture of `OUT_W` x `OUT_H`.
    fn frame(&mut self, nv12: &[u8]);
    /// The camera stopped; show the placeholder.
    fn stop(&mut self);
}

/// Where microphone audio goes.
pub trait MicSink {
    /// Opens the output; returns its sample rate.
    fn start(&mut self) -> Result<u32, String>;
    /// Mono samples at the rate `start` returned.
    fn push(&mut self, samples: &[f32]);
    fn stop(&mut self);
}

/// Handle to the media thread. Dropping it ends the thread and removes the
/// virtual camera and the audio output.
pub struct Media {
    tx: SyncSender<MediaEvent>,
}

impl Media {
    pub fn spawn(notice: impl Fn(String) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::sync_channel(64);
        std::thread::Builder::new()
            .name("media".into())
            .spawn(move || {
                let (camera, mic) = sinks();
                run(rx, camera, mic, &notice);
            })
            .expect("spawn media thread");
        Self { tx }
    }

    /// Queues an event; drops it if the media thread is behind.
    pub fn send(&self, ev: MediaEvent) {
        match self.tx.try_send(ev) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => log::debug!("media queue full, dropping a packet"),
        }
    }
}

#[cfg(windows)]
fn sinks() -> (Box<dyn CameraSink>, Box<dyn MicSink>) {
    (
        Box::new(windows::VirtualCamera::default()),
        Box::new(windows::CableOutput::default()),
    )
}

#[cfg(not(windows))]
fn sinks() -> (Box<dyn CameraSink>, Box<dyn MicSink>) {
    struct Unsupported;
    impl CameraSink for Unsupported {
        fn start(&mut self) -> Result<(), String> {
            Err("Using the tablet's camera on this PC is only supported on Windows 11.".into())
        }
        fn frame(&mut self, _: &[u8]) {}
        fn stop(&mut self) {}
    }
    impl MicSink for Unsupported {
        fn start(&mut self) -> Result<u32, String> {
            Err("Using the tablet's microphone on this PC is only supported on Windows.".into())
        }
        fn push(&mut self, _: &[f32]) {}
        fn stop(&mut self) {}
    }
    (Box::new(Unsupported), Box::new(Unsupported))
}

fn run(
    rx: Receiver<MediaEvent>,
    camera: Box<dyn CameraSink>,
    mic: Box<dyn MicSink>,
    notice: &dyn Fn(String),
) {
    let mut cam = Camera::new(camera);
    let mut mic = Mic::new(mic);
    while let Ok(ev) = rx.recv() {
        let r = catch_unwind(AssertUnwindSafe(|| match ev {
            MediaEvent::CameraState(s) => cam.state(&s, notice),
            MediaEvent::CameraVideo(p) => cam.video(&p),
            MediaEvent::MicState(s) => mic.state(&s, notice),
            MediaEvent::MicAudio(pcm) => mic.audio(&pcm),
        }));
        if r.is_err() {
            log::error!("camera/microphone handling failed; resetting it");
            cam.reset();
            mic.stop();
        }
    }
    cam.stop();
    mic.stop();
}

struct Camera {
    sink: Box<dyn CameraSink>,
    on: bool,
    /// The sink refused to start (message already shown); ignore video.
    failed: bool,
    decoder: Option<openh264::decoder::Decoder>,
    /// SPS/PPS, fed again whenever the decoder restarts.
    config: Vec<u8>,
    /// After a lost or broken frame, skip until the next keyframe.
    want_key: bool,
    rotation: u32,
    fit: Option<Fit>,
    out: Vec<u8>,
}

impl Camera {
    fn new(sink: Box<dyn CameraSink>) -> Self {
        Self {
            sink,
            on: false,
            failed: false,
            decoder: None,
            config: Vec::new(),
            want_key: true,
            rotation: 0,
            fit: None,
            out: vec![0; camshare::FRAME_SIZE],
        }
    }

    fn state(&mut self, s: &CaptureState, notice: &dyn Fn(String)) {
        if s.on {
            self.rotation = s.rotation % 360 / 90 * 90;
            self.fit = None;
            if self.on {
                // Only the tablet turned; the video carries on.
                return;
            }
            self.decoder = None;
            self.config.clear();
            self.want_key = true;
            self.on = true;
            self.failed = false;
            match self.sink.start() {
                Ok(()) => {
                    log::info!("tablet camera on");
                    notice("The PC sees the tablet camera as \"AndroScreen Camera\".".into());
                }
                Err(e) => {
                    log::warn!("virtual camera: {e}");
                    self.failed = true;
                    notice(e);
                }
            }
        } else {
            self.stop();
        }
    }

    fn stop(&mut self) {
        if self.on {
            log::info!("tablet camera off");
            self.sink.stop();
        }
        self.on = false;
        self.decoder = None;
    }

    fn reset(&mut self) {
        self.decoder = None;
        self.want_key = true;
    }

    fn video(&mut self, p: &VideoPacket) {
        if !self.on || self.failed {
            return;
        }
        if p.flags & VideoPacket::FLAG_CONFIG != 0 {
            self.config = p.data.clone();
            self.decoder = None;
            self.want_key = true;
            return;
        }
        let key = p.flags & VideoPacket::FLAG_KEYFRAME != 0;
        if self.want_key && !key {
            return;
        }
        if self.decoder.is_none() {
            if self.config.is_empty() && !key {
                return;
            }
            match openh264::decoder::Decoder::new() {
                Ok(d) => self.decoder = Some(d),
                Err(e) => {
                    log::warn!("camera decoder: {e}");
                    return;
                }
            }
        }
        let mut packet;
        let data: &[u8] = if key && !self.config.is_empty() {
            packet = self.config.clone();
            packet.extend_from_slice(&p.data);
            &packet
        } else {
            &p.data
        };
        let decoder = self.decoder.as_mut().unwrap();
        match decoder.decode(data) {
            Ok(Some(yuv)) => {
                use openh264::formats::YUVSource;
                self.want_key = false;
                let (w, h) = yuv.dimensions();
                if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                    return;
                }
                let fit = match &self.fit {
                    Some(f) if f.src == (w, h) => self.fit.as_ref().unwrap(),
                    _ => self.fit.insert(Fit::new(w, h, self.rotation)),
                };
                let (sy, su, _) = yuv.strides();
                fit.compose(yuv.y(), sy, yuv.u(), yuv.v(), su, &mut self.out);
                self.sink.frame(&self.out);
            }
            Ok(None) => self.want_key = false,
            Err(e) => {
                log::debug!("camera decode: {e}");
                self.reset();
            }
        }
    }
}

/// Maps the tablet's camera picture, turned upright, into the middle of a
/// 1280x720 NV12 picture with black bars.
pub struct Fit {
    src: (usize, usize),
    /// For each output luma pixel: (x, y) in the source, or `u32::MAX` for bars.
    luma: Vec<(u32, u32)>,
}

const BAR: (u32, u32) = (u32::MAX, u32::MAX);

impl Fit {
    pub fn new(w: usize, h: usize, rotation: u32) -> Self {
        let (rw, rh) = if rotation.is_multiple_of(180) {
            (w, h)
        } else {
            (h, w)
        };
        // Largest even-sized box of the right shape that fits.
        let scale = (OUT_W as f64 / rw as f64).min(OUT_H as f64 / rh as f64);
        let dw = (((rw as f64 * scale) as usize) & !1).clamp(2, OUT_W);
        let dh = (((rh as f64 * scale) as usize) & !1).clamp(2, OUT_H);
        let ox = ((OUT_W - dw) / 2) & !1;
        let oy = ((OUT_H - dh) / 2) & !1;
        let mut luma = vec![BAR; OUT_W * OUT_H];
        for y in 0..dh {
            let v = y * rh / dh;
            for x in 0..dw {
                let u = x * rw / dw;
                // (u, v) in the upright picture -> (sx, sy) in the camera's.
                let (sx, sy) = match rotation {
                    90 => (v, h - 1 - u),
                    180 => (w - 1 - u, h - 1 - v),
                    270 => (w - 1 - v, u),
                    _ => (u, v),
                };
                luma[(oy + y) * OUT_W + ox + x] = (sx as u32, sy as u32);
            }
        }
        Self { src: (w, h), luma }
    }

    /// Writes NV12 into `out` (`camshare::FRAME_SIZE` bytes) from I420 planes.
    pub fn compose(
        &self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        v: &[u8],
        uv_stride: usize,
        out: &mut [u8],
    ) {
        let (ys, uvs) = out.split_at_mut(OUT_W * OUT_H);
        for (o, &(sx, sy)) in ys.iter_mut().zip(&self.luma) {
            *o = if sx == u32::MAX {
                16
            } else {
                y.get(sy as usize * y_stride + sx as usize)
                    .copied()
                    .unwrap_or(16)
            };
        }
        for cy in 0..OUT_H / 2 {
            for cx in 0..OUT_W / 2 {
                let (sx, sy) = self.luma[cy * 2 * OUT_W + cx * 2];
                let i = cy * OUT_W + cx * 2;
                if sx == u32::MAX {
                    uvs[i] = 128;
                    uvs[i + 1] = 128;
                } else {
                    let s = (sy as usize / 2) * uv_stride + sx as usize / 2;
                    uvs[i] = u.get(s).copied().unwrap_or(128);
                    uvs[i + 1] = v.get(s).copied().unwrap_or(128);
                }
            }
        }
    }
}

struct Mic {
    sink: Box<dyn MicSink>,
    on: bool,
    failed: bool,
    channels: usize,
    resampler: Resampler,
    buf: Vec<f32>,
}

impl Mic {
    fn new(sink: Box<dyn MicSink>) -> Self {
        Self {
            sink,
            on: false,
            failed: false,
            channels: 1,
            resampler: Resampler::new(48_000, 48_000),
            buf: Vec::new(),
        }
    }

    fn state(&mut self, s: &CaptureState, notice: &dyn Fn(String)) {
        if !s.on {
            self.stop();
            return;
        }
        self.channels = (s.channels as usize).clamp(1, 2);
        let rate = if (8_000..=192_000).contains(&s.rate) {
            s.rate
        } else {
            48_000
        };
        self.sink.stop();
        self.on = true;
        self.failed = false;
        match self.sink.start() {
            Ok(out_rate) => {
                log::info!("tablet microphone on ({rate} Hz -> {out_rate} Hz)");
                self.resampler = Resampler::new(rate, out_rate);
                notice("Apps on the PC can now use \"CABLE Output\" as the microphone.".into());
            }
            Err(e) => {
                log::warn!("microphone output: {e}");
                self.failed = true;
                notice(e);
            }
        }
    }

    fn stop(&mut self) {
        if self.on {
            log::info!("tablet microphone off");
            self.sink.stop();
        }
        self.on = false;
    }

    fn audio(&mut self, pcm: &[u8]) {
        if !self.on || self.failed {
            return;
        }
        // Little-endian 16-bit samples, interleaved; mix to mono.
        let frame = 2 * self.channels;
        let mono: Vec<f32> = pcm
            .chunks_exact(frame)
            .map(|f| {
                let sum: f32 = f
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|s| i16::from_le_bytes(*s) as f32 / 32768.0)
                    .sum();
                sum / self.channels as f32
            })
            .collect();
        self.buf.clear();
        self.resampler.process(&mono, &mut self.buf);
        self.sink.push(&self.buf);
    }
}

/// Linear-interpolation resampler for one channel, keeping its position
/// across calls so chunk boundaries don't click.
pub struct Resampler {
    step: f64,
    pos: f64,
    last: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: from as f64 / to as f64,
            pos: 0.0,
            last: 0.0,
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        // Positions are relative to `input`, with -1 meaning `last`.
        let n = input.len() as f64;
        let at = |i: isize| -> f32 {
            if i < 0 {
                self.last
            } else {
                input[i as usize]
            }
        };
        let mut pos = self.pos;
        while pos < n - 1.0 + 1e-9 && !input.is_empty() {
            let i = pos.floor();
            let frac = (pos - i) as f32;
            let a = at(i as isize);
            let b = if (i + 1.0) < n { at(i as isize + 1) } else { a };
            out.push(a + (b - a) * frac);
            pos += self.step;
        }
        if let Some(&l) = input.last() {
            self.last = l;
            self.pos = pos - n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: usize, h: usize) -> Vec<u8> {
        (0..w * h).map(|i| ((i % w) * 255 / w) as u8).collect()
    }

    #[test]
    fn landscape_fills_the_frame() {
        let fit = Fit::new(1280, 720, 0);
        assert!(fit.luma.iter().all(|&p| p != BAR));
    }

    #[test]
    fn portrait_gets_bars_and_turns() {
        // A 640x480 picture turned 90 degrees is 480x640: bars left and right.
        let fit = Fit::new(640, 480, 90);
        assert_eq!(fit.luma[OUT_W * 360], BAR);
        let mid = fit.luma[OUT_W * 360 + OUT_W / 2];
        assert_ne!(mid, BAR);
        // Top-left of the upright picture comes from the bottom-left of the camera's.
        let left = ((OUT_W - 540) / 2) & !1;
        let first = fit.luma[left + 2];
        assert_eq!(first.0, 0);
        assert!(first.1 >= 470);
    }

    #[test]
    fn compose_writes_nv12() {
        let (w, h) = (320, 240);
        let y = checker(w, h);
        let u = vec![100u8; w * h / 4];
        let v = vec![200u8; w * h / 4];
        let mut out = vec![0u8; camshare::FRAME_SIZE];
        Fit::new(w, h, 270).compose(&y, w, &u, &v, w / 2, &mut out);
        let uv = &out[OUT_W * OUT_H..];
        // Bars are black, the picture keeps its colours.
        assert_eq!(out[0], 16);
        assert_eq!(&uv[0..2], &[128, 128]);
        let mid = (OUT_H / 4) * OUT_W + OUT_W / 2;
        assert_eq!(&uv[mid..mid + 2], &[100, 200]);
    }

    #[test]
    fn resampler_keeps_length_and_is_smooth() {
        let mut r = Resampler::new(48_000, 44_100);
        let mut out = Vec::new();
        let input: Vec<f32> = (0..960).map(|i| i as f32 / 960.0).collect();
        for chunk in input.chunks(960 / 4) {
            r.process(chunk, &mut out);
        }
        let expected = 960.0 * 44_100.0 / 48_000.0;
        assert!((out.len() as f64 - expected).abs() <= 2.0, "{}", out.len());
        assert!(out.windows(2).all(|p| p[1] >= p[0] - 1e-6));
    }

    struct Fake(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
    impl CameraSink for Fake {
        fn start(&mut self) -> Result<(), String> {
            self.0.lock().unwrap().push("start".into());
            Ok(())
        }
        fn frame(&mut self, _: &[u8]) {
            self.0.lock().unwrap().push("frame".into());
        }
        fn stop(&mut self) {
            self.0.lock().unwrap().push("stop".into());
        }
    }

    #[test]
    fn garbage_video_does_not_crash() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut cam = Camera::new(Box::new(Fake(log.clone())));
        cam.state(
            &CaptureState {
                on: true,
                width: 1280,
                height: 720,
                ..Default::default()
            },
            &|_| {},
        );
        for i in 0..50u8 {
            cam.video(&VideoPacket {
                flags: VideoPacket::FLAG_KEYFRAME,
                pts_us: i as u64,
                data: (0..500).map(|j| (j as u8).wrapping_mul(i)).collect(),
            });
        }
        cam.state(&CaptureState::default(), &|_| {});
        let log = log.lock().unwrap();
        assert_eq!(log.first().map(String::as_str), Some("start"));
        assert_eq!(log.last().map(String::as_str), Some("stop"));
    }
}
