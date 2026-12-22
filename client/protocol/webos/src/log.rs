//! A bounded log file in the data folder (`nightjar.log`, rotated to `nightjar.log.prev` on
//! startup and when the active log reaches its size cap), also written to stderr, which the TV's
//! dev-mode shell shows when the app is started by hand.

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

/// Cap each log file to 3 MiB before rotating to `nightjar.log.prev`.
const MAX_LOG_BYTES: u64 = 3 * 1024 * 1024;
/// Flush buffered non-error log lines at least every two seconds.
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);

struct LogWriter {
    dir: PathBuf,
    file: Option<BufWriter<File>>,
    written: u64,
    max_bytes: u64,
    last_flush: Instant,
    start: Instant,
}

impl LogWriter {
    fn open(dir: PathBuf, max_bytes: u64) -> Self {
        let now = Instant::now();
        let file = Self::rotate_and_open(&dir);
        Self {
            dir,
            file,
            written: 0,
            max_bytes: max_bytes.max(1),
            last_flush: now,
            start: now,
        }
    }

    fn rotate_and_open(dir: &Path) -> Option<BufWriter<File>> {
        let path = dir.join("nightjar.log");
        let prev = dir.join("nightjar.log.prev");
        let _ = fs::rename(&path, &prev);
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .ok()
            .map(BufWriter::new)
    }

    fn write_formatted(&mut self, text: &str, urgent: bool) {
        let bytes = text.as_bytes();
        if self.written > 0 && self.written.saturating_add(bytes.len() as u64) > self.max_bytes {
            if let Some(mut file) = self.file.take() {
                let _ = file.flush();
            }
            self.file = Self::rotate_and_open(&self.dir);
            self.written = 0;
            self.last_flush = Instant::now();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(bytes).is_ok() {
                self.written = self.written.saturating_add(bytes.len() as u64);
            }
            if urgent || self.last_flush.elapsed() >= FLUSH_INTERVAL {
                let _ = file.flush();
                self.last_flush = Instant::now();
            }
        }
    }

    fn line(&mut self, message: &str) {
        let elapsed = self.start.elapsed();
        let text = format!(
            "[{:>5}.{:03}] {message}\n",
            elapsed.as_secs(),
            elapsed.subsec_millis()
        );
        eprint!("{text}");
        self.write_formatted(&text, is_urgent(message));
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
            self.last_flush = Instant::now();
        }
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        self.flush();
    }
}

fn is_urgent(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    ["error", "fail", "refused", "warn", "panic", "exiting", "crash"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn sink() -> &'static Mutex<LogWriter> {
    static SINK: OnceLock<Mutex<LogWriter>> = OnceLock::new();
    SINK.get_or_init(|| Mutex::new(LogWriter::open(crate::paths::data_dir(), MAX_LOG_BYTES)))
}

pub fn line(message: &str) {
    sink()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .line(message);
}

/// Keeps a crash in the log. The TV's build aborts on a panic, and what Rust prints of it goes to
/// stderr, which nobody sees there. Call it once the log is open.
pub fn keep_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        // Never waits: the panic may come from a thread that holds the log.
        match sink().try_lock() {
            Ok(mut sink) => sink.line(&panic_line(info)),
            Err(TryLockError::Poisoned(sink)) => sink.into_inner().line(&panic_line(info)),
            Err(TryLockError::WouldBlock) => {}
        }
    }));
}

/// Named so that [`is_urgent`] writes it, and all before it, to the file at once.
fn panic_line(info: impl std::fmt::Display) -> String {
    format!("panic: {info}")
}

/// Flushes any buffered log lines to disk (called before process exit).
pub fn flush() {
    sink().lock().unwrap_or_else(|p| p.into_inner()).flush();
}

#[macro_export]
macro_rules! logf {
    ($($arg:tt)*) => {
        $crate::log::line(&format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_to_prev_when_cap_exceeded() {
        let dir = std::env::temp_dir().join(format!(
            "nightjar-webos-log-test-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let mut writer = LogWriter::open(dir.clone(), 64);
        for i in 0..10 {
            writer.write_formatted(&format!("line-{i:02}: 1234567890abcdef\n"), false);
        }
        writer.flush();

        let current = fs::read_to_string(dir.join("nightjar.log")).expect("current log");
        let prev = fs::read_to_string(dir.join("nightjar.log.prev")).expect("prev log");
        assert!(current.len() <= 64, "active log exceeded cap: {}", current.len());
        assert!(prev.len() <= 64, "rotated log exceeded cap: {}", prev.len());
        assert!(current.contains("line-09"), "latest line should be in active log: {current:?}");
        assert!(!prev.is_empty(), "prev log should hold rotated lines");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crash_is_in_the_file_with_what_came_before_it() {
        let dir = std::env::temp_dir().join(format!("nightjar-webos-crash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let mut writer = LogWriter::open(dir.clone(), MAX_LOG_BYTES);
        writer.line("SDL2 from the package");
        writer.line(&panic_line("panicked at src/gfx.rs:71: no version"));
        // Nothing flushes after an abort.
        let log = fs::read_to_string(dir.join("nightjar.log")).expect("log");
        assert!(log.contains("SDL2 from the package"), "{log}");
        assert!(log.contains("src/gfx.rs:71"), "{log}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn urgent_detects_errors_and_exit() {
        assert!(is_urgent("video: NDL refused frame 1"));
        assert!(is_urgent("saving settings failed: disk full"));
        assert!(is_urgent("exiting"));
        assert!(!is_urgent("video: 1920x1080 @ 60 HEVC, format 0x100"));
    }
}
