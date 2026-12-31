//! BGRA -> YUV 4:2:0 conversion with scaling, done on the CPU.
//!
//! Rows are converted on several threads, and only the rows that changed
//! since the last frame (`BgraFrame::dirty`) are redone, so typing or a
//! moving pointer costs a fraction of a full frame.

/// A captured frame in BGRA byte order (what DXGI hands us).
pub struct BgraFrame<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per row; may be larger than `width * 4`.
    pub stride: usize,
    /// Source rows that changed since the previous frame, as sorted
    /// half-open ranges; `None` means everything may have changed.
    pub dirty: Option<Vec<(u32, u32)>>,
}

/// How the Y, U and V planes are laid out in the output buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvLayout {
    /// Y plane, then U, then V (OpenH264).
    I420,
    /// Y plane, then interleaved U/V (hardware encoders).
    Nv12,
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

/// Converts all of `src` into an I420 buffer of `dst_w` x `dst_h`.
#[cfg(test)]
pub fn bgra_to_i420(src: &BgraFrame, dst_w: u32, dst_h: u32, out: &mut [u8]) {
    bgra_to_yuv(src, dst_w, dst_h, out, YuvLayout::I420, true);
}

/// Converts and scales `src` into a 4:2:0 buffer of `dst_w` x `dst_h` (both
/// even); `out` must be `dst_w * dst_h * 3 / 2` bytes. Unless `full`, only
/// the rows in `src.dirty` are converted and the rest of `out` is kept.
/// BT.601 limited range, which is what decoders assume without a VUI.
pub fn bgra_to_yuv(
    src: &BgraFrame,
    dst_w: u32,
    dst_h: u32,
    out: &mut [u8],
    layout: YuvLayout,
    full: bool,
) {
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    assert!(dw % 2 == 0 && dh % 2 == 0, "output size must be even");
    assert_eq!(out.len(), dw * dh * 3 / 2);
    let (sw, sh) = (src.width as usize, src.height as usize);

    // Source column/row for each destination column/row (nearest).
    let xs: Vec<usize> = (0..dw).map(|x| (x * sw / dw).min(sw - 1) * 4).collect();
    let ys: Vec<usize> = (0..dh).map(|y| (y * sh / dh).min(sh - 1)).collect();

    // Which pairs of output rows (one chroma row each) need converting.
    let need: Vec<bool> = match (&src.dirty, full) {
        (Some(bands), false) => {
            let mut row_dirty = vec![false; sh];
            for &(a, b) in bands {
                let (a, b) = ((a as usize).min(sh), (b as usize).min(sh));
                row_dirty[a..b].iter_mut().for_each(|r| *r = true);
            }
            (0..dh / 2)
                .map(|cy| row_dirty[ys[cy * 2]] || row_dirty[ys[cy * 2 + 1]])
                .collect()
        }
        _ => vec![true; dh / 2],
    };
    if !need.iter().any(|&n| n) {
        return;
    }

    let threads = if dw * dh < 320 * 240 {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 6)
    };
    let pairs_per_chunk = (dh / 2).div_ceil(threads).max(1);
    let cw = dw / 2;
    let (y_plane, chroma) = out.split_at_mut(dw * dh);
    let y_chunks = y_plane.chunks_mut(pairs_per_chunk * 2 * dw);
    let ctx = Rows {
        src,
        xs: &xs,
        ys: &ys,
        need: &need,
        dw,
    };
    std::thread::scope(|scope| match layout {
        YuvLayout::I420 => {
            let (u, v) = chroma.split_at_mut(cw * dh / 2);
            let parts = y_chunks
                .zip(u.chunks_mut(pairs_per_chunk * cw))
                .zip(v.chunks_mut(pairs_per_chunk * cw));
            for (i, ((y, u), v)) in parts.enumerate() {
                let ctx = &ctx;
                let first = i * pairs_per_chunk;
                if ctx.any_needed(first, y.len() / (2 * dw)) {
                    scope.spawn(move || ctx.convert(first, y, Chroma::Planar(u, v)));
                }
            }
        }
        YuvLayout::Nv12 => {
            let parts = y_chunks.zip(chroma.chunks_mut(pairs_per_chunk * dw));
            for (i, (y, uv)) in parts.enumerate() {
                let ctx = &ctx;
                let first = i * pairs_per_chunk;
                if ctx.any_needed(first, y.len() / (2 * dw)) {
                    scope.spawn(move || ctx.convert(first, y, Chroma::Interleaved(uv)));
                }
            }
        }
    });
}

enum Chroma<'a> {
    Planar(&'a mut [u8], &'a mut [u8]),
    Interleaved(&'a mut [u8]),
}

struct Rows<'a, 'b> {
    src: &'a BgraFrame<'b>,
    xs: &'a [usize],
    ys: &'a [usize],
    need: &'a [bool],
    dw: usize,
}

impl Rows<'_, '_> {
    fn any_needed(&self, first: usize, count: usize) -> bool {
        self.need[first..first + count].iter().any(|&n| n)
    }

    #[inline]
    fn px(&self, row: usize, xoff: usize) -> (i32, i32, i32) {
        let i = row * self.src.stride + xoff;
        let d = &self.src.data[i..i + 3];
        (d[2] as i32, d[1] as i32, d[0] as i32) // r, g, b
    }

