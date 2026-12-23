//! Lightweight Rust text-cleaning pipeline, per-thread debounce coalescer,
//! repeated-character / duplicate-line deduplicator, and rolling AI context history.

use super::filters::{apply_filter_chain, filter_enabled, FilterKind, TextFilterRule};
use super::stats::{is_jiten_countable_char, normalize_for_counting};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

pub const DEFAULT_FLUSH_DELAY_MS: u64 = 200;
pub const MIN_FLUSH_DELAY_MS: u64 = 0;
pub const MAX_FLUSH_DELAY_MS: u64 = 10_000;
pub const DEFAULT_MAX_HISTORY_LINES: usize = 50;

/// Retain only the newest `max_chars` Unicode scalar values from `s` (never panics on multibyte UTF-8).
pub fn truncate_tail_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let skip = total - max_chars;
    match s.char_indices().nth(skip) {
        Some((byte_idx, _)) => s[byte_idx..].to_string(),
        None => String::new(),
    }
}

/// Retain only the first `max_chars` Unicode scalar values from `s` (never panics on multibyte UTF-8).
pub fn truncate_head_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => s[..byte_idx].to_string(),
        None => s.to_string(),
    }
}

/// Safe pre-cleanup hard cap (`max(max_buffer_size, max_output_len * 8)`) to prevent OOM
/// before running cleanup/dedup when `max_output_len > 0`.
pub fn pre_cleanup_hard_cap(max_buffer_size: usize, max_output_len: usize) -> Option<usize> {
    if max_output_len == 0 {
        None
    } else {
        Some(max_buffer_size.max(max_output_len.saturating_mul(8)))
    }
}

/// Returns `true` when `max_output_len > 0` and `cleaned` exceeds `max_output_len` Unicode chars.
pub fn exceeds_max_output_len(cleaned: &str, max_output_len: usize) -> bool {
    max_output_len > 0 && cleaned.chars().count() > max_output_len
}

/// Configuration for the Rust text-cleaning pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineConfig {
    pub flush_delay_ms: u64,
    pub dedup_repeated_chars: bool,
    #[serde(default)]
    pub merge_line_breaks: bool,
    #[serde(default)]
    pub remove_spaces: bool,
    pub drop_consecutive_duplicates: bool,
    pub strip_control_chars: bool,
    pub max_history_lines: usize,
    /// Optional ordered LunaTranslator-parity filter chain. When `None`, falls back to the
    /// legacy boolean flags (`dedup_repeated_chars`, `merge_line_breaks`, `remove_spaces`).
    #[serde(default)]
    pub text_filters: Option<Vec<TextFilterRule>>,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            flush_delay_ms: DEFAULT_FLUSH_DELAY_MS,
            dedup_repeated_chars: true,
            merge_line_breaks: false,
            remove_spaces: false,
            drop_consecutive_duplicates: true,
            strip_control_chars: true,
            max_history_lines: DEFAULT_MAX_HISTORY_LINES,
            text_filters: None,
        }
    }
}

impl PipelineConfig {
    pub fn clamped_flush_delay_ms(&self) -> u64 {
        self.flush_delay_ms
            .clamp(MIN_FLUSH_DELAY_MS, MAX_FLUSH_DELAY_MS)
    }

    pub fn dedup_char_repeat_enabled(&self) -> bool {
        match &self.text_filters {
            Some(rules) => filter_enabled(rules, FilterKind::DedupCharRepeat),
            None => self.dedup_repeated_chars,
        }
    }
}

/// Unique live thread identifier emitted by LunaHost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadKey {
    pub pid: u32,
    pub addr: u64,
    pub ctx: u64,
    pub ctx2: u64,
}

impl ThreadKey {
    pub fn id_string(&self) -> String {
        format!(
            "{}:{:x}:{:x}:{:x}",
            self.pid, self.addr, self.ctx, self.ctx2
        )
    }
}

