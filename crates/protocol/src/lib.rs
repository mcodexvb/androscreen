//! AndroScreen wire protocol.
//!
//! Every message on the TCP connection is framed as:
//!
//! ```text
//! +---------+----------------+-------------------+
//! | type u8 | length u32 BE  | payload (length)  |
//! +---------+----------------+-------------------+
//! ```
//!
//! All multi-byte integers and floats are big-endian. The Android client
//! (`android/.../Protocol.kt`) mirrors this file; keep the two in sync and bump
//! [`PROTOCOL_VERSION`] on any incompatible change.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub mod h264;
pub mod pairing;

/// Bumped on any incompatible change to the framing or message layout.
pub const PROTOCOL_VERSION: u32 = 3;

/// Default TCP port. With USB, `adb reverse tcp:27183 tcp:27183` makes the
/// phone's `127.0.0.1:27183` reach the PC.
pub const DEFAULT_PORT: u16 = 27183;

/// UDP port the PC listens on for LAN discovery broadcasts.
pub const DISCOVERY_PORT: u16 = 27184;
/// Payload of a discovery broadcast from the phone.
pub const DISCOVERY_MAGIC: &[u8] = b"ANDROSCREEN_DISCOVER_V1";

/// The PC's answer to a discovery broadcast (JSON over UDP).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryReply {
    pub protocol_version: u32,
    /// Computer name, for the phone's list.
    pub name: String,
    /// TCP port to connect to.
    pub port: u16,
    /// Hex SHA-256 of the PC's TLS certificate; lets the phone mark PCs it
    /// has already paired with.
    pub fingerprint: String,
}

/// Upper bound for a single message payload, to reject garbage early.
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;

pub mod msg_type {
    /// Client -> host, JSON [`super::Hello`].
    pub const HELLO: u8 = 0x01;
    /// Host -> client, JSON [`super::StreamConfig`].
    pub const STREAM_CONFIG: u8 = 0x02;
    /// Host -> client, [`super::VideoPacket`].
    pub const VIDEO: u8 = 0x10;
    /// Client -> host, [`super::TouchEvent`].
    pub const TOUCH: u8 = 0x20;
    /// Either direction, u64 timestamp in microseconds, echoed back as PONG.
    pub const PING: u8 = 0x30;
    pub const PONG: u8 = 0x31;
    /// Client -> host, empty: ask the encoder for a new keyframe (e.g. after a
    /// decoder reset).
    pub const REQUEST_KEYFRAME: u8 = 0x40;

    // Pairing (see `pairing.rs`). All run inside TLS, before STREAM_CONFIG.
    /// Host -> client, 32 bytes: SHA-256 commitment to the host's nonce.
    pub const PAIR_COMMIT: u8 = 0x50;
    /// Client -> host, 32 bytes: the client's nonce.
    pub const PAIR_NONCE: u8 = 0x51;
    /// Host -> client, 32 bytes: the host's nonce (must match the commitment).
    pub const PAIR_REVEAL: u8 = 0x52;
    /// Client -> host, 1 byte: 1 if the user confirmed the code on the phone.
    pub const PAIR_CONFIRM: u8 = 0x53;
    /// Host -> client, JSON [`super::PairResult`].
    pub const PAIR_RESULT: u8 = 0x54;
}

/// First message from the phone: who it is and what it can show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    /// Human-readable device name, e.g. "Pixel 8".
    pub device_name: String,
    /// Physical screen size in pixels, in the orientation the app is showing.
    pub screen_width: u32,
    pub screen_height: u32,
    /// Screen density in dpi, used later to pick a sensible scale for extend mode.
    pub density_dpi: u32,
    /// Hex access token from an earlier pairing with this PC, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The phone doesn't recognise this PC's certificate and wants to pair,
    /// even if it sent a token.
    #[serde(default)]
    pub pair: bool,
}

