//! Pairing approval through the app window instead of the console.

use androscreen_host::approve::Approver;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A pairing request waiting for the person at the PC.
#[derive(Debug, Clone, Serialize)]
pub struct PairingRequest {
    pub id: u64,
    pub device: String,
    pub code: String,
    /// Seconds the person has to answer.
    pub timeout_secs: u64,
}

/// Too many unanswered or declined requests in a row: refuse new ones for a
/// while, so a stranger on the network can't flood the PC with prompts.
const MAX_REFUSALS: usize = 3;
const REFUSAL_WINDOW: Duration = Duration::from_secs(120);
const COOL_DOWN: Duration = Duration::from_secs(60);

pub struct GuiApprover {
    next_id: AtomicU64,
    pending: Mutex<Option<(PairingRequest, Sender<bool>)>>,
    refusals: Mutex<Vec<Instant>>,
    /// Called when a request appears (Some) or goes away (None).
    notify: Box<dyn Fn(Option<PairingRequest>) + Send + Sync>,
}

impl GuiApprover {
    pub fn new(notify: impl Fn(Option<PairingRequest>) + Send + Sync + 'static) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            pending: Mutex::new(None),
            refusals: Mutex::new(Vec::new()),
            notify: Box::new(notify),
        }
    }

    pub fn pending(&self) -> Option<PairingRequest> {
        self.pending
            .lock()
            .unwrap()
            .as_ref()
            .map(|(r, _)| r.clone())
    }

    /// The person's answer from the window. Ignored if `id` is stale.
    pub fn answer(&self, id: u64, accept: bool) {
        let mut pending = self.pending.lock().unwrap();
        if pending.as_ref().is_some_and(|(r, _)| r.id == id) {
            let (_, tx) = pending.take().unwrap();
            let _ = tx.send(accept);
        }
    }

    fn cooling_down(&self) -> bool {
        let mut r = self.refusals.lock().unwrap();
        r.retain(|t| t.elapsed() < REFUSAL_WINDOW);
        r.len() >= MAX_REFUSALS && r.last().is_some_and(|t| t.elapsed() < COOL_DOWN)
    }

    fn record(&self, accepted: bool) {
        let mut r = self.refusals.lock().unwrap();
        if accepted {
            r.clear();
        } else {
            r.push(Instant::now());
        }
    }
}

impl Approver for GuiApprover {
    fn approve(
        &self,
        device_name: &str,
        code: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> bool {
        if self.cooling_down() {
            log::warn!(
                "ignoring a pairing request from \"{device_name}\": too many refused requests, \
                 try again in a minute"
            );
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let request = PairingRequest {
            id: self.next_id.fetch_add(1, Ordering::SeqCst),
            device: device_name.to_string(),
            code: code.to_string(),
            timeout_secs: timeout.as_secs(),
        };
        *self.pending.lock().unwrap() = Some((request.clone(), tx));
        (self.notify)(Some(request.clone()));

        let deadline = Instant::now() + timeout;
        let answer = loop {
            if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline {
                break false;
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(a) => break a,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break false,
            }
        };
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.as_ref().is_some_and(|(r, _)| r.id == request.id) {
                *pending = None;
            }
        }
        (self.notify)(None);
        self.record(answer);
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn answer_reaches_the_waiting_request() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let a = Arc::new(GuiApprover::new(move |r| {
            s.lock().unwrap().push(r.map(|r| r.id))
        }));
        let a2 = a.clone();
        let t = std::thread::spawn(move || {
            a2.approve(
                "Tab",
                "123 456",
                Duration::from_secs(5),
                &AtomicBool::new(false),
            )
        });
        let id = loop {
            if let Some(r) = a.pending() {
                break r.id;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        a.answer(id + 1, false); // stale id: ignored
        a.answer(id, true);
        assert!(t.join().unwrap());
        assert!(a.pending().is_none());
        assert_eq!(*seen.lock().unwrap(), vec![Some(id), None]);
    }

    #[test]
    fn cancel_and_cool_down() {
        let a = GuiApprover::new(|_| {});
        for _ in 0..MAX_REFUSALS {
            assert!(!a.approve("x", "1", Duration::from_secs(5), &AtomicBool::new(true)));
        }
        assert!(a.cooling_down());
    }
}