/// Persistent thread signature that survives process restarts (PID/ASLR-independent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSignature {
    pub hook_name: String,
    pub hook_code: String,
    pub ctx: u64,
    pub ctx2: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SignatureMatch {
    None = 0,
    HookCodeOnly = 1,
    Exact = 2,
}

impl ThreadSignature {
    pub fn new(hook_name: impl Into<String>, hook_code: impl Into<String>, ctx: u64, ctx2: u64) -> Self {
        Self {
            hook_name: hook_name.into(),
            hook_code: hook_code.into(),
            ctx,
            ctx2,
        }
    }

    /// Canonical string stored in `games.json` (`hook_name|hook_code|ctx_hex|ctx2_hex`).
    pub fn canonical(&self) -> String {
        format!(
            "{}|{}|{:x}|{:x}",
            self.hook_name.trim(),
            self.hook_code.trim(),
            self.ctx,
            self.ctx2
        )
    }

    /// Hook-level prefix without dynamic context (`hook_name|hook_code`).
    pub fn hook_prefix(&self) -> String {
        format!("{}|{}", self.hook_name.trim(), self.hook_code.trim())
    }

    /// During automatic restoration prefer a script hook over a rendering API.
    /// Never infer a new selection for a game with no saved dialogue stream.
    pub fn selection_rank(&self, saved: &str) -> Option<(bool, SignatureMatch)> {
        fn renderer(name: &str) -> bool {
            [
                "gdi", "glyph", "textout", "drawtext", "textextent", "charwidth",
                "charabcwidth", "font", "dwrite", "directwrite", "getcharacterplacement",
            ].iter().any(|api| name.contains(api))
        }
        let quality = self.match_saved(saved);
        let name = self.hook_name.trim().to_ascii_lowercase();
        let engine = !name.is_empty() && !renderer(&name);
        if quality == SignatureMatch::None {
            let (saved_name, _) = saved.split_once('|')?;
            let script = ["script", "scenario", "dialogue", "circus", "kirikiri", "siglus",
                "artemis", "majiro", "reallive", "bgi", "advhd", "yuris", "yu-ris"]
                .iter().any(|marker| name.contains(marker));
            if !engine || !script || !renderer(&saved_name.to_ascii_lowercase()) {
                return None;
            }
        }
        Some((engine, quality))
    }

    /// Compare this live thread against a remembered signature string.
    pub fn match_saved(&self, saved: &str) -> SignatureMatch {
        let saved = saved.trim();
        if saved.is_empty() {
            return SignatureMatch::None;
        }
        if self.canonical() == saved {
            return SignatureMatch::Exact;
        }
        let mut parts = saved.splitn(4, '|');
        let s_name = parts.next().unwrap_or("").trim();
        let s_code = parts.next().unwrap_or("").trim();
        if !s_code.is_empty() && s_code == self.hook_code.trim() {
            if s_name.is_empty() || s_name == self.hook_name.trim() {
                return SignatureMatch::HookCodeOnly;
            }
        }
        SignatureMatch::None
    }
}

// ====================== PER-THREAD DEBOUNCE / COALESCER ======================

#[derive(Debug, Clone)]
struct PendingChunkBuffer {
    text: String,
    char_count: usize,
    last_update_ms: u64,
    // Byte offset of the final frame while the entire sequence is growing.
    last_frame: Option<usize>,
    frames: usize,
}

impl PendingChunkBuffer {
    fn assemble(self) -> String {
        if let Some(start) = self.last_frame {
            if self.frames >= 3 {
                return self.text[start..].to_owned();
            }
            // Two pieces can also be a split outline pass ("こん" +
            // "こんにちにちはは"). Keep that evidence for the post-flush filter.
            if self.frames == 2 && self.text[..start].chars().nth(1).is_some() {
                let chars = self.text.chars().collect::<Vec<_>>();
                if paired_chunks(&chars).is_none() {
                    return self.text[start..].to_owned();
                }
            }
        }
        self.text
    }
}

