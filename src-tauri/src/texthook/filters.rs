//! Clean-room LunaTranslator HOOK deduplicators (5) and general text-processing filters (13)
//! implemented as an ordered, toggleable pure-Rust pipeline.
//!
//! Guarantees:
//! - Preserves `v2.4.6` `EmbedKrkrZ` partial-line 2x/3x jitter collapsing and all Japanese/English
//!   false-positive guards when `dedup_char_repeat` is in Auto mode (`repeat_count <= 1`).
//! - Zero panics on arbitrary multibyte UTF-8 / CJK / emoji strings or invalid user regexes.
//! - Linear-time `regex` crate (zero catastrophic backtracking / ReDoS).

use super::pipeline::{cleanup_whitespace, collapse_repeated_chars};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub const MAX_REPEAT_COUNT: u8 = 10;
pub const DEFAULT_TRUNCATE_LINES: usize = 1;
pub const MIN_TRUNCATE_LINES: usize = 1;
pub const MAX_TRUNCATE_LINES: usize = 100;

static RUBY_PAIR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([^{}/:]+)[/:][^{}]*\}").expect("valid ruby pair regex"));
static BRACE_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[^{}]*\}").expect("valid brace tag regex"));
static HTML_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]*>").expect("valid html tag regex"));

/// All 18 LunaTranslator-parity text-processing filters (5 HOOK deduplicators + 13 general filters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    // ---- 5 HOOK Deduplicators ----
    DedupCharRepeat,
    DedupLineRepeat,
    DedupSentenceRepeat,
    DedupSuffixShrink,
    DedupPrefixGrow,
    // ---- 13 General Text Filters ----
    FilterLineBreaks,
    RemoveSpaces,
    FilterControlChars,
    FilterNonShiftJis,
    StripRubyBraces,
    StripHtmlTags,
    UnicodeNormalize,
    ExtractBracketsOnly,
    FilterAsciiPunct,
    FilterDigits,
    FilterLatinLetters,
    TruncateLines,
    StringReplace,
}

pub const ALL_FILTER_KINDS: [FilterKind; 18] = [
    FilterKind::DedupCharRepeat,
    FilterKind::DedupLineRepeat,
    FilterKind::DedupSentenceRepeat,
    FilterKind::DedupSuffixShrink,
    FilterKind::DedupPrefixGrow,
    FilterKind::FilterLineBreaks,
    FilterKind::RemoveSpaces,
    FilterKind::FilterControlChars,
    FilterKind::FilterNonShiftJis,
    FilterKind::StripRubyBraces,
    FilterKind::StripHtmlTags,
    FilterKind::UnicodeNormalize,
    FilterKind::ExtractBracketsOnly,
    FilterKind::FilterAsciiPunct,
    FilterKind::FilterDigits,
    FilterKind::FilterLatinLetters,
    FilterKind::TruncateLines,
    FilterKind::StringReplace,
];

fn default_true() -> bool {
    true
}

fn default_line_count() -> usize {
    DEFAULT_TRUNCATE_LINES
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_default_line_count(v: &usize) -> bool {
    *v == DEFAULT_TRUNCATE_LINES
}

/// One pattern-replacement entry inside the `string_replace` filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub replacement: String,
    #[serde(default)]
    pub is_regex: bool,
    #[serde(default)]
    pub use_escape: bool,
}

impl Default for ReplaceRule {
    fn default() -> Self {
        Self {
            enabled: true,
            pattern: String::new(),
            replacement: String::new(),
            is_regex: false,
            use_escape: false,
        }
    }
}

/// One ordered, toggleable step in the text-processing pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextFilterRule {
    pub kind: FilterKind,
    #[serde(default)]
    pub enabled: bool,
    /// Used by `dedup_char_repeat` & `dedup_line_repeat`: `0` or `1` = Auto, `2..=10` = explicit N.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub repeat_count: u8,
    /// Used by `filter_line_breaks`: when true, replaces line breaks with `' '` for non-CJK text.
    #[serde(default, skip_serializing_if = "is_false")]
    pub replace_with_space_for_non_cjk: bool,
    /// Used by `truncate_lines`: number of lines to keep (`1..=100`, default `1`).
    #[serde(
        default = "default_line_count",
        skip_serializing_if = "is_default_line_count"
    )]
    pub line_count: usize,
    /// Used by `truncate_lines`: keep trailing `line_count` lines when true, leading lines when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_end: bool,
    /// Used by `string_replace`: ordered replacement rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replace_rules: Vec<ReplaceRule>,
}

