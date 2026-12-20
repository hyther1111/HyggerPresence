//! Duplicate-aware character counting, Ctrl-Skip fast-forward filter,
//! isolated hooked reading-time & speed engine, progress calculation,
//! and bounded in-memory LunaHook log ring buffer.

use crate::texthook::config::{CODEPAGE_BIG5, CODEPAGE_GBK, CODEPAGE_SHIFT_JIS};
use crate::texthook::installer::sha256_hex;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};

/// Lines strictly longer than 6 countable characters are hashed for per-game deduplication.
/// Natural short interjections (<= 6 chars, e.g. `うん`, `嗯`, `はい`) always count normally.
pub const DEDUP_MIN_CHARS: usize = 6;

/// Minimum hooked reading sample before reading speed is displayed (avoids wild early spikes).
pub const MIN_SPEED_SAMPLE_SECONDS: f64 = 30.0;
pub const MIN_SPEED_SAMPLE_CHARS: u64 = 50;

/// Ctrl-Skip detector thresholds.
pub const SKIP_FAST_GAP_MS: u64 = 250;
pub const SKIP_MIN_CONSECUTIVE_FAST_GAPS: u32 = 2; // 3+ lines with <250ms inter-line gap
pub const SKIP_BURST_WINDOW_MS: u64 = 1000;
pub const SKIP_BURST_CHARS_PER_SEC: u64 = 120;
pub const SKIP_COOLDOWN_MS: u64 = 1000;

/// Default Chinese-to-Japanese character ratio when using `chinese_estimated` mode.
pub const DEFAULT_CN_RATIO: f64 = 0.50;
pub const MIN_CN_RATIO: f64 = 0.35;
pub const MAX_CN_RATIO: f64 = 0.75;

/// Bounded in-memory ring buffer size for LunaHook / Text Hook live log entries (zero disk writes).
pub const MAX_HOOK_LOG_ENTRIES: usize = 300;

/// Per-game language / progress calculation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressMode {
    LocalScan,
    JapaneseJiten,
    ChineseCharsOnly,
    ChineseEstimated,
    CustomTarget,
}

impl Default for ProgressMode {
    fn default() -> Self {
        Self::JapaneseJiten
    }
}

impl ProgressMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalScan => "local_scan",
            Self::JapaneseJiten => "japanese_jiten",
            Self::ChineseCharsOnly => "chinese_chars_only",
            Self::ChineseEstimated => "chinese_estimated",
            Self::CustomTarget => "custom_target",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "local_scan" => Self::LocalScan,
            "chinese_chars_only" => Self::ChineseCharsOnly,
            "chinese_estimated" => Self::ChineseEstimated,
            "custom_target" => Self::CustomTarget,
            _ => Self::JapaneseJiten,
        }
    }

    /// Auto-default mode from a game's active Text Hook codepage.
    /// `932` (Shift-JIS) -> `japanese_jiten`; `936`/`950` (GBK/Big5) -> `chinese_chars_only`.
    pub fn default_for_codepage(codepage: u32) -> Self {
        if codepage == CODEPAGE_GBK || codepage == CODEPAGE_BIG5 {
            Self::ChineseCharsOnly
        } else {
            Self::JapaneseJiten
        }
    }
}

pub fn clamp_cn_ratio(ratio: f64) -> f64 {
    if !ratio.is_finite() {
        DEFAULT_CN_RATIO
    } else {
        ratio.clamp(MIN_CN_RATIO, MAX_CN_RATIO)
    }
}

// ====================== CHARACTER COUNTING (JITEN-COMPARABLE) ======================

/// Returns `true` for Jiten-comparable countable text characters:
/// excludes all whitespace, ASCII/CJK punctuation, quotes/brackets (`「」『』（）()`),
/// ellipses (`……`), dashes (`―—─-`), symbols, and control / zero-width characters,
/// while preserving letters, digits, Kana (including katakana prolonged sound mark `ー`),
/// iteration marks (`々`, `ゝ`, `ゞ`, `ヽ`, `ヾ`), and CJK ideographs.
#[inline]
pub fn is_jiten_countable_char(ch: char) -> bool {
    is_visible_char(ch) && ch.is_alphanumeric()
}

