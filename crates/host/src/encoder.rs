//! H.264 encoding.
//!
//! On Windows the GPU's hardware encoder is used when there is one (see
//! hwenc.rs): far less CPU and better quality per bit. OpenH264 (software,
//! built from source) is the fallback everywhere, and takes over by itself
//! if the hardware encoder fails mid-stream.

#[cfg(windows)]
use crate::convert::i420_to_nv12;
use crate::convert::{nv12_to_i420, YuvLayout};
use anyhow::{Context, Result};
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType,
};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;

/// Which encoder to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum EncoderKind {
    /// Hardware if available, otherwise software.
    #[default]
    Auto,
    Hardware,
    Software,
}

pub struct H264Encoder {
    #[cfg(windows)]
    hw: Option<crate::hwenc::HwEncoder>,
    soft: Option<SoftEncoder>,
    width: u32,
    height: u32,
    fps: u32,
    kbps: u32,
    /// Conversion buffer for a frame in the other layout.
    scratch: Vec<u8>,
}

impl H264Encoder {
    pub fn new(
        kind: EncoderKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self> {
        let mut e = Self {
            #[cfg(windows)]
            hw: None,
            soft: None,
            width,
            height,
            fps,
            kbps: bitrate_kbps,
            scratch: Vec::new(),
        };
        #[cfg(windows)]
        if kind != EncoderKind::Software {
            match crate::hwenc::HwEncoder::new(width, height, fps, bitrate_kbps) {
                Ok(h) => e.hw = Some(h),
                Err(err) if kind == EncoderKind::Hardware => return Err(err),
                Err(err) => log::info!("no hardware encoder ({err:#}); using software"),
            }
        }
        #[cfg(not(windows))]
        if kind == EncoderKind::Hardware {
            anyhow::bail!("hardware encoding is only supported on Windows");
        }
        if !e.is_hardware() {
            e.soft = Some(SoftEncoder::new(width, height, fps, bitrate_kbps)?);
        }
        Ok(e)
    }

    /// Like `new`, but on Windows first tries a hardware encoder that reads
    /// NV12 textures on `device` (the capture's GPU), so frames stay on the
    /// GPU. Falls back to `new` when that isn't possible.
    #[cfg(windows)]
    pub fn new_gpu(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        kind: EncoderKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self> {
        if kind != EncoderKind::Software {
            match crate::hwenc::HwEncoder::new_d3d(device, width, height, fps, bitrate_kbps) {
                Ok(h) => {
                    return Ok(Self {
                        hw: Some(h),
                        soft: None,
                        width,
                        height,
                        fps,
                        kbps: bitrate_kbps,
                        scratch: Vec::new(),
                    })
                }
                Err(e) => log::info!("GPU textures can't go straight to the encoder ({e:#})"),
            }
        }
        Self::new(kind, width, height, fps, bitrate_kbps)
    }

    /// Whether frames go in as GPU textures (`encode_texture`).
    pub fn takes_textures(&self) -> bool {
        #[cfg(windows)]
        return self.hw.as_ref().is_some_and(|h| h.takes_textures());
        #[cfg(not(windows))]
        false
    }

    /// The GPU device textures must come from.
    #[cfg(windows)]
    pub fn device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        self.hw.as_ref().and_then(|h| h.device())
    }

    /// Encodes an NV12 texture. If the hardware encoder fails, switches to
    /// software and returns nothing; frames must then come from the CPU.
    #[cfg(windows)]
    pub fn encode_texture(
        &mut self,
        texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ) -> Result<Vec<u8>> {
        let Some(hw) = &mut self.hw else {
            anyhow::bail!("no texture encoder");
        };
        match hw.encode_texture(texture) {
            Ok(au) => Ok(au),
            Err(e) => {
                log::warn!("hardware encoder failed ({e:#}); switching to software");
                self.hw = None;
                self.soft = Some(SoftEncoder::new(
                    self.width,
                    self.height,
                    self.fps,
                    self.kbps,
                )?);
                Ok(Vec::new())
            }
        }
    }

    pub fn is_hardware(&self) -> bool {
        #[cfg(windows)]
        return self.hw.is_some();
        #[cfg(not(windows))]
        false
    }

    /// Short description for logs and the status line.
    pub fn describe(&self) -> String {
        #[cfg(windows)]
        if let Some(h) = &self.hw {
            return format!(
                "hardware ({}){}",
                h.name,
                if h.takes_textures() {
                    ", GPU conversion"
                } else {
                    ""
                }
            );
        }
        "software (OpenH264)".into()
    }

    /// The layout `encode` takes without converting.
    pub fn layout(&self) -> YuvLayout {
        if self.is_hardware() {
            YuvLayout::Nv12
        } else {
            YuvLayout::I420
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn set_rate(&mut self, bitrate_kbps: u32, fps: u32) -> Result<()> {
        self.kbps = bitrate_kbps;
        self.fps = fps;
        #[cfg(windows)]
        if let Some(h) = &mut self.hw {
            // The frame rate follows the frames we send; only the bitrate changes.
            return h.set_bitrate(bitrate_kbps);
        }
        match &mut self.soft {
            Some(s) => s.set_rate(bitrate_kbps, fps),
            None => Ok(()),
        }
    }

    pub fn force_keyframe(&mut self) {
        #[cfg(windows)]
        if let Some(h) = &mut self.hw {
            h.force_keyframe();
            return;
        }
        if let Some(s) = &mut self.soft {
            s.force_keyframe();
        }
    }

    /// Encodes one 4:2:0 frame in `layout`; best in `self.layout()`.
    pub fn encode(&mut self, yuv: &[u8], layout: YuvLayout) -> Result<Vec<u8>> {
        let (w, h) = (self.width as usize, self.height as usize);
        #[cfg(windows)]
        if let Some(hw) = &mut self.hw {
            let nv12 = if layout == YuvLayout::Nv12 {
                yuv
            } else {
                i420_to_nv12(yuv, w, h, &mut self.scratch);
                &self.scratch
            };
            match hw.encode_nv12(nv12) {
                Ok(au) => return Ok(au),
                Err(e) => {
                    log::warn!("hardware encoder failed ({e:#}); switching to software");
                    self.hw = None;
                    self.soft = Some(SoftEncoder::new(
                        self.width,
                        self.height,
                        self.fps,
                        self.kbps,
                    )?);
                }
            }
        }
        let i420 = if layout == YuvLayout::I420 {
            yuv
        } else {
            nv12_to_i420(yuv, w, h, &mut self.scratch);
            &self.scratch
        };
        match &mut self.soft {
            Some(s) => s.encode(i420),
            None => anyhow::bail!("no encoder"),
        }
    }
}

pub struct SoftEncoder {
    inner: Encoder,
    width: u32,
    height: u32,
}

impl SoftEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate_kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            // OpenH264 can only hold the bitrate if it may skip frames.
            .skip_frames(true)
            // Not supported for screen content; set explicitly to avoid warnings.
            .adaptive_quantization(false)
            .background_detection(false)
            // A keyframe every ~4 s so a lost packet heals on its own.
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 4));
        let inner = Encoder::with_api_config(OpenH264API::from_source(), config)
            .context("creating OpenH264 encoder")?;
        Ok(Self {
            inner,
            width,
            height,
        })
    }

    /// Changes the target bitrate and frame rate on the fly, without a new
    /// keyframe (used to adapt to the network).
    pub fn set_rate(&mut self, bitrate_kbps: u32, fps: u32) -> Result<()> {
        use openh264_sys2::{
            SBitrateInfo, ENCODER_OPTION_BITRATE, ENCODER_OPTION_FRAME_RATE, SPATIAL_LAYER_ALL,
        };
        let mut info = SBitrateInfo {
            iLayer: SPATIAL_LAYER_ALL,
            iBitrate: bitrate_kbps.saturating_mul(1000).min(i32::MAX as u32) as i32,
        };
        let mut rate = fps as f32;
        // SAFETY: the encoder is initialized; both options take a pointer to
        // the value, which lives for the duration of the call.
        let (a, b) = unsafe {
            let api = self.inner.raw_api();
            (
                api.set_option(
                    ENCODER_OPTION_BITRATE,
                    (&mut info as *mut SBitrateInfo).cast(),
                ),
                api.set_option(ENCODER_OPTION_FRAME_RATE, (&mut rate as *mut f32).cast()),
            )
        };
        if a != 0 || b != 0 {
            anyhow::bail!("the encoder refused the new rate ({a}, {b})");
        }
        Ok(())
    }

    pub fn force_keyframe(&mut self) {
        self.inner.force_intra_frame();
    }

    /// Encodes one I420 frame (`width * height * 3 / 2` bytes) and returns the
    /// Annex-B access unit. It may be empty if the encoder skipped the frame.
    pub fn encode(&mut self, i420: &[u8]) -> Result<Vec<u8>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let (y, uv) = i420.split_at(w * h);
        let (u, v) = uv.split_at(w * h / 4);
        let yuv = YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2));
        let bitstream = self.inner.encode(&yuv).context("encoding frame")?;
        Ok(bitstream.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use androscreen_protocol::h264::split_parameter_sets;

    #[test]
    fn first_frame_is_idr_with_parameter_sets() {
        let (w, h) = (320, 240);
        let mut enc = SoftEncoder::new(w, h, 30, 2000).unwrap();
        let frame = vec![128u8; (w * h * 3 / 2) as usize];
        let au = enc.encode(&frame).unwrap();
        let (params, rest, idr) = split_parameter_sets(&au);
        assert!(!params.is_empty(), "expected SPS/PPS on first frame");
        assert!(!rest.is_empty());
        assert!(idr);

        let au2 = enc.encode(&frame).unwrap();
        let (params2, _, idr2) = split_parameter_sets(&au2);
        assert!(
            params2.is_empty() && !idr2,
            "second frame should be a P-frame"
        );
    }

    #[test]
    fn rate_changes_without_a_keyframe() {
        let (w, h) = (320, 240);
        let mut enc = SoftEncoder::new(w, h, 30, 2000).unwrap();
        let frame = vec![128u8; (w * h * 3 / 2) as usize];
        enc.encode(&frame).unwrap();
        enc.set_rate(500, 15).unwrap();
        let au = enc.encode(&frame).unwrap();
        let (params, _, idr) = split_parameter_sets(&au);
        assert!(params.is_empty() && !idr);
    }
}
