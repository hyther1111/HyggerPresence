//! Text Hook global settings, per-game remembered thread/H-code persistence,
//! and Windows 32/64-bit target process detection & binary routing.

use crate::core::APP_DIR;
use crate::store::write_json_atomic;
use crate::texthook::filters::{
    default_text_filters_from_flags, filter_enabled, normalize_filter_chain,
    set_filter_enabled, FilterKind, TextFilterRule,
};
use crate::texthook::pipeline::{
    PipelineConfig, DEFAULT_FLUSH_DELAY_MS, DEFAULT_MAX_HISTORY_LINES, MAX_FLUSH_DELAY_MS,
    MIN_FLUSH_DELAY_MS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const CODEPAGE_SHIFT_JIS: u32 = 932;
pub const CODEPAGE_GBK: u32 = 936;
pub const CODEPAGE_BIG5: u32 = 950;
pub const CODEPAGE_UTF8: u32 = 65001;
pub const CODEPAGE_LATIN1: u32 = 1252;
pub const DEFAULT_CODEPAGE: u32 = CODEPAGE_SHIFT_JIS;
pub const SUPPORTED_CODEPAGES: [u32; 5] = [
    CODEPAGE_SHIFT_JIS,
    CODEPAGE_GBK,
    CODEPAGE_BIG5,
    CODEPAGE_UTF8,
    CODEPAGE_LATIN1,
];

pub const DEFAULT_MAX_BUFFER_SIZE: usize = 3_000;
pub const MIN_MAX_BUFFER_SIZE: usize = 64;
pub const MAX_MAX_BUFFER_SIZE: usize = 100_000;

pub const DEFAULT_MAX_CACHE_LEN: usize = 1_000;
pub const MIN_MAX_CACHE_LEN: usize = 100;
pub const MAX_MAX_CACHE_LEN: usize = 1_000_000;

pub const DEFAULT_MAX_OUTPUT_LEN: usize = 1_000;
pub const MIN_MAX_OUTPUT_LEN: usize = 0;
pub const MAX_MAX_OUTPUT_LEN: usize = 100_000;

pub const DEFAULT_INJECT_DELAY_MS: u64 = 0;
pub const MIN_INJECT_DELAY_MS: u64 = 0;
pub const MAX_INJECT_DELAY_MS: u64 = 30_000;

pub const DEFAULT_AUTO_COPY_LINES: usize = 1;
pub const ALLOWED_AUTO_COPY_LINES: [usize; 4] = [1, 3, 5, 10];
pub const DEFAULT_PAUSE_HOTKEY: &str = "Ctrl+Shift+P";

pub fn normalize_auto_copy_lines(n: usize) -> usize {
    if ALLOWED_AUTO_COPY_LINES.contains(&n) {
        n
    } else {
        DEFAULT_AUTO_COPY_LINES
    }
}

pub fn normalize_codepage(cp: u32) -> u32 {
    if cp == 0 {
        DEFAULT_CODEPAGE
    } else {
        cp
    }
}

pub fn clamp_flush_delay_ms(ms: u64) -> u64 {
    ms.clamp(MIN_FLUSH_DELAY_MS, MAX_FLUSH_DELAY_MS)
}

pub fn clamp_max_buffer_size(chars: usize) -> usize {
    chars.clamp(MIN_MAX_BUFFER_SIZE, MAX_MAX_BUFFER_SIZE)
}

pub fn clamp_max_cache_len(chars: usize) -> usize {
    chars.clamp(MIN_MAX_CACHE_LEN, MAX_MAX_CACHE_LEN)
}

pub fn clamp_max_output_len(chars: usize) -> usize {
    chars.clamp(MIN_MAX_OUTPUT_LEN, MAX_MAX_OUTPUT_LEN)
}

pub fn clamp_inject_delay_ms(ms: u64) -> u64 {
    ms.clamp(MIN_INJECT_DELAY_MS, MAX_INJECT_DELAY_MS)
}

fn default_codepage() -> u32 {
    DEFAULT_CODEPAGE
}

fn default_flush_delay_ms() -> u64 {
    DEFAULT_FLUSH_DELAY_MS
}

fn default_max_buffer_size() -> usize {
    DEFAULT_MAX_BUFFER_SIZE
}

fn default_max_cache_len() -> usize {
    DEFAULT_MAX_CACHE_LEN
}

fn default_max_output_len() -> usize {
    DEFAULT_MAX_OUTPUT_LEN
}

fn default_inject_delay_ms() -> u64 {
    DEFAULT_INJECT_DELAY_MS
}

fn default_auto_attach() -> bool {
    true
}

fn default_dedup_repeated_chars() -> bool {
    true
}

fn default_drop_consecutive_duplicates() -> bool {
    true
}

fn default_pause_hotkey() -> String {
    DEFAULT_PAUSE_HOTKEY.to_string()
}

/// All 7 LunaTranslator HOOK host settings (shared by global defaults and per-game overrides).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookHostSettings {
    #[serde(default = "default_codepage")]
    pub codepage: u32,
    #[serde(default = "default_flush_delay_ms")]
    pub flush_delay_ms: u64,
    #[serde(default = "default_max_buffer_size")]
    pub max_buffer_size: usize,
    #[serde(default = "default_max_cache_len")]
    pub max_cache_len: usize,
    #[serde(default = "default_max_output_len")]
    pub max_output_len: usize,
    #[serde(default = "default_inject_delay_ms")]
    pub inject_delay_ms: u64,
    #[serde(default)]
    pub win32_generic_hooks: bool,
}