fn is_visible_char(ch: char) -> bool {
    !ch.is_control() && !ch.is_whitespace()
        && !matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}')
}

fn count_with_punctuation(text: &str) -> u64 {
    text.chars().filter(|&ch| is_visible_char(ch)).count() as u64
}

/// Normalize a cleaned dialogue line for counting and duplicate-aware hashing:
/// keeps only Jiten-countable characters (with ASCII letters lowercased for consistent dedup).
pub fn normalize_for_counting(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if is_jiten_countable_char(ch) {
            if ch.is_ascii_uppercase() {
                out.push(ch.to_ascii_lowercase());
            } else {
                out.push(ch);
            }
        }
    }
    out
}

/// Count Jiten-comparable non-whitespace, non-punctuation characters in `text`.
pub fn count_jiten_chars(text: &str) -> u64 {
    text.chars().filter(|&ch| is_jiten_countable_char(ch)).count() as u64
}

/// Deterministic 64-bit hash (signed `i64` for SQLite `INTEGER` storage) of a normalized line.
/// Uses the first 8 bytes of SHA-256 so hashes remain 100% stable across app restarts and Rust versions.
pub fn hash_normalized_line(normalized: &str) -> i64 {
    let hex = sha256_hex(normalized.as_bytes());
    let first_16 = &hex[..16];
    let u = u64::from_str_radix(first_16, 16).unwrap_or(0);
    u as i64
}

// ====================== CTRL-SKIP / FAST-FORWARD DETECTOR ======================

/// Detects Ctrl-Skip / fast-forwarding bursts in the finalized dialogue stream.
///
/// Triggers when:
/// - 3+ consecutive lines arrive with inter-line gap `< 250 ms` (`fast_gap_streak >= 2`), OR
/// - Burst output rate exceeds `120 chars/sec` across 2+ lines inside a rolling 1-second window.
#[derive(Debug, Default, Clone)]
pub struct SkipDetector {
    last_line_ms: Option<u64>,
    fast_gap_streak: u32,
    window: VecDeque<(u64, u64)>,
    skip_active_until_ms: u64,
}

impl SkipDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.last_line_ms = None;
        self.fast_gap_streak = 0;
        self.window.clear();
        self.skip_active_until_ms = 0;
    }

    /// Observe a finalized dialogue line of `char_count` countable characters at monotonic `now_ms`.
    /// Returns `true` if this line is part of a Ctrl-Skip / fast-forward burst.
    pub fn observe_line(&mut self, now_ms: u64, char_count: u64) -> bool {
        let cutoff = now_ms.saturating_sub(SKIP_BURST_WINDOW_MS);
        while let Some(&(ts, _)) = self.window.front() {
            if ts < cutoff {
                self.window.pop_front();
            } else {
                break;
            }
        }

        if let Some(prev) = self.last_line_ms {
            let gap = now_ms.saturating_sub(prev);
            if gap < SKIP_FAST_GAP_MS {
                self.fast_gap_streak = self.fast_gap_streak.saturating_add(1);
            } else {
                self.fast_gap_streak = 0;
            }
        } else {
            self.fast_gap_streak = 0;
        }
        self.last_line_ms = Some(now_ms);
        self.window.push_back((now_ms, char_count));

        let window_chars: u64 = self.window.iter().map(|(_, c)| *c).sum();
        let window_lines = self.window.len();

        let fast_gap_burst = self.fast_gap_streak >= SKIP_MIN_CONSECUTIVE_FAST_GAPS;
        let high_rate_burst = window_lines >= 2 && window_chars > SKIP_BURST_CHARS_PER_SEC;

        if fast_gap_burst || high_rate_burst {
            self.skip_active_until_ms = now_ms.saturating_add(SKIP_COOLDOWN_MS);
            true
        } else {
            false
        }
    }

    /// Returns `true` while currently inside a Ctrl-Skip burst cooldown window
    /// (used to pause `hook_reading_seconds` accumulation during fast-forwarding).
    pub fn is_skipping(&self, now_ms: u64) -> bool {
        self.skip_active_until_ms > 0 && now_ms <= self.skip_active_until_ms
    }
}