impl TextFilterRule {
    pub fn default_for(kind: FilterKind) -> Self {
        Self {
            kind,
            enabled: matches!(kind, FilterKind::DedupCharRepeat),
            repeat_count: 0,
            replace_with_space_for_non_cjk: false,
            line_count: DEFAULT_TRUNCATE_LINES,
            from_end: false,
            replace_rules: Vec::new(),
        }
    }

    pub fn normalized(mut self) -> Self {
        self.repeat_count = if self.repeat_count <= 1 {
            0
        } else {
            self.repeat_count.min(MAX_REPEAT_COUNT)
        };
        self.line_count = self.line_count.clamp(MIN_TRUNCATE_LINES, MAX_TRUNCATE_LINES);
        self
    }
}

/// Canonical default ordered filter chain (all 18 filters).
/// Preserves Hygger Presence `v2.4.5`–`v2.4.7` defaults (`dedup_char_repeat` ON,
/// `filter_line_breaks` & `remove_spaces` OFF by default and synced with legacy toggles).
pub fn default_text_filters() -> Vec<TextFilterRule> {
    ALL_FILTER_KINDS
        .iter()
        .copied()
        .map(TextFilterRule::default_for)
        .collect()
}

/// Build the canonical default filter chain seeded from legacy boolean toggles.
pub fn default_text_filters_from_flags(
    dedup_repeated_chars: bool,
    merge_line_breaks: bool,
    remove_spaces: bool,
) -> Vec<TextFilterRule> {
    let mut rules = default_text_filters();
    set_filter_enabled(&mut rules, FilterKind::DedupCharRepeat, dedup_repeated_chars);
    set_filter_enabled(&mut rules, FilterKind::FilterLineBreaks, merge_line_breaks);
    set_filter_enabled(&mut rules, FilterKind::RemoveSpaces, remove_spaces);
    rules
}

/// Deduplicate by `FilterKind`, clamp parameters, and append any missing filters in canonical order
/// so all 18 filters are always present while preserving user execution order.
pub fn normalize_filter_chain(rules: Vec<TextFilterRule>) -> Vec<TextFilterRule> {
    let mut seen = HashSet::with_capacity(ALL_FILTER_KINDS.len());
    let mut out = Vec::with_capacity(ALL_FILTER_KINDS.len());
    for rule in rules {
        if seen.insert(rule.kind) {
            out.push(rule.normalized());
        }
    }
    for kind in ALL_FILTER_KINDS {
        if seen.insert(kind) {
            out.push(TextFilterRule::default_for(kind));
        }
    }
    out
}

pub fn filter_enabled(rules: &[TextFilterRule], kind: FilterKind) -> bool {
    rules
        .iter()
        .find(|r| r.kind == kind)
        .map(|r| r.enabled)
        .unwrap_or_else(|| TextFilterRule::default_for(kind).enabled)
}

pub fn set_filter_enabled(rules: &mut Vec<TextFilterRule>, kind: FilterKind, enabled: bool) {
    if let Some(rule) = rules.iter_mut().find(|r| r.kind == kind) {
        rule.enabled = enabled;
    } else {
        let mut rule = TextFilterRule::default_for(kind);
        rule.enabled = enabled;
        rules.push(rule);
    }
}

/// Validate a user regex pattern using Rust's linear-time `regex` engine.
pub fn validate_regex_pattern(pattern: &str) -> Result<(), String> {
    compile_pattern(pattern).map(|_| ())
}

fn compile_pattern(pattern: &str) -> Result<Regex, String> {
    if pattern.len() > 16 * 1024 {
        return Err("Regex exceeds 16 KiB".into());
    }
    regex::RegexBuilder::new(pattern)
        .size_limit(1024 * 1024)
        .build()
        .map_err(|e| e.to_string())
}

// ====================== SHARED HELPERS ======================

