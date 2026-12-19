//! Hygger Presence - Isolated Folder-Title Visual Novel Auto-Import (Visual Backlog Shelf).
//!
//! Strictly read-only on scanned directories:
//! - Discovers immediate child folders (1 level deep), ignoring hidden/system folders.
//! - Cleans release/archive noise from folder names for VNDB Kana `/vn` search.
//! - Applies strict high-confidence matching (exact normalized match or high Dice/token
//!   similarity with a clear margin over #2) so ambiguous/weak matches are skipped as Unsure.
//! - Optionally auto-selects the game's `.exe` when a folder contains exactly 1 game `.exe`;
//!   otherwise imports the game as a clean folder-only shelf entry (`path = game_dir`).
//! - Deduplicates by both folder path (exact dir or existing `.exe` inside dir) and `vndb_id`.

use crate::core::debug_log;
use crate::detector::norm_path_key;
use crate::vndb::{
    build_headers, cancellable_sleep, extract_vn_info, send_with_backoff, shared_http_client,
    API_BASE,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

/// VNDB `/vn` fields requested during folder import (standard `VN_FIELDS` + `aliases` + `titles.latin`).
pub const IMPORT_VN_FIELDS: &str = "id,title,alttitle,aliases,titles.title,titles.latin,titles.lang,\
image.url,released,developers.name,average,rating,votecount,\
length_minutes,length_votes";

/// Polite delay between consecutive VNDB HTTP requests during batch folder scanning.
const REQUEST_SPACING_MS: u64 = 220;

/// Strict fuzzy match acceptance thresholds (when no exact normalized match exists).
const FUZZY_MIN_SCORE: f64 = 0.84;
const FUZZY_MIN_MARGIN: f64 = 0.08;
const FUZZY_MIN_QUERY_CHARS: usize = 3;

// ====================== REPORT TYPES ======================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportedFolderItem {
    pub folder_name: String,
    pub folder_path: String,
    pub assigned_path: String,
    /// `"auto_exe"` or `"folder_only"`
    pub path_kind: String,
    pub vndb_id: String,
    pub title: String,
    pub exe_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnsureFolderItem {
    pub folder_name: String,
    pub folder_path: String,
    pub cleaned_query: String,
    /// `"no_results"`, `"low_confidence"`, `"ambiguous"`, `"empty_title"`, or `"network_error"`
    pub reason_code: String,
    pub reason_detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DuplicateFolderItem {
    pub folder_name: String,
    pub folder_path: String,
    pub existing_title: String,
    pub vndb_id: String,
    /// `"folder_path"` or `"vndb_id"`
    pub matched_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderImportReport {
    pub root_dir: String,
    pub scanned: usize,
    pub total_folders: usize,
    pub cancelled: bool,
    pub imported: Vec<ImportedFolderItem>,
    pub unsure: Vec<UnsureFolderItem>,
    pub already_in_library: Vec<DuplicateFolderItem>,
}

/// Internal scan output pairing the user-facing report with the constructed `GameEntry` JSON values.
pub struct FolderImportOutcome {
    pub report: FolderImportReport,
    pub new_games: Vec<Value>,
}

// ====================== FOLDER DISCOVERY (READ-ONLY) ======================

const IGNORED_SYSTEM_DIRS: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "$windows.~bt",
    "$windows.~ws",
    "recycler",
    "config.msi",
    "recovery",
    "msocache",
    "perflogs",
];

fn is_ignored_top_folder(path: &Path, name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.starts_with('$') {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    if IGNORED_SYSTEM_DIRS.contains(&low.as_str()) {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(meta) = fs::symlink_metadata(path) {
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
            if meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
                return true;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    false
}

/// Discover immediate child subdirectories (1 level deep), ignoring hidden/system folders.
/// Strictly read-only — never writes or modifies anything in `root`.
pub fn discover_subfolders(root: &Path) -> Result<Vec<PathBuf>, String> {
    if !root.is_dir() {
        return Err(format!("Selected folder does not exist: {}", root.display()));
    }
    let entries = fs::read_dir(root)
        .map_err(|e| format!("Failed to read folder {}: {e}", root.display()))?;
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_ignored_top_folder(&path, &name) {
            continue;
        }
        dirs.push(path);
    }
    dirs.sort_by(|a, b| {
        let na = a
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let nb = b
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        na.cmp(&nb)
    });
    Ok(dirs)
}

// ====================== FOLDER TITLE CLEANING ======================

static LEADING_BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:\[[^\[\]]*\]|【[^【】]*】|［[^［］]*］|〔[^〔〕]*〕)\s*").unwrap()
});

static LEADING_NOISE_PAREN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:\(([^()]*)\)|（([^（）]*)）)\s*").unwrap()
});

static TRAILING_BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s*(?:\[[^\[\]]*\]|【[^【】]*】|［[^［］]*］|〔[^〔〕]*〕)\s*$").unwrap()
});

static ANY_PAREN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\(([^()]*)\)|（([^（）]*)）").unwrap()
});

static ANY_SQUARE_BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[([^\[\]]*)\]|【([^【】]*)】|［([^［］]*)］|〔([^〔〕]*)〕").unwrap()
});

static NOISE_TAG_INNER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:",
        r"\d{4}[-./_]?\d{2}(?:[-./_]?\d{2})?|",
        r"\d{6,8}|",
        r"jp|jpn|ja|en|eng|cn|chs|cht|zh|zh[-_]?(?:cn|tw|hans|hant)|kr|ko|",
        r"raw|uncensored|censored|steam|gog|dl|dl版|pkg|iso|dvd|cd|pc|win|windows|hd|fhd|remaster|",
        r"r18|r-18|18\+|18禁|18禁ゲーム|全年齢|全年龄|体験版|体验版|trial|demo|",
        r"中文|简体|繁体|簡體|繁體|简中|繁中|双语|雙語|多语言|多語言|官中|官方中文|",
        r"汉化|漢化|机翻|機翻|精翻|生肉|熟肉|移植|破解|修正|去码|去碼|无码|無碼|步兵|无修|無修|無修正|无修正|",
        r"硬盘版|硬盤版|免安装|免安裝|绿色版|綠色版|完整版|整合版|典藏版|豪华版|豪華版|",
        r"全cg|cg|ost|特典|攻略|存档|存檔|补丁|補丁|dlc|patch|update|",
        r"v(?:er)?\.?\s*\d+(?:\.\d+)*[a-z]?|",
        r".*(?:汉化|漢化|字幕|翻译|翻譯|壓制|压制|移植|官中|中文|修正|無修|无修|特典|硬盘|硬盤|免安装|免安裝|DL版|18禁).*",
        r")$"
    ))
    .unwrap()
});