// ====================== PERSISTED PER-GAME HOOK ANALYTICS ======================

/// Row stored in `stats.db::hook_game_stats`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookGameStatsRow {
    pub game_key: String,
    pub total_chars_read: u64,
    // None means historical lines cannot be recounted. Never mix partial
    // punctuation totals with an all-time denominator.
    #[serde(default)]
    pub chars_all: Option<u64>,
    pub unique_chars_read: u64,
    pub skipped_lines: u64,
    pub hook_reading_seconds: f64,
    pub progress_mode: ProgressMode,
    #[serde(default)]
    pub progress_mode_explicit: Option<bool>,
    pub cn_ratio: f64,
    pub custom_target_chars: u64,
    pub jiten_chars: u64,
    pub jiten_url: String,
    pub jiten_title: String,
    pub jiten_fetched_at: i64,
}

impl HookGameStatsRow {
    pub(crate) fn resolve_legacy_mode(&mut self, cp: u32) {
        self.progress_mode_explicit.get_or_insert(self.progress_mode != ProgressMode::default_for_codepage(cp));
    }

    pub fn new_for_game(game_key: impl Into<String>, codepage: u32) -> Self {
        Self {
            game_key: game_key.into(),
            total_chars_read: 0,
            chars_all: Some(0),
            unique_chars_read: 0,
            skipped_lines: 0,
            hook_reading_seconds: 0.0,
            progress_mode: ProgressMode::default_for_codepage(codepage),
            progress_mode_explicit: Some(false),
            cn_ratio: DEFAULT_CN_RATIO,
            custom_target_chars: 0,
            jiten_chars: 0,
            jiten_url: String::new(),
            jiten_title: String::new(),
            jiten_fetched_at: 0,
        }
    }
}

/// Computed progress metrics for any supported `ProgressMode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressMetrics {
    pub target_chars: Option<u64>,
    pub progress_percent: Option<f64>,
    pub remaining_chars: Option<u64>,
    pub estimated_remaining_seconds: Option<f64>,
    pub is_estimated: bool,
}

/// Compute reading speed in `chars / hour`, gated by minimum sample thresholds
/// (`>= 30s` and `>= 50 chars`) so early lines never display noisy spikes.
pub fn compute_reading_speed_cph(chars: u64, reading_seconds: f64) -> Option<u64> {
    if !reading_seconds.is_finite()
        || reading_seconds < MIN_SPEED_SAMPLE_SECONDS
        || chars < MIN_SPEED_SAMPLE_CHARS
    {
        return None;
    }
    let hours = reading_seconds / 3600.0;
    if hours <= 0.0 {
        return None;
    }
    Some(((chars as f64) / hours).round() as u64)
}

/// Compute honest progress %, remaining chars, and estimated remaining time
/// according to the active `ProgressMode`.
pub fn compute_progress_metrics(
    row: &HookGameStatsRow,
    effective_speed_cph: Option<u64>,
) -> ProgressMetrics {
    progress_metrics(row, effective_speed_cph, row.progress_mode, None)
}

