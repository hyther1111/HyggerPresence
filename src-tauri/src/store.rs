//! Hygger Presence - config.json / games.json storage, legacy import, and Windows Startup .lnk.
//!
//! 1:1 port of `hp2/store.py` with native Windows COM (`IShellLinkW` / `IPersistFile`)
//! for Startup shortcut management (no PowerShell process spawn).

use crate::core::{
    config_file, debug_log, games_file, stats_file, APP_DIR, INSTALL_DIR, SMART_TIME_FORMAT,
};
use chrono::Local;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const TIMEFORMAT: &str = SMART_TIME_FORMAT;

pub const COVER_WIDTH_DEFAULT: i64 = 168;
pub const COVER_WIDTH_MIN: i64 = 110;
pub const COVER_WIDTH_MAX: i64 = 300;
pub const MERGE_SESSIONS_GAP_DEFAULT: i64 = 3;
pub const MERGE_SESSIONS_GAP_MIN: i64 = 1;
pub const MERGE_SESSIONS_GAP_MAX: i64 = 60;
pub const SORT_BY_DEFAULT: &str = "default";
pub const SORT_DIR_DEFAULT: &str = "asc";
pub const VALID_SORT_BY: &[&str] = &[
    "default",
    "title",
    "year",
    "playtime",
    "last_read",
    "vndb_rating",
    "bangumi_rating",
    "egs_rating",
];

/// Parse and clamp `config.ui.cover_width` into `110..=300` (default `168`).
pub fn clamp_cover_width(val: Option<&Value>) -> i64 {
    let parsed = match val {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64)),
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|f| f.round() as i64),
        _ => None,
    };
    parsed
        .unwrap_or(COVER_WIDTH_DEFAULT)
        .clamp(COVER_WIDTH_MIN, COVER_WIDTH_MAX)
}

/// Parse and clamp `config.merge_sessions_gap_minutes` into `1..=60` (default `3`).
pub fn clamp_merge_sessions_gap(val: Option<&Value>) -> i64 {
    let parsed = match val {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64)),
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|f| f.round() as i64),
        _ => None,
    };
    parsed
        .unwrap_or(MERGE_SESSIONS_GAP_DEFAULT)
        .clamp(MERGE_SESSIONS_GAP_MIN, MERGE_SESSIONS_GAP_MAX)
}

fn normalize_sort_by(val: Option<&Value>) -> &'static str {
    let s = val.and_then(Value::as_str).unwrap_or("");
    VALID_SORT_BY
        .iter()
        .copied()
        .find(|&v| v == s)
        .unwrap_or(SORT_BY_DEFAULT)
}

fn normalize_sort_dir(val: Option<&Value>) -> &'static str {
    match val.and_then(Value::as_str) {
        Some("desc") => "desc",
        _ => SORT_DIR_DEFAULT,
    }
}

fn sanitize_font_family(value: &Value) -> String {
    let name = value.as_str().unwrap_or("").trim();
    if name.starts_with('@') || name.chars().any(|c| {
        c.is_control() || matches!(c, '"' | '\'' | '\\' | ';' | '{' | '}' | '\u{2028}' | '\u{2029}')
    }) {
        return String::new();
    }
    name.chars().take(128).collect::<String>().trim_end().to_owned()
}

fn normalize_font_fields(ui: &mut Map<String, Value>) {
    if let Some(family) = ui.get_mut("font_family") {
        *family = Value::String(sanitize_font_family(family));
    }
    if let Some(all) = ui.get_mut("font_apply_all") {
        *all = Value::Bool(all.as_bool().unwrap_or(false));
    }
}

fn normalize_ui_config(ui: &mut Map<String, Value>) {
    ui.entry("font_family").or_insert(json!(""));
    ui.entry("font_apply_all").or_insert(json!(false));
    normalize_font_fields(ui);
    let cw = clamp_cover_width(ui.get("cover_width"));
    ui.insert("cover_width".to_string(), json!(cw));
    let sb = normalize_sort_by(ui.get("sort_by"));
    ui.insert("sort_by".to_string(), Value::String(sb.to_string()));
    let sd = normalize_sort_dir(ui.get("sort_dir"));
    ui.insert("sort_dir".to_string(), Value::String(sd.to_string()));
}

fn sanitize_ui_fields_if_present(ui: &mut Map<String, Value>) {
    normalize_font_fields(ui);
    if ui.contains_key("cover_width") {
        let cw = clamp_cover_width(ui.get("cover_width"));
        ui.insert("cover_width".to_string(), json!(cw));
    }
    if ui.contains_key("sort_by") {
        let sb = normalize_sort_by(ui.get("sort_by"));
        ui.insert("sort_by".to_string(), Value::String(sb.to_string()));
    }
    if ui.contains_key("sort_dir") {
        let sd = normalize_sort_dir(ui.get("sort_dir"));
        ui.insert("sort_dir".to_string(), Value::String(sd.to_string()));
    }
}

