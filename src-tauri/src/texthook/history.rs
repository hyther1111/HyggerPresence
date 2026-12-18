//! Unlimited persistent per-game dialogue history backed by `.jsonl` files
//! under `%APPDATA%\HyggerPresence\hook_history\<safe_game_id>.jsonl`.
//!
//! Architecture:
//! - O(1) appends and strict prefix extensions at the file tail so write latency stays
//!   constant regardless of file size (10 lines or 100,000+ lines).
//! - Reverse-seek fixed-chunk tail reader (`64 KiB` chunks) that reads the latest `limit`
//!   lines or older pages via `before_byte_offset` without scanning from byte 0.
//! - Each line's exact byte offset in the `.jsonl` file serves as its stable, monotonic `id`.
//! - Built-in burst guard (>20 lines/sec on a mis-selected UI thread) throttles disk writes
//!   and surfaces a subtle UI warning.

use crate::core::APP_DIR;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const DEFAULT_HISTORY_PAGE_LIMIT: usize = 150;
pub const OLDER_HISTORY_PAGE_LIMIT: usize = 100;
const REVERSE_READ_CHUNK_BYTES: usize = 64 * 1024;

pub const BURST_WINDOW_MS: u64 = 1000;
pub const BURST_MAX_LINES_PER_SEC: usize = 20;
pub const BURST_COOLDOWN_MS: u64 = 3000;

/// On-disk JSON-line schema: `{"ts": <unix_ms>, "session": <session_id>, "text": "..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonlRecord {
    pub ts: i64,
    pub session: String,
    pub text: String,
}

/// Paginated dialogue entry returned to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedHistoryEntry {
    /// Exact byte offset of this line's start in the `.jsonl` file.
    pub id: u64,
    pub ts: i64,
    pub session: String,
    pub text: String,
}

/// Paginated response for `texthook_history_page_cmd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    pub game_key: String,
    pub entries: Vec<PersistedHistoryEntry>,
    pub file_size_bytes: u64,
    pub total_lines: usize,
    pub total_lines_exact: bool,
    pub has_more: bool,
    pub next_before_offset: u64,
}

/// Incremental live-append event emitted to the frontend (`texthook://history-append`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryAppendEvent {
    pub replaces_tail: bool,
    pub game_key: String,
    pub entry: PersistedHistoryEntry,
    pub file_size_bytes: u64,
}

/// Default persistent history directory (`%APPDATA%\HyggerPresence\hook_history`).
pub fn default_history_dir() -> PathBuf {
    APP_DIR.join("hook_history")
}

/// Generate a new unique session ID on each game attach / re-launch.
pub fn new_session_id() -> String {
    let now = Utc::now();
    format!("s-{}", now.timestamp_millis())
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Convert an arbitrary `game_key` (VNDB ID like `v12345`, exe path, or title) into a
/// collision-resistant, Windows-safe filename stem without extension.
pub fn safe_game_id(game_key: &str) -> String {
    let trimmed = game_key.trim();
    if trimmed.is_empty() {
        return "unknown_game".to_string();
    }

    // Fast path for clean identifiers like VNDB IDs (`v12345`) or simple slugs.
    let is_clean_simple = trimmed.len() <= 48
        && !is_windows_reserved_name(trimmed)
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if is_clean_simple {
        return trimmed.to_string();
    }

    // Otherwise extract a readable sanitized prefix (preferring filename stem for paths)
    // plus a deterministic 12-hex-char MD5 suffix so distinct paths never collide.
    let stem_hint = Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(trimmed);

    let mut prefix = String::with_capacity(36);
    for ch in stem_hint.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            prefix.push(ch);
        } else if !prefix.ends_with('_') && !prefix.is_empty() {
            prefix.push('_');
        }
        if prefix.len() >= 32 {
            break;
        }
    }
    let prefix = prefix.trim_matches('_');
    let digest = format!("{:x}", md5::compute(trimmed.to_lowercase().as_bytes()));
    let short_hash = &digest[..12];

    if prefix.is_empty() || is_windows_reserved_name(prefix) {
        format!("game_{short_hash}")
    } else {
        format!("{prefix}_{short_hash}")
    }
}