fn count_distinct_chars(chars: &[char]) -> usize {
    let mut seen: Vec<char> = Vec::new();
    for &ch in chars {
        if !seen.contains(&ch) {
            seen.push(ch);
            // Every caller only distinguishes 0, 1, 2 or at least 3.
            if seen.len() == 3 {
                break;
            }
        }
    }
    seen.len()
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x3040..=0x309F // Hiragana
                | 0x30A0..=0x30FF // Katakana
                | 0x3400..=0x4DBF // CJK Unified Ideographs Ext A
                | 0x4E00..=0x9FFF // CJK Unified Ideographs
                | 0xAC00..=0xD7AF // Hangul Syllables
                | 0xF900..=0xFAFF // CJK Compatibility Ideographs
                | 0xFF66..=0xFF9F // Halfwidth Katakana
        )
    })
}

fn unescape_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('r') => {
                    chars.next();
                    out.push('\r');
                }
                Some('t') => {
                    chars.next();
                    out.push('\t');
                }
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

// ====================== 5 HOOK DEDUPLICATORS ======================

/// 1. `dedup_char_repeat` (`AAAABBBBCCCC -> ABC`).
/// - `repeat_count <= 1` (Auto): uses our `v2.4.6` jitter-safe `collapse_repeated_chars`.
/// - `repeat_count >= 2` (Explicit N): collapses every group of N identical consecutive
///   non-newline characters to 1 copy, preserving natural doubles (`len / N + len % N`).
pub fn dedup_char_repeat(input: &str, repeat_count: u8) -> String {
    if input.is_empty() {
        return String::new();
    }
    if repeat_count <= 1 {
        return collapse_repeated_chars(input);
    }
    let n = repeat_count as usize;
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        let mut run_len = 1usize;
        while chars.peek() == Some(&ch) {
            chars.next();
            run_len += 1;
        }
        if ch == '\n' || ch == '\r' {
            out.extend(std::iter::repeat_n(ch, run_len));
        } else {
            let kept = (run_len / n) + (run_len % n);
            out.extend(std::iter::repeat_n(ch, kept));
        }
    }
    out
}

fn dedup_line_repeat_exact_segment(chars: &[char], n: usize) -> Option<String> {
    if n < 2 || chars.len() < 2 * n || chars.len() % n != 0 {
        return None;
    }
    let seg = chars.len() / n;
    if seg < 2 || count_distinct_chars(&chars[..seg]) < 2 {
        return None;
    }
    let first = &chars[..seg];
    if (1..n).all(|i| &chars[i * seg..(i + 1) * seg] == first) {
        Some(first.iter().collect())
    } else {
        None
    }
}

fn dedup_line_repeat_auto_segment(chars: &[char]) -> Option<String> {
    let total = chars.len();
    if total < 6 {
        return None;
    }
    // Find smallest period `p` dividing `total` with `k = total / p >= 2`.
    for p in 2..=total / 2 {
        if total % p != 0 {
            continue;
        }
        let k = total / p;
        let first = &chars[..p];
        let distinct = count_distinct_chars(first);
        // Protect natural short reduplications (ドキドキ, まだまだ, いろいろ, それぞれ, だんだん),
        // punctuation runs (……), and low-entropy pairs (ああいいああいい).
        if distinct < 2 {
            continue;
        }
        if p == 2 && k < 3 {
            continue;
        }
        if k == 2 && distinct < 3 {
            continue;
        }
        if (1..k).all(|i| &chars[i * p..(i + 1) * p] == first) {
            return Some(first.iter().collect());
        }
    }
    None
}

fn dedup_line_repeat_lines(lines: &[&str], repeat_count: u8) -> Option<String> {
    let total = lines.len();
    if total < 2 {
        return None;
    }
    if repeat_count >= 2 {
        let n = repeat_count as usize;
        if total % n != 0 {
            return None;
        }
        let block = total / n;
        let first = &lines[..block];
        let joined = first.join("\n");
        let joined_chars: Vec<char> = joined.chars().collect();
        if joined_chars.len() < 2 || count_distinct_chars(&joined_chars) < 2 {
            return None;
        }
        if (1..n).all(|i| &lines[i * block..(i + 1) * block] == first) {
            return Some(joined);
        }
        return None;
    }

    // Auto mode: smallest repeating block of lines dividing `total`.
    for block in 1..=total / 2 {
        if total % block != 0 {
            continue;
        }
        let k = total / block;
        let first = &lines[..block];
        let joined = first.join("\n");
        let joined_chars: Vec<char> = joined.chars().collect();
        let distinct = count_distinct_chars(&joined_chars);
        if joined_chars.len() < 2 || distinct < 2 {
            continue;
        }
        if k == 2 && joined_chars.len() <= 2 {
            continue;
        }
        if (1..k).all(|i| &lines[i * block..(i + 1) * block] == first) {
            return Some(joined);
        }
    }
    None
}

