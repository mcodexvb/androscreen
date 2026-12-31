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
pub const PROTOCOL_VERSION: u32 = 4;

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
    /// Host -> client, 32 bytes: prove you hold the device key registered at
    /// pairing (see `pairing::device_auth_message`).
    pub const AUTH_CHALLENGE: u8 = 0x55;
    /// Client -> host: ECDSA P-256 SHA-256 signature (DER) over that message.
    pub const AUTH_PROOF: u8 = 0x56;

    /// Client -> host, 1 byte: 1 = the phone can't show video right now
    /// (minimized), so stop sending it; 0 = resume.
    pub const VIDEO_PAUSE: u8 = 0x41;
    /// Client -> host, width u32 BE, height u32 BE: the tablet turned (portrait
    /// or landscape); its screen is now this size.
    pub const SCREEN_SIZE: u8 = 0x42;
    /// Client -> host, [`super::MouseEvent`].
    pub const MOUSE: u8 = 0x21;
    /// Client -> host, UTF-8 text typed on the phone's keyboard.
    pub const TEXT: u8 = 0x22;
    /// Client -> host, 1 byte [`super::Key`]: press and release a special key.
    pub const KEY: u8 = 0x23;
    /// Client -> host, 3 bytes [`super::KeyCombo`].
    pub const KEY_COMBO: u8 = 0x24;
    /// Both ways, UTF-8 text: the other side's clipboard changed.
    pub const CLIPBOARD: u8 = 0x70;
    /// Client -> host, empty: save a screenshot of the shared screen on the PC.
    pub const SCREENSHOT: u8 = 0x71;
    /// Host -> client, UTF-8: something to tell the user (e.g. where a file went).
    pub const NOTICE: u8 = 0x72;
    /// Both ways, JSON [`super::FileOffer`]: a file transfer starts.
    pub const FILE_OFFER: u8 = 0x73;
    /// Both ways: id u32 BE, then a piece of the file (up to
    /// [`super::FILE_CHUNK`] bytes, [`super::FILE_LINK_CHUNK`] on a file link).
    pub const FILE_DATA: u8 = 0x74;
    /// Both ways: id u32 BE, then 1 byte: 1 = complete, 0 = cancelled.
    pub const FILE_END: u8 = 0x75;
    /// Host -> client, JSON [`super::FilesReady`]: the answer to a
    /// [`super::Hello`] with `purpose` "files"; the connection now carries
    /// only files.
    pub const FILES_READY: u8 = 0x76;
    /// Both ways, on a file link: id u32 BE, status u8
    /// ([`super::FileStatus`]), then a UTF-8 reason. The receiver saved the
    /// file, or won't take (the rest of) it.
    pub const FILE_ACK: u8 = 0x7B;
    /// Host -> client, empty: files are waiting on the PC, please open a
    /// file link (only sent if [`super::Hello::file_link`] is set).
    pub const OPEN_FILE_LINK: u8 = 0x7C;
    /// Host -> client, JSON [`super::Displays`]: the PC's monitors, in mirror mode.
    pub const DISPLAYS: u8 = 0x77;
    /// Client -> host, 1 byte: mirror this monitor instead (index into DISPLAYS).
    pub const SELECT_DISPLAY: u8 = 0x78;
    /// Client -> host, [`super::InkEvent`]: ink drawn over the PC's screen.
    pub const INK: u8 = 0x79;
    /// Host -> client, JSON [`super::AppContext`]: the app in front on the PC changed.
    pub const APP_CONTEXT: u8 = 0x7A;
    /// Client -> host, JSON [`super::CaptureState`]: the phone's camera stream started or stopped.
    pub const CAMERA_STATE: u8 = 0x80;
    /// Client -> host, [`super::VideoPacket`]: H.264 from the phone's camera.
    pub const CAMERA_VIDEO: u8 = 0x82;
    /// Client -> host, JSON [`super::CaptureState`]: the phone's microphone started or stopped.
    pub const MIC_STATE: u8 = 0x83;
    /// Client -> host: pts u64 BE (µs), then 16-bit little-endian PCM.
    pub const MIC_AUDIO: u8 = 0x85;
    /// Client -> host, JSON [`super::CaptureState`]: play the PC's sound on the tablet, or stop.
    pub const PC_AUDIO_STATE: u8 = 0x86;
    /// Host -> client, JSON [`super::AudioConfig`]: the PC's sound starts in this format.
    pub const PC_AUDIO_CONFIG: u8 = 0x87;
    /// Host -> client: pts u64 BE (µs), then one raw AAC frame.
    pub const PC_AUDIO: u8 = 0x88;
    /// Client -> host, 1 byte: 1 = blank the PC's own monitors (privacy mode), 0 = show them.
    pub const PRIVACY: u8 = 0x89;
    /// Host -> client, JSON [`super::WakeInfo`]: how to wake this PC later.
    pub const WAKE_INFO: u8 = 0x8A;
    /// Host -> client, 1 byte: bit 0 = the PC is locked (Win+L), bit 1 =
    /// it can be unlocked from the tablet (the unlock service is set up).
    pub const PC_LOCKED: u8 = 0x90;
    /// Client -> host, empty: the user tapped "Unlock" on the tablet.
    pub const UNLOCK_REQUEST: u8 = 0x91;
    /// Host -> client, 32 bytes from the PC's unlock service: sign
    /// `pairing::unlock_message` with the device key.
    pub const UNLOCK_CHALLENGE: u8 = 0x92;
    /// Client -> host: ECDSA P-256 SHA-256 signature (DER) over that message.
    pub const UNLOCK_PROOF: u8 = 0x93;
    /// Host -> client, UTF-8 reason, sent just before the host ends the session.
    pub const ERROR: u8 = 0x60;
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
    /// The phone's data-use cap for video in kbit/s; the host uses the lower
    /// of this and its own setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bitrate_kbps: Option<u32>,
    /// The phone's frame-rate cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<u32>,
    /// Hex X.509 SubjectPublicKeyInfo of the phone's device key (ECDSA
    /// P-256, kept in the phone's secure hardware). Sent when pairing; the
    /// PC then asks for a signature on every later connection, so a copied
    /// token is useless without the phone itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_key: Option<String>,
    /// What this connection is for: nothing (the screen) or
    /// [`PURPOSE_FILES`]. Only paired phones can open a file link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// The phone opens a file link when it gets OPEN_FILE_LINK.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub file_link: bool,
}