impl Default for HookHostSettings {
    fn default() -> Self {
        Self {
            codepage: DEFAULT_CODEPAGE,
            flush_delay_ms: DEFAULT_FLUSH_DELAY_MS,
            max_buffer_size: DEFAULT_MAX_BUFFER_SIZE,
            max_cache_len: DEFAULT_MAX_CACHE_LEN,
            max_output_len: DEFAULT_MAX_OUTPUT_LEN,
            inject_delay_ms: DEFAULT_INJECT_DELAY_MS,
            win32_generic_hooks: false,
        }
    }
}

impl HookHostSettings {
    pub fn normalized(self) -> Self {
        Self {
            codepage: normalize_codepage(self.codepage),
            flush_delay_ms: clamp_flush_delay_ms(self.flush_delay_ms),
            max_buffer_size: clamp_max_buffer_size(self.max_buffer_size),
            max_cache_len: clamp_max_cache_len(self.max_cache_len),
            max_output_len: clamp_max_output_len(self.max_output_len),
            inject_delay_ms: clamp_inject_delay_ms(self.inject_delay_ms),
            win32_generic_hooks: self.win32_generic_hooks,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct TextHookSettingsWire {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_auto_attach")]
    auto_attach: bool,
    #[serde(default)]
    auto_copy: bool,
    #[serde(default = "default_auto_copy_lines")]
    auto_copy_lines: usize,
    #[serde(default)]
    copy_paused: bool,
    #[serde(default = "default_pause_hotkey")]
    pause_hotkey: String,
    #[serde(default = "default_flush_delay_ms")]
    flush_delay_ms: u64,
    #[serde(default)]
    dedup_repeated_chars: Option<bool>,
    #[serde(default)]
    collapse_repeated_chars: Option<bool>,
    #[serde(default)]
    merge_line_breaks: bool,
    #[serde(default)]
    remove_spaces: bool,
    #[serde(default = "default_drop_consecutive_duplicates")]
    drop_consecutive_duplicates: bool,
    #[serde(default = "default_codepage")]
    codepage: u32,
    #[serde(default)]
    count_skipped_in_progress: bool,
    #[serde(default = "default_max_buffer_size")]
    max_buffer_size: usize,
    #[serde(default = "default_max_cache_len")]
    max_cache_len: usize,
    #[serde(default = "default_max_output_len")]
    max_output_len: usize,
    #[serde(default = "default_inject_delay_ms")]
    inject_delay_ms: u64,
    #[serde(default)]
    win32_generic_hooks: bool,
    #[serde(default)]
    auto_select_matching_contexts: bool,
    #[serde(default)]
    text_filters: Option<Vec<TextFilterRule>>,
}

/// User settings persisted under `config.json["texthook"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "TextHookSettingsWire")]
pub struct TextHookSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_auto_attach")]
    pub auto_attach: bool,
    #[serde(default)]
    pub auto_copy: bool,
    #[serde(default = "default_auto_copy_lines")]
    pub auto_copy_lines: usize,
    #[serde(default)]
    pub copy_paused: bool,
    #[serde(default = "default_pause_hotkey")]
    pub pause_hotkey: String,
    #[serde(default = "default_flush_delay_ms")]
    pub flush_delay_ms: u64,
    #[serde(default = "default_dedup_repeated_chars")]
    pub dedup_repeated_chars: bool,
    #[serde(default)]
    pub merge_line_breaks: bool,
    #[serde(default)]
    pub remove_spaces: bool,
    #[serde(default = "default_drop_consecutive_duplicates")]
    pub drop_consecutive_duplicates: bool,
    #[serde(default = "default_codepage")]
    pub codepage: u32,
    #[serde(default)]
    pub count_skipped_in_progress: bool,
    #[serde(default = "default_max_buffer_size")]
    pub max_buffer_size: usize,
    #[serde(default = "default_max_cache_len")]
    pub max_cache_len: usize,
    #[serde(default = "default_max_output_len")]
    pub max_output_len: usize,
    #[serde(default = "default_inject_delay_ms")]
    pub inject_delay_ms: u64,
    #[serde(default)]
    pub win32_generic_hooks: bool,
    #[serde(default)]
    pub auto_select_matching_contexts: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_filters: Vec<TextFilterRule>,
}

impl From<TextHookSettingsWire> for TextHookSettings {
    fn from(wire: TextHookSettingsWire) -> Self {
        let mut out = Self {
            enabled: wire.enabled,
            auto_attach: wire.auto_attach,
            auto_copy: wire.auto_copy,
            auto_copy_lines: wire.auto_copy_lines,
            copy_paused: wire.copy_paused,
            pause_hotkey: wire.pause_hotkey,
            flush_delay_ms: wire.flush_delay_ms,
            dedup_repeated_chars: wire.dedup_repeated_chars
                .or(wire.collapse_repeated_chars).unwrap_or_else(default_dedup_repeated_chars),
            merge_line_breaks: wire.merge_line_breaks,
            remove_spaces: wire.remove_spaces,
            drop_consecutive_duplicates: wire.drop_consecutive_duplicates,
            codepage: wire.codepage,
            count_skipped_in_progress: wire.count_skipped_in_progress,
            max_buffer_size: wire.max_buffer_size,
            max_cache_len: wire.max_cache_len,
            max_output_len: wire.max_output_len,
            inject_delay_ms: wire.inject_delay_ms,
            win32_generic_hooks: wire.win32_generic_hooks,
            auto_select_matching_contexts: wire.auto_select_matching_contexts,
            text_filters: wire
                .text_filters
                .filter(|v| !v.is_empty())
                .map(normalize_filter_chain)
                .unwrap_or_default(),
        };
        if !out.text_filters.is_empty() {
            out.sync_flags_from_filters();
        }
        out.normalized()
    }
}

fn default_auto_copy_lines() -> usize {
    DEFAULT_AUTO_COPY_LINES
}

impl Default for TextHookSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_attach: true,
            auto_copy: false,
            auto_copy_lines: DEFAULT_AUTO_COPY_LINES,
            copy_paused: false,
            pause_hotkey: DEFAULT_PAUSE_HOTKEY.to_string(),
            flush_delay_ms: DEFAULT_FLUSH_DELAY_MS,
            dedup_repeated_chars: true,
            merge_line_breaks: false,
            remove_spaces: false,
            drop_consecutive_duplicates: true,
            codepage: DEFAULT_CODEPAGE,
            count_skipped_in_progress: false,
            max_buffer_size: DEFAULT_MAX_BUFFER_SIZE,
            max_cache_len: DEFAULT_MAX_CACHE_LEN,
            max_output_len: DEFAULT_MAX_OUTPUT_LEN,
            inject_delay_ms: DEFAULT_INJECT_DELAY_MS,
            win32_generic_hooks: false,
            auto_select_matching_contexts: false,
            text_filters: Vec::new(),
        }
    }
}