/// 2. `dedup_line_repeat` (`ABCDABCDABCD -> ABCD`).
/// Handles both newline-separated and concatenated exact repetitions.
pub fn dedup_line_repeat(input: &str, repeat_count: u8) -> String {
    if input.is_empty() {
        return String::new();
    }
    // 1. Check newline-separated whole-block repetition first.
    if input.contains('\n') {
        let lines: Vec<&str> = input.split('\n').collect();
        if let Some(collapsed) = dedup_line_repeat_lines(&lines, repeat_count) {
            return collapsed;
        }
    }
    // 2. Check whole-string concatenated repetition.
    let chars: Vec<char> = input.chars().collect();
    if repeat_count >= 2 {
        if let Some(collapsed) = dedup_line_repeat_exact_segment(&chars, repeat_count as usize) {
            return collapsed;
        }
    } else if let Some(collapsed) = dedup_line_repeat_auto_segment(&chars) {
        return collapsed;
    }
    // 3. For multi-line strings where each line independently repeats, apply per-line.
    if input.contains('\n') {
        let mut changed = false;
        let out_lines: Vec<String> = input
            .split('\n')
            .map(|line| {
                let lc: Vec<char> = line.chars().collect();
                let res = if repeat_count >= 2 {
                    dedup_line_repeat_exact_segment(&lc, repeat_count as usize)
                } else {
                    dedup_line_repeat_auto_segment(&lc)
                };
                match res {
                    Some(c) => {
                        changed = true;
                        c
                    }
                    None => line.to_string(),
                }
            })
            .collect();
        if changed {
            return out_lines.join("\n");
        }
    }
    input.to_string()
}