/// [`Hello::purpose`] of a file link: a second connection next to (or
/// without) the screen that carries only files, so they go as fast as the
/// network allows without disturbing the picture.
pub const PURPOSE_FILES: &str = "files";

/// The host's answer to a file link's [`Hello`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilesReady {
    /// PC name.
    pub host_name: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseKind {
    /// Move to `x`, `y` (0.0..=1.0 over the video frame).
    MoveAbsolute = 0,
    /// Move by `x`, `y` pixels of the PC's screen (trackpad mode).
    MoveRelative = 1,
    ButtonDown = 2,
    ButtonUp = 3,
    /// Vertical wheel, `amount` in notches; positive scrolls up.
    Wheel = 4,
    /// Horizontal wheel, `amount` in notches; positive scrolls right.
    HWheel = 5,
}

impl TryFrom<u8> for MouseKind {
    type Error = io::Error;
    fn try_from(v: u8) -> io::Result<Self> {
        Ok(match v {
            0 => Self::MoveAbsolute,
            1 => Self::MoveRelative,
            2 => Self::ButtonDown,
            3 => Self::ButtonUp,
            4 => Self::Wheel,
            5 => Self::HWheel,
            _ => return Err(invalid("unknown mouse event")),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
}

impl MouseButton {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Middle),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InkKind {
    /// A new stroke starts at `x`, `y` with `color` and `width`.
    Begin = 0,
    /// The current stroke continues to `x`, `y`.
    Point = 1,
    End = 2,
    /// Remove the last stroke.
    Undo = 3,
    /// Remove all ink.
    Clear = 4,
}

impl TryFrom<u8> for InkKind {
    type Error = io::Error;
    fn try_from(v: u8) -> io::Result<Self> {
        Ok(match v {
            0 => Self::Begin,
            1 => Self::Point,
            2 => Self::End,
            3 => Self::Undo,
            4 => Self::Clear,
            _ => return Err(invalid("unknown ink event")),
        })
    }
}

/// Ink drawn on the phone and shown over the PC's screen (presentations).
/// Layout: kind u8, color RGBA 4 bytes, 3 reserved, width f32 (a fraction of
/// the video's width), x f32, y f32 (0.0..=1.0 over the video frame).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InkEvent {
    pub kind: InkKind,
    pub color: [u8; 4],
    pub width: f32,
    pub x: f32,
    pub y: f32,
}

impl InkEvent {
    pub const SIZE: usize = 20;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::SIZE);
        out.push(self.kind as u8);
        out.extend_from_slice(&self.color);
        out.extend_from_slice(&[0, 0, 0]);
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.x.to_be_bytes());
        out.extend_from_slice(&self.y.to_be_bytes());
        out
    }

    pub fn decode(p: &[u8]) -> io::Result<Self> {
        if p.len() != Self::SIZE {
            return Err(invalid("ink event has wrong size"));
        }
        let f = |i: usize| f32::from_be_bytes(p[i..i + 4].try_into().unwrap());
        Ok(Self {
            kind: InkKind::try_from(p[0])?,
            color: [p[1], p[2], p[3], p[4]],
            width: f(8),
            x: f(12),
            y: f(16),
        })
    }
}

