//! A named pipe end that one thread can read while another writes.
//!
//! A pipe handle opened for synchronous I/O runs one operation at a time:
//! a write waits until a pending read returns. The unlock session reads
//! (pictures, or input) and writes (proof, input, or pictures) at the same
//! time, so with plain `File`s both sides could wait on each other
//! forever. Overlapped I/O, one event per operation, lets them run side by
//! side.

use std::io::{self, Read, Write};
use std::sync::Arc;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, HANDLE,
};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// The handle is only used through thread-safe Win32 calls.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

/// Cheap to clone; the handle closes when the last clone goes.
#[derive(Clone)]
pub struct Duplex(Arc<Owned>);

impl Duplex {
    /// Takes ownership of `handle`, which must have been opened or created
    /// with `FILE_FLAG_OVERLAPPED`.
    ///
    /// # Safety
    /// `handle` must be a valid, otherwise unowned pipe handle.
    pub unsafe fn from_raw(handle: HANDLE) -> Self {
        Self(Arc::new(Owned(handle)))
    }

    pub fn handle(&self) -> HANDLE {
        self.0 .0
    }

    /// Waits for a client on a server end (`ConnectNamedPipe`).
    pub fn connect(&self) -> io::Result<()> {
        match run(self.handle(), |ov| unsafe {
            windows::Win32::System::Pipes::ConnectNamedPipe(self.handle(), Some(ov))
        }) {
            Ok(_) => Ok(()),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED.0 as i32) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Starts one overlapped operation and waits for it.
fn run(
    handle: HANDLE,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<usize> {
    let event = unsafe { CreateEventW(None, true, false, None) }.map_err(to_io)?;
    let mut ov = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };
    let result = match start(&mut ov) {
        Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => Err(e),
        _ => {
            let mut n = 0u32;
            unsafe { GetOverlappedResult(handle, &ov, &mut n, true) }.map(|()| n as usize)
        }
    };
    unsafe {
        let _ = CloseHandle(event);
    }
    result.map_err(to_io)
}

fn to_io(e: windows::core::Error) -> io::Error {
    // HRESULT_FROM_WIN32: the Win32 code is in the low 16 bits.
    let code = e.code().0;
    if (code as u32) & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error(code & 0xFFFF)
    } else {
        io::Error::other(e)
    }
}

impl Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let h = self.handle();
        let len = buf.len().min(1 << 20);
        let ptr = buf.as_mut_ptr();
        match run(h, |ov| unsafe {
            ReadFile(
                h,
                Some(std::slice::from_raw_parts_mut(ptr, len)),
                None,
                Some(ov),
            )
        }) {
            // The other end went away: a clean end of the stream.
            Err(e)
                if e.raw_os_error() == Some(ERROR_BROKEN_PIPE.0 as i32)
                    || e.raw_os_error() == Some(ERROR_PIPE_NOT_CONNECTED.0 as i32) =>
            {
                Ok(0)
            }
            other => other,
        }
    }
}

impl Write for Duplex {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let h = self.handle();
        let len = buf.len().min(1 << 20);
        let data = &buf[..len];
        run(h, |ov| unsafe { WriteFile(h, Some(data), None, Some(ov)) })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::IntoRawHandle;
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};

    /// One thread waits in a read while the other end writes and reads on
    /// the same handle: with synchronous handles this hangs.
    #[test]
    fn reads_and_writes_at_the_same_time() {
        let name = format!(r"\\.\pipe\androscreen-test-{}", std::process::id());
        let server = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                1 << 16,
                1 << 16,
                0,
                None,
            )
        };
        assert!(!server.is_invalid());
        let server = unsafe { Duplex::from_raw(server) };
        let accept = {
            let server = server.clone();
            std::thread::spawn(move || server.connect())
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(&name)
            .unwrap();
        let client = unsafe { Duplex::from_raw(HANDLE(file.into_raw_handle() as _)) };
        accept.join().unwrap().unwrap();

        // The client's reader waits for the server's answer...
        let mut reader = client.clone();
        let read = std::thread::spawn(move || {
            let mut b = [0u8; 4];
            reader.read_exact(&mut b).map(|()| b)
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        // ...while the client writes on the same handle.
        let mut writer = client.clone();
        writer.write_all(b"ping").unwrap();
        let mut got = [0u8; 4];
        let mut s = server.clone();
        s.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        s.write_all(b"pong").unwrap();
        assert_eq!(&read.join().unwrap().unwrap(), b"pong");

        // Closing one end is a clean end of the stream for the other.
        drop((client, writer));
        let mut b = [0u8; 1];
        assert_eq!(s.read(&mut b).unwrap(), 0);
    }
}