static PLUS_BONUS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\s*[+＋]\s*(?:",
        r"全\s*cg|cg|ost|soundtrack|bgm|artbook|bonus|dlc|patch|update|",
        r"特典|攻略|存档|存檔|全存档|全存檔|补丁|補丁|修正|去码|去碼|壁紙|壁纸|",
        r"ボイス|ドラマcd|設定資料|设定资料|サントラ|ボーカル|主題歌|op|ed|ミニゲーム",
        r")[^\s+＋]*"
    ))
    .unwrap()
});

static VERSION_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|[\s._\-])(?:ver\.?|version|v|rev\.?|build|patch|update)\s*\d+(?:\.\d+)*[a-z]?($|[\s._\-+])")
        .unwrap()
});

static EDITION_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(^|[\s._\-+])(?:",
        r"硬盘版|硬盤版|免安装版?|免安裝版?|绿色版|綠色版|完整版|整合版|典藏版|豪华版|豪華版|",
        r"中文版|汉化版|漢化版|简体中文版?|簡體中文版?|繁体中文版?|繁體中文版?|日文版|英文版|官方中文|官中|",
        r"生肉|熟肉|精翻版?|机翻版?|機翻版?|步兵版?|無修正|无修正|无码版?|無碼版?|DL版|パッケージ版|Steam版?|",
        r"全CG|全cg|R18|R-18|18禁|CHS|CHT|ENG|JPN",
        r")($|[\s._\-+])"
    ))
    .unwrap()
});

static MULTI_WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());

fn is_noise_tag_inner(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return true;
    }
    NOISE_TAG_INNER_RE.is_match(trimmed)
}

fn trim_edge_separators(s: &str) -> String {
    let trimmed = s.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '_' | '+' | '＋' | '·' | '|' | '/' | '\\')
    });
    MULTI_WS_RE.replace_all(trimmed, " ").trim().to_string()
}