fn progress_metrics(
    row: &HookGameStatsRow,
    effective_speed_cph: Option<u64>,
    mode: ProgressMode,
    local: Option<&crate::wordcount::LocalTarget<'_>>,
) -> ProgressMetrics {
    let estimate = |chars: u64| (chars as f64 * clamp_cn_ratio(row.cn_ratio)).round().max(1.0) as u64;
    let (target_chars, is_estimated) = match mode {
        ProgressMode::LocalScan => match local {
            Some(t) if t.estimate => (Some(estimate(t.chars)), true),
            Some(t) => (Some(t.chars), false),
            None => (None, false),
        },
        ProgressMode::JapaneseJiten => (
            (row.jiten_chars > 0).then_some(row.jiten_chars),
            false,
        ),
        ProgressMode::ChineseCharsOnly => (None, false),
        ProgressMode::ChineseEstimated => {
            if row.jiten_chars > 0 {
                (Some(estimate(row.jiten_chars)), true)
            } else {
                (None, true)
            }
        }
        ProgressMode::CustomTarget => (
            (row.custom_target_chars > 0).then_some(row.custom_target_chars),
            false,
        ),
    };

    let Some(target) = target_chars else {
        return ProgressMetrics {
            target_chars: None,
            progress_percent: None,
            remaining_chars: None,
            estimated_remaining_seconds: None,
            is_estimated,
        };
    };

    let pct = ((row.unique_chars_read as f64 / target as f64) * 100.0).clamp(0.0, 100.0);
    let remaining = target.saturating_sub(row.unique_chars_read);
    let est_rem_secs = if remaining == 0 {
        Some(0.0)
    } else {
        effective_speed_cph
            .filter(|&cph| cph > 0)
            .map(|cph| (remaining as f64 / cph as f64) * 3600.0)
    };

    ProgressMetrics {
        target_chars: Some(target),
        progress_percent: Some(pct),
        remaining_chars: Some(remaining),
        estimated_remaining_seconds: est_rem_secs,
        is_estimated,
    }
}

/// Outcome of observing one finalized dialogue line in `ReadingAnalyticsTracker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineAnalyticsOutcome {
    pub char_count: u64,
    pub skipped: bool,
    pub counted_total: bool,
    pub counted_unique: bool,
    pub duplicate_filtered: bool,
}

/// Frontend-facing snapshot of reading analytics & progress for the active/selected game.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookAnalyticsSnapshot {
    pub progress_mode_explicit: bool,
    pub progress_language: String,
    pub game_key: String,
    pub session_total_chars: u64,
    pub session_unique_chars: u64,
    pub session_skipped_lines: u64,
    pub session_reading_seconds: f64,
    pub session_speed_cph: Option<u64>,
    pub session_speed_with_punct_cph: Option<u64>,
    pub total_chars_read: u64,
    pub unique_chars_read: u64,
    pub skipped_lines: u64,
    pub hook_reading_seconds: f64,
    pub overall_speed_cph: Option<u64>,
    pub overall_speed_with_punct_cph: Option<u64>,
    pub skip_active: bool,
    pub progress_mode: ProgressMode,
    pub cn_ratio: f64,
    pub custom_target_chars: u64,
    pub jiten_chars: u64,
    pub jiten_url: String,
    pub jiten_title: String,
    pub jiten_fetched_at: i64,
    pub target_chars: Option<u64>,
    pub progress_percent: Option<f64>,
    pub remaining_chars: Option<u64>,
    pub estimated_remaining_seconds: Option<f64>,
    pub is_estimated: bool,
}

/// Stateful per-game reading analytics engine running in memory with batched dirty flushes to SQLite.
#[derive(Debug)]
pub struct ReadingAnalyticsTracker {
    pub row: HookGameStatsRow,
    seen_hashes: HashSet<i64>,
    pending_hashes: Vec<i64>,
    removed_hashes: Vec<i64>,
    // Undo only the last line's contribution, never elapsed reading time.
    last_line: Option<(LineAnalyticsOutcome, Option<i64>, SkipDetector, u64)>,
    session_chars_all: u64,
    skip_detector: SkipDetector,
    pub session_total_chars: u64,
    pub session_unique_chars: u64,
    pub session_skipped_lines: u64,
    pub session_reading_seconds: f64,
    current_segment_reading_seconds: f64,
    dirty: bool,
}

