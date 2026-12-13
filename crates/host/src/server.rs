//! Accepts one phone at a time and streams video to it.

use crate::capture;
use crate::convert::{bgra_to_i420, fit_size};
use crate::encoder::H264Encoder;
use crate::Args;
use androscreen_protocol::h264::split_parameter_sets;
use androscreen_protocol::{
    read_message, write_message, Hello, Message, StreamConfig, VideoPacket, PROTOCOL_VERSION,
};
use anyhow::{bail, Context, Result};
use std::io::{BufReader, BufWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Re-send the last picture at least this often, so the phone can tell a
/// still screen from a dead connection.
const IDLE_REFRESH: Duration = Duration::from_secs(1);

pub fn run(args: &Args) -> Result<()> {
    let listener = TcpListener::bind((args.bind, args.port))
        .with_context(|| format!("listening on {}:{}", args.bind, args.port))?;
    log::info!("waiting for the phone on {}:{}", args.bind, args.port);
    for conn in listener.incoming() {
        let stream = match conn {
            Ok(s) => s,
            Err(e) => {
                log::warn!("accept failed: {e}");
                continue;
            }
        };
        let peer = stream
            .peer_addr()
            .map(|a| a.to_string())
            .unwrap_or_default();
        log::info!("phone connected from {peer}");
        match serve(stream, args) {
            Ok(()) => log::info!("phone {peer} disconnected"),
            Err(e) => log::error!("session with {peer} ended: {e:#}"),
        }
        log::info!("waiting for the next connection");
    }
    Ok(())
}

/// Events from the reader thread to the streaming loop.
enum Incoming {
    Ping(u64),
    KeyframeRequest,
}

fn serve(stream: TcpStream, args: &Args) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let hello = match read_message(&mut reader)? {
        Some(Message::Hello(h)) => h,
        Some(other) => bail!("expected Hello, got {other:?}"),
        None => return Ok(()),
    };
    check_hello(&hello)?;
    log::info!(
        "device: {} ({}x{} @ {} dpi)",
        hello.device_name,
        hello.screen_width,
        hello.screen_height,
        hello.density_dpi
    );
    stream.set_read_timeout(None)?;

    let mut source = capture::open(args)?;
    let (width, height) = fit_size(
        source.size(),
        (hello.screen_width, hello.screen_height),
        args.max_size,
    );
    log::info!(
        "streaming {}x{} -> {width}x{height} at up to {} fps, {} kbit/s",
        source.size().0,
        source.size().1,
        args.fps,
        args.bitrate_kbps
    );

    let mut writer = BufWriter::new(stream.try_clone()?);
    write_message(
        &mut writer,
        &Message::StreamConfig(StreamConfig {
            protocol_version: PROTOCOL_VERSION,
            codec: "h264".into(),
            width,
            height,
        }),
    )?;
    writer.flush()?;

    let mut encoder = H264Encoder::new(width, height, args.fps, args.bitrate_kbps)?;
    let (tx, rx) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let reader_thread = {
        let closed = closed.clone();
        std::thread::spawn(move || {
            read_loop(reader, tx);
            closed.store(true, Ordering::SeqCst);
        })
    };

    let result = stream_loop(
        &mut *source,
        &mut encoder,
        &mut writer,
        &rx,
        &closed,
        args.fps,
    );
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = reader_thread.join();
    result
}

fn check_hello(h: &Hello) -> Result<()> {
    if h.protocol_version != PROTOCOL_VERSION {
        bail!(
            "phone app speaks protocol v{}, this host speaks v{}; update both to the same release",
            h.protocol_version,
            PROTOCOL_VERSION
        );
    }
    Ok(())
}

fn read_loop(mut reader: BufReader<TcpStream>, tx: mpsc::Sender<Incoming>) {
    loop {
        let msg = match read_message(&mut reader) {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(e) => {
                log::debug!("read error: {e}");
                return;
            }
        };
        let event = match msg {
            Message::Ping(t) => Incoming::Ping(t),
            Message::RequestKeyframe => Incoming::KeyframeRequest,
            Message::Touch(t) => {
                // Milestone 2 turns these into real Windows touch input.
                log::debug!(
                    "touch {:?} id={} ({:.3}, {:.3})",
                    t.action,
                    t.pointer_id,
                    t.x,
                    t.y
                );
                continue;
            }
            Message::Pong(_) => continue,
            other => {
                log::debug!("ignoring {other:?}");
                continue;
            }
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}

fn stream_loop(
    source: &mut dyn capture::FrameSource,
    encoder: &mut H264Encoder,
    writer: &mut BufWriter<TcpStream>,
    rx: &mpsc::Receiver<Incoming>,
    closed: &AtomicBool,
    fps: u32,
) -> Result<()> {
    let (w, h) = encoder.size();
    let mut i420 = vec![0u8; (w * h * 3 / 2) as usize];
    let interval = Duration::from_secs(1) / fps;
    let start = Instant::now();
    let mut have_picture = false;
    let mut last_sent = Instant::now();
    let mut sent_frames: u64 = 0;
    let mut sent_bytes: u64 = 0;
    let mut last_stats = Instant::now();

    while !closed.load(Ordering::SeqCst) {
        let tick = Instant::now();

        for ev in rx.try_iter() {
            match ev {
                Incoming::Ping(t) => write_message(writer, &Message::Pong(t))?,
                Incoming::KeyframeRequest => encoder.force_keyframe(),
            }
        }

        let fresh = match source.next_frame(interval)? {
            Some(frame) => {
                bgra_to_i420(&frame, w, h, &mut i420);
                have_picture = true;
                true
            }
            None => false,
        };

        if have_picture && (fresh || last_sent.elapsed() >= IDLE_REFRESH) {
            let au = encoder.encode(&i420)?;
            if !au.is_empty() {
                let pts_us = start.elapsed().as_micros() as u64;
                let (params, frame, idr) = split_parameter_sets(&au);
                if !params.is_empty() {
                    write_message(
                        writer,
                        &Message::Video(VideoPacket {
                            flags: VideoPacket::FLAG_CONFIG,
                            pts_us,
                            data: params,
                        }),
                    )?;
                }
                sent_bytes += frame.len() as u64;
                let flags = if idr { VideoPacket::FLAG_KEYFRAME } else { 0 };
                write_message(
                    writer,
                    &Message::Video(VideoPacket {
                        flags,
                        pts_us,
                        data: frame,
                    }),
                )?;
                writer.flush()?;
                sent_frames += 1;
                last_sent = Instant::now();
            }
        }

        if last_stats.elapsed() >= Duration::from_secs(5) {
            let secs = last_stats.elapsed().as_secs_f64();
            log::info!(
                "{:.1} fps, {:.0} kbit/s",
                sent_frames as f64 / secs,
                sent_bytes as f64 * 8.0 / 1000.0 / secs
            );
            sent_frames = 0;
            sent_bytes = 0;
            last_stats = Instant::now();
        }

        if let Some(rest) = interval.checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    Ok(())
}