/// Coalesces character-by-character or chunked text emissions per hook thread
/// until `flush_delay_ms` milliseconds have elapsed since the last chunk, or
/// until `max_buffer_size` Unicode chars are reached for that thread.
#[derive(Debug, Default)]
pub struct ThreadCoalescer {
    buffers: HashMap<ThreadKey, PendingChunkBuffer>,
}

impl ThreadCoalescer {
    pub fn new() -> Self {
        Self {
            buffers: HashMap::new(),
        }
    }

    /// Append a raw chunk for `key` at logical timestamp `now_ms`.
    pub fn push_chunk(&mut self, key: ThreadKey, chunk: &str, now_ms: u64) {
        if chunk.is_empty() {
            return;
        }
        let chunk_chars = chunk.chars().count();
        self.buffers
            .entry(key)
            .and_modify(|entry| {
                entry.last_frame = entry.last_frame.and_then(|start| {
                    let last = &entry.text[start..];
                    (chunk.len() > last.len() && chunk.starts_with(last))
                        .then_some(entry.text.len())
                });
                entry.frames += 1;
                entry.text.push_str(chunk);
                entry.char_count = entry.char_count.saturating_add(chunk_chars);
                entry.last_update_ms = now_ms;
            })
            .or_insert_with(|| PendingChunkBuffer {
                text: chunk.to_string(),
                char_count: chunk_chars,
                last_update_ms: now_ms,
                last_frame: Some(0),
                frames: 1,
            });
    }

    /// Append a raw chunk into `key`'s isolated buffer and immediately force-flush
    /// that thread's buffer if its accumulated Unicode scalar `char` count reaches
    /// `max_buffer_size` (clamped `64..=100_000`), preventing constantly-refreshing
    /// threads from stalling forever.
    pub fn push_chunk_with_limit(
        &mut self,
        key: ThreadKey,
        chunk: &str,
        now_ms: u64,
        max_buffer_size: usize,
    ) -> Option<String> {
        if chunk.is_empty() {
            return None;
        }
        let limit = max_buffer_size.clamp(64, 100_000);
        self.push_chunk(key, chunk, now_ms);
        let hit_limit = self
            .buffers
            .get(&key)
            .is_some_and(|entry| entry.char_count >= limit);
        if hit_limit {
            self.buffers.remove(&key).map(|buf| {
                let assembled = buf.assemble();
                // Keep exact assembled text if it came from a single growing frame,
                // or safely cap at UTF-8 char boundary only if a single oversized
                // non-growing buffer needs safe truncation.
                assembled
            })
        } else {
            None
        }
    }

    /// Collect and remove all thread buffers whose debounce delay has elapsed,
    /// ordered deterministically by `(last_update_ms, pid, addr, ctx, ctx2)`.
    pub fn collect_due(&mut self, now_ms: u64, flush_delay_ms: u64) -> Vec<(ThreadKey, String)> {
        let delay = flush_delay_ms.clamp(MIN_FLUSH_DELAY_MS, MAX_FLUSH_DELAY_MS);
        let mut due_keys: Vec<(u64, ThreadKey)> = self
            .buffers
            .iter()
            .filter(|(_, buf)| now_ms.saturating_sub(buf.last_update_ms) >= delay)
            .map(|(k, buf)| (buf.last_update_ms, *k))
            .collect();
        due_keys.sort_by_key(|(ts, k)| (*ts, k.pid, k.addr, k.ctx, k.ctx2));
        let mut out = Vec::with_capacity(due_keys.len());
        for (_, k) in due_keys {
            if let Some(buf) = self.buffers.remove(&k) {
                out.push((k, buf.assemble()));
            }
        }
        out
    }

    /// Immediately flush and return all buffered chunks.
    pub fn flush_all(&mut self) -> Vec<(ThreadKey, String)> {
        self.buffers
            .drain()
            .map(|(k, buf)| (k, buf.assemble()))
            .collect()
    }

    pub fn remove_thread(&mut self, key: &ThreadKey) {
        self.buffers.remove(key);
    }