impl ReadingAnalyticsTracker {
    pub fn new(row: HookGameStatsRow, seen_hashes: HashSet<i64>) -> Self {
        Self {
            row,
            seen_hashes,
            pending_hashes: Vec::new(),
            removed_hashes: Vec::new(),
            last_line: None,
            session_chars_all: 0,
            skip_detector: SkipDetector::new(),
            session_total_chars: 0,
            session_unique_chars: 0,
            session_skipped_lines: 0,
            session_reading_seconds: 0.0,
            current_segment_reading_seconds: 0.0,
            dirty: false,
        }
    }

    pub fn empty(codepage: u32) -> Self {
        Self::new(HookGameStatsRow::new_for_game("", codepage), HashSet::new())
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty || !self.pending_hashes.is_empty()
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn take_flush_batch(&mut self) -> Option<(HookGameStatsRow, Vec<i64>, Vec<i64>)> {
        if self.row.game_key.is_empty() || !self.is_dirty() {
            return None;
        }
        self.dirty = false;
        let hashes = std::mem::take(&mut self.pending_hashes);
        Some((self.row.clone(), hashes, std::mem::take(&mut self.removed_hashes)))
    }

    /// A growing redraw supersedes the last logical line, including its skip
    /// sample and any unique hash it introduced before a periodic DB flush.
    pub fn replace_last_line(&mut self, text: &str, now_ms: u64, count_skipped: bool) {
        if let Some((last, inserted, detector, all)) = self.last_line.take() {
            self.session_chars_all -= all;
            if let Some(total) = &mut self.row.chars_all {
                *total -= all;
            }
            self.skip_detector = detector;
            if last.counted_total {
                self.row.total_chars_read -= last.char_count;
                self.session_total_chars -= last.char_count;
            }
            if last.counted_unique {
                self.row.unique_chars_read -= last.char_count;
                self.session_unique_chars -= last.char_count;
            }
            if last.skipped {
                self.row.skipped_lines -= 1;
                self.session_skipped_lines -= 1;
            }
            if let Some(hash) = inserted {
                self.seen_hashes.remove(&hash);
                if self.pending_hashes.last() == Some(&hash) {
                    self.pending_hashes.pop();
                } else {
                    self.removed_hashes.push(hash);
                }
            }
            self.dirty = true;
        }
        self.observe_line(text, now_ms, count_skipped);
    }

    /// Observe one finalized, cleaned dialogue line at monotonic `now_ms`.
    pub fn observe_line(
        &mut self,
        text: &str,
        now_ms: u64,
        count_skipped_in_progress: bool,
    ) -> LineAnalyticsOutcome {
        let before = self.skip_detector.clone();
        let pending = self.pending_hashes.len();
        let outcome = self.count_line(text, now_ms, count_skipped_in_progress);
        // Punctuation-only dialogue has no progress contribution but still
        // contributes visible characters outside a skip burst.
        let all = if outcome.counted_total || (outcome.char_count == 0 && !self.is_skipping(now_ms)) {
            count_with_punctuation(text)
        } else {
            0
        };
        if all > 0 {
            self.session_chars_all = self.session_chars_all.saturating_add(all);
            if let Some(total) = &mut self.row.chars_all {
                *total = total.saturating_add(all);
            }
            self.dirty = true;
        }
        self.last_line = Some((outcome, self.pending_hashes.get(pending).copied(), before, all));
        outcome
    }

    fn count_line(
        &mut self,
        text: &str,
        now_ms: u64,
        count_skipped_in_progress: bool,
    ) -> LineAnalyticsOutcome {
        let normalized = normalize_for_counting(text);
        let char_count = normalized.chars().count() as u64;
        if char_count == 0 {
            return LineAnalyticsOutcome {
                char_count: 0,
                skipped: false,
                counted_total: false,
                counted_unique: false,
                duplicate_filtered: false,
            };
        }

        let skipped = self.skip_detector.observe_line(now_ms, char_count);
        let mut counted_total = false;
        let mut counted_unique = false;
        let mut duplicate_filtered = false;

        if skipped {
            self.session_skipped_lines = self.session_skipped_lines.saturating_add(1);
            self.row.skipped_lines = self.row.skipped_lines.saturating_add(1);
            self.dirty = true;
            if !count_skipped_in_progress {
                return LineAnalyticsOutcome {
                    char_count,
                    skipped: true,
                    counted_total: false,
                    counted_unique: false,
                    duplicate_filtered: false,
                };
            }
        } else {
            self.session_total_chars = self.session_total_chars.saturating_add(char_count);
            self.row.total_chars_read = self.row.total_chars_read.saturating_add(char_count);
            counted_total = true;
            self.dirty = true;
        }

        // Duplicate-aware unique counter: lines > 6 chars are deduplicated per game via persistent hash set.
        if (char_count as usize) > DEDUP_MIN_CHARS {
            let h = hash_normalized_line(&normalized);
            if self.seen_hashes.insert(h) {
                self.pending_hashes.push(h);
                self.session_unique_chars = self.session_unique_chars.saturating_add(char_count);
                self.row.unique_chars_read = self.row.unique_chars_read.saturating_add(char_count);
                counted_unique = true;
                self.dirty = true;
            } else {
                duplicate_filtered = true;
            }
        } else {
            self.session_unique_chars = self.session_unique_chars.saturating_add(char_count);
            self.row.unique_chars_read = self.row.unique_chars_read.saturating_add(char_count);
            counted_unique = true;
            self.dirty = true;
        }

        LineAnalyticsOutcome {
            char_count,
            skipped,
            counted_total,
            counted_unique,
            duplicate_filtered,
        }
    }

    /// Advance isolated hooked reading time ONLY when `is_reading` is true and not in a Skip burst.
    /// Completely isolated from legacy `total_seconds` playtime.
    pub fn advance_reading_time(&mut self, delta_seconds: f64, is_reading: bool, now_ms: u64) {
        if !is_reading
            || self.row.game_key.is_empty()
            || !delta_seconds.is_finite()
            || delta_seconds <= 0.0
            || self.skip_detector.is_skipping(now_ms)
        {
            return;
        }
        // Cap individual delta to avoid spikes after OS sleep/hibernate.
        let dt = delta_seconds.min(5.0);
        self.session_reading_seconds += dt;
        self.row.hook_reading_seconds += dt;
        self.current_segment_reading_seconds += dt;
        self.dirty = true;
    }

    /// Close the current continuous reading segment (e.g. on Paused or Record Time OFF)
    /// without subtracting any previously read time.
    pub fn end_reading_segment(&mut self) {
        self.current_segment_reading_seconds = 0.0;
    }

    /// Retroactively uncount AFK idle time (e.g. 10s, 60s, 100s matching "Idle after")
    /// when Engine transitions from active Reading into Idle — clamped to the active
    /// continuous reading segment so earlier reading or previous sessions are never touched.
    /// Returns the exact number of seconds subtracted.
    pub fn rollback_idle_time(&mut self, idle_seconds: f64) -> f64 {
        if self.row.game_key.is_empty() || !idle_seconds.is_finite() || idle_seconds <= 0.0 {
            self.current_segment_reading_seconds = 0.0;
            return 0.0;
        }
        let subtract = idle_seconds
            .min(self.current_segment_reading_seconds)
            .min(self.session_reading_seconds)
            .min(self.row.hook_reading_seconds)
            .max(0.0);
        self.current_segment_reading_seconds = 0.0;
        if subtract > 0.0 {
            self.session_reading_seconds = (self.session_reading_seconds - subtract).max(0.0);
            self.row.hook_reading_seconds = (self.row.hook_reading_seconds - subtract).max(0.0);
            self.dirty = true;
        }
        subtract
    }

    pub fn is_skipping(&self, now_ms: u64) -> bool {
        self.skip_detector.is_skipping(now_ms)
    }

    pub fn reset_skip_detector(&mut self) {
        self.last_line = None;
        self.skip_detector.reset();
    }

    /// Zero all reading counters, hooked reading time, and seen-line hashes for this game
    /// while preserving Jiten metadata, progress mode, CN ratio, and custom target.
    pub fn reset_counters(&mut self) {
        self.row.total_chars_read = 0;
        self.row.chars_all = Some(0);
        self.session_chars_all = 0;
        self.row.unique_chars_read = 0;
        self.row.skipped_lines = 0;
        self.row.hook_reading_seconds = 0.0;
        self.session_total_chars = 0;
        self.session_unique_chars = 0;
        self.session_skipped_lines = 0;
        self.session_reading_seconds = 0.0;
        self.current_segment_reading_seconds = 0.0;
        self.seen_hashes.clear();
        self.pending_hashes.clear();
        self.removed_hashes.clear();
        self.last_line = None;
        self.skip_detector.reset();
        self.dirty = false;
    }

    pub fn snapshot(&self, now_ms: u64) -> HookAnalyticsSnapshot {
        self.snapshot_for(now_ms, None, None)
    }

    pub(crate) fn snapshot_for(
        &self,
        now_ms: u64,
        codepage: Option<u32>,
        source: Option<&crate::wordcount::ReadingSource>,
    ) -> HookAnalyticsSnapshot {
        let cp = codepage.unwrap_or_default();
        let local = source.and_then(|s| s.target(cp));
        let explicit = self.row.progress_mode_explicit.unwrap_or(false);
        let mode = if explicit || codepage.is_none() {
            self.row.progress_mode
        } else if local.is_some() {
            ProgressMode::LocalScan
        } else {
            ProgressMode::default_for_codepage(cp)
        };
        let cn = match cp { CODEPAGE_GBK => "zh_cn", CODEPAGE_BIG5 => "zh_tw", _ => "cn" };
        let language = match mode {
            ProgressMode::JapaneseJiten => "jp",
            ProgressMode::ChineseEstimated | ProgressMode::ChineseCharsOnly => cn,
            ProgressMode::LocalScan | ProgressMode::CustomTarget => local.as_ref().map_or(
                match cp { CODEPAGE_GBK | CODEPAGE_BIG5 => cn, CODEPAGE_SHIFT_JIS => "jp", _ => "unknown" },
                |t| t.code,
            ),
        };
        let session_speed_cph =
            compute_reading_speed_cph(self.session_total_chars, self.session_reading_seconds);
        let overall_speed_cph =
            compute_reading_speed_cph(self.row.total_chars_read, self.row.hook_reading_seconds);
        let effective_speed = overall_speed_cph.or(session_speed_cph);
        let prog = progress_metrics(&self.row, effective_speed, mode, local.as_ref());

        HookAnalyticsSnapshot {
            game_key: self.row.game_key.clone(),
            session_total_chars: self.session_total_chars,
            session_unique_chars: self.session_unique_chars,
            session_skipped_lines: self.session_skipped_lines,
            session_reading_seconds: self.session_reading_seconds,
            session_speed_cph,
            session_speed_with_punct_cph: session_speed_cph.and_then(|_|
                compute_reading_speed_cph(self.session_chars_all, self.session_reading_seconds)),
            total_chars_read: self.row.total_chars_read,
            unique_chars_read: self.row.unique_chars_read,
            skipped_lines: self.row.skipped_lines,
            hook_reading_seconds: self.row.hook_reading_seconds,
            overall_speed_cph,
            overall_speed_with_punct_cph: overall_speed_cph.and_then(|_|
                compute_reading_speed_cph(self.row.chars_all?, self.row.hook_reading_seconds)),
            skip_active: self.skip_detector.is_skipping(now_ms),
            progress_mode: mode,
            progress_mode_explicit: explicit,
            progress_language: language.into(),
            cn_ratio: clamp_cn_ratio(self.row.cn_ratio),
            custom_target_chars: self.row.custom_target_chars,
            jiten_chars: self.row.jiten_chars,
            jiten_url: self.row.jiten_url.clone(),
            jiten_title: self.row.jiten_title.clone(),
            jiten_fetched_at: self.row.jiten_fetched_at,
            target_chars: prog.target_chars,
            progress_percent: prog.progress_percent,
            remaining_chars: prog.remaining_chars,
            estimated_remaining_seconds: prog.estimated_remaining_seconds,
            is_estimated: prog.is_estimated,
        }
    }
}

// ====================== IN-MEMORY HOOK LOG RING BUFFER ======================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookLogEntry {
    pub id: u64,
    pub ts: i64,
    pub level: String,  // "info" | "warn" | "error"
    pub source: String, // "rust" | "lunahook"
    pub message: String,
}

