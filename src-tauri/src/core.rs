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
pub const APP_VERSION: &str = "2.4.13";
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

/// Install a process-wide panic hook writing crash diagnostics to `APP_DIR/crash.log`.
pub fn install_crash_log() {
    let crash_path = crash_log_file();
    if let Some(parent) = crash_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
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
