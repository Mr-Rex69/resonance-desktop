use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::Local;
use log::{Level, LevelFilter, Log, Metadata, Record};

const MAX_LOG_LINES: usize = 200;

#[derive(Clone)]
pub struct LogBuffer {
    lines: &'static Mutex<VecDeque<String>>,
}

static GLOBAL_LOGS: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
static LOG_VERSION: AtomicU64 = AtomicU64::new(0);

fn storage() -> &'static Mutex<VecDeque<String>> {
    GLOBAL_LOGS.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)))
}

impl LogBuffer {
    pub fn global() -> Self {
        Self { lines: storage() }
    }

    pub fn version(&self) -> u64 {
        LOG_VERSION.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|buf| buf.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut buf) = self.lines.lock() {
            buf.clear();
            LOG_VERSION.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct RingLogger {
    level: LevelFilter,
}

impl Log for RingLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        if metadata.level() > self.level {
            return false;
        }
        let target = metadata.target();
        target.starts_with("resonance_core") || target.starts_with("resonance_desktop")
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ts = Local::now().format("%H:%M:%S");
        let lvl = match record.level() {
            Level::Error => "ERR",
            Level::Warn => "WRN",
            Level::Info => "INF",
            Level::Debug => "DBG",
            Level::Trace => "TRC",
        };
        let line = format!("{ts} [{lvl}] {}", record.args());
        if let Ok(mut buf) = storage().lock() {
            if buf.len() >= MAX_LOG_LINES {
                buf.pop_front();
            }
            buf.push_back(line.clone());
            LOG_VERSION.fetch_add(1, Ordering::Relaxed);
        }
        eprintln!("{line}");
    }

    fn flush(&self) {}
}

pub fn init_logging() -> LogBuffer {
    let level = match std::env::var("RUST_LOG")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "trace" => LevelFilter::Trace,
        "debug" => LevelFilter::Debug,
        "warn" | "warning" => LevelFilter::Warn,
        "error" => LevelFilter::Error,
        "off" => LevelFilter::Off,
        _ => LevelFilter::Info,
    };

    let logger = Box::new(RingLogger { level });
    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(level);
    }
    LogBuffer::global()
}