    pub(super) fn take_thread(&mut self, key: &ThreadKey) -> Option<String> {
        self.buffers.remove(key).map(PendingChunkBuffer::assemble)
    }

    pub fn clear(&mut self) {
        self.buffers.clear();
    }

    pub fn pending_count(&self) -> usize {
        self.buffers.len()
    }
}

// ====================== TEXT CLEANING & DEDUPLICATION ======================

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Stop as soon as the signature has enough distinct letters or digits.
fn has_distinct_content<const N: usize>(chars: impl Iterator<Item = char>) -> bool {
    let mut seen = ['\0'; N];
    let mut count = 0;
    for ch in chars {
        if is_jiten_countable_char(ch) && !seen[..count].contains(&ch) {
            seen[count] = ch;
            count += 1;
            if count == N {
                return true;
            }
        }
    }
    false
}

/// Only infer a multiplier when every content run supports it. Taking the GCD
/// preserves natural doubles inside the multiplied text, including for k > 4.
fn uniform_repeat(chars: &[char]) -> Option<String> {
    let mut runs = Vec::new();
    let mut factor = 0;
    let mut start = 0;
    while start < chars.len() {
        let ch = chars[start];
        let mut end = start + 1;
        while end < chars.len() && chars[end] == ch {
            end += 1;
        }
        let len = end - start;
        runs.push((ch, len));
        if is_jiten_countable_char(ch) {
            factor = gcd(factor, len);
            if factor == 1 {
                return None;
            }
        }
        start = end;
    }
    if factor < 2 {
        return None;
    }
    let mut out = String::new();
    for (ch, len) in runs {
        // Keep unmultiplied punctuation and the conventional paired ellipsis.
        let copies = if len % factor == 0 && !(ch == '…' && len == 2) {
            len / factor
        } else {
            len
        };
        out.extend(std::iter::repeat_n(ch, copies));
    }
    Some(out)
}

// Z[i] is the length of the longest prefix starting at i. Compute once in
// linear time, even for large, highly repetitive font-hook buffers.
fn prefix_lengths(chars: &[char]) -> Vec<usize> {
    let mut z = vec![0; chars.len()];
    let (mut left, mut right) = (0, 0);
    for i in 1..chars.len() {
        if i < right {
            z[i] = z[i - left].min(right - i);
        }
        while i + z[i] < chars.len() && chars[z[i]] == chars[i + z[i]] {
            z[i] += 1;
        }
        if i + z[i] > right {
            left = i;
            right = i + z[i];
        }
    }
    z
}

/// Require at least three strictly increasing snapshots, allowing skipped frames.
fn growing_prefix(chars: &[char], z: &[usize]) -> Option<String> {
    let n = chars.len();
    // Each snapshot is a prefix of the *next* one. Comparing every
    // snapshot to the beginning of the assembled burst fails after frame 1.
    let mut pos = (1..=n / 3).find(|&w| z[w] >= w)?;
    let mut previous = pos;
    let mut snapshots = 2;
    // Bound comparisons on pathological buffers with many identical prefixes.
    let mut budget = n.saturating_mul(8);
    loop {
        let mut next = None;
        for width in previous + 1..=(n - pos - 1) / 2 {
            if chars[pos] != chars[pos + width] {
                continue;
            }
            budget = budget.checked_sub(width)?;
            if chars[pos..pos + width] == chars[pos + width..pos + 2 * width] {
                next = Some(width);
                break;
            }
        }
        let Some(width) = next else {
            return (snapshots >= 3).then(|| chars[pos..].iter().collect());
        };
        pos += width;
        previous = width;
        snapshots += 1;
    }
}

