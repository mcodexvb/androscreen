//! The lock-screen helper: started by the unlock service as SYSTEM on the
//! console session's secure desktop. Sends the lock screen to stdout and
//! types what arrives on stdin. Quits once the PC is unlocked.

use super::*;
use crate::convert::{bgra_to_yuv, fit_size};
use crate::encoder::{EncoderKind, H264Encoder};
use crate::input::{self, InputEvent};
use androscreen_protocol::Message;
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FPS: u32 = 15;
const KBPS: u32 = 3000;

/// `size` is the tablet's screen, "WxH".
pub fn run(size: &str) -> Result<()> {
    let (tw, th) = size
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .context("size must look like 2000x1200")?;
    crate::capture::on_secure_desktop();
    let mut source = crate::capture::open_primary()?;
    let mut src = source.size();
    let (mut w, mut h) = fit_size(src, (tw, th), 2560);
    let mut encoder = H264Encoder::new(EncoderKind::Auto, w, h, FPS, KBPS)?;
    let mut yuv = vec![0u8; (w * h * 3 / 2) as usize];
    let mut out = std::io::stdout().lock();
    write_frame(
        &mut out,
        CONFIG,
        &[w.to_be_bytes(), h.to_be_bytes()].concat(),
    )?;

    // Input from the tablet, typed on this (secure) desktop.
    let area: input::SharedRect = Arc::new(std::sync::Mutex::new(source.desktop_rect()));
    let inject = input::spawn(area.clone(), true);
    let done = Arc::new(AtomicBool::new(false));
    // Input only reaches the screen while the session is really locked: a
    // UAC prompt is a secure desktop too and must never be answered here.
    let console = unsafe { windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId() };
    let locked = Arc::new(AtomicBool::new(super::service::session_locked(console)));
    {
        let done = done.clone();
        let locked = locked.clone();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            while let Ok(Some((kind, p))) = read_frame(&mut stdin) {
                if kind != INPUT
                    || p.is_empty()
                    || !input_allowed(p[0])
                    || !locked.load(Ordering::SeqCst)
                {
                    continue;
                }
                let ev = match Message::parse(p[0], &p[1..]) {
                    Ok(Message::Touch(t)) => InputEvent::Touch(t),
                    Ok(Message::Mouse(m)) => InputEvent::Mouse(m),
                    Ok(Message::Text(t)) => InputEvent::Text(t),
                    Ok(Message::Key(k)) => InputEvent::Key(k),
                    Ok(Message::KeyCombo(c)) => InputEvent::Combo(c),
                    _ => continue,
                };
                if inject.send(ev).is_err() {
                    break;
                }
            }
            done.store(true, Ordering::SeqCst);
        });
    }

    let started = Instant::now();
    let interval = Duration::from_secs(1) / FPS;
    let mut last_sent = Instant::now() - Duration::from_secs(10);
    let mut have = false;
    let mut last_check = Instant::now();
    while !done.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(600) {
        // Unlocked: back to the normal desktop, nothing left to do here.
        if last_check.elapsed() > Duration::from_millis(250) {
            last_check = Instant::now();
            let still = super::service::session_locked(console);
            locked.store(still, Ordering::SeqCst);
            if !still || !crate::capture::input_desktop_is_secure() {
                break;
            }
        }
        let tick = Instant::now();
        if source.size() != src {
            src = source.size();
            let (nw, nh) = fit_size(src, (tw, th), 2560);
            if (nw, nh) != (w, h) {
                (w, h) = (nw, nh);
                encoder = H264Encoder::new(EncoderKind::Auto, w, h, FPS, KBPS)?;
                yuv = vec![0u8; (w * h * 3 / 2) as usize];
                write_frame(
                    &mut out,
                    CONFIG,
                    &[w.to_be_bytes(), h.to_be_bytes()].concat(),
                )?;
            }
            *area.lock().unwrap() = source.desktop_rect();
        }
        let fresh = match source.next_frame(interval)? {
            Some(frame) => {
                bgra_to_yuv(&frame, w, h, &mut yuv, encoder.layout(), true);
                have = true;
                true
            }
            None => false,
        };
        if have && (fresh || last_sent.elapsed() > Duration::from_secs(1)) {
            let au = encoder.encode(&yuv, encoder.layout())?;
            if !au.is_empty() {
                write_frame(&mut out, VIDEO, &au)?;
                last_sent = Instant::now();
            }
        }
        if let Some(rest) = interval.checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    Ok(())
}