fn dedup_sentence_repeat_contiguous(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    if n < 8 {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut budget = n.saturating_mul(64).max(4096);

    while i < n {
        let remaining = n - i;
        let mut matched: Option<(usize, usize)> = None;
        if remaining >= 8 && budget > 0 {
            let max_span = remaining / 2;
            for span in 4..=max_span {
                if budget == 0 {
                    break;
                }
                budget -= 1;
                if chars[i] != chars[i + span] {
                    continue;
                }
                if budget < span {
                    budget = 0;
                    break;
                }
                budget -= span;
                if chars[i..i + span] == chars[i + span..i + 2 * span] {
                    // Require >= 3 distinct non-whitespace chars to guard punctuation/interjections.
                    let non_ws: Vec<char> = chars[i..i + span]
                        .iter()
                        .copied()
                        .filter(|c| !c.is_whitespace())
                        .collect();
                    if non_ws.len() < 4 || count_distinct_chars(&non_ws) < 3 {
                        continue;
                    }
                    let mut count = 2usize;
                    while i + (count + 1) * span <= n
                        && chars[i..i + span] == chars[i + count * span..i + (count + 1) * span]
                    {
                        count += 1;
                    }
                    matched = Some((span, count));
                    break;
                }
            }
        }
        if let Some((span, count)) = matched {
            out.extend(&chars[i..i + span]);
            i += span * count;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// 3. `dedup_sentence_repeat` (`S1S1S1S2S2S2 -> S1S2`).
/// Collapses adjacent repeated sentences/clauses with arbitrary per-clause repeat counts
/// while preserving short Japanese reduplications (`ドキドキ`, `まだまだ`, `いろいろ`, etc.).
pub fn dedup_sentence_repeat(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    // Step A: If newline-separated, collapse adjacent identical lines of length >= 4 (>= 3 distinct).
    let stage1 = if input.contains('\n') {
        let mut collapsed_lines: Vec<&str> = Vec::new();
        for line in input.split('\n') {
            if let Some(&prev) = collapsed_lines.last() {
                if prev == line {
                    let non_ws: Vec<char> =
                        line.chars().filter(|c| !c.is_whitespace()).collect();
                    if non_ws.len() >= 4 && count_distinct_chars(&non_ws) >= 3 {
                        continue;
                    }
                }
            }
            collapsed_lines.push(line);
        }
        collapsed_lines.join("\n")
    } else {
        input.to_string()
    };

    // Step B: Collapse contiguous adjacent repeated spans (e.g. `S1×3 + S2×1 + S3×2 -> S1S2S3`).
    dedup_sentence_repeat_contiguous(&stage1)
}

fn find_suffix_shrink_concat(chars: &[char]) -> Option<String> {
    let n = chars.len();
    if n < 5 {
        return None;
    }
    // Try candidate first-segment length `m` (`T = chars[0..m]`).
    // Prefer standard exact `m*(m+1)/2 == n` first, then general shrinking chains.
    let second = chars.iter().position(|&ch| ch != chars[0])?;
    let third = chars.iter().position(|&ch| ch != chars[0] && ch != chars[second]);
    let mut budget = n.saturating_mul(64).max(4096);
    let mut check_m = |m: usize| -> Option<String> {
        if m < 2 || m >= n || chars[m - 1] != chars[n - 1] {
            return None;
        }
        let t = &chars[..m];
        let mut pos = m;
        let mut prev_skip = 0usize;
        let mut chunks = 1usize;
        let mut last_rem_len = m;
        while pos < n {
            let mut found = None;
            // Try contiguous 1-char shrink first (`prev_skip + 1`), then larger skips.
            for skip in (prev_skip + 1).max(m.saturating_sub(n - pos))..m {
                if budget == 0 {
                    return None;
                }
                budget -= 1;
                let rem_len = m - skip;
                if chars[pos] != t[skip] {
                    continue;
                }
                if rem_len > budget {
                    budget = 0;
                    return None;
                }
                budget -= rem_len;
                if chars[pos..pos + rem_len] == t[skip..m] {
                    found = Some((skip, rem_len));
                    break;
                }
            }
            let (skip, rem_len) = found?;
            pos += rem_len;
            prev_skip = skip;
            last_rem_len = rem_len;
            chunks += 1;
        }
        // Require >= 3 chunks total, OR 2 chunks with substantial overlap (>= 3 chars, >= 3 distinct).
        if (chunks >= 3 && second < m)
            || (chunks == 2 && m >= 4 && last_rem_len >= 3 && third.is_some_and(|i| i < m))
        {
            Some(t.iter().collect())
        } else {
            None
        }
    };

    // Fast path: check exact triangular length `m*(m+1)/2 == n`.
    let approx_m = ((((8 * n + 1) as f64).sqrt() - 1.0) / 2.0).round() as usize;
    if approx_m >= 2 && approx_m * (approx_m + 1) / 2 == n {
        if let Some(res) = check_m(approx_m) {
            return Some(res);
        }
    }

    // General path: partial or skipped-step descending suffix chain.
    for m in (2..=(n - 1)).rev() {
        if let Some(res) = check_m(m) {
            return Some(res);
        }
    }
    None
}

/// 4. `dedup_suffix_shrink` (`ABCDBCDCDD -> ABCD`).
/// Detects descending suffix chains (newline-separated or concatenated) and returns the complete first string.
pub fn dedup_suffix_shrink(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    // 1. Multi-line input: check newline-separated descending suffix chain first (`ABCD\nBCD\nCD\nD`),
    //    then collapse individual lines without crossing line boundaries.
    if input.contains('\n') {
        let lines: Vec<&str> = input.split('\n').filter(|l| !l.is_empty()).collect();
        if lines.len() >= 2 {
            let first = lines[0];
            let first_chars: Vec<char> = first.chars().collect();
            let distinct = count_distinct_chars(&first_chars);
            let strict_chain = first_chars.len() >= 2
                && distinct >= 2
                && lines.windows(2).all(|w| {
                    w[1].len() < w[0].len() && !w[1].is_empty() && w[0].ends_with(w[1])
                });
            if strict_chain {
                let enough = lines.len() >= 3
                    || (lines.len() == 2
                        && lines[1].chars().count() >= 2
                        && distinct >= 3);
                if enough {
                    return first.to_string();
                }
            }
        }
        let mut changed = false;
        let out_lines: Vec<String> = input
            .split('\n')
            .map(|line| {
                let lc: Vec<char> = line.chars().collect();
                match find_suffix_shrink_concat(&lc) {
                    Some(res) => {
                        changed = true;
                        res
                    }
                    None => line.to_string(),
                }
            })
            .collect();
        return if changed {
            out_lines.join("\n")
        } else {
            input.to_string()
        };
    }
    // 2. Single-line concatenated descending suffix chain (`ABCDBCDCDD -> ABCD`).
    let chars: Vec<char> = input.chars().collect();
    find_suffix_shrink_concat(&chars).unwrap_or_else(|| input.to_string())
}

fn find_prefix_grow_concat(chars: &[char]) -> Option<String> {
    if chars.len() < 5 {
        return None;
    }
    // Exact mirror duality: reversing `T[..1] + T[..2] + ... + T[..m]` produces
    // `rev(T)[0..] + rev(T)[1..] + ... + rev(T)[m-1..]`.
    let reversed: Vec<char> = chars.iter().rev().copied().collect();
    let rev_t = find_suffix_shrink_concat(&reversed)?;
    Some(rev_t.chars().rev().collect())
}

/// 5. `dedup_prefix_grow` (`AABABCABCD -> ABCD`).
/// Detects growing prefix chains (newline-separated or concatenated, including multi-line)
/// and returns the final complete string.
pub fn dedup_prefix_grow(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    // 1. Multi-line input: check newline-separated growing prefix chain first (`A\nAB\nABC\nABCD`),
    //    then collapse individual lines without crossing line boundaries.
    if input.contains('\n') {
        let lines: Vec<&str> = input.split('\n').filter(|l| !l.is_empty()).collect();
        if lines.len() >= 2 {
            let last = *lines.last().unwrap();
            let last_chars: Vec<char> = last.chars().collect();
            let distinct = count_distinct_chars(&last_chars);
            let strict_chain = last_chars.len() >= 2
                && distinct >= 2
                && lines.windows(2).all(|w| {
                    w[0].len() < w[1].len() && !w[0].is_empty() && w[1].starts_with(w[0])
                });
            if strict_chain {
                let enough = lines.len() >= 3
                    || (lines.len() == 2
                        && lines[0].chars().count() >= 2
                        && distinct >= 3);
                if enough {
                    return last.to_string();
                }
            }
        }
        let mut changed = false;
        let out_lines: Vec<String> = input
            .split('\n')
            .map(|line| {
                let lc: Vec<char> = line.chars().collect();
                match find_prefix_grow_concat(&lc) {
                    Some(res) => {
                        changed = true;
                        res
                    }
                    None => line.to_string(),
                }
            })
            .collect();
        return if changed {
            out_lines.join("\n")
        } else {
            input.to_string()
        };
    }
    // 2. Single-line concatenated growing prefix chain (`AABABCABCD -> ABCD`).
    let chars: Vec<char> = input.chars().collect();
    find_prefix_grow_concat(&chars).unwrap_or_else(|| input.to_string())
}

// ====================== 13 GENERAL TEXT FILTERS ======================

/// 6. `filter_line_breaks`.
pub fn filter_line_breaks(input: &str, replace_with_space_for_non_cjk: bool) -> String {
    if input.is_empty() {
        return String::new();
    }
    if !replace_with_space_for_non_cjk || contains_cjk(input) {
        return cleanup_whitespace(input, true, false);
    }
    // Non-CJK mode: replace line break runs with a single space, avoiding duplicate spaces.
    let mut out = String::with_capacity(input.len());
    let mut pending_break = false;
    for ch in input.chars() {
        if matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}') {
            pending_break = true;
            continue;
        }
        if pending_break {
            if !out.is_empty() && !out.ends_with(' ') && ch != ' ' && ch != '\t' {
                out.push(' ');
            }
            pending_break = false;
        }
        out.push(ch);
    }
    out
}

/// 7. `remove_spaces`.
pub fn filter_remove_spaces(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    cleanup_whitespace(input, false, true)
}

/// 8. `filter_control_chars`: strips ASCII control chars (`0x00..=0x1F`, `0x7F`), preserving `\n`.
pub fn filter_control_chars(input: &str) -> String {
    input
        .chars()
        .filter(|&ch| {
            if ch == '\n' {
                true
            } else {
                let code = ch as u32;
                !(code <= 0x1F || code == 0x7F)
            }
        })
        .collect()
}

/// 9. `filter_non_shift_jis`: drops characters that cannot round-trip encode in Shift-JIS,
/// preserving ASCII & newlines.
pub fn filter_non_shift_jis(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut buf = [0u8; 4];
    for ch in input.chars() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let s: &str = ch.encode_utf8(&mut buf);
        let (encoded, _, had_unmappable) = encoding_rs::SHIFT_JIS.encode(s);
        if had_unmappable {
            continue;
        }
        let (decoded, _, had_errors) = encoding_rs::SHIFT_JIS.decode(&encoded);
        if !had_errors && decoded.as_ref() == s {
            out.push(ch);
        }
    }
    out
}

/// 10. `strip_ruby_braces`: replaces `{漢字/注音}` and `{漢字:注音}` -> `漢字`,
/// then strips remaining `{...}` non-greedily.
pub fn strip_ruby_braces(input: &str) -> String {
    if !input.contains('{') {
        return input.to_string();
    }
    let step1 = RUBY_PAIR_RE.replace_all(input, "$1");
    BRACE_TAG_RE.replace_all(&step1, "").into_owned()
}

/// 11. `strip_html_tags`: strips `<[^>]*>` HTML tags.
pub fn strip_html_tags(input: &str) -> String {
    if !input.contains('<') {
        return input.to_string();
    }
    HTML_TAG_RE.replace_all(input, "").into_owned()
}

/// 12. `unicode_normalize`: Unicode NFKC normalization.
pub fn unicode_normalize(input: &str) -> String {
    input.nfkc().collect()
}

/// 13. `extract_brackets_only`: when `「...」` pairs are present, extracts the bracketed dialogue
/// segment(s) including `「」`; otherwise returns the input unchanged so narration is preserved.
pub fn extract_brackets_only(input: &str) -> String {
    if !input.contains('「') || !input.contains('」') {
        return input.to_string();
    }
    let mut extracted = String::new();
    let mut depth = 0usize;
    let mut start_byte: Option<usize> = None;

    for (idx, ch) in input.char_indices() {
        if ch == '「' {
            if depth == 0 {
                start_byte = Some(idx);
            }
            depth += 1;
        } else if ch == '」' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                if let Some(start) = start_byte.take() {
                    let end = idx + ch.len_utf8();
                    extracted.push_str(&input[start..end]);
                }
            }
        }
    }

    if extracted.is_empty() {
        input.to_string()
    } else {
        extracted
    }
}

