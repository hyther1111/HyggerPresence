//! Hygger Presence - foundation: paths, constants, logging, crash hook, time formatting/parsing.
//!
//! 1:1 port of `hp2/core.py` and `main.py:_enable_crash_log()`.

use chrono::Local;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::backtrace::Backtrace;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

// ====================== CONFIG CONSTANTS ======================

/// Match `hp2/core.py:39` (bump on every release to match the GitHub tag).
pub const APP_VERSION: &str = "2.4.14";
pub const GITHUB_REPO: &str = "hyther1111/HyggerPresence";

pub const DATA_DIR_NAME: &str = "HyggerPresence";
pub const DATA_FILES: &[&str] = &[
    "games.json",
    "config.json",
    "stats.db",
    "presence_debug.log",
];

pub const DEFAULT_CLIENT_ID: &str = "";
pub const DEBUG_LOG_MAX_BYTES: u64 = 1024 * 1024;

pub const SMART_TIME_FORMAT: &str =
    "{h?}{h}h {mm}m {ss}s{/h}{!h}{m?}{m}m {ss}s{/m}{!m}{s}s{/!m}{/!h}";

/// Status tick (focus/idle/UI). Paused<->Reading is also driven by hooks (usually << 1s).
pub const POLL_INTERVAL: u64 = 1;
/// Full process list scan interval in seconds.
pub const PROCESS_SCAN_INTERVAL: u64 = 3;
/// How long a process snapshot may be reused (seconds).
pub const PROCESS_SNAPSHOT_MAX_AGE: f64 = 2.5;

pub const UI_SCALE: f64 = 1.0;
pub const UI_FONT_SCALE: f64 = 1.0;
pub const SYSTEM_DPI: f64 = 96.0;
/// Seconds without input -> Idle while focused (core.py default).
pub const IDLE_THRESHOLD: u64 = 60;

/// Core-level default templates (`hp2/core.py:180-205`).
pub fn default_templates_core() -> Value {
    json!({
        "Reading": {
            "name": "{title}",
            "name_enabled": true,
            "details": "{developer} | {year}",
            "details_enabled": true,
            "state": "{status} \u{2022} Total {total_time}",
            "state_enabled": true,
        },
        "Paused": {
            "name": "{title}",
            "name_enabled": true,
            "details": "{developer} | {year}",
            "details_enabled": true,
            "state": "{status} \u{2022} Session {session_time} \u{2022} Total {total_time}",
            "state_enabled": true,
        },
        "Idle": {
            "name": "{title}",
            "name_enabled": true,
            "details": "{developer} | {year}",
            "details_enabled": true,
            "state": "{status} \u{2022} Session {session_time} \u{2022} Total {total_time}",
            "state_enabled": true,
        },
    })
}

/// Core-level default presence options (`hp2/core.py:207-221`).
pub fn default_presence_opts() -> Value {
    json!({
        "large_image_mode": "vndb",
        "custom_large_image": "",
        "large_text": "{title}",
        "small_image_mode": "none",
        "custom_small_image": "",
        "small_text": "",
        "show_timer": true,
        "button_enabled": true,
        "button_label": "View on VNDB",
        "button_url": "https://vndb.org/{vndb}",
        "session_time_format": SMART_TIME_FORMAT,
        "total_time_format": SMART_TIME_FORMAT,
        "debug_log": false,
    })
}

/// Default update preferences (`hp2/core.py:225-229`).
pub fn default_update_opts() -> Value {
    json!({
        "auto_check": true,
        "notify_startup": true,
        "skip_version": "",
    })
}

// ====================== PATHS & MIGRATION ======================

