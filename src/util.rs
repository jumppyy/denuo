//! Small helpers shared by every module: clock, wide strings, folders, names.

use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_LocalAppData, FOLDERID_Videos, KF_FLAG_DEFAULT};

/// 100-nanosecond units per second (the unit Windows media APIs use).
pub const HNS_PER_SEC: i64 = 10_000_000;

/// Audio sample rate used for every track.
pub const AUDIO_RATE: i64 = 48_000;

/// Samples per AAC frame.
pub const AAC_FRAME: i64 = 1024;

static QPC_FREQ: OnceLock<i64> = OnceLock::new();

/// Monotonic time in 100 ns units, from the same clock Windows uses for
/// capture and audio timestamps.
pub fn now_hns() -> i64 {
    let freq = *QPC_FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    });
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    // Split to avoid overflow on long uptimes.
    (c / freq) * HNS_PER_SEC + (c % freq) * HNS_PER_SEC / freq
}

/// Turn a UTF-16 buffer (possibly NUL-terminated) into a String.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// %USERPROFILE%\Videos\Denuo
pub fn default_clips_dir() -> PathBuf {
    known_folder(&FOLDERID_Videos)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Denuo")
}

/// %LOCALAPPDATA%\Denuo
pub fn data_dir() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Denuo")
}

/// %LOCALAPPDATA%\Denuo\buffer
pub fn default_buffer_dir() -> PathBuf {
    data_dir().join("buffer")
}

/// "2026-12-21_20-31-05" in local time.
pub fn timestamp_for_filename() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// Program name -> file name: drops ".exe" and unsafe characters.
pub fn safe_name(s: &str) -> String {
    let stem = match s.len().checked_sub(4).and_then(|i| s.split_at_checked(i)) {
        Some((stem, ext)) if ext.eq_ignore_ascii_case(".exe") => stem,
        _ => s,
    };
    let cleaned: String = stem
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim().to_string();
    if trimmed.is_empty() {
        "clip".into()
    } else {
        trimmed
    }
}

static LOG_FILE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

/// %LOCALAPPDATA%\Denuo\denuo.log
pub fn log_path() -> PathBuf {
    data_dir().join("denuo.log")
}

/// Start writing log lines to the log file (started fresh when over 1 MB).
pub fn open_log() {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let too_big = std::fs::metadata(&path).map(|m| m.len() > 1 << 20).unwrap_or(false);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(!too_big)
        .write(true)
        .truncate(too_big)
        .open(&path)
        .ok();
    *LOG_FILE.lock().unwrap() = file;
}

/// Print a line and add it to the log file.
pub fn log_line(text: &str) {
    let t = unsafe { GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, text
    );
    println!("{line}");
    if let Some(f) = LOG_FILE.lock().unwrap().as_mut() {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

/// Log a status line (console in debug builds, plus the log file).
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        $crate::util::log_line(&format!($($arg)*));
    }};
}

#[cfg(test)]
mod tests {
    use super::safe_name;

    #[test]
    fn names() {
        assert_eq!(safe_name("cs2.exe"), "cs2");
        assert_eq!(safe_name("GAME.EXE"), "GAME");
        assert_eq!(safe_name("League of Legends.exe"), "League of Legends");
        assert_eq!(safe_name("a.b:c"), "a_b_c");
        assert_eq!(safe_name(".exe"), "clip");
    }
}
