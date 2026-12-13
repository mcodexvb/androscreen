//! Logs to a file in the config folder and keeps the latest lines for the
//! window's activity panel.

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const KEEP: usize = 300;
/// Start a fresh log file when the old one is bigger than this.
const MAX_FILE: u64 = 2 * 1024 * 1024;

struct Logger {
    file: Mutex<Option<std::fs::File>>,
    recent: Mutex<VecDeque<String>>,
    level: log::LevelFilter,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

pub fn init(dir: &Path) {
    let path = dir.join("androscreen.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_FILE) {
        let _ = std::fs::rename(&path, dir.join("androscreen.old.log"));
    }
    let file = std::fs::create_dir_all(dir).ok().and_then(|_| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
    });
    let level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|l| l.parse().ok())
        .unwrap_or(log::LevelFilter::Info);
    let logger = LOGGER.get_or_init(|| Logger {
        file: Mutex::new(file),
        recent: Mutex::new(VecDeque::with_capacity(KEEP)),
        level,
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
}

pub fn recent() -> Vec<String> {
    LOGGER
        .get()
        .map(|l| l.recent.lock().unwrap().iter().cloned().collect())
        .unwrap_or_default()
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level
            && (m.target().starts_with("androscreen") || m.level() <= log::Level::Warn)
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} {:<5} {}",
            chrono::Local::now().format("%H:%M:%S"),
            record.level(),
            record.args()
        );
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{line}");
        }
        let mut recent = self.recent.lock().unwrap();
        if recent.len() == KEEP {
            recent.pop_front();
        }
        recent.push_back(line);
    }

    fn flush(&self) {
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let _ = f.flush();
        }
    }
}