/// Resolve the `.jsonl` file path for `game_key` inside `history_dir`.
pub fn history_file_in(history_dir: &Path, game_key: &str) -> PathBuf {
    history_dir.join(format!("{}.jsonl", safe_game_id(game_key)))
}

/// Append a single finalized dialogue line to `path` using O(1) append-only I/O.
/// Returns the persisted entry (with its exact starting byte offset as `id`) and the new file size.
pub fn append_history_line(
    path: &Path,
    ts: i64,
    session: &str,
    text: &str,
) -> Result<(PersistedHistoryEntry, u64), String> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating history directory: {e}"))?;
        }
    }

    let record = JsonlRecord {
        ts,
        session: session.to_string(),
        text: text.to_string(),
    };
    let mut line = serde_json::to_string(&record)
        .map_err(|e| format!("Failed serializing history record: {e}"))?;
    line.push('\n');
    let bytes = line.as_bytes();

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("Failed opening history file {}: {e}", path.display()))?;

    let start_offset = file
        .metadata()
        .map(|m| m.len())
        .unwrap_or(0);

    file.write_all(bytes)
        .map_err(|e| format!("Failed appending history line: {e}"))?;

    let new_size = start_offset.saturating_add(bytes.len() as u64);
    let entry = PersistedHistoryEntry {
        id: start_offset,
        ts,
        session: record.session,
        text: record.text,
    };
    Ok((entry, new_size))
}

/// Preserve the timestamp and byte-offset ID. Only rewrite the JSON closing
/// bytes of our own verified last record, never truncate unrelated history.
pub fn extend_history_line(
    path: &Path,
    previous: &PersistedHistoryEntry,
    text: &str,
) -> Result<(PersistedHistoryEntry, u64), String> {
    let suffix = text.strip_prefix(&previous.text).filter(|s| !s.is_empty())
        .ok_or("Expected a strict history prefix")?;
    let record = JsonlRecord {
        ts: previous.ts,
        session: previous.session.clone(),
        text: previous.text.clone(),
    };
    let mut expected = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    expected.push(b'\n');
    let mut file = OpenOptions::new().read(true).write(true).open(path)
        .map_err(|e| e.to_string())?;
    let old_size = previous.id + expected.len() as u64;
    if file.metadata().map_err(|e| e.to_string())?.len() != old_size {
        return Err("History tail size changed".into());
    }
    let mut actual = vec![0; expected.len()];
    file.seek(SeekFrom::Start(previous.id)).and_then(|_| file.read_exact(&mut actual))
        .map_err(|e| e.to_string())?;
    if actual != expected {
        return Err("History tail changed".into());
    }
    let mut extension = serde_json::to_vec(suffix).map_err(|e| e.to_string())?;
    extension.extend_from_slice(b"}\n");
    let closing = b"\"}\n";
    let pos = old_size - closing.len() as u64;
    file.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(&extension[1..]) {
        let _ = file.seek(SeekFrom::Start(pos))
            .and_then(|_| file.write_all(closing))
            .and_then(|_| file.set_len(old_size));
        return Err(e.to_string());
    }
    let entry = PersistedHistoryEntry { text: text.to_owned(), ..previous.clone() };
    Ok((entry, pos + extension.len() as u64 - 1))
}