/// Outcome of pairing, sent by the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairResult {
    pub accepted: bool,
    /// Hex access token the phone presents on later connections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// PC name, for the phone's list of paired PCs.
    pub host_name: String,
}

/// Host's answer to [`Hello`]: the size of the video that will follow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamConfig {
    pub protocol_version: u32,
    /// Always "h264" for now.
    pub codec: String,
    pub width: u32,
    pub height: u32,
}

/// One encoded access unit (Annex-B, with start codes).
#[derive(Debug, Clone, PartialEq)]
pub struct VideoPacket {
    pub flags: u8,
    /// Presentation timestamp in microseconds since the stream started.
    pub pts_us: u64,
    pub data: Vec<u8>,
}

impl VideoPacket {
    /// Packet holds only codec configuration (SPS/PPS), to be fed to the
    /// decoder with `BUFFER_FLAG_CODEC_CONFIG`.
    pub const FLAG_CONFIG: u8 = 0b01;
    /// Packet is a keyframe (IDR).
    pub const FLAG_KEYFRAME: u8 = 0b10;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 + self.data.len());
        out.push(self.flags);
        out.extend_from_slice(&self.pts_us.to_be_bytes());
        out.extend_from_slice(&self.data);
        out
    }

    pub fn decode(payload: &[u8]) -> io::Result<Self> {
        if payload.len() < 9 {
            return Err(invalid("video packet too short"));
        }
        Ok(Self {
            flags: payload[0],
            pts_us: u64::from_be_bytes(payload[1..9].try_into().unwrap()),
            data: payload[9..].to_vec(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TouchAction {
    Down = 0,
    Move = 1,
    Up = 2,
    /// The gesture was cancelled (e.g. the app lost focus): release everything.
    Cancel = 3,
    /// Pen only: hovering above the screen without touching it.
    HoverMove = 4,
    /// Pen only: moved out of hover range.
    HoverExit = 5,
}

impl TryFrom<u8> for TouchAction {
    type Error = io::Error;
    fn try_from(v: u8) -> io::Result<Self> {
        Ok(match v {
            0 => Self::Down,
            1 => Self::Move,
            2 => Self::Up,
            3 => Self::Cancel,
            4 => Self::HoverMove,
            5 => Self::HoverExit,
            _ => return Err(invalid("unknown touch action")),
        })
    }
}

/// What is touching the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Tool {
    Finger = 0,
    Pen = 1,
    /// The eraser end of a pen (or a pen with its eraser button held).
    Eraser = 2,
}

impl From<u8> for Tool {
    fn from(v: u8) -> Self {
        match v {
            1 => Self::Pen,
            2 => Self::Eraser,
            // Unknown tools (mouse, palm...) are treated as a finger.
            _ => Self::Finger,
        }
    }
}

/// One pointer's state change. Coordinates are normalized to 0.0..=1.0 over
/// the video frame, so the host can map them onto any monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchEvent {
    pub action: TouchAction,
    pub pointer_id: u8,
    pub tool: Tool,
    /// Bit flags, see [`TouchEvent::BUTTON_BARREL`].
    pub buttons: u8,
    pub x: f32,
    pub y: f32,
    /// 0.0..=1.0; fingers usually report 1.0 or a rough estimate.
    pub pressure: f32,
}

impl TouchEvent {
    pub const SIZE: usize = 16;
    /// The pen's side (barrel) button is held.
    pub const BUTTON_BARREL: u8 = 0b01;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::SIZE);
        out.push(self.action as u8);
        out.push(self.pointer_id);
        out.push(self.tool as u8);
        out.push(self.buttons);
        out.extend_from_slice(&self.x.to_be_bytes());
        out.extend_from_slice(&self.y.to_be_bytes());
        out.extend_from_slice(&self.pressure.to_be_bytes());
        out
    }

    pub fn decode(p: &[u8]) -> io::Result<Self> {
        if p.len() != Self::SIZE {
            return Err(invalid("touch event has wrong size"));
        }
        let f = |i: usize| f32::from_be_bytes(p[i..i + 4].try_into().unwrap());
        Ok(Self {
            action: TouchAction::try_from(p[0])?,
            pointer_id: p[1],
            tool: Tool::from(p[2]),
            buttons: p[3],
            x: f(4),
            y: f(8),
            pressure: f(12),
        })
    }
}