/// Outline passes can redraw a succession of different-sized chunks. Require
/// a complete tiling by adjacent pairs, never delete an isolated local double.
fn paired_chunks(chars: &[char]) -> Option<String> {
    let n = chars.len();
    if n % 2 != 0 {
        return None;
    }
    // Limit the search per reachable boundary. Whole phrases have no such cap.
    let mut widths = vec![0; n + 1];
    for end in (2..=n).step_by(2) {
        for w in 1..=64.min(end / 2) {
            let start = end - 2 * w;
            if (start == 0 || widths[start] != 0)
                && chars[start..start + w] == chars[start + w..end]
            {
                widths[end] = w;
                break;
            }
        }
    }
    let mut out = Vec::with_capacity(n / 2);
    let mut end = n;
    let mut multi = false;
    while end > 0 {
        let w = widths[end];
        if w == 0 {
            return None;
        }
        multi |= w > 1;
        out.extend(chars[end - w..end].iter().rev().copied());
        end -= 2 * w;
    }
    multi.then(|| out.into_iter().rev().collect())
}

struct CharRun {
    ch: char,
    start: usize,
    len: usize,
}

/// A redraw can start or stop anywhere in a burst. Require independent
/// evidence from text, so punctuation and repeated interjections don't vote.
fn span_multiplier(span: &[CharRun], whole: bool) -> Option<usize> {
    // Short whole utterances like いいこと have just three runs.
    let short = whole && span.len() == 3;
    let chars = span.iter().map(|r| r.ch);
    let enough = if short {
        has_distinct_content::<3>(chars)
    } else {
        span.len() >= 4 && has_distinct_content::<4>(chars)
    };
    if !enough {
        return None;
    }
    let mut factor = 0;
    let mut pairs = 0usize;
    let mut triples = 0usize;
    let mut content = 0usize;
    for run in span.iter().filter(|r| is_jiten_countable_char(r.ch)) {
        content += 1;
        factor = gcd(factor, run.len);
        pairs += usize::from(run.len == 2);
        triples += usize::from(run.len == 3);
    }
    if factor >= 2 {
        Some(factor)
    } else if short {
        // Only accept jitter here alongside a genuine doubled character.
        (pairs == 1 && triples == 1 && span.iter().any(|r| r.len == 4)).then_some(2)
    } else if pairs >= 2 && pairs > triples && (pairs + triples) * 2 >= content {
        Some(2)
    } else if triples * 2 > content {
        Some(3)
    } else {
        None
    }
}

/// Ignore separators for detection, but keep them in the original order for
/// cleanup_whitespace. A blank line ends a burst even if merging is enabled.
fn collapse_spans(input: &str) -> Option<String> {
    let mut runs: Vec<CharRun> = Vec::new();
    for (start, ch) in input.char_indices().filter(|(_, ch)| !ch.is_whitespace()) {
        match runs.last_mut() {
            Some(last) if last.ch == ch => last.len += 1,
            _ => runs.push(CharRun { ch, start, len: 1 }),
        }
    }
    let mut out = String::new();
    let mut cursor = 0;
    for span in runs.split(|r| r.len == 1) {
        let Some(k) = span_multiplier(span, span.len() == runs.len()) else {
            continue;
        };
        for run in span {
            // In a 2x burst, 3 is jitter, but 4 and 6 represent
            // genuine doubles and triples.
            let copies = match run.len {
                3 if k == 2 => 1,
                n if n % k == 0 => n / k,
                _ => continue,
            };
            out.push_str(&input[cursor..run.start]);
            cursor = run.start;
            let mut seen = 0;
            for ch in input[run.start..].chars() {
                if !ch.is_whitespace() {
                    seen += 1;
                }
                if ch.is_whitespace() || seen <= copies {
                    out.push(ch);
                }
                cursor += ch.len_utf8();
                if seen == run.len {
                    break;
                }
            }
        }
    }
    if cursor == 0 {
        return None;
    }
    out.push_str(&input[cursor..]);
    Some(out)
}

