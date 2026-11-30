use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 1_048_576;

static LOGGER: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

/// Inicializa o caminho do arquivo de log em `%LOCALAPPDATA%\VoxChannel\vox-channel.log`.
pub fn init(log_path: PathBuf) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let lock = LOGGER.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(log_path);
    }
}

pub fn log(level: &str, msg: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{ts}] [{level}] {msg}\n");

    #[cfg(debug_assertions)]
    eprint!("{line}");

    let Some(lock) = LOGGER.get() else {
        return;
    };
    let Ok(guard) = lock.lock() else {
        return;
    };
    let Some(path) = guard.as_ref() else {
        return;
    };

    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_BYTES {
            let backup = path.with_extension("log.old");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(path, &backup);
        }
    }

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn info(msg: &str) {
    log("INFO", msg);
}

pub fn warn(msg: &str) {
    log("WARN", msg);
}

pub fn error(msg: &str) {
    log("ERROR", msg);
}
