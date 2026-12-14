//! Colour conversion and scaling on the GPU.
//!
//! The captured desktop never leaves the graphics card: the GPU's video
//! processor scales the BGRA picture and turns it into NV12, and the
//! hardware encoder reads that texture directly. Compared with copying
//! 8 MB per frame to the CPU, converting there and copying it back, this
//! takes about a millisecond and no CPU time.
//!
//! Anything here that the driver refuses makes the caller fall back to the
//! CPU path, so every PC still gets a picture.

use anyhow::{bail, Context, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// NV12 pictures handed to the encoder; it may still be reading one while
/// the next is drawn, so a few take turns.
const RING: usize = 4;

/// BT.601, studio range (16-235): what the CPU converter writes and what
/// decoders assume when the stream doesn't say.
const OUTPUT_COLOR_SPACE: u32 = 1 << 4; // Nominal_Range = 16_235, YCbCr_Matrix = 601
/// Full-range RGB in.
const INPUT_COLOR_SPACE: u32 = 0;

pub struct Converter {
    video_ctx: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    pub dst: (u32, u32),
}

impl Converter {
    /// Prepares conversion of `source` (a BGRA texture) to `dst` NV12.
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        dst: (u32, u32),
    ) -> Result<Self> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            source.GetDesc(&mut desc);
            let src = (desc.Width, desc.Height);
            let video: ID3D11VideoDevice = device
                .cast()
                .context("the graphics driver has no video processor")?;
            let video_ctx: ID3D11VideoContext = context.cast()?;
            let rate = DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: src.0,
                InputHeight: src.1,
                OutputFrameRate: rate,
                OutputWidth: dst.0,
                OutputHeight: dst.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let en = video
                .CreateVideoProcessorEnumerator(&content)
                .context("CreateVideoProcessorEnumerator")?;
            let input_ok = en.CheckVideoProcessorFormat(desc.Format).unwrap_or(0)
                & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32;
            let output_ok = en.CheckVideoProcessorFormat(DXGI_FORMAT_NV12).unwrap_or(0)
                & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32;
            if input_ok == 0 || output_ok == 0 {
                bail!(
                    "the video processor can't convert {:?} to NV12",
                    desc.Format
                );
            }
            let processor = video
                .CreateVideoProcessor(&en, 0)
                .context("CreateVideoProcessor")?;
            video_ctx.VideoProcessorSetStreamColorSpace(
                &processor,
                0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: INPUT_COLOR_SPACE,
                },
            );
            video_ctx.VideoProcessorSetOutputColorSpace(
                &processor,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: OUTPUT_COLOR_SPACE,
                },
            );
            video_ctx.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // No denoise, edge enhancement and the like: text must stay crisp.
            video_ctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut input = None;
            video
                .CreateVideoProcessorInputView(source, &en, &in_desc, Some(&mut input))
                .context("CreateVideoProcessorInputView")?;
            let input = input.context("no input view")?;

            let mut outputs = Vec::with_capacity(RING);
            for _ in 0..RING {
                let tex = nv12_texture(device, dst, None)?;
                let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let mut view = None;
                video
                    .CreateVideoProcessorOutputView(&tex, &en, &out_desc, Some(&mut view))
                    .context("CreateVideoProcessorOutputView")?;
                outputs.push((tex, view.context("no output view")?));
            }
            log::info!(
                "GPU conversion: {}x{} -> {}x{} NV12",
                src.0,
                src.1,
                dst.0,
                dst.1
            );
            Ok(Self {
                video_ctx,
                processor,
                input,
                outputs,
                next: 0,
                dst,
            })
        }
    }

    /// Scales and converts the source texture into the next NV12 texture.
    pub fn convert(&mut self) -> Result<ID3D11Texture2D> {
        let (tex, view) = &self.outputs[self.next];
        self.next = (self.next + 1) % self.outputs.len();
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let mut streams = [stream];
        let r = unsafe {
            self.video_ctx
                .VideoProcessorBlt(&self.processor, view, 0, &streams)
        };
        unsafe { std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        r.context("VideoProcessorBlt")?;
        Ok(tex.clone())
    }
}

/// An NV12 texture the video processor can draw into and the encoder can
/// read. `fill` sets every byte of the Y plane (chroma is neutral grey).
pub fn nv12_texture(
    device: &ID3D11Device,
    (w, h): (u32, u32),
    fill: Option<u8>,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = fill.map(|y| {
        let (w, h) = (w as usize, h as usize);
        let mut v = vec![128u8; w * h * 3 / 2];
        v[..w * h].fill(y);
        v
    });
    let init = data.as_ref().map(|d| D3D11_SUBRESOURCE_DATA {
        pSysMem: d.as_ptr().cast(),
        SysMemPitch: w,
        SysMemSlicePitch: 0,
    });
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, init.as_ref().map(|d| d as *const _), Some(&mut tex))
            .context("creating an NV12 texture")?;
    }
    tex.context("no NV12 texture")
}

/// A BGRA texture on the GPU that the video processor can read.
pub fn bgra_texture(device: &ID3D11Device, (w, h): (u32, u32)) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .context("creating a BGRA texture")?;
    }
    tex.context("no BGRA texture")
}

/// A BGRA texture the CPU can read (and write, if `write`).
pub fn staging_texture(
    device: &ID3D11Device,
    (w, h): (u32, u32),
    write: bool,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: if write {
            (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32
        } else {
            D3D11_CPU_ACCESS_READ.0 as u32
        },
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .context("creating a staging texture")?;
    }
    tex.context("no staging texture")
}