/// Read up to `limit` dialogue entries ending before `before_byte_offset` (or EOF when `None`)
/// by seeking backwards in fixed 64 KiB chunks. Never scans from byte 0 on large files.
/// Returns entries in chronological order (oldest -> newest).
pub fn read_history_page_from_file(
    path: &Path,
    game_key: &str,
    before_byte_offset: Option<u64>,
    limit: usize,
) -> Result<HistoryPage, String> {
    if !path.exists() {
        return Ok(HistoryPage {
            game_key: game_key.to_string(),
            entries: Vec::new(),
            file_size_bytes: 0,
            total_lines: 0,
            total_lines_exact: true,
            has_more: false,
            next_before_offset: 0,
        });
    }

    let mut file =
        File::open(path).map_err(|e| format!("Failed opening history file {}: {e}", path.display()))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("Failed reading history metadata: {e}"))?
        .len();

    let end = before_byte_offset.unwrap_or(file_size).min(file_size);
    if end == 0 || limit == 0 {
        return Ok(HistoryPage {
            game_key: game_key.to_string(),
            entries: Vec::new(),
            file_size_bytes: file_size,
            total_lines: 0,
            total_lines_exact: file_size == 0,
            has_more: false,
            next_before_offset: 0,
        });
    }

    let mut cursor = end;
    let mut buf = vec![0u8; REVERSE_READ_CHUNK_BYTES];
    let mut carry: Vec<u8> = Vec::new();
    let mut collected_rev: Vec<(u64, Vec<u8>)> = Vec::with_capacity(limit.min(256));

    'outer: while cursor > 0 && collected_rev.len() < limit {
        let chunk_len = cursor.min(REVERSE_READ_CHUNK_BYTES as u64) as usize;
        let chunk_start = cursor - chunk_len as u64;
        file.seek(SeekFrom::Start(chunk_start))
            .map_err(|e| format!("Seek failed on history file: {e}"))?;
        file.read_exact(&mut buf[..chunk_len])
            .map_err(|e| format!("Read failed on history file: {e}"))?;

        let mut line_end = chunk_len;
        let mut i = chunk_len;
        while i > 0 {
            i -= 1;
            if buf[i] == b'\n' {
                let seg_start = i + 1;
                let mut line_bytes =
                    Vec::with_capacity((line_end - seg_start) + carry.len());
                line_bytes.extend_from_slice(&buf[seg_start..line_end]);
                if !carry.is_empty() {
                    line_bytes.extend_from_slice(&carry);
                    carry.clear();
                }
                if line_bytes.last() == Some(&b'\r') {
                    line_bytes.pop();
                }
                if !line_bytes.is_empty() {
                    let line_offset = chunk_start + seg_start as u64;
                    collected_rev.push((line_offset, line_bytes));
                    if collected_rev.len() >= limit {
                        break 'outer;
                    }
                }
                line_end = i;
            }
        }

        // Preserve any partial line at the beginning of this chunk to prepend to carry.
        if line_end > 0 {
            let mut next_carry = Vec::with_capacity(line_end + carry.len());
            next_carry.extend_from_slice(&buf[..line_end]);
            if !carry.is_empty() {
                next_carry.extend_from_slice(&carry);
            }
            carry = next_carry;
        }

        cursor = chunk_start;

        // If we reached the start of the file, emit the very first line in `carry`.
        if cursor == 0 && !carry.is_empty() && collected_rev.len() < limit {
            if carry.last() == Some(&b'\r') {
                carry.pop();
            }
            if !carry.is_empty() {
                let first_line = std::mem::take(&mut carry);
                collected_rev.push((0, first_line));
            }
        }
    }

    // Reverse into chronological order (oldest -> newest).
    collected_rev.reverse();

    let earliest_offset = collected_rev.first().map(|(off, _)| *off).unwrap_or(0);
    let mut entries = Vec::with_capacity(collected_rev.len());
    for (offset, raw) in collected_rev {
        if let Ok(rec) = serde_json::from_slice::<JsonlRecord>(&raw) {
            entries.push(PersistedHistoryEntry {
                id: offset,
                ts: rec.ts,
                session: rec.session,
                text: rec.text,
            });
        }
    }

    let has_more = earliest_offset > 0;
    let (total_lines, total_lines_exact) = if !has_more && end == file_size {
        (entries.len(), true)
    } else if entries.is_empty() {
        (0, false)
    } else {
        let covered_bytes = end.saturating_sub(earliest_offset).max(1);
        let avg_bytes_per_line = (covered_bytes as f64) / (entries.len() as f64);
        let approx = ((file_size as f64) / avg_bytes_per_line.max(1.0)).round() as usize;
        (approx.max(entries.len()), false)
    };

    Ok(HistoryPage {
        game_key: game_key.to_string(),
        entries,
        file_size_bytes: file_size,
        total_lines,
        total_lines_exact,
        has_more,
        next_before_offset: earliest_offset,
    })
}

