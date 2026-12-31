//! Everything TinyWispr does that is not a window.

pub mod control;
pub mod flow;
pub mod history;
pub mod language;
pub mod packs;
pub mod recognizer;
pub mod settings;
pub mod text;
pub mod wav;
#[cfg(windows)]
pub mod win;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;

const LOG_MAX_BYTES: u64 = 256 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Return TinyWispr's data directory: `TINYWISPR_DATA` if set and non-empty,
/// else `%LOCALAPPDATA%\TinyWispr` on Windows (or a local fallback elsewhere).
pub fn data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("TINYWISPR_DATA") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        // Not `TinyWispr`: that is where the installer puts the program. This is the folder it offers to
        // delete when uninstalling.
        return PathBuf::from(local).join("io.github.mehashonhold.tinywispr");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".tinywispr");
    }
    std::env::temp_dir().join("TinyWispr")
}

/// Append a log line to `<data_dir>/log.txt`, rotating once at 256 KB.
/// Callers must never pass dictated text to this function.
pub fn log_to(data_dir: &Path, level: &str, message: &str) {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = fs::create_dir_all(data_dir);
    let path = data_dir.join("log.txt");

    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= LOG_MAX_BYTES
    {
        let backup = data_dir.join("log.txt.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let clean = message.replace(['\r', '\n'], " ");
        let _ = writeln!(f, "[{ts}] {level}: {clean}");
    }
}

pub fn log_info(message: &str) {
    log_to(&data_dir(), "INFO", message);
}

pub fn log_warn(message: &str) {
    log_to(&data_dir(), "WARN", message);
}

pub fn log_error(message: &str) {
    log_to(&data_dir(), "ERROR", message);
}

/// The text of a panic if it is fixed in the code. A formatted one may quote what was dictated (Rust's
/// string slicing does), and that must not reach the log.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> &'static str {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .unwrap_or("details left out, see the location")
}

/// Atomically serialize `value` as pretty JSON: write to `<path>.tmp`, flush, sync, and rename.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_vec_pretty(value)
        .map_err(|e| format!("cannot serialize {}: {e}", path.display()))?;

    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", path.display()));
    }

    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", path.display())
    })
}

/// Read JSON from `path`; if missing return `T::default()`.
/// If unreadable or malformed, rename the file to `<path>.bad` and return `T::default()`.
pub fn read_json_or_recover<T: DeserializeOwned + Default>(path: &Path) -> T {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(_) => {
            rename_to_bad(path);
            return T::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            rename_to_bad(path);
            T::default()
        }
    }
}

/// An error for a file that is there but cannot be read as `T`.
pub(crate) fn check_json<T: DeserializeOwned>(path: &Path) -> Result<(), String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<T>(&bytes)
            .map(drop)
            .map_err(|_| format!("{name} is damaged.")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(format!("{name} could not be read.")),
    }
}

fn rename_to_bad(path: &Path) {
    let mut bad_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    bad_name.push(".bad");
    let bad = path.with_file_name(bad_name);
    let _ = fs::remove_file(&bad);
    let _ = fs::rename(path, &bad);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rotates_once_at_256kb() {
        let dir = std::env::temp_dir().join(format!("tinywispr-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // Pre-fill log.txt just over 256 KB.
        let path = dir.join("log.txt");
        fs::write(&path, vec![b'x'; LOG_MAX_BYTES as usize + 10]).expect("seed");
        log_to(&dir, "INFO", "rotated entry");

        assert!(dir.join("log.txt.1").exists());
        let current = fs::read_to_string(&path).expect("read");
        assert!(current.contains("rotated entry"));
        assert!(current.len() < 1024);

        let _ = fs::remove_dir_all(&dir);
    }
}