/// Mouse input from the phone's mouse and trackpad modes.
/// Layout: kind u8, button u8 (0 if none), 2 reserved bytes, x f32, y f32,
/// amount f32.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub button: Option<MouseButton>,
    pub x: f32,
    pub y: f32,
    pub amount: f32,
}

impl MouseEvent {
    pub const SIZE: usize = 16;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::SIZE);
        out.push(self.kind as u8);
        out.push(self.button.map_or(0, |b| b as u8));
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&self.x.to_be_bytes());
        out.extend_from_slice(&self.y.to_be_bytes());
        out.extend_from_slice(&self.amount.to_be_bytes());
        out
    }

    pub fn decode(p: &[u8]) -> io::Result<Self> {
        if p.len() != Self::SIZE {
            return Err(invalid("mouse event has wrong size"));
        }
        let f = |i: usize| f32::from_be_bytes(p[i..i + 4].try_into().unwrap());
        Ok(Self {
            kind: MouseKind::try_from(p[0])?,
            button: MouseButton::from_u8(p[1]),
            x: f(4),
            y: f(8),
            amount: f(12),
        })
    }
}

/// Keys the phone's keyboard can't send as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Key {
    Backspace = 1,
    Enter = 2,
    Tab = 3,
    Escape = 4,
    Left = 5,
    Right = 6,
    Up = 7,
    Down = 8,
    Delete = 9,
    Home = 10,
    End = 11,
    PageUp = 12,
    PageDown = 13,
    F1 = 14,
    F2 = 15,
    F3 = 16,
    F4 = 17,
    F5 = 18,
    F6 = 19,
    F7 = 20,
    F8 = 21,
    F9 = 22,
    F10 = 23,
    F11 = 24,
    F12 = 25,
    Space = 26,
    /// Media keys: the PC's volume and its music/video player.
    VolumeUp = 27,
    VolumeDown = 28,
    VolumeMute = 29,
    PlayPause = 30,
    NextTrack = 31,
    PrevTrack = 32,
}

impl Key {
    pub fn from_u8(v: u8) -> Option<Self> {
        use Key::*;
        Some(match v {
            1 => Backspace,
            2 => Enter,
            3 => Tab,
            4 => Escape,
            5 => Left,
            6 => Right,
            7 => Up,
            8 => Down,
            9 => Delete,
            10 => Home,
            11 => End,
            12 => PageUp,
            13 => PageDown,
            14 => F1,
            15 => F2,
            16 => F3,
            17 => F4,
            18 => F5,
            19 => F6,
            20 => F7,
            21 => F8,
            22 => F9,
            23 => F10,
            24 => F11,
            25 => F12,
            26 => Space,
            27 => VolumeUp,
            28 => VolumeDown,
            29 => VolumeMute,
            30 => PlayPause,
            31 => NextTrack,
            32 => PrevTrack,
            _ => return None,
        })
    }
}

/// Modifier bits of [`KeyCombo::mods`].
pub mod mods {
    pub const CTRL: u8 = 1;
    pub const ALT: u8 = 2;
    pub const SHIFT: u8 = 4;
    pub const WIN: u8 = 8;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ComboAction {
    /// Press the modifiers and key, then release them all (a shortcut).
    Tap = 0,
    /// Press and keep holding (e.g. Alt while a three-finger swipe flips windows).
    Down = 1,
    /// Release what `Down` pressed.
    Up = 2,
}

/// The key of a combination: nothing (modifiers only), a named key, or a
/// letter/digit (uppercase ASCII).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComboKey {
    None,
    Named(Key),
    Char(u8),
}

/// A keyboard shortcut from the phone's quick menu and gestures.
/// Layout: action u8, mods u8, key u8 (0 = none, 1..=0x1f = [`Key`],
/// '0'..='9' and 'A'..='Z' = that key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCombo {
    pub action: ComboAction,
    pub mods: u8,
    pub key: ComboKey,
}

impl KeyCombo {
    pub fn encode(&self) -> Vec<u8> {
        let key = match self.key {
            ComboKey::None => 0,
            ComboKey::Named(k) => k as u8,
            ComboKey::Char(c) => c,
        };
        vec![self.action as u8, self.mods, key]
    }

    pub fn decode(p: &[u8]) -> io::Result<Self> {
        if p.len() != 3 {
            return Err(invalid("key combo has wrong size"));
        }
        let action = match p[0] {
            0 => ComboAction::Tap,
            1 => ComboAction::Down,
            2 => ComboAction::Up,
            _ => return Err(invalid("unknown key combo action")),
        };
        let key = match p[2] {
            0 => ComboKey::None,
            c @ (b'0'..=b'9' | b'A'..=b'Z') => ComboKey::Char(c),
            k => ComboKey::Named(Key::from_u8(k).ok_or_else(|| invalid("unknown key"))?),
        };
        Ok(Self {
            action,
            mods: p[1] & 0x0f,
            key,
        })
    }
}