pub fn collapse_repeated_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (i, block) in input.split("\n\n").enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        let collapsed = collapse_spans(block);
        let lines = collapsed.as_deref().unwrap_or(block).split('\n');
        for (j, (raw, line)) in block.split('\n').zip(lines).enumerate() {
            if j > 0 {
                out.push('\n');
            }
            // Never feed a repaired line back into another redraw heuristic.
            if raw == line {
                out.push_str(&collapse_repeated_chars_line(raw));
            } else {
                out.push_str(line);
            }
        }
    }
    out
}

fn collapse_repeated_chars_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    // Whole-line and phrase redraws must not swallow repeated interjections
    // like いい、いい、いい, even when every run has a common divisor.
    if chars.len() < 6 || !has_distinct_content::<3>(chars.iter().copied()) {
        return line.to_owned();
    }
    if let Some(out) = uniform_repeat(&chars) {
        return out;
    }
    // Ignore a single surrounding pair when matching quoted redraws.
    let quoted = !chars[1..chars.len() - 1].contains(&chars[0]) && matches!((chars[0], chars[chars.len() - 1]),
        ('「', '」') | ('『', '』') | ('“', '”') | ('【', '】') | ('(', ')') | ('（', '）'));
    let inner = if quoted { &chars[1..chars.len() - 1] } else { &chars };
    let n = inner.len();
    if inner.iter().filter(|&&c| is_jiten_countable_char(c)).take(6).count() < 6 {
        return line.to_owned();
    }
    let z = prefix_lengths(inner);
    // Avoid turning a doubled syllable / sound effect into one character.
    let period = (1..=n / 2).find(|&w| n % w == 0 && z[w] == n - w);
    let result = match period {
        Some(w) if w >= 3 => Some(inner[..w].iter().collect()),
        Some(_) => None,
        None => growing_prefix(inner, &z).or_else(|| paired_chunks(inner)),
    };
    match result {
        Some(text) if quoted => format!("{}{}{}", chars[0], text, chars[chars.len() - 1]),
        Some(text) => text,
        None => line.to_owned(),
    }
}

/// Collapse only enabled separators. A run separates words only if both
/// immediate neighbors are ASCII alphanumerics. Disabled separators pass through.
pub fn cleanup_whitespace(text: &str, merge_line_breaks: bool, remove_spaces: bool) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len());
    let mut pending = false;
    let mut after_word = false;
    for ch in text.chars() {
        if (merge_line_breaks && matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}'))
            || (remove_spaces && matches!(ch, ' ' | '\t' | '\u{3000}' | '\u{00a0}'))
        {
            pending = true;
            continue;
        }
        let word = ch.is_ascii_alphanumeric();
        if pending && after_word && word {
            out.push(' ');
        }
        out.push(ch);
        after_word = word;
        pending = false;
    }
    out
}