impl TextHookSettings {
    /// Return the full normalized 18-filter chain for this settings object,
    /// seeding from legacy boolean flags if `text_filters` is empty.
    pub fn resolved_text_filters(&self) -> Vec<TextFilterRule> {
        if self.text_filters.is_empty() {
            default_text_filters_from_flags(
                self.dedup_repeated_chars,
                self.merge_line_breaks,
                self.remove_spaces,
            )
        } else {
            normalize_filter_chain(self.text_filters.clone())
        }
    }

    pub fn sync_flags_from_filters(&mut self) {
        if self.text_filters.is_empty() {
            return;
        }
        self.text_filters = normalize_filter_chain(std::mem::take(&mut self.text_filters));
        self.dedup_repeated_chars = filter_enabled(&self.text_filters, FilterKind::DedupCharRepeat);
        self.merge_line_breaks = filter_enabled(&self.text_filters, FilterKind::FilterLineBreaks);
        self.remove_spaces = filter_enabled(&self.text_filters, FilterKind::RemoveSpaces);
    }

    pub fn sync_filters_from_flags(&mut self) {
        if self.text_filters.is_empty() {
            return;
        }
        self.text_filters = normalize_filter_chain(std::mem::take(&mut self.text_filters));
        set_filter_enabled(
            &mut self.text_filters,
            FilterKind::DedupCharRepeat,
            self.dedup_repeated_chars,
        );
        set_filter_enabled(
            &mut self.text_filters,
            FilterKind::FilterLineBreaks,
            self.merge_line_breaks,
        );
        set_filter_enabled(
            &mut self.text_filters,
            FilterKind::RemoveSpaces,
            self.remove_spaces,
        );
    }

