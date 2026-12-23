//! Hygger Presence - playtime storage (`stats.db` SQLite, bundled via rusqlite).
//!
//! 1:1 port of `hp2/stats.py` with identical schema, index, PRAGMAs, and SQL queries.

use crate::core::debug_log;
use crate::texthook::stats::{clamp_cn_ratio, HookGameStatsRow, ProgressMode};
use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};
use rusqlite::{params, types::Value as SqlValue, Connection};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayStat {
    pub day: String,
    pub seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayGameStat {
    pub day: String,
    pub vn: String,
    pub seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MonthStat {
    pub month: String,
    pub seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GameStat {
    pub title: String,
    pub vndb_id: String,
    pub seconds: f64,
    pub last_day: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionRow {
    pub id: i64,
    pub day: String,
    pub title: String,
    pub seconds: f64,
    pub start_ts: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TotalStat {
    pub seconds: f64,
    pub sessions: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_sessions: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConstituentSession {
    pub id: i64,
    pub day: String,
    pub start_ts: i64,
    pub seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisualSessionRow {
    pub id: i64,
    pub day: String,
    pub title: String,
    pub seconds: f64,
    pub start_ts: i64,
    pub raw_ids: Vec<i64>,
    pub parts: Vec<ConstituentSession>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergedSessionsPage {
    pub rows: Vec<VisualSessionRow>,
    pub merged_count: usize,
    pub raw_count: usize,
}

#[derive(Debug, Clone)]
pub struct RawSessionForMerge {
    pub id: i64,
    pub game_key: String,
    pub day: String,
    pub title: String,
    pub start_ts: i64,
    pub seconds: f64,
}

/// Pure visual-only session merging (NEVER mutates SQLite rows or raw time).
///
/// Groups sessions by `game_key`, sorts chronologically by `(start_ts, id)`, and chains adjacent
/// same-game sessions whenever `max(0.0, next.start_ts - block_end) < gap_minutes * 60.0`.
/// Merged length equals the sum of actual reading seconds ONLY (never includes AFK gaps).
/// Results are sorted descending matching the sessions table (`day DESC, start_ts DESC, id DESC`).
pub fn merge_visual_sessions(
    raw: Vec<RawSessionForMerge>,
    gap_minutes: i64,
) -> Vec<VisualSessionRow> {
    let threshold_secs = (gap_minutes.clamp(1, 60) as f64) * 60.0;
    let mut by_game: HashMap<String, Vec<RawSessionForMerge>> = HashMap::new();
    for item in raw {
        by_game.entry(item.game_key.clone()).or_default().push(item);
    }

    let mut merged: Vec<VisualSessionRow> = Vec::new();
    for mut group in by_game.into_values() {
        group.sort_by(|a, b| a.start_ts.cmp(&b.start_ts).then_with(|| a.id.cmp(&b.id)));
        let mut current: Option<(VisualSessionRow, f64)> = None;

        for s in group {
            let secs = if s.seconds.is_finite() {
                s.seconds.max(0.0)
            } else {
                0.0
            };
            let s_start = s.start_ts as f64;
            let s_end = s_start + secs;
            let part = ConstituentSession {
                id: s.id,
                day: s.day.clone(),
                start_ts: s.start_ts,
                seconds: secs,
            };

            if let Some((ref mut block, ref mut block_end)) = current {
                let gap = (s_start - *block_end).max(0.0);
                if gap < threshold_secs {
                    block.seconds += secs;
                    if s_end > *block_end {
                        *block_end = s_end;
                    }
                    block.raw_ids.push(s.id);
                    block.parts.push(part);
                    continue;
                }
            }

            if let Some((done, _)) = current.take() {
                merged.push(done);
            }
            current = Some((
                VisualSessionRow {
                    id: s.id,
                    day: s.day,
                    title: s.title,
                    seconds: secs,
                    start_ts: s.start_ts,
                    raw_ids: vec![s.id],
                    parts: vec![part],
                },
                s_end,
            ));
        }
        if let Some((done, _)) = current {
            merged.push(done);
        }
    }

    merged.sort_by(|a, b| {
        b.day
            .cmp(&a.day)
            .then_with(|| b.start_ts.cmp(&a.start_ts))
            .then_with(|| b.id.cmp(&a.id))
    });
    merged
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HeatmapStats {
    pub days: Vec<DayStat>,
    pub current_streak: i64,
    pub longest_streak: i64,
    pub active_days: i64,
    pub total_seconds: f64,
    pub years: Vec<i32>,
}

/// Compute `(current_streak, longest_streak)` in consecutive active reading days.
/// `current_streak` counts consecutive active days ending on `today` (or `today - 1 day` if
/// nothing has been recorded yet today, so an active streak is preserved through the day).
pub fn compute_streaks(days: &[DayStat], today: &str) -> (i64, i64) {
    let mut active: BTreeSet<NaiveDate> = BTreeSet::new();
    for d in days {
        if d.seconds.is_finite() && d.seconds > 0.0 {
            if let Ok(nd) = NaiveDate::parse_from_str(d.day.trim(), "%Y-%m-%d") {
                active.insert(nd);
            }
        }
    }
    if active.is_empty() {
        return (0, 0);
    }

    let mut longest: i64 = 0;
    let mut run: i64 = 0;
    let mut prev: Option<NaiveDate> = None;
    for &dt in &active {
        if prev.is_some_and(|p| p + Duration::days(1) == dt) {
            run += 1;
        } else {
            run = 1;
        }
        if run > longest {
            longest = run;
        }
        prev = Some(dt);
    }

    let today_date = NaiveDate::parse_from_str(today.trim(), "%Y-%m-%d")
        .unwrap_or_else(|_| Local::now().date_naive());
    let active_set: HashSet<NaiveDate> = active.into_iter().collect();
    let start = if active_set.contains(&today_date) {
        Some(today_date)
    } else {
        let yday = today_date - Duration::days(1);
        active_set.contains(&yday).then_some(yday)
    };
    let mut current: i64 = 0;
    if let Some(mut cursor) = start {
        while active_set.contains(&cursor) {
            current += 1;
            cursor -= Duration::days(1);
        }
    }
    (current, longest)
}

/// Append-only playtime log with the aggregates the dashboard and Library need.
pub struct StatsStore {
    pub path: PathBuf,
    // Outer None means checked out. Inner None means closed/unavailable.
    conn: Mutex<Option<Option<Connection>>>,
    returned: std::sync::Condvar,
}

struct Checkout<'a> {
    owner: &'a StatsStore,
    connection: Option<Connection>,
}

impl std::ops::Deref for Checkout<'_> {
    type Target = Option<Connection>;
    fn deref(&self) -> &Self::Target { &self.connection }
}
impl std::ops::DerefMut for Checkout<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.connection }
}
impl Drop for Checkout<'_> {
    fn drop(&mut self) {
        *self.owner.conn.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.connection.take());
        self.owner.returned.notify_one();
    }
}

impl StatsStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = match Self::init_connection(&path) {
            Ok(c) => {
                debug_log(&format!("stats.db ready: {}", path.display()));
                Some(c)
            }
            Err(err) => {
                debug_log(&format!("stats.db unavailable: {err}"));
                None
            }
        };
        Self {
            path,
            conn: Mutex::new(Some(conn)),
            returned: std::sync::Condvar::new(),
        }
    }

    fn init_connection(path: &Path) -> rusqlite::Result<Connection> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS sessions(
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 vndb_id TEXT,
                 title TEXT,
                 exe_name TEXT,
                 day TEXT NOT NULL,
                 start_ts INTEGER,
                 end_ts INTEGER,
                 seconds REAL
             );
             CREATE INDEX IF NOT EXISTS idx_sessions_day ON sessions(day);
             CREATE TABLE IF NOT EXISTS hook_game_stats(
                 game_key TEXT PRIMARY KEY,
                 total_chars_read INTEGER NOT NULL DEFAULT 0,
                 unique_chars_read INTEGER NOT NULL DEFAULT 0,
                 skipped_lines INTEGER NOT NULL DEFAULT 0,
                 hook_reading_seconds REAL NOT NULL DEFAULT 0.0,
                 progress_mode TEXT NOT NULL DEFAULT 'japanese_jiten',
                 cn_ratio REAL NOT NULL DEFAULT 0.50,
                 custom_target_chars INTEGER NOT NULL DEFAULT 0,
                 jiten_chars INTEGER NOT NULL DEFAULT 0,
                 jiten_url TEXT NOT NULL DEFAULT '',
                 jiten_title TEXT NOT NULL DEFAULT '',
                 jiten_fetched_at INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS hook_seen_hashes(
                 game_key TEXT NOT NULL,
                 hash INTEGER NOT NULL,
                 PRIMARY KEY (game_key, hash)
             );
             CREATE INDEX IF NOT EXISTS idx_hook_seen_hashes_game ON hook_seen_hashes(game_key);",
        )?;
        // NULL identifies pre-selector rows. Resolve them once the game's codepage is known.
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('hook_game_stats') WHERE name='progress_mode_explicit')",
            [], |row| row.get::<_, bool>(0),
        )? {
            conn.execute_batch("ALTER TABLE hook_game_stats ADD COLUMN progress_mode_explicit INTEGER")?;
        }
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('hook_game_stats') WHERE name='chars_all')",
            [], |row| row.get::<_, bool>(0),
        )? {
            conn.execute_batch("ALTER TABLE hook_game_stats ADD COLUMN chars_all INTEGER")?;
        }
        Ok(conn)
    }

    // Move the connection out. Queries, transactions, VACUUM, close and
    // restore run without a MutexGuard. Even unwinding returns the slot.
    fn checkout(&self) -> Checkout<'_> {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut slot = self.returned.wait_while(guard, |s| s.is_none())
            .unwrap_or_else(|e| e.into_inner());
        Checkout { owner: self, connection: slot.take().unwrap() }
    }

    pub fn is_open(&self) -> bool {
        self.checkout().is_some()
    }

    // ---------- writes ----------

    /// Record a playtime session if `seconds >= min_seconds` (default in Python: `5.0`).
    pub fn add(
        &self,
        vndb_id: &str,
        title: &str,
        exe_name: &str,
        start_ts: i64,
        end_ts: i64,
        seconds: f64,
        min_seconds: f64,
    ) -> bool {
        if !seconds.is_finite() || seconds < min_seconds {
            return false;
        }
        let day = match Local.timestamp_opt(start_ts, 0).single() {
            Some(dt) => dt.format("%Y-%m-%d").to_string(),
            None => Local::now().format("%Y-%m-%d").to_string(),
        };
        let mut guard = self.checkout();
        if guard.is_none() {
            match Self::init_connection(&self.path) {
                Ok(conn) => *guard = Some(conn),
                Err(e) => {
                    debug_log(&format!("stats reopen failed: {e}"));
                    return false;
                }
            }
        }
        let Some(ref conn) = *guard else { return false };
        if let Err(err) = conn.execute(
            "INSERT INTO sessions(vndb_id,title,exe_name,day,start_ts,end_ts,seconds) \
             VALUES(?,?,?,?,?,?,?)",
            params![vndb_id, title, exe_name, day, start_ts, end_ts, seconds],
        ) {
            debug_log(&format!("stats insert failed: {err}"));
            return false;
        }
        debug_log(&format!("stats committed {exe_name}: {seconds:.3}s on {day}"));
        true
    }

    /// Last day each game was read, keyed by `"vn:<vndb_id>"`, `title`, and `exe_name`.
    /// Newest day wins (`hp2/stats.py:last_read()`).
    pub fn last_read(&self) -> HashMap<String, String> {
        let mut latest = HashMap::new();
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return latest;
        };
        let mut stmt = match conn.prepare(
            "SELECT vndb_id, title, exe_name, day FROM sessions \
             WHERE day IS NOT NULL AND day != '' \
             ORDER BY day DESC",
        ) {
            Ok(s) => s,
            Err(err) => {
                debug_log(&format!("stats last_read failed: {err}"));
                return latest;
            }
        };
        let rows = match stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                row.get::<_, String>(3)?,
            ))
        }) {
            Ok(r) => r,
            Err(err) => {
                debug_log(&format!("stats last_read failed: {err}"));
                return latest;
            }
        };
        for row in rows.flatten() {
            let (vndb_id, title, exe_name, day) = row;
            let vn_key = if vndb_id.is_empty() {
                String::new()
            } else {
                format!("vn:{vndb_id}")
            };
            for key in [vn_key, title, exe_name] {
                if !key.is_empty() && !latest.contains_key(&key) {
                    latest.insert(key, day.clone());
                }
            }
        }
        latest
    }

    /// Delete specific session IDs (`hp2/stats.py:delete_sessions()`).
    pub fn delete_sessions(&self, ids: &[i64]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let mut guard = self.checkout();
        let Some(ref mut conn) = *guard else {
            return 0;
        };
        let tx = match conn.transaction() {
            Ok(t) => t,
            Err(err) => {
                debug_log(&format!("stats delete failed: {err}"));
                return 0;
            }
        };
        let mut deleted = 0;
        {
            let mut stmt = match tx.prepare("DELETE FROM sessions WHERE id = ?") {
                Ok(s) => s,
                Err(err) => {
                    debug_log(&format!("stats delete failed: {err}"));
                    return 0;
                }
            };
            for &id in ids {
                match stmt.execute(params![id]) {
                    Ok(n) => deleted += n,
                    Err(err) => {
                    debug_log(&format!("stats delete failed: {err}"));
                    return 0;
                    }
                }
            }
        }
        if let Err(err) = tx.commit() {
            debug_log(&format!("stats delete failed: {err}"));
            return 0;
        }
        deleted
    }

    /// Delete a single visual novel's sessions inside `[day_from, day_to]`.
    pub fn delete_range_for(
        &self,
        day_from: &str,
        day_to: &str,
        title: Option<&str>,
        vndb_id: Option<&str>,
    ) -> usize {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return 0;
        };
        let (where_sql, extra) = Self::session_filter(title, vndb_id);
        let sql = format!("DELETE FROM sessions WHERE day BETWEEN ? AND ?{where_sql}");
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(day_from.to_string()),
            SqlValue::Text(day_to.to_string()),
        ];
        values.extend(extra.into_iter().map(SqlValue::Text));
        match conn.execute(&sql, rusqlite::params_from_iter(values)) {
            Ok(n) => n,
            Err(err) => {
                debug_log(&format!("stats delete failed: {err}"));
                0
            }
        }
    }

    /// Delete all sessions inside `[day_from, day_to]`.
    pub fn delete_range(&self, day_from: &str, day_to: &str) -> usize {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return 0;
        };
        match conn.execute(
            "DELETE FROM sessions WHERE day BETWEEN ? AND ?",
            params![day_from, day_to],
        ) {
            Ok(n) => n,
            Err(err) => {
                debug_log(&format!("stats delete range failed: {err}"));
                0
            }
        }
    }

    // ---------- queries ----------

    pub fn total(&self, day_from: &str, day_to: &str) -> (f64, i64) {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return (0.0, 0);
        };
        conn.query_row(
            "SELECT COALESCE(SUM(seconds),0), COUNT(*) FROM sessions WHERE day BETWEEN ? AND ?",
            params![day_from, day_to],
            |row| Ok((row.get::<_, f64>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap_or((0.0, 0))
    }

    /// `{key: seconds}` over every session ever recorded, keyed by `vndb_id` if present else `title`.
    pub fn seconds_by_game(&self) -> HashMap<String, f64> {
        self.try_seconds_by_game().unwrap_or_else(|err| {
            debug_log(&format!("stats query failed: {err}"));
            HashMap::new()
        })
    }

    pub fn try_seconds_by_game(&self) -> Result<HashMap<String, f64>, String> {
        let guard = self.checkout();
        let conn = guard.as_ref().ok_or("Statistics database unavailable")?;
        let mut stmt = conn.prepare(
            "SELECT COALESCE(NULLIF(vndb_id,''), title, ''), COALESCE(SUM(seconds),0) \
             FROM sessions GROUP BY 1",
        ).map_err(|err| err.to_string())?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        }).map_err(|err| err.to_string())?;
        let mut map = HashMap::new();
        for row in rows {
            let (key, seconds) = row.map_err(|err| err.to_string())?;
            if !key.is_empty() {
                map.insert(key, seconds);
            }
        }
        Ok(map)
    }

    /// Raise stored `total_seconds` in `games` that fell behind `stats.db` by more than `slack`
    /// (default `0.5`). Never lowers a manually-entered total (`hp2/stats.py:heal_totals()`).
    pub fn heal_totals(&self, games: &mut [Value], slack: f64) {
        let sums = self.seconds_by_game();
        for game in games.iter_mut() {
            let Some(map) = game.as_object_mut() else {
                continue;
            };
            let vndb_id = map
                .get("vndb_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let key = if !vndb_id.is_empty() {
                vndb_id.to_string()
            } else {
                let orig = map
                    .get("original")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if !orig.is_empty() {
                    orig.to_string()
                } else {
                    map.get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string()
                }
            };
            let Some(&recorded) = sums.get(&key) else {
                continue;
            };
            let stored = map
                .get("total_seconds")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            if recorded > stored + slack {
                if let Some(num) = serde_json::Number::from_f64(recorded) {
                    map.insert("total_seconds".to_string(), Value::Number(num));
                }
            }
        }
    }

    pub fn by_day(&self, day_from: &str, day_to: &str) -> Vec<DayStat> {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT day, SUM(seconds) FROM sessions WHERE day BETWEEN ? AND ? \
             GROUP BY day ORDER BY day",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![day_from, day_to], |row| {
            Ok(DayStat {
                day: row.get(0)?,
                seconds: row.get(1)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    /// `(day, vn key, seconds)` — one row per day and visual novel.
    pub fn by_day_game(&self, day_from: &str, day_to: &str) -> Vec<DayGameStat> {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT day, COALESCE(NULLIF(title,''), NULLIF(vndb_id,''), exe_name, '?') \
             AS vn, SUM(seconds) FROM sessions \
             WHERE day BETWEEN ? AND ? GROUP BY day, vn ORDER BY day",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![day_from, day_to], |row| {
            Ok(DayGameStat {
                day: row.get(0)?,
                vn: row.get(1)?,
                seconds: row.get(2)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    pub fn by_month(&self, day_from: &str, day_to: &str) -> Vec<MonthStat> {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT substr(day,1,7) AS m, SUM(seconds) FROM sessions \
             WHERE day BETWEEN ? AND ? GROUP BY m ORDER BY m",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![day_from, day_to], |row| {
            Ok(MonthStat {
                month: row.get(0)?,
                seconds: row.get(1)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    /// Exact (title, VNDB ID) pairs for repair. Unlike dashboard grouping,
    /// an empty title or ID remains distinct from a SQL NULL.
    pub(crate) fn repair_totals(&self) -> Option<HashMap<(String, String), f64>> {
        let guard = self.checkout();
        let conn = guard.as_ref()?;
        let mut stmt = conn.prepare(
            "SELECT title, vndb_id, COALESCE(SUM(seconds), 0) FROM sessions
             WHERE title IS NOT NULL AND vndb_id IS NOT NULL GROUP BY title, vndb_id",
        ).ok()?;
        let rows = stmt.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?))).ok()?;
        rows.collect::<rusqlite::Result<_>>().ok()
    }

    /// Everything `stats.db` holds for one visual novel, keyed by `(title, vndb_id)`.
    pub fn sum_seconds(&self, title: &str, vndb_id: &str) -> Option<f64> {
        let guard = self.checkout();
        let ref conn = (*guard).as_ref()?;
        match conn.query_row(
            "SELECT COALESCE(SUM(seconds), 0) FROM sessions WHERE title = ? AND vndb_id = ?",
            params![title, vndb_id],
            |row| row.get::<_, f64>(0),
        ) {
            Ok(v) => Some(v),
            Err(err) => {
                debug_log(&format!("stats sum_seconds failed: {err}"));
                None
            }
        }
    }

    pub fn by_game(&self, day_from: &str, day_to: &str, limit: i64) -> Vec<GameStat> {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT COALESCE(NULLIF(title,''), MAX(exe_name), vndb_id, '?'), vndb_id, \
             SUM(seconds), MAX(day), COUNT(*) FROM sessions \
             WHERE day BETWEEN ? AND ? \
             GROUP BY title, vndb_id ORDER BY 3 DESC LIMIT ?",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![day_from, day_to, limit], |row| {
            Ok(GameStat {
                title: row.get::<_, Option<String>>(0)?.unwrap_or_else(|| "?".into()),
                vndb_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                seconds: row.get(2)?,
                last_day: row.get(3)?,
                count: row.get(4)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    fn session_filter(title: Option<&str>, vndb_id: Option<&str>) -> (String, Vec<String>) {
        let mut clauses = Vec::new();
        let mut params = Vec::new();
        if let Some(t) = title.filter(|s| !s.is_empty()) {
            clauses.push("title = ?");
            params.push(t.to_string());
            clauses.push("COALESCE(NULLIF(title,''), exe_name, vndb_id, '?') = ?");
            params.push(t.to_string());
        }
        if let Some(v) = vndb_id.filter(|s| !s.is_empty()) {
            clauses.push("vndb_id = ?");
            params.push(v.to_string());
        }
        if clauses.is_empty() {
            return (String::new(), Vec::new());
        }
        (format!(" AND ({})", clauses.join(" OR ")), params)
    }

    /// Rows in `[day_from, day_to]`, newest first. `limit = None` (or `<= 0`) returns all rows.
    pub fn sessions(
        &self,
        day_from: &str,
        day_to: &str,
        limit: Option<i64>,
        title: Option<&str>,
        vndb_id: Option<&str>,
        offset: i64,
    ) -> Vec<SessionRow> {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return Vec::new();
        };
        let mut sql = String::from(
            "SELECT id, day, COALESCE(NULLIF(title,''), exe_name, vndb_id, '?'), \
             seconds, start_ts FROM sessions WHERE day BETWEEN ? AND ?",
        );
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(day_from.to_string()),
            SqlValue::Text(day_to.to_string()),
        ];
        let (where_sql, extra) = Self::session_filter(title, vndb_id);
        sql.push_str(&where_sql);
        values.extend(extra.into_iter().map(SqlValue::Text));
        sql.push_str(" ORDER BY day DESC, start_ts DESC");
        if let Some(lim) = limit.filter(|&l| l > 0) {
            sql.push_str(" LIMIT ? OFFSET ?");
            values.push(SqlValue::Integer(lim));
            values.push(SqlValue::Integer(offset.max(0)));
        }

        let Ok(mut stmt) = conn.prepare(&sql) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(values), |row| {
            Ok(SessionRow {
                id: row.get(0)?,
                day: row.get(1)?,
                title: row.get::<_, Option<String>>(2)?.unwrap_or_else(|| "?".into()),
                seconds: row.get(3)?,
                start_ts: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    pub fn count_sessions(
        &self,
        day_from: &str,
        day_to: &str,
        title: Option<&str>,
        vndb_id: Option<&str>,
    ) -> i64 {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return 0;
        };
        let mut sql = String::from("SELECT COUNT(*) FROM sessions WHERE day BETWEEN ? AND ?");
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(day_from.to_string()),
            SqlValue::Text(day_to.to_string()),
        ];
        let (where_sql, extra) = Self::session_filter(title, vndb_id);
        sql.push_str(&where_sql);
        values.extend(extra.into_iter().map(SqlValue::Text));
        conn.query_row(&sql, rusqlite::params_from_iter(values), |row| {
            row.get::<_, i64>(0)
        })
        .unwrap_or(0)
    }

    fn raw_sessions_for_merge(
        &self,
        day_from: &str,
        day_to: &str,
        title: Option<&str>,
        vndb_id: Option<&str>,
        query: Option<&str>,
    ) -> Vec<RawSessionForMerge> {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return Vec::new();
        };
        let mut sql = String::from(
            "SELECT id, COALESCE(NULLIF(vndb_id,''), COALESCE(NULLIF(title,''), exe_name, '?')), \
             day, COALESCE(NULLIF(title,''), exe_name, vndb_id, '?'), seconds, start_ts \
             FROM sessions WHERE day BETWEEN ? AND ?",
        );
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(day_from.to_string()),
            SqlValue::Text(day_to.to_string()),
        ];
        let (where_sql, extra) = Self::session_filter(title, vndb_id);
        sql.push_str(&where_sql);
        values.extend(extra.into_iter().map(SqlValue::Text));

        let Ok(mut stmt) = conn.prepare(&sql) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(values), |row| {
            Ok(RawSessionForMerge {
                id: row.get(0)?,
                game_key: row.get::<_, Option<String>>(1)?.unwrap_or_else(|| "?".into()),
                day: row.get(2)?,
                title: row.get::<_, Option<String>>(3)?.unwrap_or_else(|| "?".into()),
                seconds: row.get(4)?,
                start_ts: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
            })
        }) else {
            return Vec::new();
        };

        let needle = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let mut out = Vec::new();
        for item in rows.flatten() {
            if let Some(ref q) = needle {
                let hay = format!("{} {}", item.title, item.day).to_lowercase();
                if !hay.contains(q.as_str()) {
                    continue;
                }
            }
            out.push(item);
        }
        out
    }

    /// Visually merge adjacent same-game sessions across the full filtered range + optional search,
    /// then paginate post-merge so no merged block is ever split across page boundaries.
    #[allow(clippy::too_many_arguments)]
    pub fn merged_sessions(
        &self,
        day_from: &str,
        day_to: &str,
        title: Option<&str>,
        vndb_id: Option<&str>,
        query: Option<&str>,
        gap_minutes: i64,
        limit: Option<i64>,
        offset: i64,
    ) -> MergedSessionsPage {
        let raw = self.raw_sessions_for_merge(day_from, day_to, title, vndb_id, query);
        let raw_count = raw.len();
        let all_merged = merge_visual_sessions(raw, gap_minutes);
        let merged_count = all_merged.len();
        let start = (offset.max(0) as usize).min(merged_count);
        let rows = match limit.filter(|&l| l > 0) {
            Some(lim) => {
                let end = start.saturating_add(lim as usize).min(merged_count);
                all_merged[start..end].to_vec()
            }
            None => all_merged[start..].to_vec(),
        };
        MergedSessionsPage {
            rows,
            merged_count,
            raw_count,
        }
    }

    /// Count visually merged sessions in `[day_from, day_to]` without mutating the database.
    pub fn count_merged_sessions(
        &self,
        day_from: &str,
        day_to: &str,
        title: Option<&str>,
        vndb_id: Option<&str>,
        gap_minutes: i64,
    ) -> usize {
        let raw = self.raw_sessions_for_merge(day_from, day_to, title, vndb_id, None);
        merge_visual_sessions(raw, gap_minutes).len()
    }

    pub fn first_day(&self) -> Option<String> {
        let guard = self.checkout();
        let ref conn = (*guard).as_ref()?;
        conn.query_row("SELECT MIN(day) FROM sessions", [], |row| {
            row.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
    }

    /// Aggregate daily totals for the GitHub-style annual reading heatmap + all-time streaks
    /// and distinct recorded years in a single grouped SQLite query.
    pub fn heatmap(&self, day_from: &str, day_to: &str, today: &str) -> HeatmapStats {
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return HeatmapStats {
                days: Vec::new(),
                current_streak: 0,
                longest_streak: 0,
                active_days: 0,
                total_seconds: 0.0,
                years: Vec::new(),
            };
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT day, SUM(seconds) FROM sessions \
             WHERE day IS NOT NULL AND day != '' \
             GROUP BY day ORDER BY day",
        ) else {
            return HeatmapStats {
                days: Vec::new(),
                current_streak: 0,
                longest_streak: 0,
                active_days: 0,
                total_seconds: 0.0,
                years: Vec::new(),
            };
        };
        let all_days: Vec<DayStat> = match stmt.query_map([], |row| {
            Ok(DayStat {
                day: row.get(0)?,
                seconds: row.get(1)?,
            })
        }) {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => Vec::new(),
        };

        let (current_streak, longest_streak) = compute_streaks(&all_days, today);

        let mut year_set: BTreeSet<i32> = BTreeSet::new();
        let mut range_days = Vec::new();
        let mut active_days: i64 = 0;
        let mut total_seconds: f64 = 0.0;
        for row in all_days {
            if let Ok(nd) = NaiveDate::parse_from_str(row.day.trim(), "%Y-%m-%d") {
                if row.seconds > 0.0 {
                    year_set.insert(nd.year());
                }
            }
            if row.day.as_str() >= day_from && row.day.as_str() <= day_to && row.seconds > 0.0 {
                active_days += 1;
                total_seconds += row.seconds;
                range_days.push(row);
            }
        }
        let mut years: Vec<i32> = year_set.into_iter().collect();
        years.reverse();

        HeatmapStats {
            days: range_days,
            current_streak,
            longest_streak,
            active_days,
            total_seconds,
            years,
        }
    }

    // ---------- Text Hook reading analytics ----------

    /// Fetch the persisted `hook_game_stats` row for `game_key`, or `None` if no record exists yet.
    pub fn get_hook_game_stats(&self, game_key: &str) -> Option<HookGameStatsRow> {
        let key = game_key.trim();
        if key.is_empty() {
            return None;
        }
        let guard = self.checkout();
        let conn = guard.as_ref()?;
        conn.query_row(
            "SELECT game_key, total_chars_read, unique_chars_read, skipped_lines, \
             hook_reading_seconds, progress_mode, cn_ratio, custom_target_chars, \
             jiten_chars, jiten_url, jiten_title, jiten_fetched_at, progress_mode_explicit, COALESCE(chars_all, CASE WHEN total_chars_read=0 THEN 0 END) \
             FROM hook_game_stats WHERE game_key = ?1",
            params![key],
            |row| {
                let mode_str: String = row.get(5)?;
                Ok(HookGameStatsRow {
                    game_key: row.get(0)?,
                    total_chars_read: row.get::<_, i64>(1)?.max(0) as u64,
                    unique_chars_read: row.get::<_, i64>(2)?.max(0) as u64,
                    skipped_lines: row.get::<_, i64>(3)?.max(0) as u64,
                    hook_reading_seconds: row.get::<_, f64>(4)?.max(0.0),
                    progress_mode: ProgressMode::from_str_lossy(&mode_str),
                    progress_mode_explicit: row.get(12)?,
                    chars_all: row.get(13)?,
                    cn_ratio: clamp_cn_ratio(row.get::<_, f64>(6)?),
                    custom_target_chars: row.get::<_, i64>(7)?.max(0) as u64,
                    jiten_chars: row.get::<_, i64>(8)?.max(0) as u64,
                    jiten_url: row.get::<_, Option<String>>(9)?.unwrap_or_default(),
                    jiten_title: row.get::<_, Option<String>>(10)?.unwrap_or_default(),
                    jiten_fetched_at: row.get::<_, i64>(11)?.max(0),
                })
            },
        )
        .ok()
    }

    /// Load a game's hook stats row (falling back to codepage-aware defaults) and its persisted
    /// set of seen line hashes (`> 6` chars) in a single lock acquisition.
    pub fn load_hook_game_state(
        &self,
        game_key: &str,
        default_codepage: u32,
    ) -> (HookGameStatsRow, HashSet<i64>) {
        let key = game_key.trim();
        if key.is_empty() {
            return (
                HookGameStatsRow::new_for_game("", default_codepage),
                HashSet::new(),
            );
        }
        let guard = self.checkout();
        let Some(ref conn) = *guard else {
            return (
                HookGameStatsRow::new_for_game(key, default_codepage),
                HashSet::new(),
            );
        };

        let mut row = conn
            .query_row(
                "SELECT game_key, total_chars_read, unique_chars_read, skipped_lines, \
                 hook_reading_seconds, progress_mode, cn_ratio, custom_target_chars, \
                 jiten_chars, jiten_url, jiten_title, jiten_fetched_at, progress_mode_explicit, COALESCE(chars_all, CASE WHEN total_chars_read=0 THEN 0 END) \
                 FROM hook_game_stats WHERE game_key = ?1",
                params![key],
                |r| {
                    let mode_str: String = r.get(5)?;
                    Ok(HookGameStatsRow {
                        game_key: r.get(0)?,
                        total_chars_read: r.get::<_, i64>(1)?.max(0) as u64,
                        unique_chars_read: r.get::<_, i64>(2)?.max(0) as u64,
                        skipped_lines: r.get::<_, i64>(3)?.max(0) as u64,
                        hook_reading_seconds: r.get::<_, f64>(4)?.max(0.0),
                        progress_mode: ProgressMode::from_str_lossy(&mode_str),
                        progress_mode_explicit: r.get(12)?,
                        chars_all: r.get(13)?,
                        cn_ratio: clamp_cn_ratio(r.get::<_, f64>(6)?),
                        custom_target_chars: r.get::<_, i64>(7)?.max(0) as u64,
                        jiten_chars: r.get::<_, i64>(8)?.max(0) as u64,
                        jiten_url: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
                        jiten_title: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
                        jiten_fetched_at: r.get::<_, i64>(11)?.max(0),
                    })
                },
            )
            .unwrap_or_else(|_| HookGameStatsRow::new_for_game(key, default_codepage));

        row.resolve_legacy_mode(default_codepage);
        let mut seen = HashSet::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT hash FROM hook_seen_hashes WHERE game_key = ?1")
        {
            if let Ok(rows) = stmt.query_map(params![key], |r| r.get::<_, i64>(0)) {
                for h in rows.flatten() {
                    seen.insert(h);
                }
            }
        }
        (row, seen)
    }

    /// Persist a dirty `HookGameStatsRow` and any newly observed unique-line hashes in one
    /// atomic SQLite transaction (never called on idle ticks).
    pub fn save_hook_game_batch(&self, row: &HookGameStatsRow, new_hashes: &[i64]) -> bool {
        self.save_hook_game_changes(row, new_hashes, &[])
    }

    pub fn save_hook_game_changes(
        &self,
        row: &HookGameStatsRow,
        new_hashes: &[i64],
        removed_hashes: &[i64],
    ) -> bool {
        let key = row.game_key.trim();
        if key.is_empty() {
            return false;
        }
        let mut guard = self.checkout();
        if guard.is_none() {
            match Self::init_connection(&self.path) {
                Ok(conn) => *guard = Some(conn),
                Err(e) => {
                    debug_log(&format!("stats reopen failed during hook flush: {e}"));
                    return false;
                }
            }
        }
        let Some(ref mut conn) = *guard else {
            return false;
        };
        let tx = match conn.transaction() {
            Ok(t) => t,
            Err(err) => {
                debug_log(&format!("hook stats tx begin failed: {err}"));
                return false;
            }
        };
        if let Err(err) = tx.execute(
            "INSERT INTO hook_game_stats(
                 game_key, total_chars_read, unique_chars_read, skipped_lines,
                 hook_reading_seconds, progress_mode, cn_ratio, custom_target_chars,
                 jiten_chars, jiten_url, jiten_title, jiten_fetched_at, progress_mode_explicit, chars_all
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(game_key) DO UPDATE SET
                 total_chars_read = excluded.total_chars_read,
                 chars_all = excluded.chars_all,
                 unique_chars_read = excluded.unique_chars_read,
                 skipped_lines = excluded.skipped_lines,
                 hook_reading_seconds = excluded.hook_reading_seconds,
                 progress_mode = excluded.progress_mode,
                 progress_mode_explicit = excluded.progress_mode_explicit,
                 cn_ratio = excluded.cn_ratio,
                 custom_target_chars = excluded.custom_target_chars,
                 jiten_chars = excluded.jiten_chars,
                 jiten_url = excluded.jiten_url,
                 jiten_title = excluded.jiten_title,
                 jiten_fetched_at = excluded.jiten_fetched_at",
            params![
                key,
                row.total_chars_read as i64,
                row.unique_chars_read as i64,
                row.skipped_lines as i64,
                row.hook_reading_seconds.max(0.0),
                row.progress_mode.as_str(),
                clamp_cn_ratio(row.cn_ratio),
                row.custom_target_chars as i64,
                row.jiten_chars as i64,
                row.jiten_url,
                row.jiten_title,
                row.jiten_fetched_at,
                row.progress_mode_explicit,
                row.chars_all,
            ],
        ) {
            debug_log(&format!("hook stats upsert failed: {err}"));
            return false;
        }
        // A superseded prefix may have reached disk in an earlier batch.
        // Delete first in case that text was read again as a standalone line.
        for &hash in removed_hashes {
            if let Err(err) = tx.execute(
                "DELETE FROM hook_seen_hashes WHERE game_key = ?1 AND hash = ?2",
                params![key, hash],
            ) {
                debug_log(&format!("hook prefix hash removal failed: {err}"));
                return false;
            }
        }
        if !new_hashes.is_empty() {
            let mut stmt = match tx.prepare(
                "INSERT OR IGNORE INTO hook_seen_hashes(game_key, hash) VALUES (?1, ?2)",
            ) {
                Ok(s) => s,
                Err(err) => {
                    debug_log(&format!("hook seen hashes prepare failed: {err}"));
                    return false;
                }
            };
            for &h in new_hashes {
                if let Err(err) = stmt.execute(params![key, h]) {
                    debug_log(&format!("hook seen hashes insert failed: {err}"));
                    return false;
                }
            }
        }
        if let Err(err) = tx.commit() {
            debug_log(&format!("hook stats tx commit failed: {err}"));
            return false;
        }
        true
    }

    /// Reset a single game's reading counters and delete its `hook_seen_hashes` in one atomic
    /// transaction while preserving Jiten metadata, progress mode, and all `sessions` playtime.
    pub fn reset_hook_game_stats(&self, row: &HookGameStatsRow) -> bool {
        let key = row.game_key.trim();
        if key.is_empty() {
            return false;
        }
        let mut guard = self.checkout();
        if guard.is_none() {
            match Self::init_connection(&self.path) {
                Ok(conn) => *guard = Some(conn),
                Err(e) => {
                    debug_log(&format!("stats reopen failed during hook reset: {e}"));
                    return false;
                }
            }
        }
        let Some(ref mut conn) = *guard else {
            return false;
        };
        let tx = match conn.transaction() {
            Ok(t) => t,
            Err(err) => {
                debug_log(&format!("hook reset tx begin failed: {err}"));
                return false;
            }
        };
        if let Err(err) = tx.execute(
            "DELETE FROM hook_seen_hashes WHERE game_key = ?1",
            params![key],
        ) {
            debug_log(&format!("hook reset seen_hashes delete failed: {err}"));
            return false;
        }
        if let Err(err) = tx.execute(
            "INSERT INTO hook_game_stats(
                 game_key, total_chars_read, unique_chars_read, skipped_lines,
                 hook_reading_seconds, progress_mode, cn_ratio, custom_target_chars,
                 jiten_chars, jiten_url, jiten_title, jiten_fetched_at, progress_mode_explicit
             ) VALUES (?1, 0, 0, 0, 0.0, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(game_key) DO UPDATE SET
                 total_chars_read = 0,
                 chars_all = 0,
                 unique_chars_read = 0,
                 skipped_lines = 0,
                 hook_reading_seconds = 0.0,
                 progress_mode = excluded.progress_mode,
                 progress_mode_explicit = excluded.progress_mode_explicit,
                 cn_ratio = excluded.cn_ratio,
                 custom_target_chars = excluded.custom_target_chars,
                 jiten_chars = excluded.jiten_chars,
                 jiten_url = excluded.jiten_url,
                 jiten_title = excluded.jiten_title,
                 jiten_fetched_at = excluded.jiten_fetched_at",
            params![
                key,
                row.progress_mode.as_str(),
                clamp_cn_ratio(row.cn_ratio),
                row.custom_target_chars as i64,
                row.jiten_chars as i64,
                row.jiten_url,
                row.jiten_title,
                row.jiten_fetched_at,
                row.progress_mode_explicit,
            ],
        ) {
            debug_log(&format!("hook reset row upsert failed: {err}"));
            return false;
        }
        if let Err(err) = tx.commit() {
            debug_log(&format!("hook reset tx commit failed: {err}"));
            return false;
        }
        true
    }

    /// Create a consistent, standalone SQLite snapshot using `VACUUM INTO` (safe while WAL is active).
    pub fn snapshot_to(&self, dest: &Path) -> Result<(), String> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
        }
        if dest.exists() {
            let _ = std::fs::remove_file(dest);
        }
        let dest_str = dest
            .to_str()
            .ok_or_else(|| "Destination path is not valid UTF-8".to_string())?;
        let guard = self.checkout();
        let conn = guard.as_ref().ok_or("Statistics database unavailable")?;
        conn.execute("VACUUM INTO ?1", params![dest_str])
            .map_err(|e| format!("SQLite VACUUM INTO failed: {e}"))?;
        Ok(())
    }

    /// Import/reload while the WAL and database handles are closed. Keep the
    /// same shared store so the engine and IPC readers switch together.
    pub fn with_closed<T>(&self, operation: impl FnOnce() -> T) -> Result<T, String> {
        let mut guard = self.checkout();
        drop(guard.take());
        let value = operation();
        *guard = Some(Self::init_connection(&self.path).map_err(|e| e.to_string())?);
        Ok(value)
    }

    pub fn close(&self) {
        let mut guard = self.checkout();
        let _ = guard.take();
    }
}
