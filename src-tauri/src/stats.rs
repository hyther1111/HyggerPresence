//! Hygger Presence - playtime storage (`stats.db` SQLite, bundled via rusqlite).
//!
//! 1:1 port of `hp2/stats.py` with identical schema, index, PRAGMAs, and SQL queries.

use crate::core::debug_log;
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
    conn: Mutex<Option<Connection>>,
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
            conn: Mutex::new(conn),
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
             CREATE INDEX IF NOT EXISTS idx_sessions_day ON sessions(day);",
        )?;
        Ok(conn)
    }

    pub fn is_open(&self) -> bool {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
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
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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

    pub fn first_day(&self) -> Option<String> {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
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
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let conn = guard.as_ref().ok_or("Statistics database unavailable")?;
        conn.execute("VACUUM INTO ?1", params![dest_str])
            .map_err(|e| format!("SQLite VACUUM INTO failed: {e}"))?;
        Ok(())
    }

    /// Import/reload while the WAL and database handles are closed. Keep the
    /// same shared store so the engine and IPC readers switch together.
    pub fn with_closed<T>(&self, operation: impl FnOnce() -> T) -> Result<T, String> {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        drop(guard.take());
        let value = operation();
        *guard = Some(Self::init_connection(&self.path).map_err(|e| e.to_string())?);
        Ok(value)
    }

    pub fn close(&self) {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = guard.take();
    }
}
