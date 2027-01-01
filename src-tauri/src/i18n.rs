//! UI strings, translations, and live language switching.
//!
//! 1:1 port of `hp2/i18n.py` (JSON table loading with UTF-8/BOM handling,
//! live reload from disk, English key fallback).

use crate::core::{debug_log, APP_DIR, BUNDLE_DIR, INSTALL_DIR};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("zh_TW", "\u{7e41}\u{9ad4}\u{4e2d}\u{6587}"),
    ("zh_CN", "\u{7b80}\u{4f53}\u{4e2d}\u{6587}"),
];

const EMBEDDED_EN_JSON: &str = include_str!("../resources/locales/en.json");
const EMBEDDED_ZH_TW_JSON: &str = include_str!("../resources/locales/zh_TW.json");
const EMBEDDED_ZH_CN_JSON: &str = include_str!("../resources/locales/zh_CN.json");

fn embedded_locale_table(code: &str) -> HashMap<String, String> {
    let raw = match code {
        "en" => EMBEDDED_EN_JSON,
        "zh_TW" => EMBEDDED_ZH_TW_JSON,
        "zh_CN" => EMBEDDED_ZH_CN_JSON,
        _ => return HashMap::new(),
    };
    parse_locale_json(raw, code)
}

#[derive(Debug, Clone, Serialize)]
pub struct LanguageInfo {
    pub code: String,
    pub label: String,
}

pub fn available_languages() -> Vec<LanguageInfo> {
    LANGUAGES
        .iter()
        .map(|(code, label)| LanguageInfo {
            code: (*code).to_string(),
            label: (*label).to_string(),
        })
        .collect()
}

/// Locate an optional on-disk locales directory for user overrides.
/// In release builds, no external `resources/` directory is required because all
/// bundled locale JSON files are compiled into the binary via `include_str!`.
pub fn default_locale_dir() -> PathBuf {
    let candidates: Vec<PathBuf> = vec![
        APP_DIR.join("locales"),
        BUNDLE_DIR.join("resources").join("locales"),
        INSTALL_DIR.join("resources").join("locales"),
        INSTALL_DIR.join("locales"),
        #[cfg(debug_assertions)]
        PathBuf::from("src-tauri").join("resources").join("locales"),
        #[cfg(debug_assertions)]
        PathBuf::from("resources").join("locales"),
        #[cfg(debug_assertions)]
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("locales"),
    ];
    for c in candidates {
        if c.join("en.json").exists() {
            return c;
        }
    }
    #[cfg(debug_assertions)]
    {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("locales")
    }
    #[cfg(not(debug_assertions))]
    {
        INSTALL_DIR.join("resources").join("locales")
    }
}

/// Thread-safe translation manager with live reload from disk and compile-time embedded fallback.
pub struct I18n {
    locale_dir: Mutex<PathBuf>,
    current: Mutex<String>,
    tables: Mutex<HashMap<String, Arc<HashMap<String, String>>>>,
    use_embedded_fallback: bool,
}

impl I18n {
    pub fn new(locale_dir: PathBuf) -> Self {
        Self {
            locale_dir: Mutex::new(locale_dir),
            current: Mutex::new("en".to_string()),
            tables: Mutex::new(HashMap::new()),
            use_embedded_fallback: false,
        }
    }

    pub fn with_default_dir() -> Self {
        Self {
            locale_dir: Mutex::new(default_locale_dir()),
            current: Mutex::new("en".to_string()),
            tables: Mutex::new(HashMap::new()),
            use_embedded_fallback: true,
        }
    }

    /// Construct with a custom disk directory while still merging compile-time embedded fallback keys.
    pub fn with_embedded_and_dir(locale_dir: PathBuf) -> Self {
        Self {
            locale_dir: Mutex::new(locale_dir),
            current: Mutex::new("en".to_string()),
            tables: Mutex::new(HashMap::new()),
            use_embedded_fallback: true,
        }
    }

    pub fn set_locale_dir(&self, dir: PathBuf) {
        *self.locale_dir.lock().unwrap_or_else(|e| e.into_inner()) = dir;
        self.reload_locales();
    }

    pub fn locale_dir(&self) -> PathBuf {
        self.locale_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Load a cached locale table handle (O(1) clone, zero full-table allocation on cache hits).
    fn load_table_arc(&self, code: &str) -> Arc<HashMap<String, String>> {
        {
            let cache = self.tables.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = cache.get(code) {
                return Arc::clone(existing);
            }
        }

        let dir = self.locale_dir();
        let path = dir.join(format!("{code}.json"));
        let disk_table = read_locale_file(&path, code);
        let table = Arc::new(if self.use_embedded_fallback {
            let mut merged = embedded_locale_table(code);
            for (k, v) in disk_table {
                if !v.is_empty() {
                    merged.insert(k, v);
                }
            }
            merged
        } else {
            disk_table
        });

        let mut cache = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(code.to_string(), Arc::clone(&table));
        table
    }

    /// Load a single locale JSON file (UTF-8 with optional BOM). Cached until `reload_locales()`.
    pub fn load_table(&self, code: &str) -> HashMap<String, String> {
        (*self.load_table_arc(code)).clone()
    }

    /// Forget cached tables so edited JSON files on disk are picked up immediately.
    pub fn reload_locales(&self) -> usize {
        let mut cache = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        cache.clear();
        cache.len()
    }

    /// Set the active language code; unknown codes fall back to `"en"`.
    pub fn set_language(&self, code: &str) -> String {
        let valid = if LANGUAGES.iter().any(|(k, _)| *k == code) {
            code.to_string()
        } else {
            "en".to_string()
        };
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = valid.clone();
        let _ = self.load_table_arc(&valid);
        valid
    }

    pub fn language(&self) -> String {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Translate `text` in the active language, falling back to the English key `text`.
    pub fn tr(&self, text: &str) -> String {
        let lang = self.language();
        let table = self.load_table_arc(&lang);
        table
            .get(text)
            .cloned()
            .unwrap_or_else(|| text.to_string())
    }

    /// Return the full active translation dictionary (or for a specific language code).
    pub fn get_table(&self, code: Option<&str>) -> HashMap<String, String> {
        let lang = match code {
            Some(c) if LANGUAGES.iter().any(|(k, _)| *k == c) => c.to_string(),
            Some(_) => "en".to_string(),
            None => self.language(),
        };
        self.load_table(&lang)
    }

    /// Collect all known English source keys across all languages (`hp2/i18n.py:_sources()`).
    pub fn all_sources(&self) -> HashSet<String> {
        let mut sources = HashSet::new();
        for (code, _) in LANGUAGES {
            for key in self.load_table_arc(code).keys() {
                sources.insert(key.clone());
            }
        }
        sources
    }
}

fn parse_locale_json(raw: &str, code: &str) -> HashMap<String, String> {
    // Strip UTF-8 BOM (matching Python's encoding="utf-8-sig")
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Object(map)) => map
            .into_iter()
            .map(|(k, v)| {
                let val_str = match v {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                };
                (k, val_str)
            })
            .collect(),
        Ok(_) => {
            debug_log(&format!("locale {code} failed to load: root is not an object"));
            HashMap::new()
        }
        Err(err) => {
            debug_log(&format!("locale {code} failed to load: {err}"));
            HashMap::new()
        }
    }
}

fn read_locale_file(path: &Path, code: &str) -> HashMap<String, String> {
    if !path.exists() {
        return HashMap::new();
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            debug_log(&format!("locale {code} failed to load: {err}"));
            return HashMap::new();
        }
    };
    parse_locale_json(&raw, code)
}