/// Largest file chunk either side sends in one FILE_DATA message.
pub const FILE_CHUNK: usize = 128 * 1024;
/// The same on a file link, where no video waits behind a chunk.
pub const FILE_LINK_CHUNK: usize = 256 * 1024;

/// What became of a file, from the side that receives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FileStatus {
    /// Complete and on disk.
    Saved = 0,
    /// Refused or not written; the reason says why.
    Failed = 1,
    /// The receiving side's user cancelled it.
    Cancelled = 2,
}

/// The PC's monitors the phone can switch between.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Displays {
    pub names: Vec<String>,
    pub current: u32,
}

/// The app in front on the PC, so the phone can offer tools for it. Only the
/// program and its kind are sent, never window titles.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AppContext {
    /// Executable name, lowercase, e.g. "powerpnt.exe". Empty if unknown.
    pub exe: String,
    /// Friendly name, e.g. "PowerPoint".
    pub name: String,
    /// "presentation", "browser", "document", "spreadsheet", "drawing",
    /// "pdf", "media", "code", "files" or "other".
    pub kind: String,
    /// A full-screen slide show is running.
    #[serde(default)]
    pub slideshow: bool,
}

/// The PC's network card addresses, for Wake-on-LAN.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WakeInfo {
    /// "aa:bb:cc:dd:ee:ff", wired cards first.
    pub macs: Vec<String>,
    /// The cloud relay this PC waits on (https://…), if any: the tablet's
    /// last resort when it can't reach the PC otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub relay: String,
}

/// Format of the PC's sound sent to the tablet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioConfig {
    /// "aac" (AAC-LC, raw frames).
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    /// The AAC AudioSpecificConfig (codec-specific data for the decoder).
    pub asc: Vec<u8>,
}

/// The phone's camera or microphone stream started (`on`) or stopped; also
/// the tablet asking for the PC's sound.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CaptureState {
    pub on: bool,
    /// Camera: picture size and how far to turn it clockwise to stand upright.
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub rotation: u32,
    #[serde(default)]
    pub front: bool,
    /// Microphone: sample rate and channels.
    #[serde(default)]
    pub rate: u32,
    #[serde(default)]
    pub channels: u32,
    /// PC sound: mute the PC's own speakers while it plays on the tablet.
    #[serde(default)]
    pub mute_pc: bool,
}