/// Clean release/archive noise from a folder name while preserving the real VN title.
/// Falls back to the raw trimmed folder name if aggressive stripping leaves an empty/too-short result.
pub fn clean_folder_title(folder_name: &str) -> String {
    let raw = folder_name.trim();
    if raw.is_empty() {
        return String::new();
    }

    let mut s = raw.to_string();

    // 1. Strip repeated leading bracketed tags like `[20250418]`, `[JP]`, `[ゆずソフト]`, `【汉化】`
    //    and leading noise parentheses like `(18禁ゲーム)` / `(CN)`.
    loop {
        let mut progressed = false;
        if let Some(m) = LEADING_BRACKET_RE.find(&s) {
            let rest = s[m.end()..].trim();
            if !rest.is_empty() {
                s = rest.to_string();
                progressed = true;
            }
        }
        if let Some(caps) = LEADING_NOISE_PAREN_RE.captures(&s) {
            let inner = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            if is_noise_tag_inner(inner) {
                let whole = caps.get(0).unwrap();
                let rest = s[whole.end()..].trim();
                if !rest.is_empty() {
                    s = rest.to_string();
                    progressed = true;
                }
            }
        }
        if !progressed {
            break;
        }
    }

    // 2. Strip repeated trailing `[...]`, `【...】` tags when title text precedes them.
    loop {
        if let Some(m) = TRAILING_BRACKET_RE.find(&s) {
            let before = s[..m.start()].trim();
            if !before.is_empty() {
                s = before.to_string();
                continue;
            }
        }
        break;
    }

    // 3. Strip inline/trailing noise parentheses like `(CHS)`, `（中文）`, `[DL版]`, `[無修正]`.
    s = ANY_SQUARE_BRACKET_RE
        .replace_all(&s, |caps: &regex::Captures| {
            let inner = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .or_else(|| caps.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            if is_noise_tag_inner(inner) {
                " ".to_string()
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    s = ANY_PAREN_RE
        .replace_all(&s, |caps: &regex::Captures| {
            let inner = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            if is_noise_tag_inner(inner) {
                " ".to_string()
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    // 4. Strip bonus tags (`+全CG`, `+OST`, `+特典`), version tags (`v1.0`, `ver1.02`),
    //    and release/edition suffixes (`硬盘版`, `免安装`, etc.).
    s = PLUS_BONUS_RE.replace_all(&s, " ").into_owned();
    loop {
        let next = VERSION_SUFFIX_RE.replace_all(&s, "$1 $2").into_owned();
        if next == s {
            break;
        }
        s = next;
    }
    loop {
        let next = EDITION_SUFFIX_RE.replace_all(&s, "$1 $2").into_owned();
        if next == s {
            break;
        }
        s = next;
    }

    // Re-strip trailing brackets exposed after removing version/edition suffixes.
    loop {
        if let Some(m) = TRAILING_BRACKET_RE.find(&s) {
            let before = s[..m.start()].trim();
            if !before.is_empty() {
                s = before.to_string();
                continue;
            }
        }
        break;
    }

    // 5. Normalize underscores and collapse whitespace/dangling separators.
    s = s.replace('_', " ");
    s = trim_edge_separators(&s);

    // 6. Fallback to raw-trimmed query if aggressive stripping left an empty or too-short string.
    let raw_alnum = raw.chars().filter(|c| c.is_alphanumeric()).count();
    let cleaned_alnum = s.chars().filter(|c| c.is_alphanumeric()).count();
    if s.is_empty() || (cleaned_alnum < 2 && raw_alnum >= 2) {
        return raw.to_string();
    }
    s
}

// ====================== SINGLE-.EXE DETECTION ======================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExeDetection {
    Single(PathBuf),
    Multiple(usize),
    None,
}

const IGNORED_HELPER_EXES_EXACT: &[&str] = &[
    "crashpad_handler.exe",
    "dxsetup.exe",
    "dxwebsetup.exe",
    "leproc.exe",
    "autorun.exe",
    "oalinst.exe",
    "notification_helper.exe",
    "elevated_tracing_service.exe",
];

const IGNORED_HELPER_EXE_PREFIXES: &[&str] = &[
    "unins",
    "setup",
    "install",
    "config",
    "setting",
    "unitycrashhandler",
    "ue4prereq",
    "ue5prereq",
    "vcredist",
    "vc_redist",
    "locale.emulator",
    "updater",
    "reg",
    "crashpad",
    "crashhandler",
    "crashreporter",
];

const IGNORED_NESTED_SUBDIRS: &[&str] = &[
    "_commonredist",
    "redist",
    "directx",
    "support",
    "bonus",
    "ost",
    "soundtrack",
    "save",
    "savedata",
    "manual",
    "wallpaper",
    "cg",
    "artbook",
];

/// Returns `true` when an `.exe` filename is an obvious non-game helper, redist, or uninstaller.
pub fn is_ignored_helper_exe(file_name: &str) -> bool {
    let low = file_name.trim().to_ascii_lowercase();
    if !low.ends_with(".exe") {
        return true;
    }
    if IGNORED_HELPER_EXES_EXACT.contains(&low.as_str()) {
        return true;
    }
    IGNORED_HELPER_EXE_PREFIXES
        .iter()
        .any(|prefix| low.starts_with(prefix))
}

fn collect_game_exes_in_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_ignored_helper_exe(&name) {
            found.push(path);
        }
    }
    found.sort_by(|a, b| norm_path_key(a).cmp(&norm_path_key(b)));
    found
}

/// Inspect `.exe` files in `game_dir` (and 1 level deep only if the immediate folder has 0 game `.exe`s),
/// filtering out non-game helper/redist executables. Strictly read-only.
pub fn detect_single_game_exe(game_dir: &Path) -> ExeDetection {
    if !game_dir.is_dir() {
        return ExeDetection::None;
    }
    let mut found = collect_game_exes_in_dir(game_dir);
    if found.is_empty() {
        if let Ok(entries) = fs::read_dir(game_dir) {
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    if !p.is_dir() {
                        return false;
                    }
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    !name.is_empty()
                        && !name.starts_with('.')
                        && !IGNORED_NESTED_SUBDIRS.contains(&name.as_str())
                })
                .collect();
            subdirs.sort_by(|a, b| norm_path_key(a).cmp(&norm_path_key(b)));
            for sub in subdirs {
                found.extend(collect_game_exes_in_dir(&sub));
            }
        }
    }

    match found.len() {
        0 => ExeDetection::None,
        1 => ExeDetection::Single(found.into_iter().next().unwrap()),
        n => ExeDetection::Multiple(n),
    }
}

// ====================== STRICT VNDB CONFIDENCE MATCHING ======================

/// NFKC-normalized, lowercase, punctuation/whitespace-stripped comparison string.
pub fn normalize_for_match(s: &str) -> String {
    s.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

static SEQUEL_NUM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-~〜:：/])(?:(?:vol\.?|part|ep\.?|episode|chapter|#)\s*)?(\d{1,2}|ii|iii|iv|vi|vii|viii)(?:$|[\s._\-~〜:：/!！?？])")
        .unwrap()
});

fn extract_sequel_markers(s: &str) -> Vec<String> {
    let nfkc: String = s.nfkc().collect();
    let mut markers = Vec::new();
    for caps in SEQUEL_NUM_RE.captures_iter(&nfkc) {
        if let Some(m) = caps.get(1) {
            let tok = m.as_str().to_ascii_lowercase();
            let canonical = match tok.as_str() {
                "ii" => "2".to_string(),
                "iii" => "3".to_string(),
                "iv" => "4".to_string(),
                "vi" => "6".to_string(),
                "vii" => "7".to_string(),
                "viii" => "8".to_string(),
                other => other.trim_start_matches('0').to_string(),
            };
            if !canonical.is_empty() && !markers.contains(&canonical) {
                markers.push(canonical);
            }
        }
    }
    markers
}

fn char_bigram_dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }
    if ca == cb {
        return 1.0;
    }
    if ca.len() < 2 || cb.len() < 2 {
        return 0.0;
    }
    let mut counts: HashMap<(char, char), usize> = HashMap::with_capacity(ca.len());
    for pair in ca.windows(2) {
        *counts.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for pair in cb.windows(2) {
        if let Some(cnt) = counts.get_mut(&(pair[0], pair[1])) {
            if *cnt > 0 {
                *cnt -= 1;
                overlap += 1;
            }
        }
    }
    (2.0 * overlap as f64) / ((ca.len() - 1) + (cb.len() - 1)) as f64
}

fn split_word_tokens(s: &str) -> Vec<String> {
    let nfkc: String = s.nfkc().flat_map(char::to_lowercase).collect();
    nfkc.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_string)
        .collect()
}

