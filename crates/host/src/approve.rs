//! Asking the person at the PC to approve a new phone.
//!
//! The console version reads y/n from the terminal; the desktop app will
//! provide a dialog through the same trait.

use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub trait Approver: Send + Sync {
    /// Blocks until the user accepts (true), rejects, `timeout` passes or
    /// `cancel` is set (false).
    fn approve(
        &self,
        device_name: &str,
        code: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> bool;
}

pub struct ConsoleApprover {
    lines: Mutex<Receiver<String>>,
}

impl ConsoleApprover {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("stdin".into())
            .spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { return };
                    if tx.send(line).is_err() {
                        return;
                    }
                }
            })
            .expect("spawning stdin thread");
        Self {
            lines: Mutex::new(rx),
        }
    }
}

impl Default for ConsoleApprover {
    fn default() -> Self {
        Self::new()
    }
}

impl Approver for ConsoleApprover {
    fn approve(
        &self,
        device_name: &str,
        code: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> bool {
        let lines = self.lines.lock().unwrap();
        // Ignore anything typed before the prompt.
        while lines.try_recv().is_ok() {}
        println!();
        println!("  \"{device_name}\" wants to connect.");
        println!("  Pairing code: {code}");
        println!("  Accept only if the phone shows the same code. Accept? [y/N]");
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::SeqCst) {
                println!("  Pairing cancelled on the phone.");
                return false;
            }
            if Instant::now() >= deadline {
                println!("  No answer; pairing cancelled.");
                return false;
            }
            match lines.recv_timeout(Duration::from_millis(200)) {
                Ok(l) => match l.trim().to_ascii_lowercase().as_str() {
                    "y" | "yes" => return true,
                    "n" | "no" | "" => return false,
                    _ => println!("  Please type y or n."),
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}