/// Folder the program itself lives in (read-only for data).
pub fn resolve_install_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Resolve the data directory (`%APPDATA%\HyggerPresence` on Windows, or `HYGGER_DATA_DIR`),
/// creating it and running the one-time migration from `install_dir` if needed.
pub fn resolve_base_dir(
    override_env: Option<&str>,
    appdata_env: Option<&str>,
    localappdata_env: Option<&str>,
    install_dir: &Path,
) -> PathBuf {
    let mut target = if let Some(ov) = override_env.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(ov)
    } else if cfg!(windows) {
        let root = appdata_env
            .filter(|s| !s.is_empty())
            .or_else(|| localappdata_env.filter(|s| !s.is_empty()));
        match root {
            Some(r) => PathBuf::from(r).join(DATA_DIR_NAME),
            None => user_home_dir().join(format!(".{DATA_DIR_NAME}")),
        }
    } else {
        user_home_dir().join(".config").join(DATA_DIR_NAME)
    };

    if fs::create_dir_all(&target).is_err() {
        target = install_dir.to_path_buf();
    }
    migrate_if_needed(install_dir, &target);
    target
}

fn user_home_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.is_empty() {
            return PathBuf::from(profile);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(".")
}

/// Copy data files left next to the program into the target folder, once.
/// Skips if `source == target` or `target/games.json` already exists.
pub fn migrate_if_needed(source: &Path, target: &Path) -> Vec<String> {
    if source == target {
        return Vec::new();
    }
    if target.join("games.json").exists() {
        return Vec::new();
    }
    let mut moved = Vec::new();
    for &name in DATA_FILES {
        let candidate = source.join(name);
        if !candidate.exists() {
            continue;
        }
        let dest = target.join(name);
        if dest.exists() {
            continue;
        }
        if name == "stats.db" {
            if let Some(imported) = crate::store::import_file_into(&candidate, target) {
                moved.push(imported);
            }
        } else if fs::read(&candidate).and_then(|bytes| crate::store::replace_bytes(&dest, &bytes)).is_ok() {
            moved.push(name.to_string());
        }
    }
    if !moved.is_empty() {
        // Log directly to the target's debug log (if debug is enabled)
        let log_path = target.join("presence_debug.log");
        debug_log_to(
            &log_path,
            is_debug_enabled(),
            DEBUG_LOG_MAX_BYTES,
            &format!("migrated {} from {}", moved.join(", "), source.display()),
        );
    }
    moved
}

pub static INSTALL_DIR: LazyLock<PathBuf> = LazyLock::new(resolve_install_dir);

pub static APP_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    let override_env = std::env::var("HYGGER_DATA_DIR").ok();
    let appdata = std::env::var("APPDATA").ok();
    let localappdata = std::env::var("LOCALAPPDATA").ok();
    resolve_base_dir(
        override_env.as_deref(),
        appdata.as_deref(),
        localappdata.as_deref(),
        &INSTALL_DIR,
    )
});

pub static BUNDLE_DIR: LazyLock<PathBuf> = LazyLock::new(|| INSTALL_DIR.clone());

pub fn games_file() -> PathBuf {
    APP_DIR.join("games.json")
}

pub fn config_file() -> PathBuf {
    APP_DIR.join("config.json")
}

pub fn stats_file() -> PathBuf {
    APP_DIR.join("stats.db")
}

pub fn debug_log_file() -> PathBuf {
    APP_DIR.join("presence_debug.log")
}

pub fn crash_log_file() -> PathBuf {
    APP_DIR.join("crash.log")
}

// ====================== DEBUG LOGGING ======================

/// Parse `HYGGER_DEBUG` env value identically to `hp2/core.py:132-133`.
pub fn parse_debug_env(val: Option<&str>) -> bool {
    let s = val.unwrap_or("").trim().to_ascii_lowercase();
    !matches!(s.as_str(), "" | "0" | "false" | "no" | "off")
}

pub static DEBUG_ENV_DEFAULT: LazyLock<bool> = LazyLock::new(|| {
    let val = std::env::var("HYGGER_DEBUG").ok();
    parse_debug_env(val.as_deref())
});

static DEBUG_LOG_ENABLED: LazyLock<AtomicBool> =
    LazyLock::new(|| AtomicBool::new(*DEBUG_ENV_DEFAULT));

static DEBUG_WRITER: LazyLock<std::sync::mpsc::SyncSender<String>> = LazyLock::new(|| {
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(512);
    let _ = std::thread::Builder::new().name("hp-debug-log".into()).spawn(move || {
        for msg in rx { debug_log_to(&debug_log_file(), true, DEBUG_LOG_MAX_BYTES, &msg); }
    });
    tx
});