/// Bounded in-memory ring buffer (last 300 entries, zero disk writes).
#[derive(Debug)]
pub struct HookLogBuffer {
    cap: usize,
    next_id: u64,
    entries: VecDeque<HookLogEntry>,
}

impl Default for HookLogBuffer {
    fn default() -> Self {
        Self::new(MAX_HOOK_LOG_ENTRIES)
    }
}

impl HookLogBuffer {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            next_id: 1,
            entries: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(
        &mut self,
        ts: i64,
        level: impl Into<String>,
        source: impl Into<String>,
        message: impl Into<String>,
    ) -> HookLogEntry {
        let entry = HookLogEntry {
            id: self.next_id,
            ts,
            level: level.into(),
            source: source.into(),
            message: message.into(),
        };
        self.next_id = self.next_id.saturating_add(1);
        if self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());
        entry
    }

    pub fn entries(&self) -> Vec<HookLogEntry> {
        self.entries.iter().cloned().collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
#[cfg(test)]
#[test]
fn paired_speed_counts_redraw_and_persistence() {
    let line = "「你 好！」A,\tB。\n★　";
    assert_eq!(count_jiten_chars(line), 4);
    assert_eq!(count_with_punctuation(line), 10);
    let mut tracker = ReadingAnalyticsTracker::new(HookGameStatsRow::new_for_game("v1", 932), HashSet::new());
    tracker.observe_line("start…", 0, false);
    tracker.replace_last_line(&line.repeat(15), 2000, false);
    for _ in 0..12 { tracker.advance_reading_time(5.0, true, 3000); }
    let snapshot = tracker.snapshot(3000);
    assert_eq!(snapshot.session_speed_cph, Some(3600));
    assert_eq!(snapshot.session_speed_with_punct_cph, Some(9000));
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test_tmp");
    std::fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::tempdir_in(base).unwrap();
    let db = crate::stats::StatsStore::open(tmp.path().join("test.db"));
    assert!(db.save_hook_game_batch(&tracker.row, &[]));
    let (row, seen) = db.load_hook_game_state("v1", 932);
    let mut loaded = ReadingAnalyticsTracker::new(row, seen);
    assert_eq!(loaded.snapshot(4000).overall_speed_with_punct_cph, Some(9000));
    loaded.row.chars_all = None;
    assert!(db.save_hook_game_batch(&loaded.row, &[]));
    let legacy = db.get_hook_game_stats("v1").unwrap();
    let snapshot = ReadingAnalyticsTracker::new(legacy, HashSet::new()).snapshot(5000);
    assert_eq!(snapshot.overall_speed_cph, Some(3600));
    assert_eq!(snapshot.overall_speed_with_punct_cph, None);
    loaded.reset_counters();
    assert_eq!(loaded.row.chars_all, Some(0));
}