/// Fast O(1)-chunk helper to fetch the last `count` dialogue lines from disk in chronological
/// order (oldest -> newest) joined by `\n`, spanning across session boundaries seamlessly.
pub fn format_last_n_from_file(path: &Path, count: usize) -> Result<(String, usize), String> {
    if count == 0 {
        return Ok((String::new(), 0));
    }
    let page = read_history_page_from_file(path, "", None, count)?;
    let actual = page.entries.len();
    let joined = page
        .entries
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((joined, actual))
}

/// Delete a game's `.jsonl` history file cleanly.
pub fn clear_history_file(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_file(path)
            .map_err(|e| format!("Failed clearing history file {}: {e}", path.display()))?;
    }
    Ok(())
}

fn format_session_header(ts_ms: i64, session: &str) -> String {
    if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ts_ms) {
        let local: DateTime<Local> = dt.with_timezone(&Local);
        format!("=== Session {} ({}) ===", local.format("%Y-%m-%d %H:%M:%S"), session)
    } else {
        format!("=== Session ({session}) ===")
    }
}

fn format_entry_time(ts_ms: i64) -> String {
    if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ts_ms) {
        let local: DateTime<Local> = dt.with_timezone(&Local);
        local.format("%H:%M:%S").to_string()
    } else {
        "00:00:00".to_string()
    }
}

/// Export a game's full `.jsonl` dialogue history as readable, session-grouped UTF-8 plain text.
pub fn export_history_to_txt(path: &Path, game_title: &str) -> Result<String, String> {
    if !path.exists() {
        return Err("No saved dialogue history to export".to_string());
    }
    let file =
        File::open(path).map_err(|e| format!("Failed opening history file for export: {e}"))?;
    let reader = BufReader::new(file);

    let mut out = String::new();
    let title = game_title.trim();
    if !title.is_empty() {
        out.push_str(&format!("# {title}\n"));
    }

    let mut current_session: Option<String> = None;
    let mut count = 0usize;

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<JsonlRecord>(trimmed) else {
            continue;
        };
        if current_session.as_deref() != Some(rec.session.as_str()) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format_session_header(rec.ts, &rec.session));
            out.push('\n');
            current_session = Some(rec.session);
        }
        let time_str = format_entry_time(rec.ts);
        out.push_str(&format!("[{time_str}] {}\n", rec.text));
        count += 1;
    }

    if count == 0 {
        return Err("No saved dialogue history to export".to_string());
    }
    Ok(out)
}

/// Lightweight high-frequency burst guard for the selected thread.
/// If a mis-selected UI/timer thread emits >20 lines/sec continuously, disk writes are
/// throttled and a subtle warning is surfaced in the UI.
#[derive(Debug, Default)]
pub struct BurstGuard {
    recent_ms: VecDeque<u64>,
    throttled_until_ms: u64,
    dropped_count: u64,
}

impl BurstGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an emission at logical timestamp `now_ms`.
    /// Returns `true` if the line should be persisted to disk, or `false` if throttled.
    pub fn allow_write(&mut self, now_ms: u64) -> bool {
        let cutoff = now_ms.saturating_sub(BURST_WINDOW_MS);
        while let Some(&front) = self.recent_ms.front() {
            if front < cutoff {
                self.recent_ms.pop_front();
            } else {
                break;
            }
        }
        if self.recent_ms.len() >= BURST_MAX_LINES_PER_SEC {
            self.throttled_until_ms = now_ms.saturating_add(BURST_COOLDOWN_MS);
            self.dropped_count += 1;
            return false;
        }
        if now_ms < self.throttled_until_ms {
            // Still in cooldown; allow only if rate has clearly settled (< 5 lines/sec).
            if self.recent_ms.len() >= 5 {
                self.dropped_count += 1;
                return false;
            }
        }
        self.recent_ms.push_back(now_ms);
        true
    }

    pub fn is_throttled(&self, now_ms: u64) -> bool {
        now_ms < self.throttled_until_ms
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    pub fn reset(&mut self) {
        self.recent_ms.clear();
        self.throttled_until_ms = 0;
        self.dropped_count = 0;
    }
}
