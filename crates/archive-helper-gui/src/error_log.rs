use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::settings::AppSettings;

static LOG_MUTEX: Mutex<()> = Mutex::new(());

/// Returns the path to `%APPDATA%\ArchiveHelper\error.log` when `APPDATA` is set.
pub fn log_path() -> Option<PathBuf> {
    Some(AppSettings::app_dir()?.join("error.log"))
}

/// Appends a timestamped single-line error entry to `%APPDATA%\ArchiveHelper\error.log`.
///
/// Logging failures are silently ignored so error reporting never interferes with app flow.
pub fn append_entry(context: &str, message: &str) {
    let Some(path) = log_path() else {
        return;
    };
    let _ = append_entry_to(&path, context, message);
}

fn append_entry_to(path: &Path, context: &str, message: &str) -> std::io::Result<()> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ts = format_utc_timestamp(secs);
    let line = format!("[{ts}] [{context}] {}\n", sanitize_single_line(message));

    let _guard = LOG_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

fn sanitize_single_line(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut prev_ws = false;
    for ch in message.chars() {
        if ch == '\r' || ch == '\n' {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            prev_ws = ch.is_whitespace();
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn format_utc_timestamp(secs_since_epoch: u64) -> String {
    let days = (secs_since_epoch / 86_400) as i64;
    let time_of_day = secs_since_epoch % 86_400;
    let hour = time_of_day / 3_600;
    let minute = (time_of_day % 3_600) / 60;
    let second = time_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "archive-helper-error-log-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn test_format_utc_timestamp() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_709_251_199), "2024-02-29T23:59:59Z");
        assert_eq!(format_utc_timestamp(1_709_251_200), "2024-03-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_798_327_604), "2026-12-26T23:26:44Z");
    }

    #[test]
    fn test_append_entry_to_creates_and_appends_single_line() {
        let dir = unique_temp_dir("append");
        let log_file = dir.join("nested").join("error.log");

        append_entry_to(&log_file, "zip", "C:\\a\\b: disk full\r\nretry failed").unwrap();
        append_entry_to(&log_file, "unzip", "C:\\c\\d.zip: corrupt archive").unwrap();

        let contents = fs::read_to_string(&log_file).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("] [zip] C:\\a\\b: disk full retry failed"));
        assert!(lines[1].ends_with("] [unzip] C:\\c\\d.zip: corrupt archive"));
        assert!(lines[0].starts_with('[') && lines[0].contains("Z] "));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_sanitize_single_line_collapses_newlines() {
        assert_eq!(sanitize_single_line("line1\r\n\r\nline2\n"), "line1 line2");
        assert_eq!(sanitize_single_line("  hello  "), "hello");
    }
}