/// A decoded message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Hello(Hello),
    StreamConfig(StreamConfig),
    Video(VideoPacket),
    Touch(TouchEvent),
    Ping(u64),
    Pong(u64),
    RequestKeyframe,
    PairCommit([u8; 32]),
    PairNonce([u8; 32]),
    PairReveal([u8; 32]),
    PairConfirm(bool),
    PairResult(PairResult),
    /// A message type this build does not know; skipped for forward compatibility.
    Unknown(u8),
}

impl Message {
    pub fn type_and_payload(&self) -> io::Result<(u8, Vec<u8>)> {
        use msg_type::*;
        Ok(match self {
            Message::Hello(h) => (HELLO, serde_json::to_vec(h).map_err(io::Error::other)?),
            Message::StreamConfig(c) => (
                STREAM_CONFIG,
                serde_json::to_vec(c).map_err(io::Error::other)?,
            ),
            Message::Video(v) => (VIDEO, v.encode()),
            Message::Touch(t) => (TOUCH, t.encode()),
            Message::Ping(t) => (PING, t.to_be_bytes().to_vec()),
            Message::Pong(t) => (PONG, t.to_be_bytes().to_vec()),
            Message::RequestKeyframe => (REQUEST_KEYFRAME, Vec::new()),
            Message::PairCommit(b) => (PAIR_COMMIT, b.to_vec()),
            Message::PairNonce(b) => (PAIR_NONCE, b.to_vec()),
            Message::PairReveal(b) => (PAIR_REVEAL, b.to_vec()),
            Message::PairConfirm(ok) => (PAIR_CONFIRM, vec![*ok as u8]),
            Message::PairResult(r) => (
                PAIR_RESULT,
                serde_json::to_vec(r).map_err(io::Error::other)?,
            ),
            Message::Unknown(t) => return Err(invalid(&format!("cannot send unknown type {t}"))),
        })
    }

    pub fn parse(ty: u8, payload: &[u8]) -> io::Result<Self> {
        use msg_type::*;
        let u64_payload = |p: &[u8]| -> io::Result<u64> {
            Ok(u64::from_be_bytes(
                p.try_into()
                    .map_err(|_| invalid("expected 8-byte payload"))?,
            ))
        };
        Ok(match ty {
            HELLO => Message::Hello(serde_json::from_slice(payload).map_err(json_err)?),
            STREAM_CONFIG => {
                Message::StreamConfig(serde_json::from_slice(payload).map_err(json_err)?)
            }
            VIDEO => Message::Video(VideoPacket::decode(payload)?),
            TOUCH => Message::Touch(TouchEvent::decode(payload)?),
            PING => Message::Ping(u64_payload(payload)?),
            PONG => Message::Pong(u64_payload(payload)?),
            REQUEST_KEYFRAME => Message::RequestKeyframe,
            PAIR_COMMIT => Message::PairCommit(bytes32(payload)?),
            PAIR_NONCE => Message::PairNonce(bytes32(payload)?),
            PAIR_REVEAL => Message::PairReveal(bytes32(payload)?),
            PAIR_CONFIRM => Message::PairConfirm(payload.first().copied().unwrap_or(0) == 1),
            PAIR_RESULT => Message::PairResult(serde_json::from_slice(payload).map_err(json_err)?),
            other => Message::Unknown(other),
        })
    }
}

/// Write one framed message.
pub fn write_message<W: Write>(w: &mut W, msg: &Message) -> io::Result<()> {
    let (ty, payload) = msg.type_and_payload()?;
    write_raw(w, ty, &payload)
}

