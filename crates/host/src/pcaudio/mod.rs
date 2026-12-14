//! The PC's sound, played on the tablet.
//!
//! The tablet asks for it (Quick menu > PC sound). The host then records what
//! the PC plays (WASAPI loopback, so nothing to install), encodes it as AAC
//! at 128 kbit/s, which every Android device decodes in hardware, and sends
//! one frame about every 21 ms. Recording stops as soon as the tablet turns
//! it off or the session ends.

use androscreen_protocol::Message;

#[cfg(windows)]
pub mod speakers;
#[cfg(windows)]
mod windows;

/// Bitrate of the AAC stream.
#[cfg_attr(not(windows), allow(dead_code))]
pub const KBPS: u32 = 128;

/// Sends a message to the tablet; false once the session is gone.
pub type Sender = Box<dyn Fn(Message) -> bool + Send>;

/// Plays the PC's sound on the tablet while it exists.
pub struct PcAudio {
    #[cfg(windows)]
    inner: windows::Capture,
}

impl PcAudio {
    /// Starts recording and sending. Problems are told to the tablet as a
    /// notice, so this never fails the session.
    #[cfg(windows)]
    pub fn start(send: Sender) -> Self {
        Self {
            inner: windows::Capture::start(send),
        }
    }

    #[cfg(not(windows))]
    pub fn start(send: Sender) -> Self {
        send(Message::Notice(
            "Playing the PC's sound on the tablet works with Windows PCs only.".into(),
        ));
        Self {}
    }

    pub fn is_running(&self) -> bool {
        #[cfg(windows)]
        return self.inner.is_running();
        #[cfg(not(windows))]
        false
    }
}

/// The AAC AudioSpecificConfig for AAC-LC at `rate` with `channels`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn audio_specific_config(rate: u32, channels: u32) -> Vec<u8> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let idx = RATES.iter().position(|&r| r == rate).unwrap_or(3) as u8;
    let object = 2u8; // AAC-LC
    vec![
        (object << 3) | (idx >> 1),
        ((idx & 1) << 7) | ((channels as u8 & 0x0f) << 3),
    ]
}

/// Interleaved samples to 16-bit stereo: the first two channels, or a mono
/// channel twice.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn to_stereo_i16(input: &[f32], channels: usize, out: &mut Vec<i16>) {
    let ch = channels.max(1);
    let conv = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;
    for frame in input.chunks_exact(ch) {
        let l = conv(frame[0]);
        let r = if ch > 1 { conv(frame[1]) } else { l };
        out.push(l);
        out.push(r);
    }
}

/// Linear resampler for interleaved stereo, keeping its place between calls.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Resampler {
    step: f64,
    pos: f64,
    last: (f32, f32),
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            step: from as f64 / to as f64,
            pos: 0.0,
            last: (0.0, 0.0),
        }
    }

    /// `input` is interleaved stereo; appends interleaved stereo to `out`.
    pub fn run(&mut self, input: &[i16], out: &mut Vec<i16>) {
        let frames = input.len() / 2;
        let at = |i: isize, last: (f32, f32)| -> (f32, f32) {
            if i < 0 {
                last
            } else {
                let i = i as usize * 2;
                (input[i] as f32, input[i + 1] as f32)
            }
        };
        // Positions are relative to this block; -1 is the previous block's last frame.
        while self.pos < frames as f64 - 1.0 {
            let i = self.pos.floor();
            let t = (self.pos - i) as f32;
            let a = at(i as isize, self.last);
            let b = at(i as isize + 1, self.last);
            out.push((a.0 + (b.0 - a.0) * t) as i16);
            out.push((a.1 + (b.1 - a.1) * t) as i16);
            self.pos += self.step;
        }
        if frames > 0 {
            self.last = at(frames as isize - 1, self.last);
            self.pos -= frames as f64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asc_for_48k_stereo() {
        // AAC-LC, index 3, 2 channels: 00010 0011 0010 000
        assert_eq!(audio_specific_config(48_000, 2), vec![0x11, 0x90]);
        assert_eq!(audio_specific_config(44_100, 2), vec![0x12, 0x10]);
    }

    #[test]
    fn stereo_from_mono_and_surround() {
        let mut out = Vec::new();
        to_stereo_i16(&[0.5, -0.5], 1, &mut out);
        assert_eq!(out, vec![16383, 16383, -16383, -16383]);
        out.clear();
        to_stereo_i16(&[1.0, -1.0, 0.3, 0.3, 0.0, 0.0], 6, &mut out);
        assert_eq!(out, vec![32767, -32767]);
    }

    #[test]
    fn resampler_keeps_the_rate() {
        let mut r = Resampler::new(96_000, 48_000);
        let input: Vec<i16> = (0..9600).map(|i| (i % 100) as i16).collect();
        let mut out = Vec::new();
        for chunk in input.chunks(480) {
            r.run(chunk, &mut out);
        }
        // 4800 stereo frames in, about 2400 out.
        assert!((out.len() as i64 / 2 - 2400).abs() <= 2, "{}", out.len());
    }
}