/// 14. `filter_ascii_punct`: strips ASCII punctuation `!"#$%&'()*+,-./:;<=>?@[\]^_`{|}~`.
pub fn filter_ascii_punct(input: &str) -> String {
    input.chars().filter(|ch| !ch.is_ascii_punctuation()).collect()
}

/// 15. `filter_digits`: strips ASCII `0-9`.
pub fn filter_digits(input: &str) -> String {
    input.chars().filter(|ch| !ch.is_ascii_digit()).collect()
}

/// 16. `filter_latin_letters`: strips ASCII `A-Za-z`.
pub fn filter_latin_letters(input: &str) -> String {
    input.chars().filter(|ch| !ch.is_ascii_alphabetic()).collect()
}

/// 17. `truncate_lines`: retains the first (or last, if `from_end`) `line_count` lines.
pub fn truncate_lines(input: &str, line_count: usize, from_end: bool) -> String {
    let count = line_count.clamp(MIN_TRUNCATE_LINES, MAX_TRUNCATE_LINES);
    let lines: Vec<&str> = input.split('\n').collect();
    if lines.len() <= count {
        return input.to_string();
    }
    if from_end {
        lines[lines.len() - count..].join("\n")
    } else {
        lines[..count].join("\n")
    }
}

// Bound intermediate allocations even when final output length is unlimited.
const MAX_FILTER_BYTES: usize = 4 * 1024 * 1024;