/// Turn the debug log on/off at runtime.
pub fn set_debug_enabled(value: bool) {
    DEBUG_LOG_ENABLED.store(value, Ordering::SeqCst);
}

pub fn is_debug_enabled() -> bool {
    DEBUG_LOG_ENABLED.load(Ordering::SeqCst)
}

/// Write a timestamped line to `presence_debug.log` with 1 MB rotation.
pub fn debug_log(msg: &str) {
    if is_debug_enabled() {
        let _ = DEBUG_WRITER.try_send(msg.to_owned());
    }
}

/// Parameterized helper for writing to an arbitrary log file with size-based rotation.
pub fn debug_log_to(log_path: &Path, enabled: bool, max_bytes: u64, msg: &str) {
    if !enabled {
        return;
    }
    if let Ok(meta) = fs::metadata(log_path) {
        if meta.len() > max_bytes {
            let _ = fs::remove_file(log_path);
        }
    }
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match OpenOptions::new().create(true).append(true).open(log_path) {
        Ok(mut file) => {
            let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(file, "{ts} {msg}");
        }
        Err(err) => {
            eprintln!(
                "[hygger-presence] debug_log write failed ({}): {err} | {msg}",
                log_path.display()
            );
        }
    }
}

// ====================== CRASH LOG PANIC HOOK ======================

/// Append crash diagnostics to `crash_path` (`%APPDATA%\HyggerPresence\crash.log`).
pub fn write_crash_entry(crash_path: &Path, payload: &str, location: Option<&str>, backtrace: &str) {
    if let Some(parent) = crash_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(crash_path) {
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
        let loc = location.unwrap_or("<unknown location>");
        let _ = writeln!(file, "=== CRASH {ts} (v{APP_VERSION}) ===");
        let _ = writeln!(file, "Location: {loc}");
        let _ = writeln!(file, "Panic: {payload}");
        let _ = writeln!(file, "Backtrace:\n{backtrace}");
        let _ = writeln!(file);
        let _ = file.flush();
    }
}

/// Stack-only timestamp used by the heap-free native exception crash logger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCrashTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// Format a native Windows SEH crash entry directly into a caller-provided stack buffer
/// with zero heap allocations (safe even when the NT process heap is corrupted).
pub fn format_native_crash_entry(
    buf: &mut [u8],
    ts: NativeCrashTime,
    code: u32,
    addr: usize,
    tid: u32,
    module_basename: &str,
    module_offset: Option<usize>,
) -> usize {
    struct StackWriter<'a> {
        buf: &'a mut [u8],
        pos: usize,
    }
    impl<'a> std::fmt::Write for StackWriter<'a> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let bytes = s.as_bytes();
            let avail = self.buf.len().saturating_sub(self.pos);
            let n = bytes.len().min(avail);
            self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
            self.pos += n;
            Ok(())
        }
    }
    use std::fmt::Write as _;
    let mut w = StackWriter { buf, pos: 0 };
    let _ = writeln!(
        w,
        "=== NATIVE CRASH {:04}-{:02}-{:02} {:02}:{:02}:{:02} (v{APP_VERSION}) ===",
        ts.year, ts.month, ts.day, ts.hour, ts.minute, ts.second
    );
    let _ = writeln!(w, "Exception: 0x{code:08X} at 0x{addr:016X} (tid={tid})");
    match module_offset {
        Some(off) if !module_basename.is_empty() => {
            let _ = writeln!(w, "Module: {module_basename}+0x{off:X}");
        }
        _ => {
            let _ = writeln!(w, "Module: <unknown>");
        }
    }
    let _ = writeln!(w);
    w.pos
}

