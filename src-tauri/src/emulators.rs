//! Hygger Presence - Emulator detection helpers (Vita3K, Ryujinx, & Eden).
//!
//! 1:1 port of `hp2/emulators.py` plus running-emulator scanners from `hp2/ui.py:85-259`.

use crate::winapi;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

// ====================== REGISTRIES & CONSTANTS ======================

pub const EMULATOR_EXES: &[(&str, &str)] = &[
    ("vita3k.exe", "vita3k"),
    ("ryujinx.exe", "ryujinx"),
    ("ryujinx.console.exe", "ryujinx"),
    ("ryujinx-canary.exe", "ryujinx"),
    ("ryujinx.canary.exe", "ryujinx"),
    ("ryubing.exe", "ryujinx"),
    ("eden.exe", "eden"),
    ("eden-cli.exe", "eden"),
];

pub const EMULATOR_LABELS: &[(&str, &str)] = &[
    ("vita3k", "Vita3K"),
    ("ryujinx", "Ryujinx"),
    ("eden", "Eden"),
];

pub const RYUJINX_ROM_EXTENSIONS: &[&str] = &[".nsp", ".xci", ".nsz", ".xcz", ".nro"];

const IGNORED_WINDOW_PARTS: &[&str] = &[
    "__wgldummywindowfodder",
    "_q_titlebar",
    "qtrayiconmessagewindow",
    "msctfime",
    "default ime",
    "gdi+ window",
    ".net-broadcasteventwindow",
    "temp window",
];

const RYU_LOG_STOP_MARKERS: &[&str] = &[
    "application reloadconfig:",
    "servicenv close: closing channel",
    "gpu : flushing threaded commands",
    "unhandled exception caught:",
];
const RYU_LOG_PAUSE_MARKER: &str = "emulation was paused.";
const RYU_LOG_RESUME_MARKER: &str = "emulation was resumed.";

const EDEN_LOG_STOP_MARKERS: &[&str] = &[
    "shutting down emulation",
    "force stopping emuthread",
    "shutdown complete",
    "emulationstopped",
    "emulationstopping",
];
const EDEN_LOG_PAUSE_MARKERS: &[&str] = &["emulation paused", "emulation was paused"];
const EDEN_LOG_RESUME_MARKERS: &[&str] = &["emulation resumed", "emulation was resumed"];

const LOG_TAIL_CAP_BYTES: u64 = 524_288; // 512 KB

// ====================== REGEXES ======================

static VITA_TITLE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z]{4}\d{5}$").unwrap());
static VITA_WINDOW_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(\s*([A-Z]{4}\d{5})\s*\)").unwrap());

static SWITCH_TITLE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9A-F]{16}$").unwrap());
static HEX_RUN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9A-Fa-f]+").unwrap());

static RYU_CACHE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[/\\]games[/\\]([0-9A-Fa-f]{16})[/\\]").unwrap());
static RYU_LOG_LOADED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Application Loaded:\s*(.+?)\s+v[^\s\[]+\s+\[([0-9A-Fa-f]{16})\]").unwrap()
});
static RYU_LOG_IDENTITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Process identity:.*\bapplication=([0-9A-Fa-f]{16})\b").unwrap()
});

static EDEN_LOG_BOOT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Booting game:\s*([0-9A-Fa-f]{16})\s*\|\s*(.+?)(?:\s*\|\s*[^|]+)?\s*$").unwrap()
});
static EDEN_LOG_LOAD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bCore\s+<Info>.*\bLoad:\s*Loading\s+(.+?)\s+\(([0-9A-Fa-f]{16})\)").unwrap()
});
static EDEN_ARCH_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\((?:64|32)-bit\)\s*$").unwrap());
static EDEN_CACHE_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[/\\](?:shader|cache|custom|load)[/\\]([0-9A-Fa-f]{16})(?:[/\\]|\.ini$)")
        .unwrap()
});

static CLEAN_ROM_BRACKETS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[\[\(][^\]\)]*[\]\)]\s*").unwrap());

