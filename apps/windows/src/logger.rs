use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use sub_core::AppConfig;

const MAX_LOG_BYTES: u64 = 512 * 1024;

static LOG_FILE: OnceLock<Mutex<Option<fs::File>>> = OnceLock::new();

pub fn init_logger() {
    let _ = LOG_FILE.get_or_init(|| {
        let dir = AppConfig::app_data_dir();
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("livesub.log");
        let truncate = fs::metadata(&path)
            .map(|m| m.len() > MAX_LOG_BYTES)
            .unwrap_or(false);
        let mut opts = OpenOptions::new();
        opts.create(true).write(true);
        if truncate {
            opts.truncate(true);
        } else {
            opts.append(true);
        }
        Mutex::new(opts.open(&path).ok())
    });
    log_line("=== LiveSub session started ===");
}

pub fn log_line(msg: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{}] {}\n", ts, msg);
    if let Some(lock) = LOG_FILE.get() {
        if let Ok(mut guard) = lock.lock() {
            if let Some(ref mut file) = *guard {
                let _ = file.write_all(line.as_bytes());
                let _ = file.flush();
            }
        }
    }
}
