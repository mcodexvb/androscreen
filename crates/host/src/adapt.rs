//! Adaptive quality for slow or busy networks.
//!
//! The stream loop measures how long sending each frame blocks. When the
//! network can't keep up, writes start to block (the send buffer is kept
//! small so this happens before seconds of delay pile up). Once a second the
//! controller looks at the share of time spent blocked: if it is high it
//! lowers the bitrate quickly, and then the frame rate; when sending has been
//! easy for a few seconds it raises them again, frame rate first, up to the
//! user's settings. Lower bitrate keeps the picture live rather than sharp;
//! the screen-content encoder sharpens still areas again on its own.

use std::time::{Duration, Instant};

pub const MIN_KBPS: u32 = 300;
pub const MIN_FPS: u32 = 8;

pub struct Adapt {
    max_kbps: u32,
    max_fps: u32,
    kbps: u32,
    fps: u32,
    blocked: Duration,
    window: Instant,
    calm_secs: u32,
}

impl Adapt {
    pub fn new(max_kbps: u32, max_fps: u32) -> Self {
        Self {
            max_kbps: max_kbps.max(MIN_KBPS),
            max_fps: max_fps.max(MIN_FPS),
            kbps: max_kbps.max(MIN_KBPS),
            fps: max_fps.max(MIN_FPS),
            blocked: Duration::ZERO,
            window: Instant::now(),
            calm_secs: 0,
        }
    }

    pub fn kbps(&self) -> u32 {
        self.kbps
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// Time a send (write and flush) of video spent blocked.
    pub fn sent(&mut self, took: Duration) {
        self.blocked += took;
    }

    /// Call every loop. Returns the new (kbps, fps) when they change.
    pub fn tick(&mut self, now: Instant) -> Option<(u32, u32)> {
        let elapsed = now.saturating_duration_since(self.window);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let busy = self.blocked.as_secs_f64() / elapsed.as_secs_f64();
        self.blocked = Duration::ZERO;
        self.window = now;
        self.decide(busy)
    }

    /// `busy` is the share of the last second spent blocked on sending.
    fn decide(&mut self, busy: f64) -> Option<(u32, u32)> {
        let before = (self.kbps, self.fps);
        if busy > 0.3 {
            // Badly behind: cut hard, and the frame rate too once the bitrate is low.
            self.calm_secs = 0;
            if self.kbps > MIN_KBPS * 2 {
                self.kbps = (self.kbps * 6 / 10).max(MIN_KBPS);
            } else {
                self.kbps = MIN_KBPS;
                self.fps = (self.fps * 7 / 10).max(MIN_FPS);
            }
        } else if busy > 0.1 {
            self.calm_secs = 0;
            self.kbps = (self.kbps * 85 / 100).max(MIN_KBPS);
        } else if busy < 0.03 {
            self.calm_secs += 1;
            if self.calm_secs >= 3 {
                // Recover in small steps, one every two seconds.
                self.calm_secs = 1;
                if self.fps < self.max_fps {
                    self.fps = (self.fps + 4).min(self.max_fps);
                } else {
                    self.kbps = (self.kbps * 12 / 10 + 50).min(self.max_kbps);
                }
            }
        }
        let after = (self.kbps, self.fps);
        (after != before).then_some(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_off_then_recovers() {
        let mut a = Adapt::new(8000, 30);
        assert_eq!(a.decide(0.5), Some((4800, 30)));
        assert_eq!(a.decide(0.5), Some((2880, 30)));
        while a.kbps() > MIN_KBPS {
            a.decide(0.5);
        }
        // Once the bitrate is at its floor, the frame rate goes down too.
        assert_eq!(a.fps(), 21);
        assert_eq!(a.decide(0.5), Some((MIN_KBPS, 14)));
        // A little busy: a small cut, never below the floor.
        assert_eq!(a.decide(0.2), None);
        // Calm for a while: frame rate comes back first, then bitrate.
        let mut steps = 0;
        while a.fps() < 30 || a.kbps() < 8000 {
            a.decide(0.0);
            steps += 1;
            assert!(steps < 200);
        }
        assert_eq!((a.kbps(), a.fps()), (8000, 30));
    }

    #[test]
    fn steady_when_fine() {
        let mut a = Adapt::new(8000, 30);
        for _ in 0..10 {
            assert_eq!(a.decide(0.05), None);
        }
    }
}