// Short bounded matches and runs of one class/literal cannot repeatedly scan
// an unbounded suffix. Keep dense replacements such as \d+ working on long lines.
fn needs_rescan_budget(pattern: &str) -> bool {
    use regex_syntax::hir::HirKind;
    let Ok(hir) = regex_syntax::parse(pattern) else { return true };
    let mut expr = &hir;
    while let HirKind::Capture(capture) = expr.kind() {
        expr = &capture.sub;
    }
    if expr.properties().maximum_len().is_some_and(|len| len <= 256) {
        return false;
    }
    !matches!(expr.kind(), HirKind::Repetition(rep)
        if matches!(rep.sub.kind(), HirKind::Class(_) | HirKind::Literal(_)))
}

/// 18. Applies enabled replacement rules in order.
/// Invalid user regexes are safely skipped with zero panics.
pub fn string_replace(input: &str, rules: &[ReplaceRule]) -> String {
    if input.is_empty() || rules.is_empty() {
        return input.to_string();
    }
    let mut current = input.to_string();
    for rule in rules {
        if !rule.enabled || rule.pattern.is_empty() {
            continue;
        }
        let rep = if rule.use_escape {
            unescape_basic(&rule.replacement)
        } else {
            rule.replacement.clone()
        };
        if rule.is_regex {
            let Ok(re) = compile_pattern(&rule.pattern) else {
                // Invalid regex: never panic, safely skip at runtime.
                continue;
            };
            let refs = rep.matches('$').count();
            let mut out = String::new();
            let mut end = 0;
            // Individual searches are linear, but greedy alternatives can rescan
            // the entire remaining suffix at every match. Bound that work too.
            let mut budget = 32 * 1024 * 1024usize + current.len().saturating_mul(16);
            let variable = current.len() > 4096 && needs_rescan_budget(&rule.pattern);
            for caps in re.captures_iter(&current) {
                if variable {
                    let cost = current.len() - end;
                    if cost > budget {
                        return String::new();
                    }
                    budget -= cost;
                }
                let m = caps.get(0).expect("capture zero is the full match");
                out.push_str(&current[end..m.start()]);
                // Each expanded group is a substring of the match. Check before
                // expand() so even thousands of copies of $0 cannot exhaust RAM.
                let bound = rep.len().saturating_add(refs.saturating_mul(m.len()));
                if out.len().saturating_add(bound) > MAX_FILTER_BYTES {
                    return String::new();
                }
                caps.expand(&rep, &mut out);
                end = m.end();
            }
            out.push_str(&current[end..]);
            current = out;
        } else {
            let pat = if rule.use_escape { unescape_basic(&rule.pattern) } else { rule.pattern.clone() };
            let growth = rep.len().saturating_sub(pat.len());
            if growth > 0 && current.len().saturating_add(
                growth.saturating_mul(current.matches(&pat).count())
            ) > MAX_FILTER_BYTES {
                return String::new();
            }
            current = current.replace(&pat, &rep);
        }
        if current.len() > MAX_FILTER_BYTES || current.is_empty() {
            return String::new();
        }
    }
    current
}