#[cfg(windows)]
mod win_seh {
    use super::{format_native_crash_entry, NativeCrashTime};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HMODULE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, WriteFile, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS,
    };
    use windows::Win32::System::Diagnostics::Debug::{
        SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::System::Threading::GetCurrentThreadId;

    static CRASH_PATH_WIDE: OnceLock<Vec<u16>> = OnceLock::new();
    static IN_CRASH_HANDLER: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn unhandled_exception_filter(info: *const EXCEPTION_POINTERS) -> i32 {
        if IN_CRASH_HANDLER.swap(true, Ordering::AcqRel) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let Some(path_wide) = CRASH_PATH_WIDE.get() else {
            return EXCEPTION_CONTINUE_SEARCH;
        };

        let (code, addr) = if !info.is_null() {
            let rec = (*info).ExceptionRecord;
            if !rec.is_null() {
                ((*rec).ExceptionCode.0 as u32, (*rec).ExceptionAddress as usize)
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };

        // Resolve faulting module basename & relative offset using stack buffers only
        // (zero heap allocations and no full personal directory paths).
        let mut mod_utf8 = [0u8; 128];
        let mut mod_len = 0usize;
        let mut mod_offset: Option<usize> = None;
        if addr != 0 {
            let mut hmod = HMODULE::default();
            let ok = GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(addr as *const u16),
                &mut hmod,
            )
            .is_ok();
            if ok && !hmod.0.is_null() {
                let base = hmod.0 as usize;
                if addr >= base {
                    mod_offset = Some(addr - base);
                }
                let mut wpath = [0u16; 260];
                let n = GetModuleFileNameW(hmod, &mut wpath) as usize;
                let n = n.min(wpath.len());
                let mut start = 0usize;
                for (i, &ch) in wpath[..n].iter().enumerate() {
                    if ch == b'\\' as u16 || ch == b'/' as u16 {
                        start = i + 1;
                    }
                }
                for &ch in &wpath[start..n] {
                    if mod_len >= mod_utf8.len() {
                        break;
                    }
                    mod_utf8[mod_len] = if (0x20..=0x7E).contains(&ch) {
                        ch as u8
                    } else {
                        b'?'
                    };
                    mod_len += 1;
                }
            }
        }
        let mod_name = std::str::from_utf8(&mod_utf8[..mod_len]).unwrap_or("");

        let st = GetLocalTime();
        let ts = NativeCrashTime {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
            second: st.wSecond,
        };
        let tid = GetCurrentThreadId();

        let mut out = [0u8; 512];
        let written_len = format_native_crash_entry(&mut out, ts, code, addr, tid, mod_name, mod_offset);

        if let Ok(h) = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_APPEND_DATA.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            if h != INVALID_HANDLE_VALUE {
                let mut written: u32 = 0;
                let _ = WriteFile(h, Some(&out[..written_len]), Some(&mut written), None);
                let _ = CloseHandle(h);
            }
        }

        EXCEPTION_CONTINUE_SEARCH
    }

    pub fn install(crash_path: &Path) {
        let _ = CRASH_PATH_WIDE.get_or_init(|| {
            crash_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        });
        unsafe {
            SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
        }
    }
}

/// Install a process-wide panic hook (and Windows SEH filter) writing crash diagnostics to `APP_DIR/crash.log`.
pub fn install_crash_log() {
    let crash_path = crash_log_file();
    if let Some(parent) = crash_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    #[cfg(windows)]
    win_seh::install(&crash_path);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let bt = Backtrace::force_capture().to_string();
        write_crash_entry(&crash_path, &payload, loc.as_deref(), &bt);
        prev(info);
    }));
}

// ====================== TIME FORMATTING & PARSING ======================

static RE_INV_H: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\{!h\}(.*?)\{/!h\}").unwrap());
static RE_INV_M: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\{!m\}(.*?)\{/!m\}").unwrap());
static RE_INV_S: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\{!s\}(.*?)\{/!s\}").unwrap());

static RE_COND_H: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\{h\?\}(.*?)\{/h\}").unwrap());
static RE_COND_M: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\{m\?\}(.*?)\{/m\}").unwrap());
static RE_COND_S: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\{s\?\}(.*?)\{/s\}").unwrap());

static RE_COLON_TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+:\d{1,2}(:\d{1,2})?$").unwrap());
static RE_UNIT_TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)([hms]?)").unwrap());

fn apply_inv(text: &str, re: &Regex, value: u64) -> String {
    re.replace_all(text, |caps: &Captures| {
        if value == 0 {
            caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string()
        } else {
            String::new()
        }
    })
    .into_owned()
}