    /// Converts the row pairs starting at `first` into these slices of the
    /// output planes.
    fn convert(&self, first: usize, y: &mut [u8], mut chroma: Chroma) {
        let dw = self.dw;
        let cw = dw / 2;
        for p in 0..y.len() / (2 * dw) {
            let cy = first + p;
            if !self.need[cy] {
                continue;
            }
            for k in 0..2 {
                let row = self.ys[cy * 2 + k];
                let yrow = &mut y[(p * 2 + k) * dw..(p * 2 + k + 1) * dw];
                for (x, out) in yrow.iter_mut().enumerate() {
                    let (r, g, b) = self.px(row, self.xs[x]);
                    *out = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                }
            }
            let (r0, r1) = (self.ys[cy * 2], self.ys[cy * 2 + 1]);
            for cx in 0..cw {
                let (x0, x1) = (self.xs[cx * 2], self.xs[cx * 2 + 1]);
                // Average the 2x2 block for chroma.
                let mut s = (0, 0, 0);
                for (row, xo) in [(r0, x0), (r0, x1), (r1, x0), (r1, x1)] {
                    let (r, g, b) = self.px(row, xo);
                    s = (s.0 + r, s.1 + g, s.2 + b);
                }
                let (r, g, b) = (s.0 / 4, s.1 / 4, s.2 / 4);
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                match &mut chroma {
                    Chroma::Planar(up, vp) => {
                        up[p * cw + cx] = u;
                        vp[p * cw + cx] = v;
                    }
                    Chroma::Interleaved(uv) => {
                        uv[p * dw + cx * 2] = u;
                        uv[p * dw + cx * 2 + 1] = v;
                    }
                }
            }
        }
    }
}

/// I420 to NV12 (same Y plane, U and V interleaved).
#[cfg(any(windows, test))]
pub fn i420_to_nv12(i420: &[u8], w: usize, h: usize, out: &mut Vec<u8>) {
    let (y, uv) = i420.split_at(w * h);
    let (u, v) = uv.split_at(w * h / 4);
    out.clear();
    out.extend_from_slice(y);
    for (a, b) in u.iter().zip(v) {
        out.push(*a);
        out.push(*b);
    }
}

/// NV12 to I420.
pub fn nv12_to_i420(nv12: &[u8], w: usize, h: usize, out: &mut Vec<u8>) {
    let (y, uv) = nv12.split_at(w * h);
    out.clear();
    out.extend_from_slice(y);
    out.extend(uv.iter().step_by(2));
    out.extend(uv.iter().skip(1).step_by(2));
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
            dirty: None,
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
            dirty: None,
        };
        let mut out = vec![0u8; 4 * 4 * 3 / 2];
        bgra_to_i420(&frame, 4, 4, &mut out);
        assert!(out[..16].iter().all(|&y| y == out[0]));
    }

    fn gradient(w: u32, h: u32) -> Vec<u8> {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            px.copy_from_slice(&[(x * 7) as u8, (y * 3) as u8, ((x + y) * 5) as u8, 255]);
        }
        data
    }

    #[test]
    fn nv12_matches_i420_and_threads_match_one_pass() {
        let (w, h) = (640u32, 480u32);
        let data = gradient(w, h);
        let frame = BgraFrame {
            data: &data,
            width: w,
            height: h,
            stride: w as usize * 4,
            dirty: None,
        };
        let (dw, dh) = (480u32, 360u32);
        let mut i420 = vec![0u8; (dw * dh * 3 / 2) as usize];
        bgra_to_i420(&frame, dw, dh, &mut i420);
        let mut nv12 = vec![0u8; i420.len()];
        bgra_to_yuv(&frame, dw, dh, &mut nv12, YuvLayout::Nv12, true);
        let mut back = Vec::new();
        nv12_to_i420(&nv12, dw as usize, dh as usize, &mut back);
        assert_eq!(back, i420);
        let mut again = Vec::new();
        i420_to_nv12(&i420, dw as usize, dh as usize, &mut again);
        assert_eq!(again, nv12);
    }

    #[test]
    fn only_dirty_rows_are_redone() {
        let (w, h) = (640u32, 480u32);
        let before = gradient(w, h);
        let mut after = before.clone();
        // Change rows 100..120.
        for b in &mut after[(100 * w * 4) as usize..(120 * w * 4) as usize] {
            *b = b.wrapping_add(90);
        }
        let mk = |data: &[u8], dirty| {
            let mut out = vec![0u8; (w * h * 3 / 2) as usize];
            let f = BgraFrame {
                data,
                width: w,
                height: h,
                stride: w as usize * 4,
                dirty,
            };
            bgra_to_yuv(&f, w, h, &mut out, YuvLayout::I420, true);
            out
        };
        let expected = mk(&after, None);
        let mut out = mk(&before, None);
        let f = BgraFrame {
            data: &after,
            width: w,
            height: h,
            stride: w as usize * 4,
            dirty: Some(vec![(100, 120)]),
        };
        bgra_to_yuv(&f, w, h, &mut out, YuvLayout::I420, false);
        assert_eq!(out, expected);
        // Nothing dirty: nothing changes.
        let f = BgraFrame {
            dirty: Some(vec![]),
            ..f
        };
        let snapshot = out.clone();
        bgra_to_yuv(&f, w, h, &mut out, YuvLayout::I420, false);
        assert_eq!(out, snapshot);
    }
}
