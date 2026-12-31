//! The app's side of an unlock session: talks to the unlock service over
//! its pipe and turns what it hears into [`Event`]s for the stream loop.

use super::pipe::Duplex;
use super::*;
use anyhow::{bail, Context, Result};
use std::os::windows::io::IntoRawHandle;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::GetNamedPipeServerSessionId;

/// Whether this PC can be unlocked from the tablet.
pub fn available() -> bool {
    super::service::running()
}

/// Sends tablet input to the lock screen; cheap to clone.
#[derive(Clone)]
pub struct Input(Arc<Mutex<Duplex>>);

impl Input {
    /// `kind` and `payload` of one protocol message.
    pub fn send(&self, kind: u8, payload: &[u8]) -> Result<()> {
        if !input_allowed(kind) {
            return Ok(());
        }
        let mut frame = Vec::with_capacity(payload.len() + 1);
        frame.push(kind);
        frame.extend_from_slice(payload);
        write_frame(&mut *self.0.lock().unwrap(), INPUT, &frame)?;
        Ok(())
    }
}

pub struct Session {
    pipe: Arc<Mutex<Duplex>>,
    /// Set when the app is done; the reader then hangs up at the next
    /// picture (one comes at least every second), which ends the helper.
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Session {
    /// Connects to the service; events arrive through `events`.
    pub fn start(
        tablet: (u32, u32),
        events: impl Fn(Event) -> bool + Send + 'static,
    ) -> Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .access_mode(super::service::CLIENT_ACCESS)
            .custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED.0)
            .open(PIPE_NAME)
            .context("the unlock service isn't running")?;
        // Overlapped, so the proof and input can be written while the
        // reader below waits for pictures.
        let pipe = unsafe { Duplex::from_raw(HANDLE(file.into_raw_handle() as _)) };
        // Only a Windows service (session 0) may answer here; a program in
        // the user's own session could have created a pipe of that name.
        let mut session = u32::MAX;
        unsafe { GetNamedPipeServerSessionId(pipe.handle(), &mut session) }
            .context("checking the unlock service")?;
        if session != 0 {
            bail!("the unlock pipe isn't served by a Windows service");
        }
        let mut writer = pipe.clone();
        let hello = serde_json::to_vec(&Hello {
            width: tablet.0,
            height: tablet.1,
        })?;
        write_frame(&mut writer, HELLO, &hello)?;
        let mut reader = pipe;
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = closed.clone();
        std::thread::spawn(move || {
            let reason = loop {
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let ev = match read_frame(&mut reader) {
                    Ok(Some((CHALLENGE, p))) if p.len() == 32 => {
                        Event::Challenge(p.try_into().unwrap())
                    }
                    Ok(Some((CONFIG, p))) if p.len() == 8 => Event::Config(
                        u32::from_be_bytes(p[..4].try_into().unwrap()),
                        u32::from_be_bytes(p[4..].try_into().unwrap()),
                    ),
                    Ok(Some((VIDEO, p))) => Event::Video(p),
                    Ok(Some((END, p))) => break String::from_utf8_lossy(&p).into_owned(),
                    Ok(Some(_)) => continue,
                    Ok(None) => break String::new(),
                    Err(e) => break format!("The unlock connection failed: {e}"),
                };
                if !events(ev) {
                    return;
                }
            };
            events(Event::Ended(reason));
        });
        Ok(Self {
            pipe: Arc::new(Mutex::new(writer)),
            closed,
        })
    }

    /// Passes on the tablet's signature over the challenge.
    pub fn prove(&self, key: &str, signature: &[u8]) -> Result<()> {
        let proof = serde_json::to_vec(&Proof {
            key: key.to_string(),
            signature: to_hex(signature),
        })?;
        write_frame(&mut *self.pipe.lock().unwrap(), PROOF, &proof)?;
        Ok(())
    }

    pub fn input(&self) -> Input {
        Input(self.pipe.clone())
    }
}