fn apply_cond(text: &str, re: &Regex, value: u64) -> String {
    re.replace_all(text, |caps: &Captures| {
        if value > 0 {
            caps.get(1).map(|m| m.as_str()).unwrap_or("").to_string()
        } else {
            String::new()
        }
    })
    .into_owned()
}

/// Format seconds using a template. Exact 1:1 port of `hp2/core.py:format_time()`.
///
/// Basic placeholders (longer tokens first):
///   `{hh}` `{mm}` `{ss}` — zero-padded (`03`, `15`, `02`)
///   `{h}`  `{m}`  `{s}`  — no leading zero (`3`, `15`, `2`)
///
/// Conditional blocks:
///   `{h?}...{/h}`  — include `...` only if hours > 0 (same for `m`/`s`)
///   `{!h}...{/!h}` — include `...` only if hours == 0 (same for `m`/`s`)
///
/// Convenience tokens (value + trailing colon, only if > 0):
///   `{h:}` `{hh:}` `{m:}` `{mm:}` `{s:}` `{ss:}`
pub fn format_time(seconds: f64, fmt: Option<&str>) -> String {
    let secs: u64 = if seconds.is_nan() || seconds <= 0.0 {
        0
    } else {
        seconds as u64
    };
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;

    let trimmed = fmt.unwrap_or("").trim();
    let template = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        SMART_TIME_FORMAT
    } else {
        trimmed
    };

    if template == SMART_TIME_FORMAT {
        return match (h, m) {
            (0, 0) => format!("{s}s"),
            (0, _) => format!("{m}m {s:02}s"),
            _ => format!("{h}h {m:02}m {s:02}s"),
        };
    }
    let mut result = template.to_string();
    result = apply_inv(&result, &RE_INV_H, h);
    result = apply_inv(&result, &RE_INV_M, m);
    result = apply_inv(&result, &RE_INV_S, s);
    result = apply_cond(&result, &RE_COND_H, h);
    result = apply_cond(&result, &RE_COND_M, m);
    result = apply_cond(&result, &RE_COND_S, s);

    result = result.replace("{hh:}", &if h > 0 { format!("{h:02}:") } else { String::new() });
    result = result.replace("{h:}", &if h > 0 { format!("{h}:") } else { String::new() });
    result = result.replace("{mm:}", &if m > 0 { format!("{m:02}:") } else { String::new() });
    result = result.replace("{m:}", &if m > 0 { format!("{m}:") } else { String::new() });
    result = result.replace("{ss:}", &if s > 0 { format!("{s:02}:") } else { String::new() });
    result = result.replace("{s:}", &if s > 0 { format!("{s}:") } else { String::new() });

    result = result.replace("{hh}", &format!("{h:02}"));
    result = result.replace("{mm}", &format!("{m:02}"));
    result = result.replace("{ss}", &format!("{s:02}"));
    result = result.replace("{h}", &h.to_string());
    result = result.replace("{m}", &m.to_string());
    result = result.replace("{s}", &s.to_string());
    result
}

/// Parse user playtime strings (`727`, `12:07`, `1:02:05`, `1h 30m`, `3h15m`, etc.)
/// into seconds. Exact 1:1 port of `hp2/core.py:parse_time_input()`.
pub fn parse_time_input(text: &str) -> i64 {
    let cleaned = text.trim().to_lowercase().replace(' ', "");
    if cleaned.is_empty() {
        return 0;
    }
    if RE_COLON_TIME.is_match(&cleaned) {
        let parts: Vec<i64> = cleaned
            .split(':')
            .filter_map(|p| p.parse::<i64>().ok())
            .collect();
        if parts.len() == 3 {
            return parts[0] * 3600 + parts[1] * 60 + parts[2];
        }
        if parts.len() == 2 {
            return parts[0] * 60 + parts[1];
        }
    }
    let mut total: i64 = 0;
    for caps in RE_UNIT_TIME.captures_iter(&cleaned) {
        let num: i64 = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<i64>().ok())
            .unwrap_or(0);
        let unit = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        match unit {
            "h" => total += num * 3600,
            "m" => total += num * 60,
            _ => total += num,
        }
    }
    total
}
