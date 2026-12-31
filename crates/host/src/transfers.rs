//! The list of file transfers the PC app shows: what is moving, how fast,
//! and what became of it. Both ways of moving files (the file link and,
//! as a fallback, the screen connection) report here.

use serde::Serialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Waiting for its turn.
    Queued,
    Active,
    Done,
    Failed,
    Cancelled,
}

impl State {
    pub fn finished(self) -> bool {
        !matches!(self, State::Queued | State::Active)
    }
}

/// One file, as shown to the person.
#[derive(Debug, Clone, Serialize)]
pub struct Transfer {
    pub id: u64,
    /// The phone or tablet on the other side.
    pub device: String,
    pub name: String,
    /// From the tablet to this PC.
    pub incoming: bool,
    pub size: u64,
    pub done: u64,
    pub state: State,
    /// Why it failed.
    pub error: String,
    /// Where a received file was saved.
    pub path: Option<PathBuf>,
    /// Current speed while active, average speed once done.
    pub bytes_per_sec: f64,
    #[serde(skip)]
    started: Option<Instant>,
    #[serde(skip)]
    sample: Option<(Instant, u64)>,
}

/// Entries kept; the oldest finished ones make room for new ones.
const KEEP: usize = 200;
/// How often the speed is measured.
const SAMPLE: Duration = Duration::from_millis(500);
/// How often progress is worth a redraw.
const NOTIFY: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Inner {
    next: u64,
    list: VecDeque<Transfer>,
    notified: Option<Instant>,
}

/// Shared by the server threads and the PC app.
pub struct Transfers {
    inner: Mutex<Inner>,
    /// Called when the list changed (progress at most four times a second).
    changed: Box<dyn Fn() + Send + Sync>,
}

impl Transfers {
    pub fn new(changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            changed: Box::new(changed),
        }
    }

    pub fn list(&self) -> Vec<Transfer> {
        self.inner.lock().unwrap().list.iter().cloned().collect()
    }

    /// Adds a waiting file and returns its id.
    pub fn add(&self, device: &str, name: &str, incoming: bool, size: u64) -> u64 {
        let id = {
            let mut i = self.inner.lock().unwrap();
            while i.list.len() >= KEEP {
                match i.list.iter().position(|t| t.state.finished()) {
                    Some(at) => i.list.remove(at),
                    None => break,
                };
            }
            i.next += 1;
            let id = i.next;
            i.list.push_back(Transfer {
                id,
                device: device.into(),
                name: name.into(),
                incoming,
                size,
                done: 0,
                state: State::Queued,
                error: String::new(),
                path: None,
                bytes_per_sec: 0.0,
                started: None,
                sample: None,
            });
            id
        };
        (self.changed)();
        id
    }

    fn update<R>(&self, id: u64, f: impl FnOnce(&mut Transfer) -> R) -> Option<R> {
        let mut i = self.inner.lock().unwrap();
        // Newest first: that's where the active ones are.
        i.list.iter_mut().rev().find(|t| t.id == id).map(f)
    }

    /// The file starts moving. False if it was cancelled while waiting.
    pub fn start(&self, id: u64) -> bool {
        let ok = self
            .update(id, |t| {
                if t.state != State::Queued {
                    return false;
                }
                let now = Instant::now();
                t.state = State::Active;
                t.started = Some(now);
                t.sample = Some((now, 0));
                true
            })
            .unwrap_or(false);
        (self.changed)();
        ok
    }

    /// `n` more bytes moved. False once the person cancelled the file.
    pub fn progress(&self, id: u64, n: u64) -> bool {
        let going = self
            .update(id, |t| {
                t.done += n;
                if let Some((at, bytes)) = t.sample {
                    let took = at.elapsed();
                    if took >= SAMPLE {
                        t.bytes_per_sec = (t.done - bytes) as f64 / took.as_secs_f64();
                        t.sample = Some((Instant::now(), t.done));
                    }
                }
                t.state == State::Active
            })
            .unwrap_or(false);
        let notify = {
            let mut i = self.inner.lock().unwrap();
            let due = i.notified.is_none_or(|at| at.elapsed() >= NOTIFY);
            if due {
                i.notified = Some(Instant::now());
            }
            due
        };
        if notify {
            (self.changed)();
        }
        going
    }

    pub fn done(&self, id: u64, path: Option<&Path>) {
        self.finish(id, State::Done, "", path);
    }

    pub fn failed(&self, id: u64, why: &str) {
        self.finish(id, State::Failed, why, None);
    }

    /// Cancels a waiting or active file; whoever moves it notices.
    pub fn cancel(&self, id: u64) {
        self.finish(id, State::Cancelled, "", None);
    }

    /// Cancels everything that hasn't finished.
    pub fn cancel_all(&self) {
        let open: Vec<u64> = self
            .list()
            .iter()
            .filter(|t| !t.state.finished())
            .map(|t| t.id)
            .collect();
        for id in open {
            self.cancel(id);
        }
    }

    /// Forgets finished files (the files themselves stay).
    pub fn clear_finished(&self) {
        self.inner
            .lock()
            .unwrap()
            .list
            .retain(|t| !t.state.finished());
        (self.changed)();
    }

    /// The first outcome counts: a cancelled file doesn't turn into a
    /// failed one when its connection then ends.
    fn finish(&self, id: u64, state: State, error: &str, path: Option<&Path>) {
        self.update(id, |t| {
            if t.state.finished() {
                return;
            }
            t.state = state;
            t.error = error.into();
            t.path = path.map(Path::to_path_buf);
            let secs = t.started.map_or(0.0, |s| s.elapsed().as_secs_f64());
            t.bytes_per_sec = if secs > 0.0 {
                t.done as f64 / secs
            } else {
                0.0
            };
        });
        (self.changed)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_file_stays_cancelled() {
        let t = Transfers::new(|| {});
        let a = t.add("Tab", "a.bin", false, 10);
        assert!(t.start(a));
        assert!(t.progress(a, 4));
        t.cancel(a);
        assert!(!t.progress(a, 4), "the sender is told to stop");
        t.failed(a, "the connection ended");
        assert_eq!(t.list()[0].state, State::Cancelled);

        let b = t.add("Tab", "b.bin", false, 10);
        t.cancel(b);
        assert!(!t.start(b), "cancelled before its turn");
        t.clear_finished();
        assert!(t.list().is_empty());
    }

    #[test]
    fn old_finished_files_make_room_but_waiting_ones_stay() {
        let t = Transfers::new(|| {});
        let waiting = t.add("Tab", "first", false, 1);
        for i in 0..KEEP + 20 {
            let id = t.add("Tab", &format!("f{i}"), true, 1);
            t.start(id);
            t.done(id, None);
        }
        let list = t.list();
        assert_eq!(list.len(), KEEP);
        assert!(list.iter().any(|x| x.id == waiting));
    }
}