/// Normalize a user-supplied screenshot folder or sound path:
/// trims whitespace and strips matching surrounding `"..."` quotes
/// (e.g. from Windows Explorer's "Copy as path"), while preserving
/// spaces and Unicode/CJK characters verbatim.
pub fn normalize_screenshot_path(raw: &str) -> String {
    let mut s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = s[1..s.len() - 1].trim();
    }
    s.to_string()
}

fn normalize_screenshot_fields_if_present(shot: &mut Map<String, Value>) {
    shot.remove("screen_hotkey");
    if let Some(v) = shot.get("path") {
        let clean = v
            .as_str()
            .map(normalize_screenshot_path)
            .unwrap_or_default();
        shot.insert("path".to_string(), Value::String(clean));
    }
    if let Some(v) = shot.get("hotkey") {
        let clean = v.as_str().map(str::trim).unwrap_or("").to_string();
        shot.insert("hotkey".to_string(), Value::String(clean));
    }
    if let Some(v) = shot.get("sound") {
        let clean = v
            .as_str()
            .map(normalize_screenshot_path)
            .unwrap_or_default();
        shot.insert("sound".to_string(), Value::String(clean));
    }
    if let Some(v) = shot.get("trim_bars") {
        let b = v.as_bool().unwrap_or(true);
        shot.insert("trim_bars".to_string(), Value::Bool(b));
    }
    if let Some(v) = shot.get("copy_clipboard") {
        let b = v.as_bool().unwrap_or(false);
        shot.insert("copy_clipboard".to_string(), Value::Bool(b));
    }
    if let Some(v) = shot.get("hide_cursor") {
        let b = v.as_bool().unwrap_or(false);
        shot.insert("hide_cursor".to_string(), Value::Bool(b));
    }
}

/// Exact default presence options (`hp2/store.py:19-32`).
pub fn default_presence() -> Value {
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
        "session_time_format": TIMEFORMAT,
        "total_time_format": TIMEFORMAT,
    })
}

/// Exact default status templates (`hp2/store.py:36-46`).
pub fn default_templates() -> Value {
    json!({
        "Reading": {
            "name": "{title}",
            "details": "{developer} | {year}",
            "details_enabled": true,
            "state_enabled": true,
            "state": "{status} \u{2022} Total {total_time}",
        },
        "Paused": {
            "name": "{title}",
            "details": "{developer} | {year}",
            "details_enabled": true,
            "state_enabled": true,
            "state": "{status} \u{2022} Session {session_time} \u{2022} Total {total_time}",
        },
        "Idle": {
            "name": "{title}",
            "details": "{developer} | {year}",
            "details_enabled": true,
            "state_enabled": true,
            "state": "{status} \u{2022} Session {session_time} \u{2022} Total {total_time}",
        },
    })
}

/// Exact `DEFAULT_CONFIG` (`hp2/store.py:34-78`).
pub fn default_config() -> Value {
    json!({
        "client_id": "",
        "bangumi_token": "",
        "bangumi_username": "",
        "bangumi_nickname": "",
        "templates": default_templates(),
        "theme": "dark",
        "debug_log": false,
        "presence": default_presence(),
        "launchers": [],
        "close_to_tray": true,
        "idle_seconds": 300,
        "record_time": true,
        "stop_counting_finished_games": false,
        "merge_sessions_enabled": false,
        "merge_sessions_gap_minutes": MERGE_SESSIONS_GAP_DEFAULT,
        "window": {},
        "ui": {
            "font_family": "",
            "font_apply_all": false,
            "cover_width": COVER_WIDTH_DEFAULT,
            "sort_by": SORT_BY_DEFAULT,
            "sort_dir": SORT_DIR_DEFAULT,
        },
        "screenshot": {
            "path": "",
            "hotkey": "",
            "sound": "",
            "trim_bars": true,
            "copy_clipboard": false,
            "hide_cursor": false,
        },
        "vndb": {
            "api_token": "",
            "username": "",
            "user_id": "",
            "permissions": [],
            "enable_search": true,
            "enable_list_sync": false,
            "sync_labels": [],
            "auto_sync_on_start": false,
            "auto_mark_playing": false,
        },
        "ratings": {
            "fetch_vndb_rank": true,
            "fetch_bangumi": true,
            "fetch_erogamescape": true,
        },
        "texthook": {
            "enabled": false,
            "auto_attach": true,
            "auto_copy": false,
            "auto_copy_lines": 1,
            "copy_paused": false,
            "pause_hotkey": "Ctrl+Shift+P",
            "flush_delay_ms": 200,
            "dedup_repeated_chars": true,
            "merge_line_breaks": false,
            "remove_spaces": false,
            "drop_consecutive_duplicates": true,
            "codepage": 932,
            "count_skipped_in_progress": false,
            "max_buffer_size": 3000,
            "max_cache_len": 1000,
            "max_output_len": 1000,
            "inject_delay_ms": 0,
            "win32_generic_hooks": false,
            "auto_select_matching_contexts": false,
            "text_filters": [],
        },
    })
}

// ====================== JSON & QUARANTINE HELPERS ======================