/// Strip stray control characters, normalize newlines, collapse excess blank lines,
/// and apply either the ordered LunaTranslator-parity filter chain (`text_filters`) or
/// legacy repeated-character / whitespace cleanup.
pub fn clean_text_line(raw: &str, cfg: &PipelineConfig) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");

    if let Some(ref rules) = cfg.text_filters {
        // Strip zero-width invisible characters up front; ASCII control characters (`0x00..=0x1F`,
        // `0x7F`) are governed cleanly by the ordered `filter_control_chars` rule.
        let base: String = normalized
            .chars()
            .filter(|&ch| !matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}'))
            .collect();

        // Trim trailing horizontal spaces per line and collapse >2 consecutive newlines,
        // preserving ASCII control chars until the ordered chain decides what to strip.
        let mut cleaned_lines: Vec<String> = Vec::new();
        let mut prev_empty = false;
        for part in base.split('\n') {
            let trimmed = part.trim_end_matches([' ', '\u{3000}', '\u{00A0}']);
            if trimmed.trim_matches([' ', '\t', '\u{3000}', '\u{00A0}']).is_empty() {
                if !cleaned_lines.is_empty() && !prev_empty {
                    cleaned_lines.push(String::new());
                    prev_empty = true;
                }
            } else {
                cleaned_lines.push(trimmed.to_string());
                prev_empty = false;
            }
        }
        while cleaned_lines.last().is_some_and(|l| l.is_empty()) {
            cleaned_lines.pop();
        }
        let joined = cleaned_lines
            .join("\n")
            .trim_matches([' ', '\u{3000}', '\u{00A0}', '\n'])
            .to_string();
        if joined.is_empty() {
            return String::new();
        }
        let filtered = apply_filter_chain(&joined, rules);
        if filtered.trim().is_empty() {
            return String::new();
        }
        return filtered;
    }

    let stripped: String = if cfg.strip_control_chars {
        normalized
            .chars()
            .filter(|&ch| {
                if ch == '\n' || ch == '\t' {
                    true
                } else if ch.is_control() || matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}') {
                    false
                } else {
                    true
                }
            })
            .collect()
    } else {
        normalized
    };

    // Trim each line's trailing spaces and drop excess consecutive empty lines.
    let mut cleaned_lines: Vec<String> = Vec::new();
    let mut prev_empty = false;
    for part in stripped.split('\n') {
        let trimmed = part.trim_end().trim_start_matches('\t');
        if trimmed.trim().is_empty() {
            if !cleaned_lines.is_empty() && !prev_empty {
                cleaned_lines.push(String::new());
                prev_empty = true;
            }
        } else {
            cleaned_lines.push(trimmed.to_string());
            prev_empty = false;
        }
    }
    while cleaned_lines.last().is_some_and(|l| l.is_empty()) {
        cleaned_lines.pop();
    }
    let joined = cleaned_lines.join("\n").trim().to_string();
    if joined.is_empty() {
        return String::new();
    }
    let text = if cfg.dedup_repeated_chars {
        collapse_repeated_chars(&joined)
    } else {
        joined
    };
    if cfg.merge_line_breaks || cfg.remove_spaces {
        cleanup_whitespace(&text, cfg.merge_line_breaks, cfg.remove_spaces)
    } else {
        text
    }
}

const SESSION_LINES: usize = 400;
const LOG_MIN_CHARS: usize = 20;
const LOG_MIN_LINE_CHARS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineAction {
    Append,
    Replace,
    Duplicate,
    Replay { matched: usize, coverage_pct: usize },
}

/// Session-only replay memory. Never seeded from cross-session clipboard history.
#[derive(Debug, Default)]
pub struct LineDeduplicator {
    last_emitted: Option<String>,
    // Keep the persisted prefix intact when reformatting a live preview.
    reformatted: Option<String>,
    // Short replies age older entries out of the 400-line window too.
    recent: VecDeque<(String, usize)>,
    last_line_count: usize,
}

impl LineDeduplicator {
    pub fn new() -> Self {
        Self::default()
    }

    fn replay(&self, text: &str) -> Option<LineAction> {
        let len = text.chars().count();
        if len < LOG_MIN_CHARS {
            return None;
        }
        // A name or interjection is common inside unrelated prose. A single
        // long match can also just be the prefix of a growing live line.
        let mut candidates: Vec<_> = self.recent.iter()
            .filter(|(line, width)| *width >= LOG_MIN_LINE_CHARS && text.contains(line))
            .collect();
        if candidates.len() < 2 {
            return None;
        }
        // Prefer complete longer lines over nested fragments. Consume each
        // distinct line once, splitting only at UTF-8 boundaries. Byte slices
        // locate matches, but coverage uses countable Unicode characters.
        candidates.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        candidates.dedup();
        let mut remaining = vec![text];
        let (mut matched, mut covered) = (0, 0);
        for (line, width) in candidates {
            if let Some((index, (left, right))) = remaining.iter().enumerate()
                .find_map(|(i, part)| part.split_once(line).map(|halves| (i, halves)))
            {
                remaining[index] = left;
                remaining.push(right);
                matched += 1;
                covered += width;
            }
        }
        (matched >= 2 && covered * 5 >= len * 3).then_some(LineAction::Replay {
            matched,
            coverage_pct: covered * 100 / len,
        })
    }