/// Announces a file the sender is about to send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileOffer {
    pub id: u32,
    /// File name only, no directories.
    pub name: String,
    pub size: u64,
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
    /// Like `PairCommit`, and the PC asks for its pairing password
    /// (wire: `PAIR_COMMIT` with a 33rd byte, bit 0 set).
    PairCommitPassword([u8; 32]),
    /// The phone accepts and proves it knows the PC's password
    /// (wire: `PAIR_CONFIRM` = 1 followed by `pairing::password_proof`).
    PairConfirmPassword([u8; 32]),
    AuthChallenge([u8; 32]),
    AuthProof(Vec<u8>),
    PairResult(PairResult),
    VideoPause(bool),
    /// The tablet's screen size after it turned.
    ScreenSize(u32, u32),
    Mouse(MouseEvent),
    Text(String),
    Key(Key),
    KeyCombo(KeyCombo),
    Clipboard(String),
    Screenshot,
    Notice(String),
    FileOffer(FileOffer),
    FileData {
        id: u32,
        data: Vec<u8>,
    },
    FileEnd {
        id: u32,
        complete: bool,
    },
    FilesReady(FilesReady),
    FileAck {
        id: u32,
        status: FileStatus,
        reason: String,
    },
    OpenFileLink,
    Displays(Displays),
    SelectDisplay(u8),
    Ink(InkEvent),
    AppContext(AppContext),
    CameraState(CaptureState),
    CameraVideo(VideoPacket),
    MicState(CaptureState),
    MicAudio {
        pts_us: u64,
        pcm: Vec<u8>,
    },
    PcAudioState(CaptureState),
    PcAudioConfig(AudioConfig),
    PcAudio {
        pts_us: u64,
        data: Vec<u8>,
    },
    Privacy(bool),
    WakeInfo(WakeInfo),
    PcLocked {
        locked: bool,
        can_unlock: bool,
    },
    UnlockRequest,
    UnlockChallenge([u8; 32]),
    UnlockProof(Vec<u8>),
    Error(String),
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
            Message::PairCommitPassword(b) => (PAIR_COMMIT, [&b[..], &[1]].concat()),
            Message::PairConfirmPassword(proof) => (PAIR_CONFIRM, [&[1], &proof[..]].concat()),
            Message::AuthChallenge(c) => (AUTH_CHALLENGE, c.to_vec()),
            Message::AuthProof(sig) => (AUTH_PROOF, sig.clone()),
            Message::PairResult(r) => (
                PAIR_RESULT,
                serde_json::to_vec(r).map_err(io::Error::other)?,
            ),
            Message::VideoPause(p) => (VIDEO_PAUSE, vec![*p as u8]),
            Message::ScreenSize(w, h) => {
                let mut p = w.to_be_bytes().to_vec();
                p.extend_from_slice(&h.to_be_bytes());
                (SCREEN_SIZE, p)
            }
            Message::Mouse(m) => (MOUSE, m.encode()),
            Message::Text(t) => (TEXT, t.as_bytes().to_vec()),
            Message::Key(k) => (KEY, vec![*k as u8]),
            Message::KeyCombo(c) => (KEY_COMBO, c.encode()),
            Message::Clipboard(t) => (CLIPBOARD, t.as_bytes().to_vec()),
            Message::Displays(d) => (DISPLAYS, serde_json::to_vec(d).map_err(io::Error::other)?),
            Message::SelectDisplay(i) => (SELECT_DISPLAY, vec![*i]),
            Message::Ink(e) => (INK, e.encode()),
            Message::AppContext(c) => (
                APP_CONTEXT,
                serde_json::to_vec(c).map_err(io::Error::other)?,
            ),
            Message::CameraState(c) => (
                CAMERA_STATE,
                serde_json::to_vec(c).map_err(io::Error::other)?,
            ),
            Message::CameraVideo(v) => (CAMERA_VIDEO, v.encode()),
            Message::MicState(c) => (MIC_STATE, serde_json::to_vec(c).map_err(io::Error::other)?),
            Message::MicAudio { pts_us, pcm } => {
                let mut p = Vec::with_capacity(8 + pcm.len());
                p.extend_from_slice(&pts_us.to_be_bytes());
                p.extend_from_slice(pcm);
                (MIC_AUDIO, p)
            }
            Message::PcAudioState(c) => (
                PC_AUDIO_STATE,
                serde_json::to_vec(c).map_err(io::Error::other)?,
            ),
            Message::PcAudioConfig(c) => (
                PC_AUDIO_CONFIG,
                serde_json::to_vec(c).map_err(io::Error::other)?,
            ),
            Message::PcAudio { pts_us, data } => {
                let mut p = Vec::with_capacity(8 + data.len());
                p.extend_from_slice(&pts_us.to_be_bytes());
                p.extend_from_slice(data);
                (PC_AUDIO, p)
            }
            Message::Privacy(on) => (PRIVACY, vec![*on as u8]),
            Message::WakeInfo(w) => (WAKE_INFO, serde_json::to_vec(w).map_err(io::Error::other)?),
            Message::PcLocked { locked, can_unlock } => {
                (PC_LOCKED, vec![*locked as u8 | (*can_unlock as u8) << 1])
            }
            Message::UnlockRequest => (UNLOCK_REQUEST, Vec::new()),
            Message::UnlockChallenge(c) => (UNLOCK_CHALLENGE, c.to_vec()),
            Message::UnlockProof(sig) => (UNLOCK_PROOF, sig.clone()),
            Message::Screenshot => (SCREENSHOT, Vec::new()),
            Message::Notice(t) => (NOTICE, t.as_bytes().to_vec()),
            Message::FileOffer(o) => (FILE_OFFER, serde_json::to_vec(o).map_err(io::Error::other)?),
            Message::FileData { id, data } => {
                let mut p = Vec::with_capacity(4 + data.len());
                p.extend_from_slice(&id.to_be_bytes());
                p.extend_from_slice(data);
                (FILE_DATA, p)
            }
            Message::FileEnd { id, complete } => {
                let mut p = id.to_be_bytes().to_vec();
                p.push(*complete as u8);
                (FILE_END, p)
            }
            Message::FilesReady(r) => (
                FILES_READY,
                serde_json::to_vec(r).map_err(io::Error::other)?,
            ),
            Message::FileAck { id, status, reason } => {
                let mut p = id.to_be_bytes().to_vec();
                p.push(*status as u8);
                p.extend_from_slice(reason.as_bytes());
                (FILE_ACK, p)
            }
            Message::OpenFileLink => (OPEN_FILE_LINK, Vec::new()),
            Message::Error(e) => (ERROR, e.as_bytes().to_vec()),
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
            PAIR_COMMIT if payload.len() == 33 && payload[32] & 1 == 1 => {
                Message::PairCommitPassword(bytes32(&payload[..32])?)
            }
            PAIR_COMMIT if payload.len() == 33 => Message::PairCommit(bytes32(&payload[..32])?),
            PAIR_COMMIT => Message::PairCommit(bytes32(payload)?),
            PAIR_NONCE => Message::PairNonce(bytes32(payload)?),
            PAIR_REVEAL => Message::PairReveal(bytes32(payload)?),
            PAIR_CONFIRM if payload.len() == 33 && payload[0] == 1 => {
                Message::PairConfirmPassword(bytes32(&payload[1..])?)
            }
            AUTH_CHALLENGE => Message::AuthChallenge(bytes32(payload)?),
            AUTH_PROOF if payload.len() <= 80 => Message::AuthProof(payload.to_vec()),
            AUTH_PROOF => return Err(invalid("signature too long")),
            PAIR_CONFIRM => Message::PairConfirm(payload.first().copied().unwrap_or(0) == 1),
            PAIR_RESULT => Message::PairResult(serde_json::from_slice(payload).map_err(json_err)?),
            VIDEO_PAUSE => Message::VideoPause(payload.first().copied().unwrap_or(0) == 1),
            SCREEN_SIZE if payload.len() == 8 => Message::ScreenSize(
                u32::from_be_bytes(payload[..4].try_into().unwrap()),
                u32::from_be_bytes(payload[4..].try_into().unwrap()),
            ),
            SCREEN_SIZE => return Err(invalid("screen size has wrong size")),
            MOUSE => Message::Mouse(MouseEvent::decode(payload)?),
            TEXT => Message::Text(
                String::from_utf8(payload.to_vec()).map_err(|_| invalid("text is not UTF-8"))?,
            ),
            KEY => match payload.first().copied().and_then(Key::from_u8) {
                Some(k) => Message::Key(k),
                None => Message::Unknown(KEY),
            },
            KEY_COMBO => match KeyCombo::decode(payload) {
                Ok(c) => Message::KeyCombo(c),
                Err(_) => Message::Unknown(KEY_COMBO),
            },
            DISPLAYS => Message::Displays(serde_json::from_slice(payload).map_err(json_err)?),
            SELECT_DISPLAY => Message::SelectDisplay(payload.first().copied().unwrap_or(0)),
            APP_CONTEXT => Message::AppContext(serde_json::from_slice(payload).map_err(json_err)?),
            CAMERA_STATE => {
                Message::CameraState(serde_json::from_slice(payload).map_err(json_err)?)
            }
            CAMERA_VIDEO => Message::CameraVideo(VideoPacket::decode(payload)?),
            MIC_STATE => Message::MicState(serde_json::from_slice(payload).map_err(json_err)?),
            MIC_AUDIO => {
                if payload.len() < 8 {
                    return Err(invalid("audio packet too short"));
                }
                Message::MicAudio {
                    pts_us: u64::from_be_bytes(payload[..8].try_into().unwrap()),
                    pcm: payload[8..].to_vec(),
                }
            }
            PC_AUDIO_STATE => {
                Message::PcAudioState(serde_json::from_slice(payload).map_err(json_err)?)
            }
            PC_AUDIO_CONFIG => {
                Message::PcAudioConfig(serde_json::from_slice(payload).map_err(json_err)?)
            }
            PC_AUDIO => {
                if payload.len() < 8 {
                    return Err(invalid("audio packet too short"));
                }
                Message::PcAudio {
                    pts_us: u64::from_be_bytes(payload[..8].try_into().unwrap()),
                    data: payload[8..].to_vec(),
                }
            }
            WAKE_INFO => Message::WakeInfo(serde_json::from_slice(payload).map_err(json_err)?),
            PC_LOCKED => {
                let b = payload.first().copied().unwrap_or(0);
                Message::PcLocked {
                    locked: b & 1 != 0,
                    can_unlock: b & 2 != 0,
                }
            }
            UNLOCK_REQUEST => Message::UnlockRequest,
            UNLOCK_CHALLENGE => Message::UnlockChallenge(bytes32(payload)?),
            UNLOCK_PROOF if payload.len() <= 80 => Message::UnlockProof(payload.to_vec()),
            PRIVACY => Message::Privacy(payload.first().is_some_and(|&b| b != 0)),
            INK => match InkEvent::decode(payload) {
                Ok(e) => Message::Ink(e),
                Err(_) => Message::Unknown(INK),
            },
            CLIPBOARD => Message::Clipboard(String::from_utf8_lossy(payload).into_owned()),
            SCREENSHOT => Message::Screenshot,
            NOTICE => Message::Notice(String::from_utf8_lossy(payload).into_owned()),
            FILE_OFFER => Message::FileOffer(serde_json::from_slice(payload).map_err(json_err)?),
            FILE_DATA => {
                if payload.len() < 4 {
                    return Err(invalid("file data too short"));
                }
                Message::FileData {
                    id: u32::from_be_bytes(payload[..4].try_into().unwrap()),
                    data: payload[4..].to_vec(),
                }
            }
            FILE_END => {
                if payload.len() < 5 {
                    return Err(invalid("file end too short"));
                }
                Message::FileEnd {
                    id: u32::from_be_bytes(payload[..4].try_into().unwrap()),
                    complete: payload[4] == 1,
                }
            }
            FILES_READY => Message::FilesReady(serde_json::from_slice(payload).map_err(json_err)?),
            FILE_ACK => {
                if payload.len() < 5 {
                    return Err(invalid("file ack too short"));
                }
                Message::FileAck {
                    id: u32::from_be_bytes(payload[..4].try_into().unwrap()),
                    status: match payload[4] {
                        0 => FileStatus::Saved,
                        2 => FileStatus::Cancelled,
                        _ => FileStatus::Failed,
                    },
                    reason: String::from_utf8_lossy(&payload[5..]).into_owned(),
                }
            }
            OPEN_FILE_LINK => Message::OpenFileLink,
            ERROR => Message::Error(String::from_utf8_lossy(payload).into_owned()),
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