// ====================== ORDERED PIPELINE EXECUTION ======================

/// Execute a single `TextFilterRule` if enabled.
pub fn apply_filter_rule(input: &str, rule: &TextFilterRule) -> String {
    if !rule.enabled || input.is_empty() {
        return input.to_string();
    }
    match rule.kind {
        FilterKind::DedupCharRepeat => dedup_char_repeat(input, rule.repeat_count),
        FilterKind::DedupLineRepeat => dedup_line_repeat(input, rule.repeat_count),
        FilterKind::DedupSentenceRepeat => dedup_sentence_repeat(input),
        FilterKind::DedupSuffixShrink => dedup_suffix_shrink(input),
        FilterKind::DedupPrefixGrow => dedup_prefix_grow(input),
        FilterKind::FilterLineBreaks => {
            filter_line_breaks(input, rule.replace_with_space_for_non_cjk)
        }
        FilterKind::RemoveSpaces => filter_remove_spaces(input),
        FilterKind::FilterControlChars => filter_control_chars(input),
        FilterKind::FilterNonShiftJis => filter_non_shift_jis(input),
        FilterKind::StripRubyBraces => strip_ruby_braces(input),
        FilterKind::StripHtmlTags => strip_html_tags(input),
        FilterKind::UnicodeNormalize => unicode_normalize(input),
        FilterKind::ExtractBracketsOnly => extract_brackets_only(input),
        FilterKind::FilterAsciiPunct => filter_ascii_punct(input),
        FilterKind::FilterDigits => filter_digits(input),
        FilterKind::FilterLatinLetters => filter_latin_letters(input),
        FilterKind::TruncateLines => truncate_lines(input, rule.line_count, rule.from_end),
        FilterKind::StringReplace => string_replace(input, &rule.replace_rules),
    }
}

/// Execute an ordered slice of `TextFilterRule`s sequentially.
pub fn apply_filter_chain(input: &str, rules: &[TextFilterRule]) -> String {
    let mut current = input.to_string();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        if current.is_empty() {
            break;
        }
        current = apply_filter_rule(&current, rule);
        if current.len() > MAX_FILTER_BYTES {
            return String::new();
        }
    }
    current
}
