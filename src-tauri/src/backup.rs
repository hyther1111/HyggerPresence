//! Hygger Presence - auto-rotating daily local backups & portable `.zip` export / restore.
//!
//! - Daily local snapshots live in `<APP_DIR>/backups/auto-YYYY-MM-DD.zip`, retaining the latest 5.
//! - `stats.db` is ALWAYS snapshotted via SQLite `VACUUM INTO` (safe while WAL is active; never
//!   raw-copying live WAL/SHM files).
//! - Restoring validates every archive entry in a staging folder, automatically creates a
//!   pre-restore safety snapshot (`pre-restore-YYYYMMDD-HHMMSS.zip`), closes `StatsStore`,
//!   checks for leftover SQLite journals, replaces files atomically, and reopens cleanly.

use crate::core::{debug_log, APP_DIR, APP_VERSION};
use crate::stats::StatsStore;
use chrono::{DateTime, Local};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const MAX_AUTO_BACKUPS: usize = 5;
const MAX_RESTORE_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";

#[derive(Debug, Clone, Serialize)]
pub struct BackupStatus {
    pub backups_dir: String,
    pub last_auto_backup: Option<String>,
    pub last_auto_file: Option<String>,
    pub auto_backup_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreBackupSummary {
    pub restored_files: Vec<String>,
    pub safety_backup_path: Option<String>,
}

pub fn backups_dir_in(base_dir: &Path) -> PathBuf {
    base_dir.join("backups")
}

pub fn backups_dir() -> PathBuf {
    backups_dir_in(&APP_DIR)
}

fn unique_stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn is_daily_auto_backup_name(name: &str) -> bool {
    // Matches `auto-YYYY-MM-DD.zip` (19 chars)
    let bytes = name.as_bytes();
    if bytes.len() != 19 || !name.starts_with("auto-") || !name.ends_with(".zip") {
        return false;
    }
    let date_part = &name[5..15];
    chrono::NaiveDate::parse_from_str(date_part, "%Y-%m-%d").is_ok()
}

/// Create a portable `.zip` archive containing a consistent `VACUUM INTO` snapshot of `stats.db`
/// alongside `games.json`, `config.json`, and `backup_meta.json`.
pub fn create_backup_zip_in(
    base_dir: &Path,
    stats: &StatsStore,
    dest_zip: &Path,
) -> Result<Vec<String>, String> {
    if let Some(parent) = dest_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create backup folder: {e}"))?;
    }

    let stage_dir = dest_zip
        .parent()
        .unwrap_or(base_dir)
        .join(format!(".backup-stage-{}-{}", std::process::id(), unique_stamp()));
    fs::create_dir_all(&stage_dir).map_err(|e| format!("Could not create staging dir: {e}"))?;

    let result = (|| -> Result<Vec<String>, String> {
        let mut included: Vec<(String, PathBuf)> = Vec::new();

        // 1. Online consistent SQLite snapshot via VACUUM INTO (never raw-copy WAL)
        let db_src = base_dir.join("stats.db");
        if db_src.exists() {
            let db_snap = stage_dir.join("stats.db");
            stats.snapshot_to(&db_snap)?;
            included.push(("stats.db".to_string(), db_snap));
        }

        // 2. JSON data files
        for fname in ["games.json", "config.json"] {
            let src = base_dir.join(fname);
            if src.is_file() {
                included.push((fname.to_string(), src));
            }
        }

        if included.is_empty() {
            return Err("No data files found to back up.".to_string());
        }

        let tmp_zip = stage_dir.join("archive.tmp");
        let file = File::create(&tmp_zip).map_err(|e| format!("Could not create archive: {e}"))?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let mut names = Vec::with_capacity(included.len());
        let mut buf = Vec::new();
        for (entry_name, src_path) in &included {
            buf.clear();
            File::open(src_path)
                .and_then(|mut f| f.read_to_end(&mut buf))
                .map_err(|e| format!("Could not read {entry_name}: {e}"))?;
            zip.start_file(entry_name.as_str(), opts)
                .map_err(|e| format!("ZIP write error for {entry_name}: {e}"))?;
            zip.write_all(&buf)
                .map_err(|e| format!("ZIP write error for {entry_name}: {e}"))?;
            names.push(entry_name.clone());
        }

        let meta = json!({
            "app": "HyggerPresence",
            "version": APP_VERSION,
            "created_at": Local::now().to_rfc3339(),
            "files": names,
        });
        let meta_bytes = serde_json::to_vec_pretty(&meta).unwrap_or_default();
        zip.start_file("backup_meta.json", opts)
            .map_err(|e| format!("ZIP write error for backup_meta.json: {e}"))?;
        zip.write_all(&meta_bytes)
            .map_err(|e| format!("ZIP write error for backup_meta.json: {e}"))?;

        let inner = zip
            .finish()
            .map_err(|e| format!("Could not finalize backup archive: {e}"))?;
        inner.sync_all().map_err(|e| format!("Could not sync archive: {e}"))?;
        drop(inner);

        fs::rename(&tmp_zip, dest_zip)
            .map_err(|e| format!("Could not finalize backup file: {e}"))?;

        Ok(names)
    })();

