//! BGRA -> I420 conversion with scaling, done on the CPU.
//!
//! This is the simple, portable path for milestone 1. A GPU shader (or the
//! hardware encoder's own converter) should replace it later.

/// A captured frame in BGRA byte order (what DXGI hands us).
pub struct BgraFrame<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per row; may be larger than `width * 4`.
    pub stride: usize,
}

/// Picks the video size for a `src` frame shown on a `screen`: keep the aspect
/// ratio, never upscale, cap the long side at `max_size`, round to even.
pub fn fit_size(src: (u32, u32), screen: (u32, u32), max_size: u32) -> (u32, u32) {
    let (sw, sh) = (src.0.max(1) as f64, src.1.max(1) as f64);
    let mut scale = 1.0f64;
    if screen.0 > 0 && screen.1 > 0 {
        scale = scale.min(screen.0 as f64 / sw).min(screen.1 as f64 / sh);
    }
    if max_size > 0 {
        scale = scale.min(max_size as f64 / sw.max(sh));
    }
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(sw * scale), even(sh * scale))
}

/// Converts and scales `src` into an I420 buffer of `dst_w` x `dst_h`
/// (both even). `out` must be `dst_w * dst_h * 3 / 2` bytes. Uses BT.601
/// limited range, which is what decoders assume when no VUI says otherwise.
pub fn bgra_to_i420(src: &BgraFrame, dst_w: u32, dst_h: u32, out: &mut [u8]) {
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    assert!(dw % 2 == 0 && dh % 2 == 0, "output size must be even");
    assert_eq!(out.len(), dw * dh * 3 / 2);
    let (sw, sh) = (src.width as usize, src.height as usize);

    // Precompute source column/row for each destination column/row (nearest).
    let xs: Vec<usize> = (0..dw).map(|x| (x * sw / dw).min(sw - 1) * 4).collect();
    let ys: Vec<usize> = (0..dh).map(|y| (y * sh / dh).min(sh - 1)).collect();

    let (y_plane, uv) = out.split_at_mut(dw * dh);
    let (u_plane, v_plane) = uv.split_at_mut(dw * dh / 4);

    let px = |row: usize, xoff: usize| -> (i32, i32, i32) {
        let i = row * src.stride + xoff;
        let d = &src.data[i..i + 3];
        (d[2] as i32, d[1] as i32, d[0] as i32) // r, g, b
    };

    for y in 0..dh {
        let row = ys[y];
        let yrow = &mut y_plane[y * dw..(y + 1) * dw];
        for (x, out) in yrow.iter_mut().enumerate() {
            let (r, g, b) = px(row, xs[x]);
            *out = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        }
    }

    let cw = dw / 2;
    for cy in 0..dh / 2 {
        let (r0, r1) = (ys[cy * 2], ys[cy * 2 + 1]);
        for cx in 0..cw {
            let (x0, x1) = (xs[cx * 2], xs[cx * 2 + 1]);
            // Average the 2x2 block for chroma.
            let mut s = (0, 0, 0);
            for (row, xo) in [(r0, x0), (r0, x1), (r1, x0), (r1, x1)] {
                let (r, g, b) = px(row, xo);
                s = (s.0 + r, s.1 + g, s.2 + b);
            }
            let (r, g, b) = (s.0 / 4, s.1 / 4, s.2 / 4);
            u_plane[cy * cw + cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            v_plane[cy * cw + cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        // 1080p desktop onto a 2400x1080 landscape phone: already fits.
        assert_eq!(fit_size((1920, 1080), (2400, 1080), 1920), (1920, 1080));
        // 4K desktop capped by max_size.
        assert_eq!(fit_size((3840, 2160), (2400, 1080), 1920), (1920, 1080));
        // Small phone screen shrinks the video.
        assert_eq!(fit_size((1920, 1080), (1280, 720), 4096), (1280, 720));
        // Odd sizes round to even.
        assert_eq!(fit_size((1366, 767), (0, 0), 0), (1366, 766));
    }

    #[test]
    fn converts_solid_colours() {
        // 4x2 frame with stride padding: white then red halves.
        let (w, h, stride) = (4u32, 2u32, 20usize);
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = &mut data[y * stride + x * 4..y * stride + x * 4 + 4];
                p.copy_from_slice(if x < 2 {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 255, 255]
                });
            }
        }
        let frame = BgraFrame {
            data: &data,
            width: w,
            height: h,
            stride,
        };
        let mut out = vec![0u8; 4 * 2 * 3 / 2];
        bgra_to_i420(&frame, 4, 2, &mut out);
        // White: Y=235, U=V=128. Red: Y~82, U~90, V~240.
        assert_eq!(&out[0..2], &[235, 235]);
        assert!((out[2] as i32 - 82).abs() <= 1);
        assert_eq!((out[8], out[10]), (128, 128));
        assert!((out[9] as i32 - 90).abs() <= 1 && (out[11] as i32 - 240).abs() <= 1);
    }

    #[test]
    fn downscales() {
        let data = vec![128u8; 8 * 8 * 4];
        let frame = BgraFrame {
            data: &data,
            width: 8,
            height: 8,
            stride: 32,
        };
        let mut out = vec![0u8; 4 * 4 * 3 / 2];
        bgra_to_i420(&frame, 4, 4, &mut out);
        assert!(out[..16].iter().all(|&y| y == out[0]));
    }
}