/// Write one framed message from a type and an already-encoded payload.
pub fn write_raw<W: Write>(w: &mut W, ty: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(invalid("payload too large"));
    }
    let mut header = [0u8; 5];
    header[0] = ty;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&header)?;
    w.write_all(payload)
}

/// Read one framed message. Returns `Ok(None)` on a clean end of stream.
pub fn read_message<R: Read>(r: &mut R) -> io::Result<Option<Message>> {
    let mut header = [0u8; 5];
    match r.read_exact(&mut header[..1]) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    r.read_exact(&mut header[1..])?;
    let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(invalid("payload too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Message::parse(header[0], &payload).map(Some)
}

fn bytes32(p: &[u8]) -> io::Result<[u8; 32]> {
    p.try_into()
        .map_err(|_| invalid("expected 32-byte payload"))
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn json_err(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(msg: Message) {
        let mut buf = Vec::new();
        write_message(&mut buf, &msg).unwrap();
        let mut cur = io::Cursor::new(buf);
        assert_eq!(read_message(&mut cur).unwrap(), Some(msg));
        assert_eq!(read_message(&mut cur).unwrap(), None);
    }

    #[test]
    fn all_messages_roundtrip() {
        roundtrip(Message::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: "Pixel".into(),
            screen_width: 1080,
            screen_height: 2400,
            density_dpi: 420,
            token: Some("ab".into()),
            pair: true,
        }));
        roundtrip(Message::PairCommit([1; 32]));
        roundtrip(Message::PairNonce([2; 32]));
        roundtrip(Message::PairReveal([3; 32]));
        roundtrip(Message::PairConfirm(true));
        roundtrip(Message::PairResult(PairResult {
            accepted: true,
            token: Some("cd".into()),
            host_name: "PC".into(),
        }));
        roundtrip(Message::StreamConfig(StreamConfig {
            protocol_version: PROTOCOL_VERSION,
            codec: "h264".into(),
            width: 1920,
            height: 1080,
        }));
        roundtrip(Message::Video(VideoPacket {
            flags: VideoPacket::FLAG_KEYFRAME,
            pts_us: 123_456,
            data: vec![0, 0, 0, 1, 0x65, 1, 2, 3],
        }));
        roundtrip(Message::Touch(TouchEvent {
            action: TouchAction::Move,
            pointer_id: 3,
            tool: Tool::Pen,
            buttons: TouchEvent::BUTTON_BARREL,
            x: 0.25,
            y: 0.75,
            pressure: 0.5,
        }));
        roundtrip(Message::Ping(42));
        roundtrip(Message::Pong(42));
        roundtrip(Message::RequestKeyframe);
    }

    #[test]
    fn touch_wire_layout_is_stable() {
        // Pinned so the Kotlin side can be checked against the same bytes.
        let ev = TouchEvent {
            action: TouchAction::Down,
            pointer_id: 1,
            tool: Tool::Pen,
            buttons: TouchEvent::BUTTON_BARREL,
            x: 0.5,
            y: 1.0,
            pressure: 1.0,
        };
        assert_eq!(
            ev.encode(),
            vec![0, 1, 1, 1, 0x3f, 0, 0, 0, 0x3f, 0x80, 0, 0, 0x3f, 0x80, 0, 0]
        );
    }

    #[test]
    fn unknown_type_is_skipped_not_fatal() {
        let mut buf = Vec::new();
        write_raw(&mut buf, 0x99, &[1, 2, 3]).unwrap();
        write_message(&mut buf, &Message::Ping(7)).unwrap();
        let mut cur = io::Cursor::new(buf);
        assert_eq!(
            read_message(&mut cur).unwrap(),
            Some(Message::Unknown(0x99))
        );
        assert_eq!(read_message(&mut cur).unwrap(), Some(Message::Ping(7)));
    }

    #[test]
    fn oversized_length_is_rejected() {
        let mut buf = vec![msg_type::VIDEO];
        buf.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(read_message(&mut io::Cursor::new(buf)).is_err());
    }
}