fn token_dice(a: &str, b: &str) -> Option<f64> {
    let ta = split_word_tokens(a);
    let tb = split_word_tokens(b);
    if ta.len() < 2 || tb.len() < 2 {
        return None;
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for t in &ta {
        *counts.entry(t.as_str()).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for t in &tb {
        if let Some(cnt) = counts.get_mut(t.as_str()) {
            if *cnt > 0 {
                *cnt -= 1;
                overlap += 1;
            }
        }
    }
    Some((2.0 * overlap as f64) / (ta.len() + tb.len()) as f64)
}

#[derive(Debug, Clone)]
struct CandidateTitle {
    text: String,
    /// 3 = primary (`title` / `alttitle`), 2 = official `titles[]`, 1 = `aliases[]`
    tier: u8,
}

fn extract_candidate_titles(vn: &Value) -> Vec<CandidateTitle> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, u8)> = HashSet::new();
    let mut push = |raw: &str, tier: u8| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = (normalize_for_match(trimmed), tier);
        if !key.0.is_empty() && seen.insert(key) {
            out.push(CandidateTitle {
                text: trimmed.to_string(),
                tier,
            });
        }
    };

    if let Some(t) = vn.get("title").and_then(Value::as_str) {
        push(t, 3);
    }
    if let Some(t) = vn.get("alttitle").and_then(Value::as_str) {
        push(t, 3);
    }
    if let Some(titles) = vn.get("titles").and_then(Value::as_array) {
        for item in titles {
            if let Some(t) = item.get("title").and_then(Value::as_str) {
                push(t, 2);
            }
            if let Some(t) = item.get("latin").and_then(Value::as_str) {
                push(t, 2);
            }
        }
    }
    if let Some(aliases) = vn.get("aliases").and_then(Value::as_array) {
        for item in aliases {
            if let Some(t) = item.as_str() {
                push(t, 1);
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchDecision {
    Matched {
        vn: Value,
        score: f64,
        exact: bool,
    },
    Unsure {
        reason_code: &'static str,
        reason_detail: String,
    },
}

fn score_candidate(query: &str, q_norm: &str, q_sequels: &[String], vn: &Value) -> (u8, f64) {
    let titles = extract_candidate_titles(vn);
    let mut best_exact_tier = 0u8;
    let mut best_fuzzy = 0.0f64;

    for ct in &titles {
        let c_norm = normalize_for_match(&ct.text);
        if c_norm.is_empty() {
            continue;
        }
        if c_norm == q_norm {
            best_exact_tier = best_exact_tier.max(ct.tier);
            best_fuzzy = 1.0;
            continue;
        }
        let cd = char_bigram_dice(q_norm, &c_norm);
        let mut sim = match token_dice(query, &ct.text) {
            Some(td) => 0.65 * cd + 0.35 * td,
            None => cd,
        };
        // Guard against sequel/volume number mismatch (e.g. `Vol. 1` vs `Vol. 2`, `D.C. 4` vs `D.C. 5`).
        let c_sequels = extract_sequel_markers(&ct.text);
        if !q_sequels.is_empty() && !c_sequels.is_empty() && q_sequels != c_sequels {
            sim *= 0.5;
        } else if q_sequels.is_empty() != c_sequels.is_empty() && sim < 0.99 {
            // Query has no sequel number while candidate does (or vice versa), e.g., "CLANNAD" vs "CLANNAD 2".
            sim *= 0.75;
        }
        if sim > best_fuzzy {
            best_fuzzy = sim;
        }
    }

    (best_exact_tier, best_fuzzy)
}

fn candidate_display_title(vn: &Value) -> String {
    let info = extract_vn_info(vn, None);
    info.get("original")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| info.get("title").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// Strictly match a cleaned folder title against raw VNDB `/vn` search candidates.
/// Never guesses on weak scores or close ties.
pub fn match_vndb_candidates(query: &str, candidates: &[Value]) -> MatchDecision {
    let q_norm = normalize_for_match(query);
    if q_norm.is_empty() {
        return MatchDecision::Unsure {
            reason_code: "empty_title",
            reason_detail: String::new(),
        };
    }
    if candidates.is_empty() {
        return MatchDecision::Unsure {
            reason_code: "no_results",
            reason_detail: String::new(),
        };
    }

    let q_sequels = extract_sequel_markers(query);

    let mut scored: Vec<(usize, u8, f64)> = candidates
        .iter()
        .enumerate()
        .map(|(i, vn)| {
            let (exact_tier, sim) = score_candidate(query, &q_norm, &q_sequels, vn);
            (i, exact_tier, sim)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.cmp(&b.0))
    });

    let (best_idx, best_exact, best_score) = scored[0];
    let second = scored.get(1).copied();

    // 1. Exact normalized match path
    if best_exact > 0 {
        if let Some((sec_idx, sec_exact, _)) = second {
            if sec_exact == best_exact {
                let t1 = candidate_display_title(&candidates[best_idx]);
                let t2 = candidate_display_title(&candidates[sec_idx]);
                return MatchDecision::Unsure {
                    reason_code: "ambiguous",
                    reason_detail: format!("{t1} / {t2}"),
                };
            }
        }
        return MatchDecision::Matched {
            vn: candidates[best_idx].clone(),
            score: 1.0,
            exact: true,
        };
    }

    // 2. Non-exact fuzzy match path (strict threshold + clear margin over #2)
    if q_norm.chars().count() < FUZZY_MIN_QUERY_CHARS {
        return MatchDecision::Unsure {
            reason_code: "low_confidence",
            reason_detail: candidate_display_title(&candidates[best_idx]),
        };
    }

    if best_score < FUZZY_MIN_SCORE {
        return MatchDecision::Unsure {
            reason_code: "low_confidence",
            reason_detail: candidate_display_title(&candidates[best_idx]),
        };
    }

    if let Some((sec_idx, _, sec_score)) = second {
        if (best_score - sec_score) < FUZZY_MIN_MARGIN {
            let t1 = candidate_display_title(&candidates[best_idx]);
            let t2 = candidate_display_title(&candidates[sec_idx]);
            return MatchDecision::Unsure {
                reason_code: "ambiguous",
                reason_detail: format!("{t1} / {t2}"),
            };
        }
    }

    MatchDecision::Matched {
        vn: candidates[best_idx].clone(),
        score: best_score,
        exact: false,
    }
}

// ====================== DUPLICATE DETECTION ======================

#[derive(Debug, Clone)]
pub struct ExistingLibraryIndex {
    /// `(normalized_exe_or_dir_path, display_title, vndb_id)`
    path_entries: Vec<(String, String, String)>,
    /// `vndb_id_lower -> display_title`
    by_vndb_id: HashMap<String, String>,
}

fn game_display_title(g: &Value) -> String {
    g.get("original")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| g.get("title").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string()
}

impl ExistingLibraryIndex {
    pub fn from_games(games: &[Value]) -> Self {
        let mut path_entries = Vec::new();
        let mut by_vndb_id = HashMap::new();
        for g in games {
            let title = game_display_title(g);
            let vid = g
                .get("vndb_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_lowercase();
            if !vid.is_empty() {
                by_vndb_id.entry(vid.clone()).or_insert_with(|| title.clone());
            }
            let raw_exe = g.get("exe").and_then(Value::as_str).unwrap_or("").trim();
            if !raw_exe.is_empty() {
                let norm = norm_path_key(Path::new(raw_exe));
                if !norm.is_empty() {
                    path_entries.push((norm, title, vid));
                }
            }
        }
        Self {
            path_entries,
            by_vndb_id,
        }
    }

    /// Check if `folder` matches an existing library entry (either exact folder path
    /// OR an existing `.exe` located inside `folder`).
    pub fn find_by_folder(&self, folder: &Path) -> Option<(String, String)> {
        let folder_norm = norm_path_key(folder);
        if folder_norm.is_empty() {
            return None;
        }
        let sep = std::path::MAIN_SEPARATOR;
        let prefix = format!("{folder_norm}{sep}");
        for (existing_norm, title, vid) in &self.path_entries {
            if existing_norm == &folder_norm || existing_norm.starts_with(&prefix) {
                return Some((title.clone(), vid.clone()));
            }
        }
        None
    }

    /// Check if `vndb_id` already exists in the library (or was imported earlier in the same batch).
    pub fn find_by_vndb_id(&self, vndb_id: &str) -> Option<String> {
        let key = vndb_id.trim().to_lowercase();
        if key.is_empty() {
            return None;
        }
        self.by_vndb_id.get(&key).cloned()
    }

    /// Record a newly imported game so subsequent duplicate folders in the same scan are caught.
    pub fn insert_imported(&mut self, path: &Path, title: &str, vndb_id: &str) {
        let norm = norm_path_key(path);
        let vid = vndb_id.trim().to_lowercase();
        if !norm.is_empty() {
            self.path_entries
                .push((norm, title.to_string(), vid.clone()));
        }
        if !vid.is_empty() {
            self.by_vndb_id
                .entry(vid)
                .or_insert_with(|| title.to_string());
        }
    }
}

// ====================== GAME ENTRY BUILDER ======================

/// Build a library `GameEntry` JSON value from a matched raw VNDB `/vn` object and resolved path.
pub fn build_imported_game_entry(vn: &Value, assigned_path: &Path) -> Value {
    let info = extract_vn_info(vn, None);
    let vid = info
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = info
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&vid)
        .to_string();
    let original = info
        .get("original")
        .and_then(Value::as_str)
        .unwrap_or(&title)
        .to_string();
    let romanized = info
        .get("romanized")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let image = info
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let developer = info
        .get("developer")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();
    let year = info
        .get("year")
        .and_then(Value::as_str)
        .unwrap_or("????")
        .to_string();
    let released = info
        .get("released")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rating_average = info
        .get("rating_average")
        .and_then(Value::as_str)
        .unwrap_or("N/A")
        .to_string();
    let rating_weighted = info
        .get("rating_weighted")
        .and_then(Value::as_str)
        .unwrap_or("N/A")
        .to_string();
    let vndb_votes = info
        .get("vndb_votes")
        .and_then(Value::as_str)
        .unwrap_or("N/A")
        .to_string();
    let length_minutes = info
        .get("length_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let length_votes = info
        .get("length_votes")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    let mut obj = json!({
        "exe": assigned_path.to_string_lossy().into_owned(),
        "vndb_id": vid,
        "title": title,
        "original": original,
        "romanized": romanized,
        "image": image,
        "developer": developer,
        "year": year,
        "released": released,
        "rating_average": rating_average,
        "rating_weighted": rating_weighted,
        "vndb_votes": vndb_votes,
        "length_minutes": length_minutes,
        "length_votes": length_votes,
        "manual": true,
        "process_names": [],
        "total_seconds": 0,
    });
    if !image.is_empty() {
        obj["vndb_image"] = json!(image);
    }
    obj
}

// ====================== LIVE VNDB SEARCH & BATCH SCANNER ======================

/// Query VNDB Kana `POST /vn` with `IMPORT_VN_FIELDS` (including `aliases`), polite 429 backoff,
/// and live cancellation support.
pub fn search_vndb_raw_for_import(
    query: &str,
    token: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Value>, String> {
    let text = query.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let http = shared_http_client();
    let url = format!("{API_BASE}/vn");
    let payload = json!({
        "filters": ["search", "=", text],
        "fields": IMPORT_VN_FIELDS,
        "sort": "searchrank",
        "results": 10,
    });
    let resp = send_with_backoff(
        || {
            http.post(&url)
                .headers(build_headers(token, true))
                .json(&payload)
                .timeout(Duration::from_secs(12))
        },
        2,
        cancel,
    )
    .map_err(|e| e.to_string())?;

    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Ok(Vec::new());
    }

    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let data: Value = resp.json().map_err(|e| e.to_string())?;
    Ok(data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Core batch folder-import runner parameterized over the VNDB lookup closure so unit tests
/// can exercise the entire pipeline deterministically without live network requests.
pub fn run_folder_import_with_search<F, P>(
    root_dir: &Path,
    existing_games: &[Value],
    auto_select_single_exe: bool,
    cancel: Option<&AtomicBool>,
    spacing: Duration,
    mut search_fn: F,
    mut on_progress: P,
) -> Result<FolderImportOutcome, String>
where
    F: FnMut(&str) -> Result<Vec<Value>, String>,
    P: FnMut(usize, usize, &str),
{
    let folders = discover_subfolders(root_dir)?;
    let total_folders = folders.len();
    let mut index = ExistingLibraryIndex::from_games(existing_games);

    let mut imported = Vec::new();
    let mut unsure = Vec::new();
    let mut already_in_library = Vec::new();
    let mut new_games = Vec::new();
    let mut scanned = 0usize;
    let mut cancelled = false;
    let mut did_network_query = false;

    for (idx, folder_path) in folders.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            cancelled = true;
            break;
        }
        let folder_name = folder_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder_str = folder_path.to_string_lossy().into_owned();
        scanned = idx + 1;
        on_progress(scanned, total_folders, &folder_name);

        // 1. Fast duplicate check by folder path (no network call)
        if let Some((existing_title, vid)) = index.find_by_folder(folder_path) {
            already_in_library.push(DuplicateFolderItem {
                folder_name,
                folder_path: folder_str,
                existing_title,
                vndb_id: vid,
                matched_by: "folder_path".to_string(),
            });
            continue;
        }

        // 2. Clean folder title for VNDB query
        let cleaned = clean_folder_title(&folder_name);
        if normalize_for_match(&cleaned).is_empty() {
            unsure.push(UnsureFolderItem {
                folder_name,
                folder_path: folder_str,
                cleaned_query: cleaned,
                reason_code: "empty_title".to_string(),
                reason_detail: String::new(),
            });
            continue;
        }

        // Polite spacing between consecutive network queries
        if did_network_query && !spacing.is_zero() {
            if !cancellable_sleep(spacing, cancel) {
                cancelled = true;
                break;
            }
        }
        did_network_query = true;

        // 3. Query VNDB
        let candidates = match search_fn(&cleaned) {
            Ok(list) => list,
            Err(err) => {
                debug_log(&format!("folder_import VNDB search error for '{cleaned}': {err}"));
                unsure.push(UnsureFolderItem {
                    folder_name,
                    folder_path: folder_str,
                    cleaned_query: cleaned,
                    reason_code: "network_error".to_string(),
                    reason_detail: err,
                });
                continue;
            }
        };

        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            cancelled = true;
            break;
        }

        // 4. Strict confidence matching
        match match_vndb_candidates(&cleaned, &candidates) {
            MatchDecision::Unsure {
                reason_code,
                reason_detail,
            } => {
                unsure.push(UnsureFolderItem {
                    folder_name,
                    folder_path: folder_str,
                    cleaned_query: cleaned,
                    reason_code: reason_code.to_string(),
                    reason_detail,
                });
            }
            MatchDecision::Matched { vn, .. } => {
                let info = extract_vn_info(&vn, None);
                let vid = info
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase();
                let title = info
                    .get("original")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| info.get("title").and_then(Value::as_str))
                    .unwrap_or(&vid)
                    .to_string();

                // 5. Duplicate check by VNDB ID (including items imported earlier in this batch)
                if let Some(existing_title) = index.find_by_vndb_id(&vid) {
                    already_in_library.push(DuplicateFolderItem {
                        folder_name,
                        folder_path: folder_str,
                        existing_title,
                        vndb_id: vid,
                        matched_by: "vndb_id".to_string(),
                    });
                    continue;
                }

                // 6. Optional single-.exe detection (NEVER skips multi-exe or 0-exe folders!)
                let detection = detect_single_game_exe(folder_path);
                let (assigned_path, path_kind, exe_count) = match detection {
                    ExeDetection::Single(exe_path) if auto_select_single_exe => {
                        (exe_path, "auto_exe", 1)
                    }
                    ExeDetection::Single(_) => (folder_path.clone(), "folder_only", 1),
                    ExeDetection::Multiple(n) => (folder_path.clone(), "folder_only", n),
                    ExeDetection::None => (folder_path.clone(), "folder_only", 0),
                };

                let entry = build_imported_game_entry(&vn, &assigned_path);
                index.insert_imported(&assigned_path, &title, &vid);
                new_games.push(entry);
                imported.push(ImportedFolderItem {
                    folder_name,
                    folder_path: folder_str,
                    assigned_path: assigned_path.to_string_lossy().into_owned(),
                    path_kind: path_kind.to_string(),
                    vndb_id: vid,
                    title,
                    exe_count,
                });
            }
        }
    }

    Ok(FolderImportOutcome {
        report: FolderImportReport {
            root_dir: root_dir.to_string_lossy().into_owned(),
            scanned,
            total_folders,
            cancelled,
            imported,
            unsure,
            already_in_library,
        },
        new_games,
    })
}

/// Live folder-import runner backed by VNDB Kana `/vn`.
pub fn run_folder_import_live<P>(
    root_dir: &Path,
    existing_games: &[Value],
    token: Option<&str>,
    auto_select_single_exe: bool,
    cancel: Option<&AtomicBool>,
    on_progress: P,
) -> Result<FolderImportOutcome, String>
where
    P: FnMut(usize, usize, &str),
{
    run_folder_import_with_search(
        root_dir,
        existing_games,
        auto_select_single_exe,
        cancel,
        Duration::from_millis(REQUEST_SPACING_MS),
        |q| search_vndb_raw_for_import(q, token, cancel),
        on_progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn mock_vn(id: &str, title: &str, alttitle: &str, extra_titles: &[(&str, &str)], aliases: &[&str]) -> Value {
        let titles: Vec<Value> = extra_titles
            .iter()
            .map(|(lang, t)| json!({ "lang": lang, "title": t }))
            .collect();
        json!({
            "id": id,
            "title": title,
            "alttitle": if alttitle.is_empty() { Value::Null } else { json!(alttitle) },
            "titles": titles,
            "aliases": aliases,
            "released": "2020-05-29",
            "developers": [{ "name": "Test Studio" }],
            "image": { "url": format!("https://t.vndb.org/cv/00/{id}.jpg") },
            "average": 80.5,
            "rating": 79.2,
            "votecount": 420
        })
    }

    #[test]
    fn test_clean_folder_title_cases() {
        assert_eq!(
            clean_folder_title("[JP]D.C. After Seasons ~ダ・カーポ~"),
            "D.C. After Seasons ~ダ・カーポ~"
        );
        assert_eq!(
            clean_folder_title("[20250418] Title (CHS) v1.0"),
            "Title"
        );
        assert_eq!(clean_folder_title("【汉化】标题"), "标题");
        assert_eq!(
            clean_folder_title("[200828][ゆずソフト] 喫茶ステラと死神の蝶 [DL版] +全CG +OST"),
            "喫茶ステラと死神の蝶"
        );
        assert_eq!(
            clean_folder_title("(18禁ゲーム) [190628] 俺たちに翼はない [無修正] ver1.02 硬盘版"),
            "俺たちに翼はない"
        );
        assert_eq!(
            clean_folder_title("Steins_Gate_v1.04_ENG_免安装"),
            "Steins Gate"
        );
        // Pure CJK without tags stays untouched
        assert_eq!(clean_folder_title("白色相簿2"), "白色相簿2");
        // Edge case: aggressive stripping would leave empty -> falls back to raw trimmed
        assert_eq!(clean_folder_title("  [JP]  "), "[JP]");
        assert_eq!(clean_folder_title("   "), "");
    }

    fn test_tempdir() -> tempfile::TempDir {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    #[test]
    fn test_single_exe_detection_filters_helpers_and_handles_multi_or_zero() {
        let tmp = test_tempdir();

        // Case 1: 1 game exe + helper/redist exes -> picks the 1 game exe
        let d1 = tmp.path().join("SingleGame");
        fs::create_dir(&d1).unwrap();
        File::create(d1.join("GameMain.exe")).unwrap();
        File::create(d1.join("unins000.exe")).unwrap();
        File::create(d1.join("crashpad_handler.exe")).unwrap();
        File::create(d1.join("UnityCrashHandler64.exe")).unwrap();
        File::create(d1.join("vcredist_x64.exe")).unwrap();
        File::create(d1.join("config.exe")).unwrap();
        File::create(d1.join("LEProc.exe")).unwrap();
        assert_eq!(
            detect_single_game_exe(&d1),
            ExeDetection::Single(d1.join("GameMain.exe"))
        );

        // Case 2: 2 game exes -> Multiple(2) (folder-only import, NOT skipped!)
        let d2 = tmp.path().join("MultiExeGame");
        fs::create_dir(&d2).unwrap();
        File::create(d2.join("Game_JP.exe")).unwrap();
        File::create(d2.join("Game_CN.exe")).unwrap();
        File::create(d2.join("unins000.exe")).unwrap();
        assert_eq!(detect_single_game_exe(&d2), ExeDetection::Multiple(2));

        // Case 3: 0 game exes (only helpers) -> None
        let d3 = tmp.path().join("NoGameExe");
        fs::create_dir(&d3).unwrap();
        File::create(d3.join("setup.exe")).unwrap();
        File::create(d3.join("dxsetup.exe")).unwrap();
        File::create(d3.join("regtool.exe")).unwrap();
        assert_eq!(detect_single_game_exe(&d3), ExeDetection::None);

        // Case 4: 0 exes at root, 1 game exe 1 level deep -> Single(nested)
        let d4 = tmp.path().join("NestedExe");
        fs::create_dir_all(d4.join("bin")).unwrap();
        fs::create_dir_all(d4.join("_CommonRedist")).unwrap();
        File::create(d4.join("bin").join("Novel.exe")).unwrap();
        File::create(d4.join("_CommonRedist").join("redist_helper.exe")).unwrap();
        assert_eq!(
            detect_single_game_exe(&d4),
            ExeDetection::Single(d4.join("bin").join("Novel.exe"))
        );
    }

    #[test]
    fn test_strict_confidence_matcher_exact_ambiguous_and_low_similarity() {
        let dc = mock_vn(
            "v100",
            "D.C. After Seasons ~Da Capo~",
            "D.C. After Seasons ～ダ・カーポ～",
            &[("ja", "D.C. After Seasons ～ダ・カーポ～")],
            &[],
        );
        let other = mock_vn("v101", "D.C. II ~Da Capo II~", "D.C.II ～ダ・カーポII～", &[], &[]);

        // Exact normalized match passes
        let res = match_vndb_candidates("D.C. After Seasons ~ダ・カーポ~", &[dc.clone(), other]);
        match res {
            MatchDecision::Matched { vn, exact, .. } => {
                assert!(exact);
                assert_eq!(vn["id"], "v100");
            }
            other => panic!("expected exact match, got {other:?}"),
        }

        // Exact alias / zh-Hans title match passes
        let wa2 = mock_vn(
            "v7771",
            "White Album 2",
            "WHITE ALBUM2",
            &[("zh-Hans", "白色相簿2")],
            &["WA2"],
        );
        match match_vndb_candidates("白色相簿2", &[wa2]) {
            MatchDecision::Matched { vn, exact, .. } => {
                assert!(exact);
                assert_eq!(vn["id"], "v7771");
            }
            other => panic!("expected exact zh-Hans match, got {other:?}"),
        }

        // Close tie / ambiguous exact match skips as Unsure
        let dup1 = mock_vn("v201", "Same Name", "Same Name", &[], &[]);
        let dup2 = mock_vn("v202", "Same Name", "Same Name", &[], &[]);
        match match_vndb_candidates("Same Name", &[dup1, dup2]) {
            MatchDecision::Unsure { reason_code, .. } => assert_eq!(reason_code, "ambiguous"),
            other => panic!("expected ambiguous unsure, got {other:?}"),
        }

        // Close fuzzy tie skips as Unsure
        let f1 = mock_vn("v301", "Chronicle of Falling Stars Alpha", "", &[], &[]);
        let f2 = mock_vn("v302", "Chronicle of Falling Stars Beta", "", &[], &[]);
        match match_vndb_candidates("Chronicle of Falling Stars", &[f1, f2]) {
            MatchDecision::Unsure { reason_code, .. } => {
                assert!(matches!(reason_code, "ambiguous" | "low_confidence"));
            }
            other => panic!("expected unsure on close fuzzy tie, got {other:?}"),
        }

        // Low similarity skips as Unsure
        let unrelated = mock_vn("v401", "Completely Different Visual Novel", "", &[], &[]);
        match match_vndb_candidates("Totally Unrelated Folder", &[unrelated]) {
            MatchDecision::Unsure { reason_code, .. } => assert_eq!(reason_code, "low_confidence"),
            other => panic!("expected low_confidence unsure, got {other:?}"),
        }

        // Sequel number mismatch rejected
        let vol2 = mock_vn("v502", "Nekopara Vol. 2", "", &[], &[]);
        match match_vndb_candidates("Nekopara Vol. 1", &[vol2]) {
            MatchDecision::Unsure { reason_code, .. } => assert_eq!(reason_code, "low_confidence"),
            other => panic!("expected sequel mismatch to be rejected, got {other:?}"),
        }
    }

    #[test]
    fn test_duplicate_detection_and_batch_pipeline_with_folder_only_fallback() {
        let tmp = test_tempdir();
        let root = tmp.path();

        // Ignored hidden/system folders
        fs::create_dir(root.join(".hidden_meta")).unwrap();
        fs::create_dir(root.join("$RECYCLE.BIN")).unwrap();

        // 1. Existing by exe parent path -> Already in library (no network query)
        let dir_existing_exe = root.join("ExistingExeVN");
        fs::create_dir(&dir_existing_exe).unwrap();
        File::create(dir_existing_exe.join("play.exe")).unwrap();

        // 2. Existing by folder-only path -> Already in library (no network query)
        let dir_existing_folder = root.join("ExistingFolderVN");
        fs::create_dir(&dir_existing_folder).unwrap();

        // 3. Existing by VNDB ID -> Already in library (after VNDB match)
        let dir_existing_id = root.join("[JP]AlreadyById");
        fs::create_dir(&dir_existing_id).unwrap();

        // 4. Single game exe -> Imported with auto_exe
        let dir_single = root.join("[20250418] SingleExeNovel (CHS) v1.0");
        fs::create_dir(&dir_single).unwrap();
        File::create(dir_single.join("SingleExe.exe")).unwrap();
        File::create(dir_single.join("unins000.exe")).unwrap();

        // 5. Multi game exe -> STILL Imported as folder_only!
        let dir_multi = root.join("【汉化】MultiExeNovel");
        fs::create_dir(&dir_multi).unwrap();
        File::create(dir_multi.join("GameJP.exe")).unwrap();
        File::create(dir_multi.join("GameCN.exe")).unwrap();

        // 6. Unknown folder -> Unsure
        let dir_unsure = root.join("MysteryArchive");
        fs::create_dir(&dir_unsure).unwrap();

        let existing_games = vec![
            json!({
                "title": "Existing Exe Game",
                "exe": dir_existing_exe.join("play.exe").to_string_lossy(),
                "vndb_id": "v10"
            }),
            json!({
                "title": "Existing Folder Game",
                "exe": dir_existing_folder.to_string_lossy(),
                "vndb_id": "v11"
            }),
            json!({
                "title": "Already Owned By ID",
                "exe": "C:\\OtherLocation\\owned.exe",
                "vndb_id": "v12"
            }),
        ];

        let mut queried = Vec::new();
        let outcome = run_folder_import_with_search(
            root,
            &existing_games,
            true,
            None,
            Duration::ZERO,
            |q| {
                queried.push(q.to_string());
                match q {
                    "AlreadyById" => Ok(vec![mock_vn("v12", "AlreadyById", "", &[], &[])]),
                    "SingleExeNovel" => Ok(vec![mock_vn("v20", "SingleExeNovel", "シングルノベル", &[], &[])]),
                    "MultiExeNovel" => Ok(vec![mock_vn("v21", "MultiExeNovel", "マルチノベル", &[], &[])]),
                    _ => Ok(Vec::new()),
                }
            },
            |_cur, _tot, _name| {},
        )
        .unwrap();

        // Ignored hidden/system folders must not be scanned
        assert_eq!(outcome.report.total_folders, 6);
        assert_eq!(outcome.report.scanned, 6);
        assert!(!outcome.report.cancelled);

        // Existing path duplicates must NOT trigger VNDB network calls
        assert!(!queried.iter().any(|q| q.contains("ExistingExeVN") || q.contains("ExistingFolderVN")));

        // Imported: both SingleExeNovel (auto_exe) AND MultiExeNovel (folder_only)!
        assert_eq!(outcome.report.imported.len(), 2);
        assert_eq!(outcome.new_games.len(), 2);

        let imp_single = outcome
            .report
            .imported
            .iter()
            .find(|i| i.vndb_id == "v20")
            .unwrap();
        assert_eq!(imp_single.path_kind, "auto_exe");
        assert_eq!(
            PathBuf::from(&imp_single.assigned_path),
            dir_single.join("SingleExe.exe")
        );

        let imp_multi = outcome
            .report
            .imported
            .iter()
            .find(|i| i.vndb_id == "v21")
            .unwrap();
        assert_eq!(imp_multi.path_kind, "folder_only");
        assert_eq!(PathBuf::from(&imp_multi.assigned_path), dir_multi);
        assert_eq!(imp_multi.exe_count, 2);

        // Already in library: 3 (2 by folder_path, 1 by vndb_id)
        assert_eq!(outcome.report.already_in_library.len(), 3);
        assert_eq!(
            outcome
                .report
                .already_in_library
                .iter()
                .filter(|d| d.matched_by == "folder_path")
                .count(),
            2
        );
        assert_eq!(
            outcome
                .report
                .already_in_library
                .iter()
                .filter(|d| d.matched_by == "vndb_id")
                .count(),
            1
        );

        // Unsure: 1 (MysteryArchive)
        assert_eq!(outcome.report.unsure.len(), 1);
        assert_eq!(outcome.report.unsure[0].folder_name, "MysteryArchive");
        assert_eq!(outcome.report.unsure[0].reason_code, "no_results");
    }

    #[test]
    fn test_auto_select_disabled_and_live_cancellation() {
        let tmp = test_tempdir();
        let root = tmp.path();

        let d1 = root.join("AlphaVN");
        let d2 = root.join("BetaVN");
        fs::create_dir(&d1).unwrap();
        fs::create_dir(&d2).unwrap();
        File::create(d1.join("Alpha.exe")).unwrap();
        File::create(d2.join("Beta.exe")).unwrap();

        // When auto_select_single_exe is false, even a single-exe folder imports as folder_only
        let outcome_off = run_folder_import_with_search(
            root,
            &[],
            false,
            None,
            Duration::ZERO,
            |q| match q {
                "AlphaVN" => Ok(vec![mock_vn("v301", "AlphaVN", "", &[], &[])]),
                "BetaVN" => Ok(vec![mock_vn("v302", "BetaVN", "", &[], &[])]),
                _ => Ok(Vec::new()),
            },
            |_, _, _| {},
        )
        .unwrap();
        assert_eq!(outcome_off.report.imported.len(), 2);
        assert!(outcome_off
            .report
            .imported
            .iter()
            .all(|i| i.path_kind == "folder_only"));

        // Live cancellation stops after first folder while preserving already matched game
        let cancel = AtomicBool::new(false);
        let outcome_cancel = run_folder_import_with_search(
            root,
            &[],
            true,
            Some(&cancel),
            Duration::ZERO,
            |q| {
                if q == "AlphaVN" {
                    cancel.store(true, Ordering::SeqCst);
                    Ok(vec![mock_vn("v301", "AlphaVN", "", &[], &[])])
                } else {
                    panic!("should not query second folder after cancel");
                }
            },
            |_, _, _| {},
        )
        .unwrap();
        assert!(outcome_cancel.report.cancelled);
        assert_eq!(outcome_cancel.report.scanned, 1);
    }
}