    pub fn normalized(mut self) -> Self {
        self.auto_copy_lines = normalize_auto_copy_lines(self.auto_copy_lines);
        self.pause_hotkey = self.pause_hotkey.trim().to_string();
        self.codepage = normalize_codepage(self.codepage);
        self.flush_delay_ms = clamp_flush_delay_ms(self.flush_delay_ms);
        self.max_buffer_size = clamp_max_buffer_size(self.max_buffer_size);
        self.max_cache_len = clamp_max_cache_len(self.max_cache_len);
        self.max_output_len = clamp_max_output_len(self.max_output_len);
        self.inject_delay_ms = clamp_inject_delay_ms(self.inject_delay_ms);
        if !self.text_filters.is_empty() {
            self.text_filters = normalize_filter_chain(self.text_filters);
        }
        self
    }

    pub fn host_settings(&self) -> HookHostSettings {
        HookHostSettings {
            codepage: self.codepage,
            flush_delay_ms: self.flush_delay_ms,
            max_buffer_size: self.max_buffer_size,
            max_cache_len: self.max_cache_len,
            max_output_len: self.max_output_len,
            inject_delay_ms: self.inject_delay_ms,
            win32_generic_hooks: self.win32_generic_hooks,
        }
        .normalized()
    }

    pub fn from_config(config: &Value) -> Self {
        let mut out = Self::default();
        let Some(obj) = config.get("texthook").and_then(Value::as_object) else {
            return out;
        };
        if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
            out.enabled = v;
        }
        if let Some(v) = obj.get("auto_attach").and_then(Value::as_bool) {
            out.auto_attach = v;
        }
        if let Some(v) = obj.get("auto_copy").and_then(Value::as_bool) {
            out.auto_copy = v;
        }
        if let Some(v) = obj.get("auto_copy_lines").and_then(Value::as_u64) {
            out.auto_copy_lines = normalize_auto_copy_lines(v as usize);
        }
        if let Some(v) = obj.get("copy_paused").and_then(Value::as_bool) {
            out.copy_paused = v;
        }
        if let Some(v) = obj.get("pause_hotkey").and_then(Value::as_str) {
            out.pause_hotkey = v.trim().to_string();
        }
        if let Some(v) = obj.get("flush_delay_ms").and_then(Value::as_u64) {
            out.flush_delay_ms = clamp_flush_delay_ms(v);
        }
        if let Some(v) = obj.get("dedup_repeated_chars").and_then(Value::as_bool)
            .or_else(|| obj.get("collapse_repeated_chars").and_then(Value::as_bool))
        {
            out.dedup_repeated_chars = v;
        }
        out.merge_line_breaks = obj.get("merge_line_breaks").and_then(Value::as_bool).unwrap_or(false);
        out.remove_spaces = obj.get("remove_spaces").and_then(Value::as_bool).unwrap_or(false);
        if let Some(v) = obj.get("drop_consecutive_duplicates").and_then(Value::as_bool) {
            out.drop_consecutive_duplicates = v;
        }
        if let Some(v) = obj.get("codepage").and_then(Value::as_u64) {
            out.codepage = normalize_codepage(v as u32);
        }
        if let Some(v) = obj.get("count_skipped_in_progress").and_then(Value::as_bool) {
            out.count_skipped_in_progress = v;
        }
        if let Some(v) = obj.get("max_buffer_size").and_then(Value::as_u64) {
            out.max_buffer_size = clamp_max_buffer_size(v as usize);
        }
        if let Some(v) = obj.get("max_cache_len").and_then(Value::as_u64) {
            out.max_cache_len = clamp_max_cache_len(v as usize);
        }
        if let Some(v) = obj.get("max_output_len").and_then(Value::as_u64) {
            out.max_output_len = clamp_max_output_len(v as usize);
        }
        if let Some(v) = obj.get("inject_delay_ms").and_then(Value::as_u64) {
            out.inject_delay_ms = clamp_inject_delay_ms(v);
        }
        if let Some(v) = obj.get("win32_generic_hooks").and_then(Value::as_bool) {
            out.win32_generic_hooks = v;
        }
        if let Some(v) = obj.get("auto_select_matching_contexts").and_then(Value::as_bool) {
            out.auto_select_matching_contexts = v;
        }
        if let Some(raw_filters) = obj.get("text_filters") {
            if let Ok(parsed) = serde_json::from_value::<Vec<TextFilterRule>>(raw_filters.clone()) {
                if !parsed.is_empty() {
                    out.text_filters = normalize_filter_chain(parsed);
                    out.sync_flags_from_filters();
                }
            }
        }
        out
    }

    pub fn to_value(&self) -> Value {
        let s = self.clone().normalized();
        json!({
            "enabled": s.enabled,
            "auto_attach": s.auto_attach,
            "auto_copy": s.auto_copy,
            "auto_copy_lines": s.auto_copy_lines,
            "copy_paused": s.copy_paused,
            "pause_hotkey": s.pause_hotkey,
            "flush_delay_ms": s.flush_delay_ms,
            "dedup_repeated_chars": s.dedup_repeated_chars,
            "merge_line_breaks": s.merge_line_breaks,
            "remove_spaces": s.remove_spaces,
            "drop_consecutive_duplicates": s.drop_consecutive_duplicates,
            "codepage": s.codepage,
            "count_skipped_in_progress": s.count_skipped_in_progress,
            "max_buffer_size": s.max_buffer_size,
            "max_cache_len": s.max_cache_len,
            "max_output_len": s.max_output_len,
            "inject_delay_ms": s.inject_delay_ms,
            "win32_generic_hooks": s.win32_generic_hooks,
            "auto_select_matching_contexts": s.auto_select_matching_contexts,
            "text_filters": s.text_filters,
        })
    }

    pub fn pipeline_config(&self) -> PipelineConfig {
        self.pipeline_config_with_effective(self.host_settings(), self.resolved_text_filters())
    }

    pub fn pipeline_config_with_host(&self, host: HookHostSettings) -> PipelineConfig {
        self.pipeline_config_with_effective(host, self.resolved_text_filters())
    }

    pub fn pipeline_config_with_effective(
        &self,
        host: HookHostSettings,
        text_filters: Vec<TextFilterRule>,
    ) -> PipelineConfig {
        let host = host.normalized();
        let filters = normalize_filter_chain(text_filters);
        PipelineConfig {
            flush_delay_ms: host.flush_delay_ms,
            dedup_repeated_chars: filter_enabled(&filters, FilterKind::DedupCharRepeat),
            merge_line_breaks: filter_enabled(&filters, FilterKind::FilterLineBreaks),
            remove_spaces: filter_enabled(&filters, FilterKind::RemoveSpaces),
            drop_consecutive_duplicates: self.drop_consecutive_duplicates,
            strip_control_chars: filter_enabled(&filters, FilterKind::FilterControlChars),
            max_history_lines: DEFAULT_MAX_HISTORY_LINES,
            text_filters: Some(filters),
        }
    }
}

