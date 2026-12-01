//! Minimal logger: stderr plus `<app log dir>/agent.log`, so issues are inspectable
//! even when the app was not started from a terminal.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

static FILE: OnceLock<PathBuf> = OnceLock::new();

pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("agent.log");
    // Start each run with a fresh file; keep the previous one for comparison.
    let _ = std::fs::rename(&path, dir.join("agent.prev.log"));
    let _ = FILE.set(path);
}

pub fn write(msg: &str) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let line = format!("[{secs:.3}] {msg}");
    eprintln!("{line}");
    if let Some(path) = FILE.get() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}
