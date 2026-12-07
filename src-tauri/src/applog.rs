//! whisper.cpp's and ggml's messages, which otherwise go to a stderr nobody
//! sees when the app is started from Finder or the Start menu. They are
//! written to a log file (on macOS ~/Library/Logs/com.plumppu.heankieli/heankieli.log)
//! and the last warnings and errors are kept, so a failure can say why.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

struct Logger {
    file: Mutex<Option<File>>,
    recent: Mutex<VecDeque<String>>,
}

static LOGGER: Logger = Logger { file: Mutex::new(None), recent: Mutex::new(VecDeque::new()) };
static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let msg = r.args().to_string();
        let msg = msg.trim_end();
        if msg.is_empty() {
            return;
        }
        let line = format!("{:5} {msg}", r.level());
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{line}");
        }
        if cfg!(debug_assertions) {
            eprintln!("{line}");
        }
        if r.level() <= log::Level::Warn {
            let mut q = self.recent.lock().unwrap();
            if q.len() >= 12 {
                q.pop_front();
            }
            q.push_back(msg.to_string());
        }
    }

    fn flush(&self) {
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let _ = f.flush();
        }
    }
}

/// Start logging to `dir/heankieli.log` (a fresh file each run).
pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("heankieli.log");
    *LOGGER.file.lock().unwrap() = File::create(&path).ok();
    *PATH.lock().unwrap() = Some(path);
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    whisper_rs::install_logging_hooks();
    log::info!("PlumppuVox Heänkieli {} on {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);
}

/// Forget earlier warnings, so the next error only mentions what happened since.
pub fn clear_recent() {
    LOGGER.recent.lock().unwrap().clear();
}

/// The warnings and errors since the last clear, for an error message.
pub fn recent() -> String {
    LOGGER.recent.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
}

pub fn path() -> Option<PathBuf> {
    PATH.lock().unwrap().clone()
}
