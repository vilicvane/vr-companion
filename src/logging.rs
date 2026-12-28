use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_LOG_BYTES: u64 = 1024 * 1024;

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

struct Logger {
    path: PathBuf,
}

pub fn data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.is_empty()
    {
        return PathBuf::from(local).join("vr-companion");
    }

    std::env::temp_dir().join("vr-companion")
}

pub fn log_path() -> PathBuf {
    data_dir().join("vr-companion.log")
}

pub fn init() {
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);

    let path = log_path();
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() > MAX_LOG_BYTES
    {
        let backup = dir.join("vr-companion.log.old");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }

    let _ = LOGGER.set(Mutex::new(Logger { path }));
}

pub fn write_line(level: &str, message: &str) {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let line = format!("[{ms}] [{level}] {message}\n");

    if let Some(lock) = LOGGER.get()
        && let Ok(logger) = lock.lock()
        && let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&logger.path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::logging::write_line("INFO", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::logging::write_line("WARN", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::logging::write_line("ERROR", &format!($($arg)*))
    };
}