    /// Decide before touching previews, burst counters, clipboard, history or stats.
    pub fn classify(&self, cleaned: &str, cfg: &PipelineConfig) -> LineAction {
        if cleaned.is_empty() {
            return LineAction::Duplicate;
        }
        let previous = self.last_emitted.as_deref();
        let extending = cfg.dedup_char_repeat_enabled() && previous.is_some_and(|last| {
            cleaned.len() > last.len() && cleaned.starts_with(last)
        });
        let normalized = normalize_for_counting(cleaned);
        if let Some(replay) = self.replay(&normalized) {
            return replay;
        }
        // Preserve repeated one- and two-character replies (嗯, うん, はい).
        if cfg.drop_consecutive_duplicates
            && (previous == Some(cleaned) || self.reformatted.as_deref() == Some(cleaned))
            && !matches!(normalized.chars().count(), 1..=2)
        {
            return LineAction::Duplicate;
        }
        if extending { LineAction::Replace } else { LineAction::Append }
    }

    pub fn remember(&mut self, cleaned: &str, replace: bool) {
        if replace {
            self.recent.truncate(self.recent.len().saturating_sub(self.last_line_count));
        }
        self.last_line_count = 0;
        for line in cleaned.lines().map(normalize_for_counting).filter(|s| !s.is_empty()) {
            if self.recent.len() == SESSION_LINES {
                self.recent.pop_front();
            }
            let width = line.chars().count();
            self.recent.push_back((line, width));
            self.last_line_count += 1;
        }
        self.reformatted = None;
        self.last_emitted = Some(cleaned.to_string());
    }

    pub fn process(&mut self, raw: &str, cfg: &PipelineConfig) -> Option<String> {
        let cleaned = clean_text_line(raw, cfg);
        let action = self.classify(&cleaned, cfg);
        if matches!(action, LineAction::Duplicate | LineAction::Replay { .. }) {
            return None;
        }
        self.remember(&cleaned, action == LineAction::Replace);
        Some(cleaned)
    }

    pub(super) fn reformat_preview(&mut self, text: String) {
        if self.last_emitted.is_some() {
            self.reformatted = Some(text);
        }
    }

    /// Switching hooks ends prefix continuity but keeps this session's LOG guard.
    pub fn reset_stream(&mut self) {
        self.reformatted = None;
        self.last_emitted = None;
        self.last_line_count = 0;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

// ====================== ROLLING 50-LINE SESSION HISTORY ======================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u64,
    pub timestamp_ms: i64,
    pub thread_sig: String,
    pub text: String,
}

/// In-memory rolling session history (default 50 lines) with multi-line AI context helpers.
#[derive(Debug)]
pub struct HistoryBuffer {
    max_lines: usize,
    next_id: u64,
    entries: VecDeque<HistoryEntry>,
}

impl HistoryBuffer {
    pub fn new(max_lines: usize) -> Self {
        let cap = max_lines.max(1);
        Self {
            max_lines: cap,
            next_id: 1,
            entries: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(&mut self, text: String, thread_sig: String, timestamp_ms: i64) -> HistoryEntry {
        let entry = HistoryEntry {
            id: self.next_id,
            timestamp_ms,
            thread_sig,
            text,
        };
        self.next_id += 1;
        if self.entries.len() >= self.max_lines {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());
        entry
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> Vec<HistoryEntry> {
        self.entries.iter().cloned().collect()
    }

    pub fn get_by_id(&self, id: u64) -> Option<&HistoryEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Join the most recent `count` lines in chronological order (oldest -> newest)
    /// separated by `\n`, ready for pasting dialogue context into an AI assistant.
    pub fn format_last_n(&self, count: usize) -> String {
        if count == 0 || self.entries.is_empty() {
            return String::new();
        }
        let len = self.entries.len();
        let start = len.saturating_sub(count);
        self.entries
            .iter()
            .skip(start)
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
