//! Drawing the mouse pointer into captured frames. Desktop Duplication hands
//! the pointer over separately from the picture, in one of three formats.

/// Pointer image formats, as Desktop Duplication reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    /// 1 bit per pixel: an AND mask followed by an XOR mask (so `height` rows
    /// of data hold two masks of `height / 2` rows each).
    Monochrome,
    /// 32-bit BGRA with alpha.
    Color,
    /// 32-bit BGR; alpha 0 means "replace", 0xFF means "XOR with the screen".
    MaskedColor,
}

#[derive(Debug, Clone)]
pub struct Shape {
    pub kind: ShapeKind,
    pub width: u32,
    /// Rows of `data` (for monochrome, twice the visible height).
    pub height: u32,
    pub pitch: u32,
    pub data: Vec<u8>,
}

impl Shape {
    pub fn visible_height(&self) -> u32 {
        match self.kind {
            ShapeKind::Monochrome => self.height / 2,
            _ => self.height,
        }
    }
}

/// Draws `shape` with its top-left corner at (`x`, `y`) into a tightly packed
/// BGRA frame. Parts outside the frame are clipped.
pub fn draw(shape: &Shape, x: i32, y: i32, frame: &mut [u8], fw: u32, fh: u32) {
    let h = shape.visible_height();
    let pitch = shape.pitch as usize;
    for row in 0..h as i32 {
        let fy = y + row;
        if fy < 0 || fy >= fh as i32 {
            continue;
        }
        for col in 0..shape.width as i32 {
            let fx = x + col;
            if fx < 0 || fx >= fw as i32 {
                continue;
            }
            let d = (fy as usize * fw as usize + fx as usize) * 4;
            let Some(dst) = frame.get_mut(d..d + 3) else {
                continue;
            };
            let (r, c) = (row as usize, col as usize);
            match shape.kind {
                ShapeKind::Monochrome => {
                    let bit = 0x80u8 >> (c % 8);
                    let and = shape
                        .data
                        .get(r * pitch + c / 8)
                        .is_some_and(|b| b & bit != 0);
                    let xor = shape
                        .data
                        .get((r + h as usize) * pitch + c / 8)
                        .is_some_and(|b| b & bit != 0);
                    for v in dst.iter_mut() {
                        let masked = if and { *v } else { 0 };
                        *v = if xor { masked ^ 0xff } else { masked };
                    }
                }
                ShapeKind::Color => {
                    let s = r * pitch + c * 4;
                    let Some(src) = shape.data.get(s..s + 4) else {
                        continue;
                    };
                    let a = src[3] as u32;
                    for i in 0..3 {
                        dst[i] =
                            ((src[i] as u32 * a + dst[i] as u32 * (255 - a) + 127) / 255) as u8;
                    }
                }
                ShapeKind::MaskedColor => {
                    let s = r * pitch + c * 4;
                    let Some(src) = shape.data.get(s..s + 4) else {
                        continue;
                    };
                    if src[3] == 0 {
                        dst.copy_from_slice(&src[..3]);
                    } else {
                        for i in 0..3 {
                            dst[i] ^= src[i];
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, v: u8) -> Vec<u8> {
        vec![v; (w * h * 4) as usize]
    }
    fn px(f: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [f[i], f[i + 1], f[i + 2]]
    }

    #[test]
    fn color_cursor_blends_and_clips() {
        // 2x1: opaque red, fully transparent.
        let shape = Shape {
            kind: ShapeKind::Color,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![0, 0, 255, 255, 9, 9, 9, 0],
        };
        let mut f = frame(4, 2, 100);
        draw(&shape, 3, 1, &mut f, 4, 2); // second pixel falls off the right edge
        assert_eq!(px(&f, 4, 3, 1), [0, 0, 255]);
        assert_eq!(px(&f, 4, 2, 1), [100, 100, 100]);
        draw(&shape, -1, 0, &mut f, 4, 2); // first pixel off the left edge
        assert_eq!(px(&f, 4, 0, 0), [100, 100, 100]);
    }

    #[test]
    fn monochrome_and_xor_masks() {
        // 8 pixels wide, 1 visible row. AND row: 0b1100_0000 (keep 0 and 1);
        // XOR row: 0b1010_0000 (invert 0 and 2).
        let shape = Shape {
            kind: ShapeKind::Monochrome,
            width: 8,
            height: 2,
            pitch: 1,
            data: vec![0b1100_0000, 0b1010_0000],
        };
        let mut f = frame(8, 1, 0x40);
        draw(&shape, 0, 0, &mut f, 8, 1);
        assert_eq!(px(&f, 8, 0, 0), [0xbf; 3]); // kept, inverted
        assert_eq!(px(&f, 8, 1, 0), [0x40; 3]); // kept (transparent)
        assert_eq!(px(&f, 8, 2, 0), [0xff; 3]); // cleared, inverted = white
        assert_eq!(px(&f, 8, 3, 0), [0x00; 3]); // cleared = black
    }

    #[test]
    fn masked_color_replaces_or_xors() {
        let shape = Shape {
            kind: ShapeKind::MaskedColor,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![1, 2, 3, 0, 0xff, 0xff, 0xff, 0xff],
        };
        let mut f = frame(2, 1, 0x10);
        draw(&shape, 0, 0, &mut f, 2, 1);
        assert_eq!(px(&f, 2, 0, 0), [1, 2, 3]);
        assert_eq!(px(&f, 2, 1, 0), [0xef; 3]);
    }
}