    let _ = fs::remove_dir_all(&stage_dir);
    result
}

/// Create an in-memory `.zip` byte buffer for native save-dialog export.
pub fn build_backup_zip_bytes_in(base_dir: &Path, stats: &StatsStore) -> Result<Vec<u8>, String> {
    let dir = backups_dir_in(base_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create backup folder: {e}"))?;
    let tmp_path = dir.join(format!(".export-{}-{}.zip", std::process::id(), unique_stamp()));
    let res = create_backup_zip_in(base_dir, stats, &tmp_path).and_then(|_| {
        fs::read(&tmp_path).map_err(|e| format!("Could not read exported archive: {e}"))
    });
    let _ = fs::remove_file(&tmp_path);
    res
}

/// Run the daily auto-backup check for `today` (`YYYY-MM-DD`) and auto-prune older daily
/// snapshots beyond `MAX_AUTO_BACKUPS` (5). Returns `Ok(Some(path))` if a new snapshot was created.
pub fn run_daily_auto_backup_in(
    base_dir: &Path,
    stats: &StatsStore,
    today: &str,
) -> Result<Option<PathBuf>, String> {
    let dir = backups_dir_in(base_dir);
    let target = dir.join(format!("auto-{today}.zip"));
    if target.is_file() {
        prune_auto_backups_in(&dir, MAX_AUTO_BACKUPS);
        return Ok(None);
    }

    let has_any = ["stats.db", "games.json", "config.json"]
        .iter()
        .any(|f| base_dir.join(f).is_file());
    if !has_any {
        return Ok(None);
    }

    fs::create_dir_all(&dir).map_err(|e| format!("Could not create backups directory: {e}"))?;
    create_backup_zip_in(base_dir, stats, &target)?;
    prune_auto_backups_in(&dir, MAX_AUTO_BACKUPS);
    debug_log(&format!("daily auto-backup created: {}", target.display()));
    Ok(Some(target))
}

/// Remove older `auto-YYYY-MM-DD.zip` files so at most `keep` newest daily snapshots remain.
pub fn prune_auto_backups_in(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut autos: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let name = p.file_name()?.to_str()?.to_string();
            is_daily_auto_backup_name(&name).then_some((name, p))
        })
        .collect();
    // Lexicographical descending on `auto-YYYY-MM-DD.zip` puts newest dates first
    autos.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in autos.into_iter().skip(keep) {
        let _ = fs::remove_file(&old_path);
    }
}

/// Inspect the `backups/` directory and report the latest automatic daily backup status.
pub fn backup_status_in(base_dir: &Path) -> BackupStatus {
    let dir = backups_dir_in(base_dir);
    let mut autos: Vec<(String, PathBuf)> = fs::read_dir(&dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let name = p.file_name()?.to_str()?.to_string();
            is_daily_auto_backup_name(&name).then_some((name, p))
        })
        .collect();
    autos.sort_by(|a, b| b.0.cmp(&a.0));

    let count = autos.len();
    let (last_auto_file, last_auto_backup) = if let Some((name, path)) = autos.first() {
        let ts = fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|st| {
                let dt: DateTime<Local> = st.into();
                dt.format("%Y-%m-%d %H:%M:%S").to_string()
            })
            .unwrap_or_else(|| name[5..15].to_string());
        (Some(name.clone()), Some(ts))
    } else {
        (None, None)
    };

    BackupStatus {
        backups_dir: dir.to_string_lossy().into_owned(),
        last_auto_backup,
        last_auto_file,
        auto_backup_count: count,
    }
}

pub fn backup_status() -> BackupStatus {
    backup_status_in(&APP_DIR)
}