/// Copy a file we could not read (or are protecting) next to the original as
/// `<name>.corrupt-YYYYMMDD-HHMMSS`.
pub fn quarantine_file(path: &Path, reason: &str) -> Option<PathBuf> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let orig_name = path.file_name()?.to_string_lossy();
    let backup_name = format!("{orig_name}.corrupt-{stamp}");
    let backup = path.with_file_name(&backup_name);
    let saved = match fs::read(path).and_then(|bytes| fs::write(&backup, bytes)) {
        Ok(()) => Some(backup),
        Err(_) => None,
    };
    let label = saved
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "?".to_string());
    debug_log(&format!(
        "could not read {orig_name} ({reason}); kept a copy at {label}"
    ));
    saved
}

/// Deep-merge two JSON values identically to `hp2/store.py:_deep_merge()`.
pub fn deep_merge(base: &Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(over_map)) => {
            let mut result = base_map.clone();
            for (key, value) in over_map {
                if let Some(existing) = result.get(key) {
                    if existing.is_object() && value.is_object() {
                        let merged = deep_merge(existing, value);
                        result.insert(key.clone(), merged);
                        continue;
                    }
                }
                result.insert(key.clone(), value.clone());
            }
            Value::Object(result)
        }
        (_, Value::Null) => base.clone(),
        (_, other) => other.clone(),
    }
}

fn read_json_value(path: &Path) -> Value {
    if !path.exists() {
        return Value::Object(Map::new());
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return Value::Object(Map::new()),
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::Object(Map::new()))
}

/// Keep readers on the old file until the entire replacement is ready.
pub(crate) fn replace_bytes(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(data)?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

static CONFIG_WRITE: std::sync::LazyLock<crate::serial::Serial<()>> =
    std::sync::LazyLock::new(|| crate::serial::Serial::new("hp-config", ()));

/// Preserve the previous JSON file and publish the replacement atomically.
pub fn write_json_atomic(path: &Path, payload: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let text = serde_json::to_string_pretty(payload)
        .map_err(|e| format!("json serialize failed: {e}"))?;
    let orig_name = path
        .file_name()
        .ok_or_else(|| "invalid target path".to_string())?
        .to_string_lossy();
    if path.exists() {
        let bak = path.with_file_name(format!("{orig_name}.bak"));
        if let Ok(prev_bytes) = fs::read(path) {
            let _ = replace_bytes(&bak, &prev_bytes);
        }
    }
    replace_bytes(path, text.as_bytes()).map_err(|e| format!("atomic replace failed: {e}"))?;
    Ok(())
}

/// Recursively add missing keys from `base` into `data` (in place).
pub fn fill_defaults(base: &Value, data: &mut Value) {
    let (Some(base_map), Some(data_map)) = (base.as_object(), data.as_object_mut()) else {
        return;
    };
    for (key, value) in base_map {
        match data_map.get_mut(key) {
            None => {
                data_map.insert(key.clone(), value.clone());
            }
            Some(existing) => {
                if value.is_object() && existing.is_object() {
                    fill_defaults(value, existing);
                }
            }
        }
    }
}

/// Remove top-level keys whose value equals the built-in default (`hp2/store.py:_drop_defaults()`).
pub fn drop_defaults(values: &Value, defaults: &Value) -> Value {
    let Some(val_map) = values.as_object() else {
        return values.clone();
    };
    let def_map = defaults.as_object();
    let mut result = Map::new();
    for (key, value) in val_map {
        if let Some(dm) = def_map {
            if let Some(def_val) = dm.get(key) {
                if json_values_equal(value, def_val) {
                    continue;
                }
            }
        }
        result.insert(key.clone(), value.clone());
    }
    Value::Object(result)
}

/// Structural JSON equality matching Python's `==` semantics (e.g., `300 == 300.0`).
fn json_values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if na == nb {
                true
            } else {
                match (na.as_f64(), nb.as_f64()) {
                    (Some(fa), Some(fb)) => fa == fb,
                    _ => false,
                }
            }
        }
        (Value::Array(aa), Value::Array(bb)) => {
            aa.len() == bb.len() && aa.iter().zip(bb.iter()).all(|(x, y)| json_values_equal(x, y))
        }
        (Value::Object(ma), Value::Object(mb)) => {
            ma.len() == mb.len()
                && ma
                    .iter()
                    .all(|(k, v)| mb.get(k).is_some_and(|vb| json_values_equal(v, vb)))
        }
        _ => a == b,
    }
}