// ====================== TYPES ======================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct EmulatorMatchInfo {
    pub title_id: String,
    pub game_title: String,
    pub rom_path: String,
    pub paused: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmulatorLogState {
    pub running: bool,
    pub paused: bool,
    pub title_id: String,
    pub game_title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectedEmulatorGame {
    pub pid: u32,
    pub exe: String,
    pub title_id: String,
    pub game_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rom_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectedEmulatorResult {
    pub games: Vec<DetectedEmulatorGame>,
    pub exes: Vec<String>,
}

struct LogCacheEntry {
    create_time: f64,
    log_path: String,
    offset: u64,
    state: EmulatorLogState,
}

static RYU_LOG_CACHE: LazyLock<Mutex<HashMap<u32, LogCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static EDEN_LOG_CACHE: LazyLock<Mutex<HashMap<u32, LogCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// ====================== HELPERS ======================

fn basename_lower(path_or_name: &str) -> String {
    let raw = path_or_name.trim();
    if raw.is_empty() {
        return String::new();
    }
    raw.rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_lowercase()
}

/// Equivalent to Python `(?<![0-9A-Fa-f])(01[0-9A-Fa-f]{14})(?![0-9A-Fa-f])`.
pub fn find_switch_any_id(text: &str) -> Option<String> {
    for m in HEX_RUN_RE.find_iter(text) {
        let s = m.as_str();
        if s.len() == 16 && s.starts_with("01") {
            return Some(s.to_ascii_uppercase());
        }
    }
    None
}

fn system_time_to_epoch(t: std::time::SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn resolve_exe_string(p: &Path) -> String {
    match fs::canonicalize(p) {
        Ok(canon) => strip_verbatim_prefix(&canon).to_string_lossy().into_owned(),
        Err(_) => p.to_string_lossy().into_owned(),
    }
}

/// Return canonical emulator key (`"vita3k"`, `"ryujinx"`, `"eden"`) for an exe path/name, or `""`.
pub fn emulator_key_from_exe(exe_path_or_name: &str) -> &'static str {
    let name = basename_lower(exe_path_or_name);
    if name.is_empty() {
        return "";
    }
    for &(exe, key) in EMULATOR_EXES {
        if name == exe {
            return key;
        }
    }
    // Versioned Ryujinx / Ryubing builds (e.g. Ryujinx_1.4.4.exe, Ryubing-Canary.exe)
    if (name.starts_with("ryujinx") || name.starts_with("ryubing")) && name.ends_with(".exe") {
        return "ryujinx";
    }
    // Versioned Eden nightly/master builds (excluding helper tools updater / room)
    if name.starts_with("eden") && name.ends_with(".exe") {
        if !name.contains("updater") && !name.contains("room") {
            return "eden";
        }
    }
    ""
}

pub fn emulator_label(key: &str) -> &'static str {
    let k = key.trim().to_ascii_lowercase();
    for &(ek, label) in EMULATOR_LABELS {
        if k == ek {
            return label;
        }
    }
    ""
}

pub fn is_known_emulator_exe(exe_path_or_name: &str) -> bool {
    !emulator_key_from_exe(exe_path_or_name).is_empty()
}

pub fn normalize_vita3k_title_id(raw: &str) -> String {
    let text = raw.trim().to_ascii_uppercase();
    if text.is_empty() {
        return String::new();
    }
    if VITA_TITLE_ID_RE.is_match(&text) {
        return text;
    }
    if let Some(caps) = VITA_WINDOW_ID_RE.captures(&text) {
        if let Some(m) = caps.get(1) {
            return m.as_str().to_string();
        }
    }
    String::new()
}

pub fn normalize_ryujinx_title_id(raw: &str) -> String {
    let text = raw.trim().to_ascii_uppercase();
    if text.is_empty() {
        return String::new();
    }
    if SWITCH_TITLE_ID_RE.is_match(&text) {
        return text;
    }
    find_switch_any_id(&text).unwrap_or_default()
}

pub fn normalize_title_id(emu_key: &str, raw: &str) -> String {
    match emu_key.trim().to_ascii_lowercase().as_str() {
        "vita3k" => normalize_vita3k_title_id(raw),
        "ryujinx" | "eden" => normalize_ryujinx_title_id(raw),
        _ => String::new(),
    }
}

pub fn is_valid_vita3k_title_id(raw: &str) -> bool {
    !normalize_vita3k_title_id(raw).is_empty()
}

pub fn is_emulator_entry(game: &Value) -> bool {
    let Some(map) = game.as_object() else {
        return false;
    };
    let has_emu = map
        .get("emulator")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if has_emu {
        return true;
    }
    map.get("emulator_title_id")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

pub fn entry_emulator_key(game: &Value) -> String {
    let Some(map) = game.as_object() else {
        return String::new();
    };
    if let Some(explicit) = map.get("emulator").and_then(Value::as_str) {
        let cleaned = explicit.trim().to_ascii_lowercase();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    let exe = map.get("exe").and_then(Value::as_str).unwrap_or("");
    emulator_key_from_exe(exe).to_string()
}

// ====================== VITA3K ======================

/// Parse a Vita3K top-level window title (`hp2/emulators.py:parse_vita3k_window_title`).
///
/// Menu / launcher / ignored chrome windows return `None`.
pub fn parse_vita3k_window_title(window_title: &str) -> Option<EmulatorMatchInfo> {
    let raw = window_title.trim();
    if raw.is_empty() {
        return None;
    }
    let low = raw.to_lowercase();
    if IGNORED_WINDOW_PARTS.iter().any(|part| low.contains(part)) {
        return None;
    }
    let caps = VITA_WINDOW_ID_RE.captures(raw)?;
    let full = caps.get(0)?;
    let title_id = caps.get(1)?.as_str().to_ascii_uppercase();
    let mut before = raw[..full.start()].trim().to_string();
    if before.contains('|') {
        let mut parts: Vec<&str> = before
            .split('|')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if parts
            .first()
            .is_some_and(|p| p.to_lowercase().starts_with("vita3k"))
        {
            parts.remove(0);
        }
        before = parts.last().copied().unwrap_or("").to_string();
    }
    Some(EmulatorMatchInfo {
        title_id,
        game_title: before,
        rom_path: String::new(),
        paused: false,
    })
}

/// Match a Vita3K library entry against visible window titles. Score = 100 on exact Title ID match.
pub fn match_vita3k_game(game: &Value, visible_titles: &[String]) -> (i32, Option<EmulatorMatchInfo>) {
    let wanted_id = normalize_vita3k_title_id(
        game.get("emulator_title_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if wanted_id.is_empty() {
        return (0, None);
    }
    for title in visible_titles {
        if let Some(parsed) = parse_vita3k_window_title(title) {
            if parsed.title_id == wanted_id {
                return (100, Some(parsed));
            }
        }
    }
    (0, None)
}

// ====================== RYUJINX / RYUBING ======================

pub fn update_ryujinx_log_state(state: &mut EmulatorLogState, log_text: &str) {
    if log_text.is_empty() {
        return;
    }
    for line in log_text.lines() {
        if let Some(caps) = RYU_LOG_LOADED_RE.captures(line) {
            let mut name = caps
                .get(1)
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default();
            if name.eq_ignore_ascii_case("<unknown name>") {
                name.clear();
            }
            let tid = caps
                .get(2)
                .map(|m| m.as_str().to_ascii_uppercase())
                .unwrap_or_default();
            state.running = true;
            state.paused = false;
            state.title_id = tid;
            state.game_title = name;
            continue;
        }
        if let Some(caps) = RYU_LOG_IDENTITY_RE.captures(line) {
            let tid = caps
                .get(1)
                .map(|m| m.as_str().to_ascii_uppercase())
                .unwrap_or_default();
            state.running = true;
            state.paused = false;
            if tid != state.title_id {
                state.title_id = tid;
                state.game_title.clear();
            }
            continue;
        }
        let low = line.to_lowercase();
        if RYU_LOG_STOP_MARKERS.iter().any(|m| low.contains(m)) {
            state.running = false;
            state.paused = false;
            state.title_id.clear();
            state.game_title.clear();
            continue;
        }
        if state.running {
            if low.contains(RYU_LOG_PAUSE_MARKER) {
                state.paused = true;
            } else if low.contains(RYU_LOG_RESUME_MARKER) {
                state.paused = false;
            }
        }
    }
}

pub fn parse_ryujinx_log_state(log_text: &str) -> EmulatorLogState {
    let mut state = EmulatorLogState::default();
    update_ryujinx_log_state(&mut state, log_text);
    state
}

pub fn parse_ryujinx_log_text(log_text: &str) -> Option<EmulatorMatchInfo> {
    let st = parse_ryujinx_log_state(log_text);
    if !st.running || st.title_id.is_empty() {
        return None;
    }
    Some(EmulatorMatchInfo {
        title_id: st.title_id,
        game_title: st.game_title,
        rom_path: String::new(),
        paused: st.paused,
    })
}

fn find_ryujinx_log_path(exe_path: &str, create_time: f64) -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if !exe_path.is_empty() {
        if let Some(exe_dir) = Path::new(exe_path).parent() {
            dirs.push(exe_dir.join("portable").join("Logs"));
            dirs.push(exe_dir.join("Logs"));
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            dirs.push(PathBuf::from(appdata).join("Ryujinx").join("Logs"));
        }
    }

    let mut best_path = String::new();
    let mut best_mtime = -1.0f64;
    let min_mtime = create_time - 5.0;

    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !name.ends_with(".log") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let mt = system_time_to_epoch(modified);
            if mt >= min_mtime && mt > best_mtime {
                best_mtime = mt;
                best_path = entry.path().to_string_lossy().into_owned();
            }
        }
    }
    best_path
}

fn read_log_tail(log_path: &str) -> String {
    let Ok(mut fh) = File::open(log_path) else {
        return String::new();
    };
    let size = fh.metadata().map(|m| m.len()).unwrap_or(0);
    if size > LOG_TAIL_CAP_BYTES {
        let _ = fh.seek(SeekFrom::Start(size - LOG_TAIL_CAP_BYTES));
    }
    let mut buf = Vec::new();
    if fh.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub fn inspect_ryujinx_pid(
    pid: u32,
    exe_path: &str,
    create_time: Option<f64>,
) -> Option<EmulatorMatchInfo> {
    if pid == 0 {
        return None;
    }
    let ct = match create_time {
        Some(t) => t,
        None => winapi::process_create_time(pid)?,
    };
    let exe = if !exe_path.is_empty() {
        exe_path.to_string()
    } else {
        winapi::process_exe(pid)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };

    let mut cache = RYU_LOG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let needs_init = match cache.get(&pid) {
        None => true,
        Some(entry) => (entry.create_time - ct).abs() > 1.0,
    };
    if needs_init {
        if cache.len() > 16 {
            cache.clear();
        }
        let log_path = find_ryujinx_log_path(&exe, ct);
        cache.insert(
            pid,
            LogCacheEntry {
                create_time: ct,
                log_path,
                offset: 0,
                state: EmulatorLogState::default(),
            },
        );
    }

    let entry = cache.get_mut(&pid)?;
    if entry.log_path.is_empty() {
        entry.log_path = find_ryujinx_log_path(&exe, ct);
    }
    if entry.log_path.is_empty() {
        return None;
    }

    let size = match fs::metadata(&entry.log_path) {
        Ok(m) => m.len(),
        Err(_) => {
            entry.log_path.clear();
            entry.offset = 0;
            entry.state = EmulatorLogState::default();
            return None;
        }
    };

    if size < entry.offset {
        entry.offset = 0;
        entry.state = EmulatorLogState::default();
    }

    if size > entry.offset {
        if let Ok(mut fh) = File::open(&entry.log_path) {
            let start_pos = if entry.offset == 0 && size > LOG_TAIL_CAP_BYTES {
                size - LOG_TAIL_CAP_BYTES
            } else {
                entry.offset
            };
            if fh.seek(SeekFrom::Start(start_pos)).is_ok() {
                let mut chunk = Vec::new();
                if fh.read_to_end(&mut chunk).is_ok() {
                    if let Ok(pos) = fh.stream_position() {
                        entry.offset = pos;
                    }
                    if !chunk.is_empty() {
                        let text = String::from_utf8_lossy(&chunk);
                        update_ryujinx_log_state(&mut entry.state, &text);
                    }
                }
            }
        }
    }

    if !entry.state.running || entry.state.title_id.is_empty() {
        return None;
    }
    Some(EmulatorMatchInfo {
        title_id: entry.state.title_id.clone(),
        game_title: entry.state.game_title.clone(),
        rom_path: String::new(),
        paused: entry.state.paused,
    })
}

pub fn match_ryujinx_pid(
    game: &Value,
    pid: u32,
    exe_path: &str,
    create_time: Option<f64>,
) -> (i32, Option<EmulatorMatchInfo>) {
    let wanted_id = normalize_ryujinx_title_id(
        game.get("emulator_title_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if wanted_id.is_empty() {
        return (0, None);
    }
    if let Some(info) = inspect_ryujinx_pid(pid, exe_path, create_time) {
        if info.title_id == wanted_id {
            return (100, Some(info));
        }
    }
    (0, None)
}

/// Best-effort clean game title from a Switch ROM filename (`hp2/emulators.py:_clean_rom_title`).
pub fn clean_rom_title(rom_path: &str) -> String {
    let stem = Path::new(rom_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let replaced = CLEAN_ROM_BRACKETS_RE.replace_all(stem, " ");
    let cleaned = replaced.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.'));
    if SWITCH_TITLE_ID_RE.is_match(&cleaned.to_ascii_uppercase()) {
        return String::new();
    }
    cleaned.to_string()
}

pub fn inspect_ryujinx_open_files(open_paths: &[String]) -> Option<EmulatorMatchInfo> {
    let mut cache_title_id = String::new();
    let mut rom_path = String::new();
    let mut rom_title_id = String::new();
    let mut log_path = String::new();

    for raw in open_paths {
        let path = raw.trim();
        if path.is_empty() {
            continue;
        }
        let low = path.to_lowercase();
        if low.ends_with(".log") && (low.contains("\\logs\\") || low.contains("/logs/")) {
            log_path = path.to_string();
            continue;
        }
        if let Some(caps) = RYU_CACHE_ID_RE.captures(path) {
            let tid = caps.get(1).unwrap().as_str().to_ascii_uppercase();
            if !tid.starts_with("010000000000") {
                cache_title_id = tid;
            }
            continue;
        }
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        if RYUJINX_ROM_EXTENSIONS.contains(&ext.as_str()) {
            if low.contains("\\registered\\") || low.contains("/registered/") {
                continue;
            }
            rom_path = path.to_string();
            let file_name = Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if let Some(tid) = find_switch_any_id(file_name) {
                rom_title_id = tid;
            }
        }
    }

    if !log_path.is_empty() {
        let log_state = parse_ryujinx_log_state(&read_log_tail(&log_path));
        if !log_state.running || log_state.title_id.is_empty() {
            return None;
        }
        let game_title = if !log_state.game_title.is_empty() {
            log_state.game_title
        } else if !rom_path.is_empty() {
            clean_rom_title(&rom_path)
        } else {
            String::new()
        };
        return Some(EmulatorMatchInfo {
            title_id: log_state.title_id,
            game_title,
            rom_path,
            paused: log_state.paused,
        });
    }

    if cache_title_id.is_empty() && rom_path.is_empty() {
        return None;
    }
    let title_id = if !cache_title_id.is_empty() {
        cache_title_id
    } else {
        rom_title_id
    };
    if title_id.is_empty() {
        return None;
    }
    let game_title = if !rom_path.is_empty() {
        clean_rom_title(&rom_path)
    } else {
        String::new()
    };
    Some(EmulatorMatchInfo {
        title_id,
        game_title,
        rom_path,
        paused: false,
    })
}

pub fn match_ryujinx_game(game: &Value, open_paths: &[String]) -> (i32, Option<EmulatorMatchInfo>) {
    let wanted_id = normalize_ryujinx_title_id(
        game.get("emulator_title_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if wanted_id.is_empty() {
        return (0, None);
    }
    if let Some(info) = inspect_ryujinx_open_files(open_paths) {
        if info.title_id == wanted_id {
            return (100, Some(info));
        }
    }
    (0, None)
}

// ====================== EDEN (NIGHTLY, MASTER, EDEN-CLI) ======================

fn clean_eden_title(raw_title: &str) -> String {
    let stripped = EDEN_ARCH_SUFFIX_RE.replace(raw_title.trim(), "");
    let text = stripped.trim();
    if text.eq_ignore_ascii_case("<unknown name>") || text.eq_ignore_ascii_case("unknown") {
        return String::new();
    }
    text.to_string()
}

pub fn update_eden_log_state(state: &mut EmulatorLogState, log_text: &str) {
    if log_text.is_empty() {
        return;
    }
    for line in log_text.lines() {
        if let Some(caps) = EDEN_LOG_BOOT_RE.captures(line) {
            let tid = caps.get(1).unwrap().as_str().to_ascii_uppercase();
            if !tid.starts_with("010000000000") {
                state.running = true;
                state.paused = false;
                state.title_id = tid;
                state.game_title = clean_eden_title(caps.get(2).map(|m| m.as_str()).unwrap_or(""));
            }
            continue;
        }
        if let Some(caps) = EDEN_LOG_LOAD_RE.captures(line) {
            let tid = caps.get(2).unwrap().as_str().to_ascii_uppercase();
            if !tid.starts_with("010000000000") {
                state.running = true;
                state.paused = false;
                state.title_id = tid;
                let name = clean_eden_title(caps.get(1).map(|m| m.as_str()).unwrap_or(""));
                if !name.is_empty() {
                    state.game_title = name;
                }
            }
            continue;
        }
        let low = line.to_lowercase();
        if EDEN_LOG_STOP_MARKERS.iter().any(|m| low.contains(m)) {
            state.running = false;
            state.paused = false;
            state.title_id.clear();
            state.game_title.clear();
            continue;
        }
        if state.running {
            if EDEN_LOG_PAUSE_MARKERS.iter().any(|m| low.contains(m)) {
                state.paused = true;
            } else if EDEN_LOG_RESUME_MARKERS.iter().any(|m| low.contains(m)) {
                state.paused = false;
            }
        }
    }
}

pub fn parse_eden_log_state(log_text: &str) -> EmulatorLogState {
    let mut state = EmulatorLogState::default();
    update_eden_log_state(&mut state, log_text);
    state
}

fn find_eden_log_path(exe_path: &str, create_time: f64) -> String {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !exe_path.is_empty() {
        if let Some(exe_dir) = Path::new(exe_path).parent() {
            candidates.push(exe_dir.join("user").join("log").join("eden_log.txt"));
            candidates.push(exe_dir.join("log").join("eden_log.txt"));
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            candidates.push(PathBuf::from(appdata).join("eden").join("log").join("eden_log.txt"));
        }
    }

    let mut best_path = String::new();
    let mut best_mtime = -1.0f64;
    let min_mtime = create_time - 5.0;

    for candidate in candidates {
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let mt = system_time_to_epoch(modified);
        if mt >= min_mtime && mt > best_mtime {
            best_mtime = mt;
            best_path = candidate.to_string_lossy().into_owned();
        }
    }
    best_path
}

pub fn inspect_eden_pid(
    pid: u32,
    exe_path: &str,
    create_time: Option<f64>,
) -> Option<EmulatorMatchInfo> {
    if pid == 0 {
        return None;
    }
    let ct = match create_time {
        Some(t) => t,
        None => winapi::process_create_time(pid)?,
    };
    let exe = if !exe_path.is_empty() {
        exe_path.to_string()
    } else {
        winapi::process_exe(pid)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };

    let mut cache = EDEN_LOG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let needs_init = match cache.get(&pid) {
        None => true,
        Some(entry) => (entry.create_time - ct).abs() > 1.0,
    };
    if needs_init {
        if cache.len() > 16 {
            cache.clear();
        }
        let log_path = find_eden_log_path(&exe, ct);
        cache.insert(
            pid,
            LogCacheEntry {
                create_time: ct,
                log_path,
                offset: 0,
                state: EmulatorLogState::default(),
            },
        );
    }

    let entry = cache.get_mut(&pid)?;
    if entry.log_path.is_empty() {
        entry.log_path = find_eden_log_path(&exe, ct);
    }
    if entry.log_path.is_empty() {
        return None;
    }

    let size = match fs::metadata(&entry.log_path) {
        Ok(m) => m.len(),
        Err(_) => {
            entry.log_path.clear();
            entry.offset = 0;
            entry.state = EmulatorLogState::default();
            return None;
        }
    };

    if size < entry.offset {
        entry.offset = 0;
        entry.state = EmulatorLogState::default();
    }

    if size > entry.offset {
        if let Ok(mut fh) = File::open(&entry.log_path) {
            let start_pos = if entry.offset == 0 && size > LOG_TAIL_CAP_BYTES {
                size - LOG_TAIL_CAP_BYTES
            } else {
                entry.offset
            };
            if fh.seek(SeekFrom::Start(start_pos)).is_ok() {
                let mut chunk = Vec::new();
                if fh.read_to_end(&mut chunk).is_ok() {
                    if let Ok(pos) = fh.stream_position() {
                        entry.offset = pos;
                    }
                    if !chunk.is_empty() {
                        let text = String::from_utf8_lossy(&chunk);
                        update_eden_log_state(&mut entry.state, &text);
                    }
                }
            }
        }
    }

    if !entry.state.running || entry.state.title_id.is_empty() {
        return None;
    }
    Some(EmulatorMatchInfo {
        title_id: entry.state.title_id.clone(),
        game_title: entry.state.game_title.clone(),
        rom_path: String::new(),
        paused: entry.state.paused,
    })
}

pub fn inspect_eden_open_files(open_paths: &[String]) -> Option<EmulatorMatchInfo> {
    let mut cache_title_id = String::new();
    let mut rom_path = String::new();
    let mut rom_title_id = String::new();
    let mut log_path = String::new();

    for raw in open_paths {
        let path = raw.trim();
        if path.is_empty() {
            continue;
        }
        let low = path.to_lowercase();
        if low.ends_with("eden_log.txt") {
            log_path = path.to_string();
            continue;
        }
        if let Some(caps) = EDEN_CACHE_ID_RE.captures(path) {
            let tid = caps.get(1).unwrap().as_str().to_ascii_uppercase();
            if !tid.starts_with("010000000000") {
                cache_title_id = tid;
            }
            continue;
        }
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        if RYUJINX_ROM_EXTENSIONS.contains(&ext.as_str()) {
            if low.contains("\\registered\\") || low.contains("/registered/") {
                continue;
            }
            rom_path = path.to_string();
            let file_name = Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if let Some(tid) = find_switch_any_id(file_name) {
                rom_title_id = tid;
            }
        }
    }

    if !log_path.is_empty() {
        let log_state = parse_eden_log_state(&read_log_tail(&log_path));
        if !log_state.running || log_state.title_id.is_empty() {
            return None;
        }
        let game_title = if !log_state.game_title.is_empty() {
            log_state.game_title
        } else if !rom_path.is_empty() {
            clean_rom_title(&rom_path)
        } else {
            String::new()
        };
        return Some(EmulatorMatchInfo {
            title_id: log_state.title_id,
            game_title,
            rom_path,
            paused: log_state.paused,
        });
    }

    if cache_title_id.is_empty() && rom_path.is_empty() {
        return None;
    }
    let title_id = if !cache_title_id.is_empty() {
        cache_title_id
    } else {
        rom_title_id
    };
    if title_id.is_empty() {
        return None;
    }
    let game_title = if !rom_path.is_empty() {
        clean_rom_title(&rom_path)
    } else {
        String::new()
    };
    Some(EmulatorMatchInfo {
        title_id,
        game_title,
        rom_path,
        paused: false,
    })
}

pub fn match_eden_pid(
    game: &Value,
    pid: u32,
    exe_path: &str,
    create_time: Option<f64>,
) -> (i32, Option<EmulatorMatchInfo>) {
    let wanted_id = normalize_ryujinx_title_id(
        game.get("emulator_title_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if wanted_id.is_empty() {
        return (0, None);
    }
    if let Some(info) = inspect_eden_pid(pid, exe_path, create_time) {
        if info.title_id == wanted_id {
            return (100, Some(info));
        }
    }
    (0, None)
}

// ====================== RUNNING EMULATOR SCANNERS (UI AUTO-DETECT) ======================

fn collect_running_emulator_procs(emu_key: &str) -> Vec<(u32, String)> {
    let snap = winapi::snapshot_processes(0.0);
    let mut out = Vec::new();
    for entry in snap.iter() {
        if emulator_key_from_exe(&entry.name_lower) != emu_key {
            continue;
        }
        let exe = winapi::process_exe(entry.pid)
            .map(|p| resolve_exe_string(&p))
            .unwrap_or_default();
        out.push((entry.pid, exe));
    }
    out
}

/// Scan currently running Vita3K processes and visible game windows (`hp2/ui.py:detect_running_vita3k`).
pub fn detect_running_vita3k() -> DetectedEmulatorResult {
    let procs = collect_running_emulator_procs("vita3k");
    let proc_map: HashMap<u32, String> = procs.iter().cloned().collect();
    let mut games = Vec::new();
    let mut seen_ids = HashSet::new();

    if !proc_map.is_empty() {
        for w in winapi::enum_windows(0.0) {
            if !w.visible {
                continue;
            }
            let Some(exe) = proc_map.get(&w.pid) else {
                continue;
            };
            let Some(parsed) = parse_vita3k_window_title(&w.title) else {
                continue;
            };
            if !seen_ids.insert(parsed.title_id.clone()) {
                continue;
            }
            games.push(DetectedEmulatorGame {
                pid: w.pid,
                exe: exe.clone(),
                title_id: parsed.title_id,
                game_title: parsed.game_title,
                window_title: Some(w.title),
                rom_path: None,
            });
        }
    }
    let exes = procs
        .into_iter()
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty())
        .collect();
    DetectedEmulatorResult { games, exes }
}

/// Scan currently running Ryujinx/Ryubing processes and active game handles (`hp2/ui.py:detect_running_ryujinx`).
pub fn detect_running_ryujinx() -> DetectedEmulatorResult {
    let procs = collect_running_emulator_procs("ryujinx");
    let mut games = Vec::new();
    let mut seen_ids = HashSet::new();

    for (pid, exe) in &procs {
        let mut info = inspect_ryujinx_pid(*pid, exe, None);
        let mut rom_path = String::new();
        let opened = winapi::process_open_files(*pid, 0.0);
        if info.is_none() {
            info = inspect_ryujinx_open_files(&opened);
            if let Some(ref i) = info {
                rom_path = i.rom_path.clone();
            }
        } else if let Some(open_info) = inspect_ryujinx_open_files(&opened) {
            rom_path = open_info.rom_path;
        }
        let Some(info) = info else {
            continue;
        };
        if !seen_ids.insert(info.title_id.clone()) {
            continue;
        }
        games.push(DetectedEmulatorGame {
            pid: *pid,
            exe: exe.clone(),
            title_id: info.title_id,
            game_title: info.game_title,
            window_title: None,
            rom_path: Some(rom_path),
        });
    }

    let exes = procs
        .into_iter()
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty())
        .collect();
    DetectedEmulatorResult { games, exes }
}

/// Scan currently running Eden processes and active games (`hp2/ui.py:detect_running_eden`).
pub fn detect_running_eden() -> DetectedEmulatorResult {
    let procs = collect_running_emulator_procs("eden");
    let mut games = Vec::new();
    let mut seen_ids = HashSet::new();

    for (pid, exe) in &procs {
        let mut info = inspect_eden_pid(*pid, exe, None);
        let mut rom_path = String::new();
        let opened = winapi::process_open_files(*pid, 0.0);
        if info.is_none() {
            info = inspect_eden_open_files(&opened);
            if let Some(ref i) = info {
                rom_path = i.rom_path.clone();
            }
        } else if let Some(open_info) = inspect_eden_open_files(&opened) {
            rom_path = open_info.rom_path;
        }
        let Some(info) = info else {
            continue;
        };
        if !seen_ids.insert(info.title_id.clone()) {
            continue;
        }
        games.push(DetectedEmulatorGame {
            pid: *pid,
            exe: exe.clone(),
            title_id: info.title_id,
            game_title: info.game_title,
            window_title: None,
            rom_path: Some(rom_path),
        });
    }

    let exes = procs
        .into_iter()
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty())
        .collect();
    DetectedEmulatorResult { games, exes }
}

/// Dispatch running-game detection for the selected emulator (`hp2/ui.py:detect_running_emulator`).
pub fn detect_running_emulator(emu_key: &str) -> DetectedEmulatorResult {
    match emu_key.trim().to_ascii_lowercase().as_str() {
        "vita3k" => detect_running_vita3k(),
        "ryujinx" => detect_running_ryujinx(),
        "eden" => detect_running_eden(),
        _ => DetectedEmulatorResult {
            games: Vec::new(),
            exes: Vec::new(),
        },
    }
}
