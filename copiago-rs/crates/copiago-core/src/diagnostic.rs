//! Local diagnostics written to `diagnostic.log` in the data folder.
//!
//! Callers supply fixed event names, categories and measurements only. Never pass
//! clipboard content, file names, device names, serial numbers or paths: users copy
//! this log into public GitHub issues.

use std::{
    env, fmt,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use windows_sys::Win32::Storage::FileSystem::FILE_APPEND_DATA;

pub mod context;
pub mod health;

/// Current log file name inside the data folder.
pub const LOG_FILE: &str = "diagnostic.log";
/// The previous log after rotation. Kept so a report still covers the last session.
pub const OLD_LOG_FILE: &str = "diagnostic.old.log";
/// Rotate once the current log exceeds this size, bounding disk use to about twice it.
const MAX_LOG_BYTES: u64 = 512 * 1024;
const RETAINED_BYTES: u64 = 2 * (MAX_LOG_BYTES + 4096);

struct Log {
    path: PathBuf,
    start: Instant,
    /// Serializes writes and tracks the current file's size, so a long-running process
    /// rotates as it goes instead of only at startup.
    write: Mutex<WriteState>,
}

#[derive(Default)]
struct WriteState {
    size: u64,
    missed: u64,
    rotation_failed: bool,
}

static DIAGNOSTIC: OnceLock<Log> = OnceLock::new();

/// Opt in per process for reproducing a problem. Never relax redaction.
pub fn verbose() -> bool {
    static VERBOSE: OnceLock<bool> = OnceLock::new();
    *VERBOSE.get_or_init(|| {
        env::var_os("ICB_DIAGNOSTIC_VERBOSE").as_deref() == Some(std::ffi::OsStr::new("1"))
    })
}

/// Routine milestones that have a separate terminal event or summary.
pub fn detail(details: fmt::Arguments<'_>) {
    if verbose() {
        event(details);
    }
}

fn redirected_path() -> Option<PathBuf> {
    env::var_os("ICB_DIAGNOSTIC_FILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn open_log(path: PathBuf) -> &'static Log {
    DIAGNOSTIC.get_or_init(|| {
        let size = fs::metadata(&path).map_or(0, |metadata| metadata.len());
        Log {
            path,
            start: Instant::now(),
            write: Mutex::new(WriteState {
                size,
                ..Default::default()
            }),
        }
    })
}

/// Starts the host log. An explicit `ICB_DIAGNOSTIC_FILE` also enables events
/// from standalone probes before host initialization.
pub fn init(data_dir: &Path, version: &str) {
    let log = open_log(redirected_path().unwrap_or_else(|| data_dir.join(LOG_FILE)));
    if let Ok(mut state) = log.write.lock() {
        let line = format!(
            "{} event=log_opened version={version} verbose={}",
            utc_now(),
            verbose()
        );
        write_line(&log.path, &mut state, MAX_LOG_BYTES, &line);
    }
}

/// Appends one line to the host log or the explicitly requested probe log.
pub fn event(details: fmt::Arguments<'_>) {
    let Some(log) = DIAGNOSTIC.get().or_else(|| redirected_path().map(open_log)) else {
        return;
    };
    if let Ok(mut state) = log.write.lock() {
        let mut line = format!(
            "{} elapsed_ms={} {details}",
            utc_now(),
            log.start.elapsed().as_millis()
        );
        context::annotate(&mut line);
        write_line(&log.path, &mut state, MAX_LOG_BYTES, &line);
    }
}

/// Keep a count across failed writes, including when storage is temporarily unavailable.
/// No original payload is buffered. Report the gap when logging resumes.
fn write_line(path: &Path, state: &mut WriteState, limit: u64, line: &str) {
    if state.size >= limit {
        match fs::rename(path, old_path(path)) {
            Ok(()) => state.size = 0,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => state.size = 0,
            Err(_) => {
                // Do not append without bound while the previous file is locked.
                state.rotation_failed = true;
                state.missed = state.missed.saturating_add(1);
                return;
            }
        }
    }
    let note = if state.missed > 0 || state.rotation_failed {
        format!(
            " log_missed={} log_rotation_failed={}",
            state.missed, state.rotation_failed
        )
    } else {
        String::new()
    };
    if append(path, format_args!("{line}{note}")) {
        state.size += (line.len() + note.len() + 1) as u64;
        state.missed = 0;
        state.rotation_failed = false;
    } else {
        state.missed = state.missed.saturating_add(1);
    }
}

/// The current log path after initialization or the first redirected event.
pub fn log_path() -> Option<&'static Path> {
    DIAGNOSTIC.get().map(|log| log.path.as_path())
}

/// Scan both files only when a report is requested. Rotation happens before
/// the next write, so allow for a final line crossing each size threshold.
pub fn retained_lines() -> Vec<String> {
    recent_lines(usize::MAX, RETAINED_BYTES)
}

/// The last `max_lines` lines across the rotated and current log, oldest first.
///
/// Share one byte budget across both files, including line breaks.
pub fn recent_lines(max_lines: usize, max_bytes: u64) -> Vec<String> {
    let Some(log) = DIAGNOSTIC.get() else {
        return Vec::new();
    };
    let state = log.write.lock().unwrap_or_else(|p| p.into_inner());
    let mut lines = read_recent(&log.path, max_lines, max_bytes);
    if state.missed > 0 && max_lines > 0 {
        lines.push(format!(
            "event=log_write_failed log_missed={} log_rotation_failed={}",
            state.missed, state.rotation_failed
        ));
        trim_report(&mut lines, max_lines, max_bytes);
    }
    lines
}

fn read_recent(path: &Path, max_lines: usize, max_bytes: u64) -> Vec<String> {
    let mut lines = Vec::new();
    for file in [old_path(path).as_path(), path] {
        lines.extend(read_tail(file, max_bytes));
    }
    trim_report(&mut lines, max_lines, max_bytes);
    lines
}

fn trim_report(lines: &mut Vec<String>, max_lines: usize, mut remaining: u64) {
    let keep = lines
        .iter()
        .rev()
        .take(max_lines)
        .take_while(|line| {
            let Some(left) = remaining.checked_sub(line.len() as u64 + 1) else {
                return false;
            };
            remaining = left;
            true
        })
        .count();
    lines.drain(..lines.len() - keep);
}

pub fn install_crash_hook(data_dir: &Path, version: &'static str) {
    let path = data_dir.join("crash.log");
    std::panic::set_hook(Box::new(move |info| {
        // A panic message may include data. Record only the source-file name and position.
        let (file, line, column) = info.location().map_or(("unknown", 0, 0), |location| {
            let file = Path::new(location.file())
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("unknown");
            (file, location.line(), location.column())
        });
        let _ = append(
            &path,
            format_args!("version={version} file={file} line={line} column={column}"),
        );
        // Bypass the write lock: the panicking thread may already hold it.
        if let Some(log) = DIAGNOSTIC.get() {
            let _ = append(
                &log.path,
                format_args!(
                    "{} event=panic file={file} line={line} column={column}",
                    utc_now()
                ),
            );
        }
    }));
}

fn old_path(path: &Path) -> PathBuf {
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(LOG_FILE))
    {
        path.with_file_name(OLD_LOG_FILE)
    } else {
        path.with_added_extension("old")
    }
}