fn shallow_merge_over(defaults: &Value, overlay: Option<&Value>) -> Value {
    let mut out = defaults.as_object().cloned().unwrap_or_default();
    if let Some(Value::Object(map)) = overlay {
        for (k, v) in map {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

// ====================== CONFIG LOAD / SAVE ======================

/// Load `config.json` from `path` with all legacy migrations and default filling.
/// Exact 1:1 port of `hp2/store.py:load_config()`.
pub fn load_config_from(path: &Path) -> Value {
    let mut cfg = load_config_base(path);
    cfg["updates"] = crate::update_policy::migrate(&cfg, path.parent().unwrap_or(Path::new("")));
    cfg
}

fn load_config_base(path: &Path) -> Value {
    let defaults = default_config();
    if !path.exists() {
        return defaults;
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return defaults,
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let data: Value = match serde_json::from_str(trimmed) {
        Ok(v @ Value::Object(_)) => v,
        _ => return defaults,
    };
    let data_map = data.as_object().unwrap();

    let mut merged = defaults.clone();
    {
        let merged_map = merged.as_object_mut().unwrap();
        for (k, v) in data_map {
            merged_map.insert(k.clone(), v.clone());
        }

        // Fill nested template keys from defaults (2.3.2 pre-release compatibility).
        let def_templates = defaults.get("templates").cloned().unwrap_or_else(|| json!({}));
        let templates_entry = merged_map
            .entry("templates".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !templates_entry.is_object() {
            *templates_entry = Value::Object(Map::new());
        }
        fill_defaults(&def_templates, templates_entry);
        if let Some(tmap) = templates_entry.as_object_mut() {
            let def_tmap = def_templates.as_object();
            for (status, tmpl) in tmap.iter_mut() {
                if !tmpl.is_object() {
                    *tmpl = def_tmap
                        .and_then(|m| m.get(status))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                }
            }
        }

        // 1.x config migration: presence options lived in "presence_opts"
        let def_pres = default_presence();
        if data_map.contains_key("presence_opts") && !data_map.contains_key("presence") {
            let migrated = shallow_merge_over(&def_pres, data_map.get("presence_opts"));
            merged_map.insert("presence".to_string(), migrated);
        }
        let merged_pres = shallow_merge_over(&def_pres, merged_map.get("presence"));
        merged_map.insert("presence".to_string(), merged_pres);

        for key in ["ui", "window"] {
            if !merged_map.get(key).is_some_and(Value::is_object) {
                merged_map.insert(key.to_string(), json!({}));
            }
        }

        // 2.3.0 migration: top-level "library_view" -> ui["library_view"]
        let legacy_view = data_map.get("library_view").and_then(Value::as_str);
        if let Some(ui_map) = merged_map.get_mut("ui").and_then(Value::as_object_mut) {
            let current_view = ui_map.get("library_view").and_then(Value::as_str);
            if !matches!(current_view, Some("list" | "grid")) {
                if let Some(lv @ ("list" | "grid")) = legacy_view {
                    ui_map.insert("library_view".to_string(), Value::String(lv.to_string()));
                }
            }
            normalize_ui_config(ui_map);
        }
        merged_map.remove("library_view");

        // 2.3.0 dropped square-cover uploader: forget stale keys
        merged_map.remove("upload");
        merged_map.remove("square_cover_host");

        // Shallow merge screenshot, vndb, ratings over defaults
        for section in ["screenshot", "vndb", "ratings"] {
            let merged_sec = shallow_merge_over(
                defaults.get(section).unwrap(),
                merged_map.get(section),
            );
            merged_map.insert(section.to_string(), merged_sec);
        }

        // Migrate screenshot.screen_hotkey -> screenshot.hotkey when hotkey is empty
        if let Some(shot) = merged_map
            .get_mut("screenshot")
            .and_then(Value::as_object_mut)
        {
            let hotkey_empty = shot
                .get("hotkey")
                .and_then(Value::as_str)
                .map(|s| s.trim().is_empty())
                .unwrap_or(true);
            if hotkey_empty {
                let fallback = shot
                    .get("screen_hotkey")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                shot.insert("hotkey".to_string(), Value::String(fallback));
            }
            shot.remove("screen_hotkey");
            normalize_screenshot_fields_if_present(shot);
        }

        // Normalize Phase 2 tracking & visual session-merge preferences safely.
        let stop_finished = merged_map
            .get("stop_counting_finished_games")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        merged_map.insert(
            "stop_counting_finished_games".to_string(),
            Value::Bool(stop_finished),
        );
        let merge_enabled = merged_map
            .get("merge_sessions_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        merged_map.insert(
            "merge_sessions_enabled".to_string(),
            Value::Bool(merge_enabled),
        );
        let merge_gap = clamp_merge_sessions_gap(merged_map.get("merge_sessions_gap_minutes"));
        merged_map.insert("merge_sessions_gap_minutes".to_string(), json!(merge_gap));

        // Normalize optional Bangumi Personal Access Token fields safely (never logged).
        for key in ["bangumi_token", "bangumi_username", "bangumi_nickname"] {
            let clean = merged_map
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            merged_map.insert(key.to_string(), Value::String(clean));
        }
    }

    merged
}

/// Extract the optional Bangumi Personal Access Token from config without logging it.
pub fn extract_bangumi_token(cfg: &Value) -> String {
    cfg.get("bangumi_token")
        .and_then(Value::as_str)
        .or_else(|| cfg.pointer("/ratings/bangumi_token").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

pub fn load_config() -> Value {
    load_config_from(&config_file())
}

/// Write only one section of `config.json`, leaving everything else untouched.
pub fn update_config_section_in(path: &Path, section: &str, values: &Value) -> Result<(), String> {
    let args = (path.to_owned(), section.to_owned(), values.clone());
    CONFIG_WRITE.call(move |_| update_section(&args.0, &args.1, &args.2))
}

fn update_section(path: &Path, section: &str, values: &Value) -> Result<(), String> {
    let mut data = read_json_value(path);
    if !data.is_object() {
        data = Value::Object(Map::new());
    }
    let data_map = data.as_object_mut().unwrap();
    let current = data_map
        .entry(section.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !current.is_object() {
        *current = Value::Object(Map::new());
    }
    if let (Some(curr_map), Some(val_map)) = (current.as_object_mut(), values.as_object()) {
        for (k, v) in val_map {
            curr_map.insert(k.clone(), v.clone());
        }
        if section == "ui" {
            sanitize_ui_fields_if_present(curr_map);
        } else if section == "screenshot" {
            normalize_screenshot_fields_if_present(curr_map);
        }
    }
    write_json_atomic(path, &data)
}

pub fn update_config_section(section: &str, values: &Value) -> Result<(), String> {
    update_config_section_in(&config_file(), section, values)
}

/// Deep-merge with existing `config.json`, drop top-level defaults, and write atomically.
pub fn save_config_to(path: &Path, config: &Value) -> Result<(), String> {
    let (path, config) = (path.to_owned(), config.clone());
    CONFIG_WRITE.call(move |_| write_config(&path, &config))
}

fn write_config(path: &Path, config: &Value) -> Result<(), String> {
    let existing = read_json_value(path);
    let mut out = if existing.is_object() && config.is_object() {
        deep_merge(&existing, config)
    } else {
        config.clone()
    };
    if let Some(ui_map) = out.get_mut("ui").and_then(Value::as_object_mut) {
        sanitize_ui_fields_if_present(ui_map);
    }
    if let Some(shot_map) = out.get_mut("screenshot").and_then(Value::as_object_mut) {
        normalize_screenshot_fields_if_present(shot_map);
    }
    if let Some(out_map) = out.as_object_mut() {
        if out_map.contains_key("stop_counting_finished_games") {
            let v = out_map
                .get("stop_counting_finished_games")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out_map.insert("stop_counting_finished_games".to_string(), Value::Bool(v));
        }
        if out_map.contains_key("merge_sessions_enabled") {
            let v = out_map
                .get("merge_sessions_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out_map.insert("merge_sessions_enabled".to_string(), Value::Bool(v));
        }
        if out_map.contains_key("merge_sessions_gap_minutes") {
            let g = clamp_merge_sessions_gap(out_map.get("merge_sessions_gap_minutes"));
            out_map.insert("merge_sessions_gap_minutes".to_string(), json!(g));
        }
        for key in ["bangumi_token", "bangumi_username", "bangumi_nickname"] {
            if out_map.contains_key(key) {
                let clean = out_map
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                out_map.insert(key.to_string(), Value::String(clean));
            }
        }
    }
    if out.is_object() {
        out = drop_defaults(&out, &default_config());
    }
    write_json_atomic(path, &out)
}

pub fn save_config(config: &Value) -> Result<(), String> {
    save_config_to(&config_file(), config)
}

// ====================== GAMES LOAD / SAVE ======================

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn as_f64_or_zero(val: Option<&Value>) -> f64 {
    match val {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

/// Load `games.json` from `path` with `.corrupt-YYYYMMDD-HHMMSS` quarantine and `manual` inference.
/// Exact 1:1 port of `hp2/store.py:load_games()`.
pub fn load_games_from(path: &Path) -> Vec<Value> {
    if !path.exists() {
        return Vec::new();
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            quarantine_file(path, &err.to_string());
            return Vec::new();
        }
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(err) => {
            quarantine_file(path, &err.to_string());
            return Vec::new();
        }
    };
    let Value::Array(mut games) = parsed else {
        quarantine_file(path, "games.json is not a list");
        return Vec::new();
    };

    for game in &mut games {
        if let Some(map) = game.as_object_mut() {
            map.entry("total_seconds".to_string())
                .or_insert_with(|| json!(0));
            map.entry("process_names".to_string())
                .or_insert_with(|| json!([]));
            if !map.contains_key("manual") {
                let has_exe = map
                    .get("exe")
                    .and_then(Value::as_str)
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                let is_synced_only = is_truthy(map.get("vndb_synced"))
                    && !has_exe
                    && as_f64_or_zero(map.get("total_seconds")) <= 0.0;
                map.insert("manual".to_string(), Value::Bool(!is_synced_only));
            }
        }
    }
    games
}

pub fn load_games() -> Vec<Value> {
    load_games_from(&games_file())
}

/// Save `games.json`, quarantining a non-empty file if asked to write `[]`.
/// Exact 1:1 port of `hp2/store.py:save_games()`.
pub fn save_games_to(path: &Path, games: &[Value]) -> Result<(), String> {
    if games.is_empty() && path.exists() && !json_is_empty(path) {
        quarantine_file(path, "refusing to overwrite a non-empty library with []");
    }
    write_json_atomic(path, &Value::Array(games.to_vec()))
}

pub fn save_games(games: &[Value]) -> Result<(), String> {
    save_games_to(&games_file(), games)
}

// ====================== LEGACY IMPORT & DATA SUMMARY ======================

pub fn legacy_dir() -> PathBuf {
    INSTALL_DIR
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| INSTALL_DIR.clone())
}

pub fn json_is_empty(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(text) => matches!(
            text.strip_prefix('\u{feff}').unwrap_or(&text).trim(),
            "" | "[]" | "{}"
        ),
        Err(_) => false,
    }
}

pub fn stats_is_empty(path: &Path) -> bool {
    if !path.exists() {
        return true;
    }
    let conn = match Connection::open(path) {
        Ok(c) => c,
        Err(_) => return false,
    };
    matches!(conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0)), Ok(0))
}

/// True when importing over `path` would not lose existing real data (`hp2/store.py:can_replace()`).
pub fn can_replace(name: &str, path: &Path) -> bool {
    if !path.exists() {
        return true;
    }
    if name.ends_with(".json") {
        return json_is_empty(path);
    }
    if name == "stats.db" {
        return stats_is_empty(path);
    }
    false
}

/// A clean last SQLite close checkpoints its WAL. Never detach a live or
/// unrecovered journal from the database it belongs to.
pub(crate) fn ensure_no_journals(dir: &Path) -> Result<(), String> {
    for name in ["stats.db-wal", "stats.db-shm", "stats.db-journal"] {
        if dir.join(name).try_exists().map_err(|e| e.to_string())? {
            return Err(format!("Cannot replace stats.db while {name} is present"));
        }
    }
    Ok(())
}

/// Copy one file into `app_dir` if it would not clobber real data (`hp2/store.py:import_file()`).
pub fn import_file_into(source: &Path, app_dir: &Path) -> Option<String> {
    let name = source.file_name()?.to_string_lossy().into_owned();
    if !matches!(
        name.as_str(),
        "games.json" | "config.json" | "stats.db"
    ) {
        return None;
    }
    let target = app_dir.join(&name);
    if !can_replace(&name, &target) {
        return None;
    }
    let _ = fs::create_dir_all(app_dir);
    if name == "stats.db" {
        // A live legacy database may have uncheckpointed commits in its WAL.
        let conn = Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0)).ok()?;
        let staged = tempfile::NamedTempFile::new_in(app_dir).ok()?.into_temp_path();
        conn.execute("VACUUM INTO ?1", [staged.to_str()?]).ok()?;
        ensure_no_journals(app_dir).ok()?;
        staged.persist(&target).ok()?;
    } else {
        replace_bytes(&target, &fs::read(source).ok()?).ok()?;
    }
    Some(name)
}

pub fn import_file(source: &Path) -> Option<String> {
    import_file_into(source, &APP_DIR)
}

/// Copy `games.json` / `config.json` / `stats.db` from `legacy_dir` into `app_dir`.
pub fn import_legacy_from(src_legacy_dir: &Path, app_dir: &Path) -> Vec<String> {
    let mut imported = Vec::new();
    for name in ["games.json", "config.json", "stats.db"] {
        let source = src_legacy_dir.join(name);
        if source.exists() {
            if let Some(done) = import_file_into(&source, app_dir) {
                imported.push(done);
            }
        }
    }
    imported
}

pub fn import_legacy() -> Vec<String> {
    import_legacy_from(&legacy_dir(), &APP_DIR)
}

pub fn sessions_count_in(stats_path: &Path) -> i64 {
    if !stats_path.exists() {
        return 0;
    }
    let Ok(conn) = Connection::open(stats_path) else {
        return 0;
    };
    conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap_or(0)
}

pub fn sessions_count() -> i64 {
    sessions_count_in(&stats_file())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DataSummary {
    pub games: usize,
    pub sessions: i64,
}

pub fn data_summary_in(app_dir: &Path) -> DataSummary {
    DataSummary {
        games: load_games_from(&app_dir.join("games.json")).len(),
        sessions: sessions_count_in(&app_dir.join("stats.db")),
    }
}

pub fn data_summary() -> DataSummary {
    data_summary_in(&APP_DIR)
}

// ====================== WINDOWS STARTUP .LNK (NATIVE COM) ======================

pub fn startup_shortcut_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
        .join("Hygger Presence.lnk")
}

pub fn startup_enabled() -> bool {
    startup_shortcut_path().exists()
}

/// Normalize a path for containment checks even if the leaf does not yet exist.
fn resolve_loose(p: &Path) -> Option<PathBuf> {
    if let Ok(canon) = fs::canonicalize(p) {
        return Some(canon);
    }
    let mut cur = p.to_path_buf();
    let mut tail = Vec::new();
    while !cur.exists() {
        let name = cur.file_name()?.to_os_string();
        tail.push(name);
        if !cur.pop() {
            return None;
        }
    }
    let mut resolved = fs::canonicalize(&cur).ok()?;
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    Some(resolved)
}

/// True when `exe` lives inside `%TEMP%` or `%TMP%` (never point Startup at temp test builds).
pub fn runs_from_temp(exe: &Path) -> bool {
    let temp_str = std::env::var("TEMP")
        .or_else(|_| std::env::var("TMP"))
        .unwrap_or_default();
    if temp_str.is_empty() {
        return false;
    }
    let Some(temp_canon) = resolve_loose(Path::new(&temp_str)) else {
        return true;
    };
    let Some(exe_canon) = resolve_loose(exe) else {
        return true;
    };
    #[cfg(windows)]
    {
        let t = temp_canon.to_string_lossy().to_ascii_lowercase();
        let e = exe_canon.to_string_lossy().to_ascii_lowercase();
        e.starts_with(&t) && e.len() > t.len() && e.as_bytes()[t.len()] == b'\\'
    }
    #[cfg(not(windows))]
    {
        exe_canon.starts_with(&temp_canon) && exe_canon != temp_canon
    }
}

#[cfg(windows)]
mod com_lnk {
    use std::ffi::OsStr;
    use std::fs;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;

    struct ComScope {
        should_uninit: bool,
    }

    impl ComScope {
        fn enter() -> Option<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_ok() {
                Some(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // Thread already initialized as MTA; COM calls remain valid.
                Some(Self {
                    should_uninit: false,
                })
            } else {
                None
            }
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Read the target path of a Windows `.lnk` file via native COM `IShellLinkW` + `IPersistFile`.
    pub fn read_shortcut_target(lnk_path: &Path) -> Option<PathBuf> {
        if !lnk_path.exists() {
            return None;
        }
        let _com = ComScope::enter()?;
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let pf: IPersistFile = link.cast().ok()?;
            let wide_lnk = to_wide_null(lnk_path.as_os_str());
            pf.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ).ok()?;

            let mut buf = vec![0u16; 4096];
            link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            if len == 0 {
                return None;
            }
            Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
        }
    }

    /// Read the arguments stored in a Windows `.lnk` file via native COM `IShellLinkW`.
    #[allow(dead_code)]
    pub fn read_shortcut_arguments(lnk_path: &Path) -> Option<String> {
        if !lnk_path.exists() {
            return None;
        }
        let _com = ComScope::enter()?;
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let pf: IPersistFile = link.cast().ok()?;
            let wide_lnk = to_wide_null(lnk_path.as_os_str());
            pf.Load(PCWSTR(wide_lnk.as_ptr()), STGM_READ).ok()?;

            let mut buf = vec![0u16; 2048];
            link.GetArguments(&mut buf).ok()?;
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }

    /// Create or remove a Windows `.lnk` shortcut via native COM `IShellLinkW` + `IPersistFile`.
    pub fn set_shortcut(
        lnk_path: &Path,
        enabled: bool,
        target_exe: &Path,
        arguments: &str,
        working_dir: &Path,
    ) -> bool {
        if !enabled {
            let _ = fs::remove_file(lnk_path);
            return !lnk_path.exists();
        }
        if let Some(parent) = lnk_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Some(_com) = ComScope::enter() else {
            return false;
        };
        let res: windows::core::Result<()> = (|| unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let wide_target = to_wide_null(target_exe.as_os_str());
            let wide_args = to_wide_null(OsStr::new(arguments));
            let wide_dir = to_wide_null(working_dir.as_os_str());
            let wide_lnk = to_wide_null(lnk_path.as_os_str());

            link.SetPath(PCWSTR(wide_target.as_ptr()))?;
            link.SetArguments(PCWSTR(wide_args.as_ptr()))?;
            link.SetWorkingDirectory(PCWSTR(wide_dir.as_ptr()))?;
            // WindowStyle = 7 (SW_SHOWMINNOACTIVE), matching hp2/store.py:417
            link.SetShowCmd(SW_SHOWMINNOACTIVE)?;

            let pf: IPersistFile = link.cast()?;
            pf.Save(PCWSTR(wide_lnk.as_ptr()), true)?;
            Ok(())
        })();
        res.is_ok() && lnk_path.exists()
    }
}

#[cfg(not(windows))]
mod com_lnk {
    use std::path::{Path, PathBuf};

    pub fn read_shortcut_target(_lnk_path: &Path) -> Option<PathBuf> {
        None
    }

    #[allow(dead_code)]
    pub fn read_shortcut_arguments(_lnk_path: &Path) -> Option<String> {
        None
    }

    pub fn set_shortcut(
        _lnk_path: &Path,
        _enabled: bool,
        _target_exe: &Path,
        _arguments: &str,
        _working_dir: &Path,
    ) -> bool {
        false
    }
}

pub fn startup_target_of(lnk_path: &Path) -> Option<PathBuf> {
    com_lnk::read_shortcut_target(lnk_path)
}

#[cfg(test)]
pub(crate) fn startup_arguments_of(lnk_path: &Path) -> Option<String> {
    com_lnk::read_shortcut_arguments(lnk_path)
}

pub fn startup_target() -> Option<PathBuf> {
    startup_target_of(&startup_shortcut_path())
}

pub fn set_startup_at(
    lnk_path: &Path,
    enabled: bool,
    target_exe: &Path,
    arguments: &str,
    working_dir: &Path,
) -> bool {
    com_lnk::set_shortcut(lnk_path, enabled, target_exe, arguments, working_dir)
}

/// Create or remove `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\Hygger Presence.lnk`
/// pointing to the current executable with `--tray`.
pub fn set_startup(enabled: bool) -> bool {
    let lnk_path = startup_shortcut_path();
    if !enabled {
        return set_startup_at(&lnk_path, false, Path::new(""), "", Path::new(""));
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let work_dir = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    set_startup_at(&lnk_path, true, &exe, "--tray", &work_dir)
}

/// Repair a Startup shortcut whose recorded/resolved target disappeared.
/// Exact 1:1 port of `hp2/store.py:ensure_startup_entry()`.
pub fn ensure_startup_entry_with(
    config: &mut Value,
    lnk_path: &Path,
    current_exe: &Path,
    allow_repair: bool,
) -> bool {
    if !lnk_path.exists() {
        return false;
    }
    let recorded = config
        .get("startup_exe")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());

    if let Some(rec) = recorded {
        if Path::new(&rec).exists() {
            return false;
        }
    } else {
        // First run after upgrade: adopt whatever the existing .lnk says
        let Some(found) = startup_target_of(lnk_path) else {
            return false;
        };
        if found.exists() {
            if let Some(map) = config.as_object_mut() {
                map.insert(
                    "startup_exe".to_string(),
                    Value::String(found.to_string_lossy().into_owned()),
                );
            }
            return false;
        }
    }

    // Target is gone: repair only for release/installed builds outside %TEMP%
    if !allow_repair || runs_from_temp(current_exe) {
        return false;
    }
    let work_dir = current_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if set_startup_at(lnk_path, true, current_exe, "--tray", &work_dir) {
        let resolved = fs::canonicalize(current_exe).unwrap_or_else(|_| current_exe.to_path_buf());
        if let Some(map) = config.as_object_mut() {
            map.insert(
                "startup_exe".to_string(),
                Value::String(resolved.to_string_lossy().into_owned()),
            );
        }
        return true;
    }
    false
}

pub fn ensure_startup_entry(config: &mut Value) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let allow_repair = !cfg!(debug_assertions);
    ensure_startup_entry_with(config, &startup_shortcut_path(), &exe, allow_repair)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use tempfile::tempdir_in;

    #[test]
    fn ui_fonts_default_sanitize_and_round_trip() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test_tmp");
        fs::create_dir_all(&base).unwrap();
        let dir = tempdir_in(base).unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, r#"{"ui":{"cover_width":190}}"#).unwrap();
        let mut cfg = load_config_from(&path);
        assert_eq!(cfg["ui"]["font_family"], "");
        assert_eq!(cfg["ui"]["font_apply_all"], false);

        cfg["ui"]["font_family"] = json!("  微軟正黑體 UI  ");
        cfg["ui"]["font_apply_all"] = json!(true);
        save_config_to(&path, &cfg).unwrap();
        let saved = load_config_from(&path);
        assert_eq!(saved["ui"]["font_family"], "微軟正黑體 UI");
        assert_eq!(saved["ui"]["font_apply_all"], true);
        assert_eq!(saved["ui"]["cover_width"], 190);

        for bad in ["x\";color:red", "'quoted'", "a;b", "x{y}", "a\nb", "a\0b", "a\\b", "@Meiryo"] {
            let patch = json!({"font_family": bad, "font_apply_all": "false"});
            let raw = json!({"ui": patch});
            write_json_atomic(&path, &raw).unwrap();
            let loaded = load_config_from(&path);
            assert_eq!(loaded["ui"]["font_family"], "");
            assert_eq!(loaded["ui"]["font_apply_all"], false);
            save_config_to(&path, &raw).unwrap();
            assert_eq!(read_json_value(&path)["ui"]["font_family"], "");
            update_config_section_in(&path, "ui", &patch).unwrap();
            assert_eq!(read_json_value(&path)["ui"]["font_family"], "");
        }
        assert_eq!(sanitize_font_family(&json!("字".repeat(150))), "字".repeat(128));
    }

    #[test]
    fn test_shortcut_stores_tray_argument() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test_tmp");
        fs::create_dir_all(&base).unwrap();
        let dir = tempdir_in(&base).unwrap();
        let lnk = dir.path().join("Hygger Presence.lnk");
        let exe = dir.path().join("HyggerPresence.exe");
        fs::write(&exe, b"MZ").unwrap();

        assert!(set_startup_at(&lnk, true, &exe, "--tray", dir.path()));
        assert_eq!(startup_arguments_of(&lnk).as_deref(), Some("--tray"));
    }
}
