//! Unlocking the PC from the tablet.
//!
//! A normal app can't see or type on the Windows lock screen: it lives on
//! a protected desktop that only SYSTEM may use. So, like AnyDesk, an
//! optional Windows service (installed once, with the user's admin OK)
//! does that part:
//!
//! - The service (`--unlock-service`, LocalSystem, from Program Files)
//!   listens on a named pipe. The user's AndroScreen connects when the
//!   tablet asks to unlock.
//! - The service sends a random challenge. The tablet signs it with the key
//!   that never leaves its secure hardware, after its user tapped Unlock.
//!   The service only accepts tablet keys that were registered when the
//!   service was set up (stored where only admins can write), and only
//!   while the console session is really locked. A UAC prompt is a secure
//!   desktop too, but not a locked session, so it can never be answered
//!   from here.
//! - The service then starts a helper (`--unlock-helper`) as SYSTEM on the
//!   console session's lock screen. The helper sends the lock screen as
//!   H.264 and types what the tablet sends. It quits as soon as the PC is
//!   unlocked, after ten minutes, or when the tablet goes.
//!
//! Everything between the app, the service and the helper uses the small
//! framing below.

use std::io::{self, Read, Write};

#[cfg(windows)]
pub mod client;
#[cfg(windows)]
pub mod helper;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod service;

pub const SERVICE_NAME: &str = "AndroScreenUnlock";
pub const PIPE_NAME: &str = r"\\.\pipe\androscreen-unlock";

/// App -> service, JSON [`Hello`].
pub const HELLO: u8 = 1;
/// Service -> app, 32 bytes.
pub const CHALLENGE: u8 = 2;
/// App -> service, JSON [`Proof`].
pub const PROOF: u8 = 3;
/// Service/helper -> app, 8 bytes: width and height (big endian).
pub const CONFIG: u8 = 4;
/// Service/helper -> app: one H.264 access unit (Annex B).
pub const VIDEO: u8 = 5;
/// App -> service -> helper: one tablet input message (protocol type byte,
/// then its payload): touch, mouse, text, key or key combo only.
pub const INPUT: u8 = 6;
/// Service -> app, UTF-8: why the unlock session ended (may be empty).
pub const END: u8 = 7;

/// Biggest frame accepted (a keyframe of the lock screen is far smaller).
pub const MAX_FRAME: usize = 4 << 20;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Hello {
    /// The tablet's screen, to size the picture.
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Proof {
    /// The tablet's public key (SPKI, hex), as stored at pairing.
    pub key: String,
    /// DER signature over `pairing::unlock_message(challenge)`, hex.
    pub signature: String,
}

/// The tablet keys allowed to unlock, in `%ProgramData%\AndroScreen`.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AllowedKeys {
    pub keys: Vec<String>,
}

pub fn write_frame<W: Write>(w: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME {
        return Err(io::Error::other("frame too big"));
    }
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

/// `Ok(None)` at a clean end of the stream.
pub fn read_frame<R: Read>(r: &mut R) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    match r.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too big"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Some((head[0], payload)))
}

/// What the stream loop hears from an unlock session.
#[derive(Debug)]
pub enum Event {
    Challenge([u8; 32]),
    /// The lock screen's picture size; video follows.
    Config(u32, u32),
    Video(Vec<u8>),
    /// The session is over (PC unlocked, refused, or failed).
    Ended(String),
}

/// Whether a tablet input message may go to the lock screen: pointer and
/// keyboard only (no pen ink, files or anything else).
pub fn input_allowed(kind: u8) -> bool {
    use androscreen_protocol::msg_type::*;
    matches!(kind, TOUCH | MOUSE | TEXT | KEY | KEY_COMBO)
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() > 1024 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_roundtrip_and_reject_oversized() {
        let mut buf = Vec::new();
        write_frame(&mut buf, VIDEO, b"abc").unwrap();
        write_frame(&mut buf, END, b"").unwrap();
        let mut r = &buf[..];
        assert_eq!(read_frame(&mut r).unwrap(), Some((VIDEO, b"abc".to_vec())));
        assert_eq!(read_frame(&mut r).unwrap(), Some((END, Vec::new())));
        assert_eq!(read_frame(&mut r).unwrap(), None);
        let huge = [INPUT, 0xff, 0xff, 0xff, 0xff];
        assert!(read_frame(&mut &huge[..]).is_err());
    }

    #[test]
    fn only_pointer_and_keys_reach_the_lock_screen() {
        use androscreen_protocol::msg_type::*;
        assert!(input_allowed(TEXT) && input_allowed(KEY) && input_allowed(TOUCH));
        assert!(!input_allowed(INK) && !input_allowed(FILE_OFFER) && !input_allowed(CLIPBOARD));
    }

    #[test]
    fn hex_roundtrips() {
        assert_eq!(from_hex(&to_hex(&[0, 1, 0xab])), Some(vec![0, 1, 0xab]));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
    }
}