/// Validate a `.zip` backup archive and extract verified data files into `staging_dir`.
pub fn validate_and_extract_zip(zip_path: &Path, staging_dir: &Path) -> Result<Vec<String>, String> {
    let file = File::open(zip_path).map_err(|e| format!("Could not open backup archive: {e}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("Invalid ZIP archive: {e}"))?;

    fs::create_dir_all(staging_dir)
        .map_err(|e| format!("Could not create restore staging directory: {e}"))?;

    let mut extracted = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Corrupt ZIP entry: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().to_string();
        // Reject path traversal or nested directory tricks
        if raw_name.contains("..")
            || raw_name.starts_with('/')
            || raw_name.starts_with('\\')
            || raw_name.contains(':')
        {
            return Err(format!("Unsafe path inside backup archive: {raw_name}"));
        }
        let base_name = Path::new(&raw_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if base_name == "backup_meta.json" {
            continue;
        }
        if !matches!(base_name, "stats.db" | "games.json" | "config.json") {
            continue;
        }
        if entry.size() > MAX_RESTORE_ENTRY_BYTES {
            return Err(format!("Backup entry {base_name} exceeds maximum allowed size."));
        }
        let mut bytes = Vec::with_capacity(entry.size().min(16 * 1024 * 1024) as usize);
        entry
            .by_ref()
            .take(MAX_RESTORE_ENTRY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Failed reading {base_name} from ZIP: {e}"))?;
        if bytes.len() as u64 > MAX_RESTORE_ENTRY_BYTES {
            return Err(format!("Backup entry {base_name} exceeds maximum allowed size."));
        }

        // Validate file contents strictly before accepting
        match base_name {
            "games.json" => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|_| "games.json is not valid UTF-8.".to_string())?;
                let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
                let parsed: Value = serde_json::from_str(trimmed)
                    .map_err(|e| format!("games.json is not valid JSON: {e}"))?;
                if !parsed.is_array() {
                    return Err("games.json must contain a JSON array.".to_string());
                }
            }
            "config.json" => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|_| "config.json is not valid UTF-8.".to_string())?;
                let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
                let parsed: Value = serde_json::from_str(trimmed)
                    .map_err(|e| format!("config.json is not valid JSON: {e}"))?;
                if !parsed.is_object() {
                    return Err("config.json must contain a JSON object.".to_string());
                }
            }
            "stats.db" => {
                if bytes.len() < SQLITE_HEADER.len() || &bytes[..SQLITE_HEADER.len()] != SQLITE_HEADER
                {
                    return Err("stats.db is not a valid SQLite database.".to_string());
                }
            }
            _ => unreachable!(),
        }

        let staged_path = staging_dir.join(base_name);
        fs::write(&staged_path, &bytes)
            .map_err(|e| format!("Could not stage {base_name}: {e}"))?;

        if base_name == "stats.db" {
            let conn = Connection::open_with_flags(&staged_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| format!("stats.db failed SQLite open check: {e}"))?;
            let check: String = conn
                .query_row("PRAGMA quick_check", [], |r| r.get(0))
                .map_err(|e| format!("stats.db integrity check failed: {e}"))?;
            if !check.eq_ignore_ascii_case("ok") {
                return Err(format!("stats.db integrity check returned: {check}"));
            }
            let _: i64 = conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
                .map_err(|e| format!("stats.db is missing the sessions table: {e}"))?;
        }

        if !extracted.iter().any(|x| x == base_name) {
            extracted.push(base_name.to_string());
        }
    }

    if extracted.is_empty() {
        return Err(
            "Archive does not contain any Hygger Presence data files (stats.db, games.json, config.json)."
                .to_string(),
        );
    }

    Ok(extracted)
}

/// Validate a `.zip` backup, create an automatic pre-restore safety snapshot first, and
/// restore all validated files into `base_dir` while `StatsStore` is safely closed.
pub fn restore_backup_zip_in(
    base_dir: &Path,
    stats: &StatsStore,
    zip_path: &Path,
) -> Result<RestoreBackupSummary, String> {
    let dir = backups_dir_in(base_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create backups directory: {e}"))?;

    let stage_dir = dir.join(format!(
        ".restore-stage-{}-{}",
        std::process::id(),
        unique_stamp()
    ));

    let res = (|| -> Result<RestoreBackupSummary, String> {
        // 1. Validate archive completely BEFORE modifying anything
        let restored_files = validate_and_extract_zip(zip_path, &stage_dir)?;

        // 2. Create automatic pre-restore safety backup if live data exists
        let has_live = ["stats.db", "games.json", "config.json"]
            .iter()
            .any(|f| base_dir.join(f).is_file());
        let safety_backup_path = if has_live {
            let stamp = Local::now().format("%Y%m%d-%H%M%S-%f");
            let safety_zip = dir.join(format!("pre-restore-{stamp}.zip"));
            create_backup_zip_in(base_dir, stats, &safety_zip)?;
            debug_log(&format!(
                "pre-restore safety backup saved: {}",
                safety_zip.display()
            ));
            Some(safety_zip.to_string_lossy().into_owned())
        } else {
            None
        };

        // Stage on the same volume. An unsuccessful rename leaves the old file intact.
        let copy_res: Result<(), String> = stats.with_closed(|| -> Result<(), String> {
            if restored_files.iter().any(|name| name == "stats.db") {
                crate::store::ensure_no_journals(base_dir)?;
            }
            for fname in &restored_files {
                fs::rename(stage_dir.join(fname), base_dir.join(fname))
                    .map_err(|e| format!("Failed to restore {fname}: {e}"))?;
            }
            Ok(())
        })?;
        copy_res?;

        Ok(RestoreBackupSummary {
            restored_files,
            safety_backup_path,
        })
    })();

    let _ = fs::remove_dir_all(&stage_dir);
    res
}

/// Spawn a non-blocking background thread to check and create today's daily auto-backup
/// off the main UI startup path.
pub fn spawn_daily_auto_backup(stats: Arc<StatsStore>) {
    let _ = std::thread::Builder::new()
        .name("hygger-daily-backup".to_string())
        .spawn(move || {
            // Yield briefly so initial window paint and engine scan have zero I/O contention
            std::thread::sleep(Duration::from_millis(1500));
            let today = Local::now().format("%Y-%m-%d").to_string();
            if let Err(err) = run_daily_auto_backup_in(&APP_DIR, &stats, &today) {
                debug_log(&format!("daily auto-backup skipped/failed: {err}"));
            }
        });
}