// ====================== PER-GAME HOOK PROFILES ======================

/// Persistent multi-context thread matcher stored per game.
/// Matches ASLR-stable low-16-bit `(ctx & 0xFFFF, ctx2 & 0xFFFF)` by default, or any
/// context on the same `(hookname, hookcode)` when `match_any_ctx` is true.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedThreadMatcher {
    #[serde(default, alias = "hook_name")]
    pub hookname: String,
    #[serde(default, alias = "hook_code")]
    pub hookcode: String,
    #[serde(default)]
    pub ctx: u64,
    #[serde(default)]
    pub ctx2: u64,
    #[serde(default)]
    pub match_any_ctx: bool,
}

impl SavedThreadMatcher {
    pub fn from_legacy_sig(sig: &str) -> Option<Self> {
        let trimmed = sig.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut parts = trimmed.splitn(4, '|');
        let hookname = parts.next().unwrap_or("").trim().to_string();
        let hookcode = parts.next().unwrap_or("").trim().to_string();
        if hookcode.is_empty() {
            return None;
        }
        let ctx = parts
            .next()
            .and_then(|s| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            .unwrap_or(0);
        let ctx2 = parts
            .next()
            .and_then(|s| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            .unwrap_or(0);
        Some(Self {
            hookname,
            hookcode,
            ctx,
            ctx2,
            match_any_ctx: false,
        })
    }

    pub fn canonical_sig(&self) -> String {
        format!(
            "{}|{}|{:x}|{:x}",
            self.hookname.trim(),
            self.hookcode.trim(),
            self.ctx,
            self.ctx2
        )
    }

    pub fn hook_name_compatible(saved_name: &str, live_name: &str) -> bool {
        let a = saved_name.trim();
        let b = live_name.trim();
        if a.is_empty() || a == b {
            return true;
        }
        a.starts_with("UserHook") && b.starts_with("UserHook")
    }

    /// Clean-room equivalent of LunaTranslator's multi-context thread matching across restarts:
    /// compares `hookcode`, compatible `hookname` (exact or `UserHook*`), and ASLR-stable
    /// low 16 bits of `(ctx, ctx2)` unless `match_any_ctx` or `auto_select_matching_contexts` is enabled.
    pub fn matches(
        &self,
        live_hook_name: &str,
        live_hook_code: &str,
        live_ctx: u64,
        live_ctx2: u64,
        auto_select_matching_contexts: bool,
    ) -> bool {
        let saved_code = self.hookcode.trim();
        if saved_code.is_empty() || saved_code != live_hook_code.trim() {
            return false;
        }
        if !Self::hook_name_compatible(&self.hookname, live_hook_name) {
            return false;
        }
        if self.match_any_ctx || auto_select_matching_contexts {
            return true;
        }
        (self.ctx & 0xFFFF) == (live_ctx & 0xFFFF) && (self.ctx2 & 0xFFFF) == (live_ctx2 & 0xFFFF)
    }

    pub fn same_rule(&self, other: &Self) -> bool {
        self.hookcode.trim() == other.hookcode.trim()
            && self.hookname.trim() == other.hookname.trim()
            && self.match_any_ctx == other.match_any_ctx
            && (self.match_any_ctx
                || ((self.ctx & 0xFFFF) == (other.ctx & 0xFFFF)
                    && (self.ctx2 & 0xFFFF) == (other.ctx2 & 0xFFFF)))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum LegacySelectedThread {
    Sig(String),
    Matcher(SavedThreadMatcher),
}

#[derive(Debug, Clone, Default, Deserialize)]
struct GameHookProfileWire {
    #[serde(default)]
    selected_thread_sig: Option<String>,
    #[serde(default)]
    selected_thread: Option<LegacySelectedThread>,
    #[serde(default)]
    selected_threads: Vec<SavedThreadMatcher>,
    #[serde(default)]
    custom_hook_code: Option<String>,
    #[serde(default)]
    custom_hook_codes: Vec<String>,
    #[serde(default)]
    codepage: Option<u32>,
    #[serde(default)]
    use_custom_hook_settings: bool,
    #[serde(default)]
    host_settings: Option<HookHostSettings>,
    #[serde(default)]
    text_filters: Option<Vec<TextFilterRule>>,
}

/// Per-game remembered text-hook configuration stored directly inside `games.json`
/// under `game["texthook"]` (and optionally mirrored in `texthook_profiles.json` for
/// standalone persistence / fallback).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "GameHookProfileWire")]
pub struct GameHookProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_thread_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_threads: Vec<SavedThreadMatcher>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_hook_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codepage: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_custom_hook_settings: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_settings: Option<HookHostSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_filters: Option<Vec<TextFilterRule>>,
}

impl From<GameHookProfileWire> for GameHookProfile {
    fn from(wire: GameHookProfileWire) -> Self {
        let mut out = Self {
            selected_thread_sig: wire
                .selected_thread_sig
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            selected_threads: Vec::new(),
            custom_hook_codes: Vec::new(),
            codepage: wire.codepage.filter(|&cp| cp > 0),
            use_custom_hook_settings: wire.use_custom_hook_settings,
            host_settings: wire.host_settings.map(HookHostSettings::normalized),
            text_filters: wire
                .text_filters
                .filter(|v| !v.is_empty())
                .map(normalize_filter_chain),
        };
        for m in wire.selected_threads {
            out.add_selected_thread(m);
        }
        // Migrate legacy `selected_thread` (v2.4.7 string or struct) with zero loss.
        if let Some(legacy) = wire.selected_thread {
            match legacy {
                LegacySelectedThread::Sig(s) => {
                    if let Some(m) = SavedThreadMatcher::from_legacy_sig(&s) {
                        out.add_selected_thread(m);
                    }
                    if out.selected_thread_sig.is_none() && !s.trim().is_empty() {
                        out.selected_thread_sig = Some(s.trim().to_string());
                    }
                }
                LegacySelectedThread::Matcher(m) => {
                    if out.selected_thread_sig.is_none() && !m.hookcode.trim().is_empty() {
                        out.selected_thread_sig = Some(m.canonical_sig());
                    }
                    out.add_selected_thread(m);
                }
            }
        }
        // Migrate legacy `selected_thread_sig` when `selected_threads` was empty.
        if out.selected_threads.is_empty() {
            if let Some(ref sig) = out.selected_thread_sig {
                if let Some(m) = SavedThreadMatcher::from_legacy_sig(sig) {
                    out.add_selected_thread(m);
                }
            }
        }
        // Migrate legacy single `custom_hook_code` into `custom_hook_codes`.
        if let Some(single) = wire.custom_hook_code {
            out.add_hook_code(&single);
        }
        for code in wire.custom_hook_codes {
            out.add_hook_code(&code);
        }
        out
    }
}

impl GameHookProfile {
    pub fn from_game_value(game: &Value) -> Self {
        game.get("texthook")
            .and_then(|v| serde_json::from_value::<GameHookProfile>(v.clone()).ok())
            .unwrap_or_default()
    }

    pub fn apply_to_game_value(&self, game: &mut Value) {
        if let Some(obj) = game.as_object_mut() {
            if self.is_empty() {
                obj.remove("texthook");
            } else if let Ok(v) = serde_json::to_value(self) {
                obj.insert("texthook".to_string(), v);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.selected_thread_sig
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
            && self.selected_threads.is_empty()
            && self.custom_hook_codes.is_empty()
            && self.codepage.is_none()
            && !self.use_custom_hook_settings
            && self.host_settings.is_none()
            && self.text_filters.is_none()
    }

    pub fn add_selected_thread(&mut self, mut matcher: SavedThreadMatcher) -> bool {
        matcher.hookname = matcher.hookname.trim().to_string();
        matcher.hookcode = matcher.hookcode.trim().to_string();
        if matcher.hookcode.is_empty() {
            return false;
        }
        if matcher.match_any_ctx {
            self.selected_threads.retain(|existing| {
                !(existing.hookcode.trim() == matcher.hookcode
                    && SavedThreadMatcher::hook_name_compatible(
                        &existing.hookname,
                        &matcher.hookname,
                    ))
            });
            self.selected_threads.push(matcher);
            return true;
        }
        if self
            .selected_threads
            .iter()
            .any(|existing| existing.same_rule(&matcher) || (existing.match_any_ctx && existing.matches(&matcher.hookname, &matcher.hookcode, matcher.ctx, matcher.ctx2, false)))
        {
            return false;
        }
        self.selected_threads.push(matcher);
        true
    }

    pub fn matches_thread(
        &self,
        hook_name: &str,
        hook_code: &str,
        ctx: u64,
        ctx2: u64,
        auto_select_matching_contexts: bool,
    ) -> bool {
        if !self.selected_threads.is_empty() {
            return self.selected_threads.iter().any(|m| {
                m.matches(
                    hook_name,
                    hook_code,
                    ctx,
                    ctx2,
                    auto_select_matching_contexts,
                )
            });
        }
        if let Some(ref sig) = self.selected_thread_sig {
            if let Some(m) = SavedThreadMatcher::from_legacy_sig(sig) {
                return m.matches(
                    hook_name,
                    hook_code,
                    ctx,
                    ctx2,
                    auto_select_matching_contexts,
                );
            }
        }
        false
    }

    /// Resolve effective 7 LunaTranslator host settings for this game against global defaults.
    pub fn effective_host_settings(&self, global: &TextHookSettings) -> HookHostSettings {
        let mut base = global.host_settings();
        if self.use_custom_hook_settings {
            if let Some(custom) = self.host_settings {
                return custom.normalized();
            }
        }
        // Preserve legacy v2.4.7 per-game codepage override if present.
        if let Some(cp) = self.codepage {
            base.codepage = normalize_codepage(cp);
        }
        base.normalized()
    }

    /// Resolve effective ordered text-processing filter chain for this game against global defaults.
    pub fn effective_text_filters(&self, global: &TextHookSettings) -> Vec<TextFilterRule> {
        if self.use_custom_hook_settings {
            if let Some(ref custom) = self.text_filters {
                return normalize_filter_chain(custom.clone());
            }
        }
        global.resolved_text_filters()
    }

    pub fn add_hook_code(&mut self, code: &str) -> bool {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.custom_hook_codes.iter().any(|c| c == trimmed) {
            return false;
        }
        self.custom_hook_codes.push(trimmed.to_string());
        true
    }

    pub fn remove_hook_code(&mut self, code: &str) -> bool {
        let trimmed = code.trim();
        let before = self.custom_hook_codes.len();
        self.custom_hook_codes.retain(|c| c != trimmed);
        self.custom_hook_codes.len() != before
    }
}

/// Standalone profile file helper (`%APPDATA%\HyggerPresence\texthook_profiles.json`)
/// for games/PIDs keyed by normalized identity string.
pub fn profiles_file() -> PathBuf {
    APP_DIR.join("texthook_profiles.json")
}

pub fn load_profiles_from(path: &Path) -> HashMap<String, GameHookProfile> {
    if !path.exists() {
        return HashMap::new();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed).unwrap_or_default()
}

pub fn save_profiles_to(
    path: &Path,
    profiles: &HashMap<String, GameHookProfile>,
) -> Result<(), String> {
    let val = serde_json::to_value(profiles).map_err(|e| e.to_string())?;
    write_json_atomic(path, &val)
}

/// Update or insert a game's `texthook` profile in a `games` slice matching `game_id_key`
/// (`vndb_id` or `exe` lowercase). Returns `true` if a game entry was updated.
pub fn upsert_game_profile_in_list(
    games: &mut [Value],
    exe_lower: &str,
    vndb_id: &str,
    profile: &GameHookProfile,
) -> bool {
    for g in games.iter_mut() {
        let g_exe = g
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let g_vndb = g.get("vndb_id").and_then(Value::as_str).unwrap_or("");
        let matched = (!exe_lower.is_empty() && g_exe == exe_lower)
            || (!vndb_id.is_empty() && g_vndb == vndb_id);
        if matched {
            profile.apply_to_game_value(g);
            return true;
        }
    }
    false
}

// ====================== 32-BIT / 64-BIT PROCESS DETECTION & ROUTING ======================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessArch {
    X86,
    X64,
}

impl ProcessArch {
    pub fn label(self) -> &'static str {
        match self {
            ProcessArch::X86 => "32-bit",
            ProcessArch::X64 => "64-bit",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            ProcessArch::X86 => "x86",
            ProcessArch::X64 => "x64",
        }
    }
}

/// Exact resolved binary paths for attaching to a 32-bit or 64-bit target process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionRoute {
    pub arch: ProcessArch,
    pub host_dll: PathBuf,
    pub injector_exe: PathBuf,
    pub hook_dll: PathBuf,
}

/// Route a target process architecture to the matching official LunaHook binaries
/// installed under `hook_dir` (`%APPDATA%\HyggerPresence\hook\`).
pub fn route_binaries(arch: ProcessArch, hook_dir: &Path) -> InjectionRoute {
    let host_dll = hook_dir.join("LunaHost64.dll");
    match arch {
        ProcessArch::X86 => InjectionRoute {
            arch,
            host_dll,
            injector_exe: hook_dir.join("LunaSubprocess32.exe"),
            hook_dll: hook_dir.join("LunaHook32.dll"),
        },
        ProcessArch::X64 => InjectionRoute {
            arch,
            host_dll,
            injector_exe: hook_dir.join("LunaSubprocess64.exe"),
            hook_dll: hook_dir.join("LunaHook64.dll"),
        },
    }
}

/// Interpret the output of Windows `IsWow64Process2(handle, &process_machine, &native_machine)`.
/// `IMAGE_FILE_MACHINE_UNKNOWN` (0) means the target is NOT running under WOW64, so it uses
/// `native_machine` (AMD64 / ARM64 -> 64-bit; I386 -> 32-bit).
pub fn classify_wow64_machines(process_machine: u16, native_machine: u16) -> ProcessArch {
    const IMAGE_FILE_MACHINE_UNKNOWN: u16 = 0x0000;
    const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
    const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
    const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;

    if process_machine == IMAGE_FILE_MACHINE_I386 {
        return ProcessArch::X86;
    }
    if process_machine == IMAGE_FILE_MACHINE_UNKNOWN {
        return match native_machine {
            IMAGE_FILE_MACHINE_AMD64 | IMAGE_FILE_MACHINE_ARM64 => ProcessArch::X64,
            _ => ProcessArch::X86,
        };
    }
    // Any other non-zero WOW64 machine (e.g., ARM32 on ARM64) is 32-bit.
    ProcessArch::X86
}

/// Detect whether target process `pid` is 32-bit (`X86`) or 64-bit (`X64`) using
/// `IsWow64Process2` (Win10+) with graceful fallback to `IsWow64Process`.
#[cfg(windows)]
pub fn detect_process_arch(pid: u32) -> Result<ProcessArch, String> {
    use windows::core::PCSTR;
    use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::Win32::System::Threading::{
        IsWow64Process, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return Err("Invalid PID 0".to_string());
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|e| format!("OpenProcess({pid}) failed: {e}"))?;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = HandleGuard(handle);

    // Prefer IsWow64Process2 (available on Windows 10 1511+ / Windows 11).
    type IsWow64Process2Fn =
        unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> BOOL;
    unsafe {
        if let Ok(k32) = GetModuleHandleA(PCSTR(b"kernel32.dll\0".as_ptr())) {
            if let Some(proc_addr) = GetProcAddress(k32, PCSTR(b"IsWow64Process2\0".as_ptr())) {
                let func: IsWow64Process2Fn = std::mem::transmute(proc_addr);
                let mut process_machine: u16 = 0;
                let mut native_machine: u16 = 0;
                if func(handle, &mut process_machine, &mut native_machine).as_bool() {
                    return Ok(classify_wow64_machines(process_machine, native_machine));
                }
            }
        }
    }

    // Fallback to classic IsWow64Process (on 64-bit Windows, WOW64 == 32-bit).
    let mut is_wow64 = BOOL(0);
    unsafe { IsWow64Process(handle, &mut is_wow64) }
        .map_err(|e| format!("IsWow64Process({pid}) failed: {e}"))?;

    if is_wow64.as_bool() {
        Ok(ProcessArch::X86)
    } else if cfg!(target_pointer_width = "64") {
        Ok(ProcessArch::X64)
    } else {
        Ok(ProcessArch::X86)
    }
}

#[cfg(not(windows))]
pub fn detect_process_arch(_pid: u32) -> Result<ProcessArch, String> {
    Ok(ProcessArch::X64)
}