/// A whole message arrived but its contents didn't make sense. The stream
/// is still in step (the payload was read), so a reader may skip it.
#[derive(Debug)]
pub struct Malformed {
    pub message_type: u8,
    pub error: String,
}

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "malformed message 0x{:02x}: {}",
            self.message_type, self.error
        )
    }
}

impl std::error::Error for Malformed {}

impl Malformed {
    /// The [`Malformed`] inside an error from [`read_message`], if that's what it is.
    pub fn of(e: &io::Error) -> Option<&Malformed> {
        e.get_ref().and_then(|i| i.downcast_ref::<Malformed>())
    }
}

/// Read one framed message. Returns `Ok(None)` on a clean end of stream.
pub fn read_message<R: Read>(r: &mut R) -> io::Result<Option<Message>> {
    read_message_max(r, MAX_PAYLOAD)
}

/// Like [`read_message`], refusing payloads over `max` bytes before reading
/// them. Used before the other side has proved who it is, so a stranger
/// can't make the PC set aside 16 MB per connection.
pub fn read_message_max<R: Read>(r: &mut R, max: usize) -> io::Result<Option<Message>> {
    let mut header = [0u8; 5];
    match r.read_exact(&mut header[..1]) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    r.read_exact(&mut header[1..])?;
    let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
    if len > max.min(MAX_PAYLOAD) {
        return Err(invalid("payload too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Message::parse(header[0], &payload).map(Some).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            Malformed {
                message_type: header[0],
                error: e.to_string(),
            },
        )
    })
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
            max_bitrate_kbps: Some(2000),
            max_fps: None,
            device_key: Some("04ab".into()),
            purpose: Some(PURPOSE_FILES.into()),
            file_link: true,
        }));
        roundtrip(Message::PairCommit([1; 32]));
        roundtrip(Message::Mouse(MouseEvent {
            kind: MouseKind::ButtonDown,
            button: Some(MouseButton::Right),
            x: 0.25,
            y: 0.5,
            amount: 0.0,
        }));
        roundtrip(Message::Mouse(MouseEvent {
            kind: MouseKind::Wheel,
            button: None,
            x: 0.0,
            y: 0.0,
            amount: -1.5,
        }));
        roundtrip(Message::Text("héllo 👋".into()));
        roundtrip(Message::VideoPause(true));
        roundtrip(Message::Clipboard("copied".into()));
        roundtrip(Message::Screenshot);
        roundtrip(Message::Displays(Displays {
            names: vec!["1: 1920x1080".into(), "2: 2560x1440".into()],
            current: 1,
        }));
        roundtrip(Message::SelectDisplay(1));
        roundtrip(Message::CameraState(CaptureState {
            on: true,
            width: 1280,
            height: 720,
            rotation: 90,
            ..Default::default()
        }));
        roundtrip(Message::MicAudio {
            pts_us: 20_000,
            pcm: vec![1, 2, 3, 4],
        });
        roundtrip(Message::PcAudioConfig(AudioConfig {
            codec: "aac".into(),
            sample_rate: 48_000,
            channels: 2,
            asc: vec![0x11, 0x90],
        }));
        roundtrip(Message::Privacy(true));
        roundtrip(Message::WakeInfo(WakeInfo {
            macs: vec!["00:1a:2b:3c:4d:5e".into()],
            relay: "https://relay.example".into(),
        }));
        roundtrip(Message::PcAudio {
            pts_us: 21_333,
            data: vec![0x21, 0, 3],
        });
        roundtrip(Message::AppContext(AppContext {
            exe: "powerpnt.exe".into(),
            name: "PowerPoint".into(),
            kind: "presentation".into(),
            slideshow: true,
        }));
        roundtrip(Message::Ink(InkEvent {
            kind: InkKind::Begin,
            color: [239, 68, 68, 255],
            width: 0.004,
            x: 0.25,
            y: 0.75,
        }));
        roundtrip(Message::Notice("saved".into()));
        roundtrip(Message::FileOffer(FileOffer {
            id: 7,
            name: "photo.jpg".into(),
            size: 123_456,
        }));
        roundtrip(Message::FileData {
            id: 7,
            data: vec![1, 2, 3],
        });
        roundtrip(Message::FileEnd {
            id: 7,
            complete: true,
        });
        roundtrip(Message::FilesReady(FilesReady {
            host_name: "PC".into(),
        }));
        roundtrip(Message::FileAck {
            id: 7,
            status: FileStatus::Failed,
            reason: "disk full".into(),
        });
        roundtrip(Message::OpenFileLink);
        roundtrip(Message::KeyCombo(KeyCombo {
            action: ComboAction::Tap,
            mods: mods::CTRL | mods::SHIFT,
            key: ComboKey::Named(Key::Escape),
        }));
        roundtrip(Message::KeyCombo(KeyCombo {
            action: ComboAction::Down,
            mods: mods::WIN,
            key: ComboKey::Char(b'D'),
        }));
        roundtrip(Message::Key(Key::Enter));
        roundtrip(Message::Error("the PC declined pairing".into()));
        roundtrip(Message::PairNonce([2; 32]));
        roundtrip(Message::PairReveal([3; 32]));
        roundtrip(Message::PairConfirm(true));
        roundtrip(Message::PairCommitPassword([4; 32]));
        roundtrip(Message::PairConfirmPassword([5; 32]));
        roundtrip(Message::AuthChallenge([6; 32]));
        let mut big = Vec::new();
        write_message(&mut big, &Message::Text("x".repeat(100))).unwrap();
        assert!(read_message_max(&mut io::Cursor::new(&big), 50).is_err());
        assert!(read_message_max(&mut io::Cursor::new(&big), 200).is_ok());
        roundtrip(Message::AuthProof(vec![0x30, 1, 2]));
        roundtrip(Message::PcLocked {
            locked: true,
            can_unlock: false,
        });
        roundtrip(Message::UnlockRequest);
        roundtrip(Message::UnlockChallenge([9; 32]));
        roundtrip(Message::UnlockProof(vec![0x30, 4]));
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
    fn mouse_layout_is_pinned() {
        // The Android app writes this layout by hand; keep them in sync.
        let ev = MouseEvent {
            kind: MouseKind::ButtonDown,
            button: Some(MouseButton::Right),
            x: 0.5,
            y: 1.0,
            amount: -1.0,
        };
        assert_eq!(
            ev.encode(),
            vec![2, 2, 0, 0, 0x3f, 0, 0, 0, 0x3f, 0x80, 0, 0, 0xbf, 0x80, 0, 0]
        );
    }

    #[test]
    fn ink_layout_is_pinned() {
        // The Android app writes this layout by hand; keep them in sync.
        let ev = InkEvent {
            kind: InkKind::Point,
            color: [1, 2, 3, 4],
            width: 0.5,
            x: 1.0,
            y: -1.0,
        };
        assert_eq!(
            ev.encode(),
            vec![1, 1, 2, 3, 4, 0, 0, 0, 0x3f, 0, 0, 0, 0x3f, 0x80, 0, 0, 0xbf, 0x80, 0, 0]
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

#[cfg(test)]
mod media_key_tests {
    use super::*;

    #[test]
    fn media_keys_round_trip() {
        for k in 27..=32u8 {
            let key = Key::from_u8(k).unwrap();
            let (t, p) = Message::Key(key).type_and_payload().unwrap();
            assert_eq!(Message::parse(t, &p).unwrap(), Message::Key(key));
        }
        assert!(Key::from_u8(33).is_none());
    }

    #[test]
    fn a_malformed_message_can_be_skipped() {
        let mut buf = Vec::new();
        write_raw(&mut buf, msg_type::MIC_STATE, b"not json").unwrap();
        write_message(&mut buf, &Message::Ping(7)).unwrap();
        let mut r = io::Cursor::new(buf);
        let e = read_message(&mut r).unwrap_err();
        assert_eq!(Malformed::of(&e).unwrap().message_type, msg_type::MIC_STATE);
        assert_eq!(read_message(&mut r).unwrap(), Some(Message::Ping(7)));
    }

    #[test]
    fn screen_size_round_trips() {
        let m = Message::ScreenSize(1220, 2712);
        let (t, p) = m.type_and_payload().unwrap();
        assert_eq!(Message::parse(t, &p).unwrap(), m);
    }
}
