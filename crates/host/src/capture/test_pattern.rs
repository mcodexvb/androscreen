//! A synthetic source: colour bars with a moving box, so the whole pipeline
//! can be tested without a real screen (and on Linux).

use super::FrameSource;
use crate::convert::BgraFrame;
use anyhow::Result;
use std::time::{Duration, Instant};

pub struct TestPattern {
    width: u32,
    height: u32,
    buf: Vec<u8>,
    start: Instant,
    frame_interval: Duration,
    last: Option<Instant>,
}

impl TestPattern {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            width,
            height,
            buf: vec![0; (width * height * 4) as usize],
            start: Instant::now(),
            frame_interval: Duration::from_secs(1) / fps.max(1),
            last: None,
        }
    }

    fn draw(&mut self) {
        const BARS: [[u8; 4]; 7] = [
            [255, 255, 255, 255],
            [0, 255, 255, 255],
            [255, 255, 0, 255],
            [0, 255, 0, 255],
            [255, 0, 255, 255],
            [0, 0, 255, 255],
            [255, 0, 0, 255],
        ];
        let (w, h) = (self.width as usize, self.height as usize);
        let t = self.start.elapsed().as_secs_f32();
        let box_size = h / 5;
        let bx = (((t * 0.5).sin() * 0.5 + 0.5) * (w - box_size) as f32) as usize;
        let by = (((t * 0.7).cos() * 0.5 + 0.5) * (h - box_size) as f32) as usize;
        for y in 0..h {
            for x in 0..w {
                let px = if (bx..bx + box_size).contains(&x) && (by..by + box_size).contains(&y) {
                    [0, 0, 0, 255]
                } else {
                    BARS[x * BARS.len() / w]
                };
                let i = (y * w + x) * 4;
                self.buf[i..i + 4].copy_from_slice(&px);
            }
        }
    }
}

impl FrameSource for TestPattern {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<BgraFrame<'_>>> {
        if let Some(last) = self.last {
            let due = last + self.frame_interval;
            let now = Instant::now();
            if due > now {
                if due - now > timeout {
                    std::thread::sleep(timeout);
                    return Ok(None);
                }
                std::thread::sleep(due - now);
            }
        }
        self.last = Some(Instant::now());
        self.draw();
        Ok(Some(BgraFrame {
            data: &self.buf,
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            dirty: None,
        }))
    }
}