fn read_tail(path: &Path, max_bytes: u64) -> Vec<String> {
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let length = file.metadata().map_or(0, |metadata| metadata.len());
    let start = length.saturating_sub(max_bytes);
    // Keep a full first line if the byte limit falls exactly on a line boundary.
    let offset = start.saturating_sub(1);
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.take(length - offset).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    // Discard the extra byte and any partial first line it belongs to.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    lines
}

fn append(path: &Path, details: fmt::Arguments<'_>) -> bool {
    OpenOptions::new()
        .create(true)
        .append(true)
        .access_mode(FILE_APPEND_DATA)
        .open(path)
        .and_then(|mut file| file.write_all(format!("{details}\n").as_bytes()))
        .is_ok()
}

/// UTC wall-clock time, so lines from different users line up with their reports.
fn utc_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    format_utc(seconds)
}

/// Formats Unix seconds as `YYYY-MM-DDTHH:MM:SSZ` without a date library.
fn format_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Howard Hinnant's days-to-civil conversion, valid for the proleptic Gregorian calendar.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDir;

    #[test]
    fn report_scan_includes_the_start_of_the_previous_file_after_rotation() {
        let dir = TestDir::new();
        let path = dir.path().join(LOG_FILE);
        let mut state = WriteState::default();
        let problem = "2026-12-17T12:00:00Z event=pair_failed error=Timeout";
        let row = "2026-12-17T12:01:00Z elapsed_ms=60000 event=connected transport=wifi\n";
        let fill = row.repeat(MAX_LOG_BYTES as usize / row.len());
        write_line(&path, &mut state, MAX_LOG_BYTES, problem);
        write_line(&path, &mut state, MAX_LOG_BYTES, &fill);
        write_line(&path, &mut state, MAX_LOG_BYTES, "event=log_opened");
        write_line(&path, &mut state, MAX_LOG_BYTES, &fill);
        assert!(old_path(&path).exists());
        let lines = read_recent(&path, usize::MAX, RETAINED_BYTES);
        assert_eq!(lines.first().unwrap(), problem);
        assert!(lines.iter().any(|line| line == "event=log_opened"));
        assert_eq!(
            lines.iter().filter(|line| *line == row.trim_end()).count(),
            2 * (MAX_LOG_BYTES as usize / row.len())
        );
    }

    #[test]
    fn blocked_rotation_caps_writes_and_reports_the_gap_on_recovery() {
        let dir = TestDir::new();
        let path = dir.path().join(LOG_FILE);
        let previous = old_path(&path);
        fs::create_dir(&previous).unwrap();
        let mut state = WriteState::default();
        write_line(&path, &mut state, 1, "first");
        write_line(&path, &mut state, 1, "blocked");
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\n");
        fs::remove_dir(previous).unwrap();
        write_line(&path, &mut state, 1, "back");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "back log_missed=1 log_rotation_failed=true\n"
        );
    }

    #[test]
    fn logs_recover_with_a_gap_count_and_preserve_complete_lines_across_rotation() {
        let dir = TestDir::new();
        let path = dir.path().join("logs").join(LOG_FILE);
        let mut state = WriteState::default();
        write_line(&path, &mut state, 1024, "missed-1");
        write_line(&path, &mut state, 1024, "missed-2");
        assert_eq!(state.missed, 2);
        fs::create_dir(path.parent().unwrap()).unwrap();
        write_line(&path, &mut state, 1024, "event=back");
        assert_eq!(state.missed, 0);
        assert!(fs::read_to_string(&path).unwrap().contains("log_missed=2"));
        write_line(&path, &mut state, 1024, "previous");
        write_line(&path, &mut state, 1, "current");
        assert_eq!(read_recent(&path, 2, 17), ["previous", "current"]);
        assert_eq!(read_recent(&path, 2, 16), ["current"]);
        assert_eq!(read_recent(&path, 2, 8), ["current"]);
        assert_eq!(read_recent(&path, 1, 1024), ["current"]);
        assert!(read_recent(&path, 0, 1024).is_empty());
    }
}
