pub mod backup;
pub mod core;
pub mod desktop;
pub mod detector;
pub mod discord_rpc;
pub mod egs_webview;
pub mod emulators;
pub mod engine;
pub mod folder_import;
pub mod hotkey;
pub mod i18n;
pub mod img_protocol;
pub mod ratings;
pub mod screenshot;
pub mod single_instance;
pub mod stats;
pub mod store;
pub mod texthook;
mod tool_updates;
mod update_policy;
pub mod tray;
pub mod updater;
pub mod vndb;
pub mod winapi;
pub mod winframe;
mod wordcount;
mod serial;
mod watchdog;

use crate::backup::{BackupStatus, RestoreBackupSummary};
use crate::desktop::{FileFilterSpec, LeProfile};
use crate::emulators::DetectedEmulatorResult;
use crate::engine::{
    Engine, EngineService, EngineStateSnapshot, RouteInput, RouteRow, RunningGameEntry,
};
use crate::hotkey::HotkeyService;
use crate::i18n::{I18n, LanguageInfo};
use crate::ratings::BulkRatingsResult;
use crate::screenshot::{
    GameShotFolder, ScreenshotStore, ScreenshotWatcher, ShotFileInfo,
};
use crate::single_instance::{InstanceGuard, LaunchOptions, SingleInstanceStatus};
use crate::stats::{
    DayGameStat, DayStat, GameStat, HeatmapStats, MergedSessionsPage, MonthStat, SessionRow,
    StatsStore, TotalStat,
};
use crate::store::DataSummary;
use crate::texthook::config::{
    upsert_game_profile_in_list, GameHookProfile, HookHostSettings, TextHookSettings,
};
use crate::texthook::history::{default_history_dir, HistoryPage};
use crate::texthook::installer::{default_hook_dir, RuntimeInstallStatus};
use crate::texthook::jiten;
use crate::texthook::stats::{HookAnalyticsSnapshot, HookLogEntry, ProgressMode};
use crate::texthook::{TextHookService, TextHookSnapshot};
use crate::tray::TrayController;
use crate::updater::{DownloadUpdateResult, PendingUpdateStore};
use crate::vndb::{CoverDownloader, UserEntryResult, UserListResult};
use crate::winframe::{LogicalRect, WindowStateTracker};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

// Tauri sync commands run on the Windows message pump. Keep both blocking
// work and waits for the single-owner services off that pump and async executors.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|err| err.to_string())
}

#[derive(Debug, Clone, Default)]
pub struct BgmReconcileEntry {
    pub cleared_from: Option<String>,
    pub checked_authed: Option<bool>,
}

pub struct AppState {
    quitting: AtomicBool,
    exit_ready: AtomicBool,
    pub stats: Arc<StatsStore>,
    pub i18n: I18n,
    pub engine_service: Arc<EngineService>,
    pub hotkey_service: Arc<HotkeyService>,
    pub texthook: Arc<TextHookService>,
    pub shot_watcher: Mutex<Option<Arc<ScreenshotWatcher>>>,
    pub pending_update: Arc<PendingUpdateStore>,
    pub tray: Arc<TrayController>,
    pub window_tracker: Arc<WindowStateTracker>,
    pub bulk_ratings_cancel: Arc<AtomicBool>,
    pub user_list_cancel: Arc<AtomicBool>,
    pub folder_import_cancel: Arc<AtomicBool>,
    pub bgm_reconcile: Arc<Mutex<HashMap<engine::GameKey, BgmReconcileEntry>>>,
    pub _instance_guard: Option<InstanceGuard>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub github_repo: String,
    pub app_dir: String,
    pub install_dir: String,
    pub debug_enabled: bool,
    pub debug_env_enabled: bool,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: core::APP_VERSION.to_string(),
        github_repo: core::GITHUB_REPO.to_string(),
        app_dir: core::APP_DIR.to_string_lossy().into_owned(),
        install_dir: core::INSTALL_DIR.to_string_lossy().into_owned(),
        debug_enabled: core::is_debug_enabled(),
        debug_env_enabled: *core::DEBUG_ENV_DEFAULT,
    }
}

#[tauri::command]
fn set_debug_enabled(enabled: bool) {
    core::set_debug_enabled(enabled);
}

#[tauri::command]
fn format_time_cmd(seconds: f64, fmt: Option<String>) -> String {
    core::format_time(seconds, fmt.as_deref())
}

#[tauri::command]
fn parse_time_input_cmd(text: String) -> i64 {
    core::parse_time_input(&text)
}

#[tauri::command]
async fn list_system_fonts_cmd() -> Vec<String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(desktop::list_installed_fonts)
            .await
            .unwrap_or_default()
    }
    #[cfg(not(windows))]
    Vec::new()
}

#[tauri::command]
async fn load_config_cmd() -> Result<Value, String> {
    blocking(move || {
        store::load_config()
    }).await
}

#[tauri::command]
async fn save_config_cmd(
    config: Value,
    app: AppHandle,
) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let saved = config.clone();
        let th_sync = state.engine_service.engine.call(move |eng| {
            let config = saved;
            store::save_config(&config)?;
            let cid = config
                .get("client_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            eng.client_id = cid.clone();
            eng.rpc.set_client_id(cid);
            if let Some(t) = config.get("templates") {
                if t.is_object() {
                    eng.templates = t.clone();
                }
            }
            if let Some(p) = config.get("presence") {
                if p.is_object() {
                    eng.opts = p.clone();
                }
            }
            if let Some(idle) = config.get("idle_seconds").and_then(Value::as_f64) {
                eng.set_idle_seconds(idle);
            }
            if let Some(rt) = config.get("record_time").and_then(Value::as_bool) {
                eng.set_record_time(rt);
            }
            if let Some(stop_fin) = config
                .get("stop_counting_finished_games")
                .and_then(Value::as_bool)
            {
                eng.set_stop_counting_finished_games(stop_fin);
            }
            if let Some(dbg) = config.get("debug_log").and_then(Value::as_bool) {
                core::set_debug_enabled(dbg);
            }
            ratings::set_runtime_bangumi_token(&store::extract_bangumi_token(&config));
            eng.config = config.clone();
            eng.refresh_active_preview();
            eng.wake_for_new_settings();
            Ok::<_, String>((eng.status.clone(), eng.effective_record_time(), eng.idle_seconds))
        })?;

        state
            .texthook
            .on_engine_status_change(th_sync.0.as_deref(), th_sync.1, th_sync.2, 0.0);

        // Sync hotkey & screenshot watcher root with updated config
        let spec = config
            .get("screenshot")
            .and_then(|s| s.get("hotkey"))
            .and_then(Value::as_str)
            .unwrap_or("");
        state.hotkey_service.set_hotkey_spec(spec);
        let shot_root = screenshot::CaptureOptions::from_config(&config)
            .base_dir
            .unwrap_or_else(screenshot::default_base_dir);
        let watcher = state.shot_watcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(watcher) = watcher {
            watcher.set_root(shot_root);
        }
        if config.get("texthook").is_some() {
            let th_settings = TextHookSettings::from_config(&config);
            let _ = state.texthook.update_settings(th_settings);
        }
        state.tray.refresh(&app);
        Ok(())
    }).await?
}

#[tauri::command]
async fn update_config_section_cmd(section: String, values: Value, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            store::update_config_section(&section, &values)?;
            let current = &mut eng.config[&section];
            if !current.is_object() { *current = json!({}); }
            if let (Some(dest), Some(patch)) = (current.as_object_mut(), values.as_object()) {
                dest.extend(patch.clone());
            }
            ratings::set_runtime_bangumi_token(&store::extract_bangumi_token(&eng.config));
            Ok(())
        })
    }).await?
}

#[tauri::command]
async fn load_games_cmd() -> Result<Vec<Value>, String> {
    blocking(move || {
        store::load_games()
    }).await
}

// A switch can bank time for the previous game after React captured its list.
// Only an explicit time edit may replace an existing engine total.
fn preserve_banked_totals(
    current: &[Value],
    incoming: &mut [Value],
    edited_total_index: Option<usize>,
) -> Vec<(usize, f64)> {
    // The hook service also updates profiles independently of the library draft.
    let mut originals = HashMap::with_capacity(current.len());
    for game in current {
        // Avoid assigning one duplicate's playtime to another.
        originals.entry(engine::game_key(game))
            .and_modify(|v| *v = None)
            .or_insert(Some(game));
    }
    let mut corrections = Vec::new();
    for (index, game) in incoming.iter_mut().enumerate() {
        let Some(&Some(original)) = originals.get(&engine::game_key(game)) else { continue };
        if let Some(profile) = original.get("texthook") {
            game["texthook"] = profile.clone();
        }
        if Some(index) == edited_total_index { continue; }
        if let Some(total) = original.get("total_seconds").and_then(Value::as_f64) {
            if game.get("total_seconds").and_then(Value::as_f64) != Some(total) {
                engine::set_game_f64(game, "total_seconds", total);
                corrections.push((index, total));
            }
        }
    }
    corrections
}

#[test]
fn stale_library_save_preserves_switched_game_and_manual_edit() {
    let current = [
        json!({"title":"A","exe":"a.exe","total_seconds":11.75}),
        json!({"title":"B","exe":"b.exe","total_seconds":40,"texthook":{"codepage":950}}),
    ];
    let mut incoming = [
        json!({"title":"B","exe":"b.exe","total_seconds":15}),
        json!({"title":"A","exe":"a.exe","total_seconds":10}),
        json!({"title":"C","exe":"c.exe","total_seconds":3}),
    ];
    assert_eq!(preserve_banked_totals(&current, &mut incoming, Some(0)), vec![(1, 11.75)]);
    assert_eq!(incoming[0]["texthook"]["codepage"], 950);
    assert_eq!(incoming[0]["total_seconds"], 15);
    assert_eq!(incoming[1]["total_seconds"], 11.75);
    assert_eq!(incoming[2]["total_seconds"], 3);
}

fn record_bgm_reconcile_entries(
    map: &mut HashMap<engine::GameKey, BgmReconcileEntry>,
    game: &Value,
    info: &Value,
) {
    let bgm_cleared = info
        .get("bangumi_cleared")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let checked_authed = info.get("bangumi_checked_authed").and_then(Value::as_bool);
    let fresh_id = ratings::parse_bangumi_id(
        info.get("bangumi_id").and_then(Value::as_str).unwrap_or(""),
    );
    let key = engine::game_key(game);
    if bgm_cleared {
        let cleared_from = info
            .get("bangumi_cleared_from")
            .and_then(Value::as_str)
            .map(ratings::parse_bangumi_id)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let gbid = ratings::parse_bangumi_id(
                    game.get("bangumi_id").and_then(Value::as_str).unwrap_or(""),
                );
                (!gbid.is_empty()).then_some(gbid)
            });
        map.insert(
            key,
            BgmReconcileEntry {
                cleared_from,
                checked_authed,
            },
        );
    } else if !fresh_id.is_empty() || checked_authed.is_some() {
        let entry = map.entry(key).or_default();
        if !fresh_id.is_empty() {
            entry.cleared_from = None;
        }
        if checked_authed.is_some() {
            entry.checked_authed = checked_authed;
        }
    }
}

fn reconcile_bangumi_on_save(
    current: &[Value],
    incoming: &mut [Value],
    reconcile: &mut HashMap<engine::GameKey, BgmReconcileEntry>,
) {
    let mut originals = HashMap::with_capacity(current.len());
    for game in current {
        originals
            .entry(engine::game_key(game))
            .and_modify(|v| *v = None)
            .or_insert(Some(game));
    }
    for game in incoming.iter_mut() {
        let key = engine::game_key(game);
        let incoming_bid = ratings::parse_bangumi_id(
            game.get("bangumi_id").and_then(Value::as_str).unwrap_or(""),
        );
        let mut clear_stale_reconcile = false;
        if let Some(entry) = reconcile.get(&key) {
            if let Some(ref bad_id) = entry.cleared_from {
                if !bad_id.is_empty() && incoming_bid == *bad_id {
                    if let Some(obj) = game.as_object_mut() {
                        obj.insert("bangumi_id".to_string(), json!(""));
                        obj.insert("bangumi_url".to_string(), json!(""));
                        obj.insert("bangumi_checked_id".to_string(), json!(""));
                        obj.insert("bangumi_rating".to_string(), json!("N/A"));
                        obj.insert("bangumi_rank".to_string(), json!("N/A"));
                        obj.insert("bangumi_votes".to_string(), json!("N/A"));
                    }
                } else if !incoming_bid.is_empty() && incoming_bid != *bad_id {
                    // User explicitly entered a different Bangumi ID; stop overriding.
                    clear_stale_reconcile = true;
                }
            }
            if !clear_stale_reconcile {
                if let Some(authed) = entry.checked_authed {
                    if let Some(obj) = game.as_object_mut() {
                        obj.insert("bangumi_checked_authed".to_string(), json!(authed));
                    }
                }
            }
        } else if let Some(&Some(original)) = originals.get(&key) {
            if game.get("bangumi_checked_authed").is_none() {
                let orig_bid = ratings::parse_bangumi_id(
                    original
                        .get("bangumi_id")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                if incoming_bid == orig_bid {
                    if let Some(orig_authed) =
                        original.get("bangumi_checked_authed").and_then(Value::as_bool)
                    {
                        if let Some(obj) = game.as_object_mut() {
                            obj.insert("bangumi_checked_authed".to_string(), json!(orig_authed));
                        }
                    }
                }
            }
        }
        if clear_stale_reconcile {
            reconcile.remove(&key);
        }
    }
}

#[tauri::command]
async fn save_games_cmd(
    mut games: Vec<Value>,
    edited_total_index: Option<usize>,
    app: AppHandle,
) -> Result<Vec<(usize, f64)>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let reconcile_arc = Arc::clone(&state.bgm_reconcile);
        let (corrections, th_sync) = state.engine_service.engine.call(move |eng| {
            let now = engine::unix_now();
            let was_effective = eng.flush_before_games_update(&games, now);
            let corrections = preserve_banked_totals(&eng.games, &mut games, edited_total_index);
            {
                let mut rec = reconcile_arc.lock().unwrap_or_else(|e| e.into_inner());
                reconcile_bangumi_on_save(&eng.games, &mut games, &mut rec);
            }
            store::save_games(&games)?;
            eng.games = games;
            eng.sync_session_bounds();
            eng.sample_clock(Some(now));
            eng.invalidate_scan_cache();
            eng.reconcile_after_games_update(was_effective, now);
            eng.refresh_active_preview();
            Ok::<_, String>((
                corrections,
                (eng.status.clone(), eng.effective_record_time(), eng.idle_seconds),
            ))
        })?;
        state
            .texthook
            .on_engine_status_change(th_sync.0.as_deref(), th_sync.1, th_sync.2, 0.0);
        Ok(corrections)
    }).await?
}

#[tauri::command]
async fn data_summary_cmd() -> Result<DataSummary, String> {
    blocking(move || {
        store::data_summary()
    }).await
}

#[tauri::command]
async fn import_legacy_cmd(app: AppHandle) -> Result<Vec<String>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.with_closed(store::import_legacy)
    }).await?
}

#[tauri::command]
async fn import_file_cmd(path: String, app: AppHandle) -> Result<Option<String>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.with_closed(|| store::import_file(&PathBuf::from(path)))
    }).await?
}

#[tauri::command]
async fn startup_enabled_cmd() -> Result<bool, String> {
    blocking(move || {
        store::startup_enabled()
    }).await
}

#[tauri::command]
async fn startup_target_cmd() -> Result<Option<String>, String> {
    blocking(move || {
        store::startup_target().map(|p| p.to_string_lossy().into_owned())
    }).await
}

#[tauri::command]
async fn set_startup_cmd(enabled: bool) -> Result<bool, String> {
    blocking(move || {
        store::set_startup(enabled)
    }).await
}

#[derive(Debug, Clone, Serialize)]
pub struct StartupStatusInfo {
    pub enabled: bool,
    pub target: Option<String>,
    pub exists: bool,
    pub current_exe: String,
}

#[tauri::command]
async fn startup_status_cmd() -> Result<StartupStatusInfo, String> {
    blocking(move || {
        let enabled = store::startup_enabled();
        let target = if enabled { store::startup_target() } else { None };
        let exists = target.as_ref().is_some_and(|p| p.exists());
        let current_exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok().or(Some(p)))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        StartupStatusInfo {
            enabled,
            target: target.map(|p| p.to_string_lossy().into_owned()),
            exists,
            current_exe,
        }
    }).await
}

#[derive(Debug, Clone, Serialize)]
pub struct ReloadDataResult {
    pub config: Value,
    pub games: Vec<Value>,
    pub summary: DataSummary,
    pub engine_state: EngineStateSnapshot,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreBackupResult {
    pub restored_files: Vec<String>,
    pub safety_backup_path: Option<String>,
    pub reload: ReloadDataResult,
}

fn reload_state_from_disk(
    app: &AppHandle,
    state: &AppState,
    reopen_stats: bool,
) -> Result<ReloadDataResult, String> {
    if reopen_stats {
        state.stats.with_closed(|| ())?;
    }
    let (fresh_cfg, fresh_games, summary, engine_state) = state.engine_service.engine.call(|eng| {
        let fresh_cfg = store::load_config();
        let fresh_games = store::load_games();
        let summary = store::data_summary();
        let cid = fresh_cfg
            .get("client_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        eng.client_id = cid.clone();
        eng.rpc.set_client_id(cid);
        if let Some(t) = fresh_cfg.get("templates") {
            if t.is_object() {
                eng.templates = t.clone();
            }
        }
        if let Some(p) = fresh_cfg.get("presence") {
            if p.is_object() {
                eng.opts = p.clone();
            }
        }
        if let Some(idle) = fresh_cfg.get("idle_seconds").and_then(Value::as_f64) {
            eng.set_idle_seconds(idle);
        }
        if let Some(rt) = fresh_cfg.get("record_time").and_then(Value::as_bool) {
            eng.set_record_time(rt);
        }
        if let Some(stop_fin) = fresh_cfg
            .get("stop_counting_finished_games")
            .and_then(Value::as_bool)
        {
            eng.set_stop_counting_finished_games(stop_fin);
        }
        if let Some(dbg) = fresh_cfg.get("debug_log").and_then(Value::as_bool) {
            core::set_debug_enabled(dbg);
        }
        ratings::set_runtime_bangumi_token(&store::extract_bangumi_token(&fresh_cfg));
        let now = engine::unix_now();
        let was_effective = eng.flush_before_games_update(&fresh_games, now);
        eng.config = fresh_cfg.clone();
        eng.games = fresh_games.clone();
        eng.sync_session_bounds();
        eng.sample_clock(Some(now));
        eng.stats_changed();
        eng.invalidate_scan_cache();
        eng.reconcile_after_games_update(was_effective, now);
        eng.refresh_active_preview();
        eng.wake_for_new_settings();
        (fresh_cfg, fresh_games, summary, eng.state_snapshot())
    });

    state.bgm_reconcile.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let spec = fresh_cfg
        .get("screenshot")
        .and_then(|s| s.get("hotkey"))
        .and_then(Value::as_str)
        .unwrap_or("");
    state.hotkey_service.set_hotkey_spec(spec);
    state.tray.refresh(app);

    let watcher = state.shot_watcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(watcher) = watcher {
        watcher.set_root(
            screenshot::CaptureOptions::from_config(&fresh_cfg)
                .base_dir
                .unwrap_or_else(screenshot::default_base_dir),
        );
    }
    state.texthook.on_engine_status_change(
        engine_state.status.as_deref(),
        engine_state.record_time && !engine_state.time_suppressed_finished,
        engine_state.idle_seconds,
        engine_state.idle_rollback_seconds,
    );
    state.texthook.reload_analytics_from_db();
    Ok(ReloadDataResult {
        config: fresh_cfg,
        games: fresh_games,
        summary,
        engine_state,
    })
}

#[tauri::command]
async fn reload_data_cmd(app: AppHandle) -> Result<ReloadDataResult, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        reload_state_from_disk(&app, &state, true)
    }).await?
}

#[tauri::command]
async fn backup_status_cmd() -> Result<BackupStatus, String> {
    blocking(move || {
        backup::backup_status()
    }).await
}

#[tauri::command]
async fn backup_open_folder_cmd() -> Result<bool, String> {
    blocking(move || {
        let dir = backup::backups_dir();
        let _ = std::fs::create_dir_all(&dir);
        screenshot::open_folder(&dir)
    }).await
}

#[tauri::command]
async fn backup_export_zip_cmd(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    // Flush any active reading segment & Text Hook reading analytics so exported backup is up-to-the-second.
    let engine = state.engine_service.engine.clone();
    let hook = state.texthook.clone();
    let stats = Arc::clone(&state.stats);
    let owner = main_window_hwnd(&app);
    let stamp = chrono::Local::now().format("%Y-%m-%d").to_string();
    tauri::async_runtime::spawn_blocking(move || {
        engine.call(|eng| eng.flush_open_segment(None));
        hook.flush_analytics_now();
        let bytes = backup::build_backup_zip_bytes_in(&core::APP_DIR, &stats)?;
        #[cfg(windows)]
        return desktop::save_export(
            owner,
            format!("hygger-backup-{stamp}.zip"),
            "zip",
            &bytes,
        );
        #[cfg(not(windows))]
        {
            let _ = (owner, bytes);
            Err("Windows save dialog unavailable".into())
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn backup_restore_zip_cmd(
    zip_path: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<RestoreBackupResult, String> {
    let stats = Arc::clone(&state.stats);
    let path = PathBuf::from(zip_path);
    let summary: RestoreBackupSummary =
        tauri::async_runtime::spawn_blocking(move || {
            backup::restore_backup_zip_in(&core::APP_DIR, &stats, &path)
        })
        .await
        .map_err(|e| e.to_string())??;

    // Reload engine, config, games, hotkeys, watcher, and tray cleanly from restored files.
    let reload = blocking(move || reload_state_from_disk(&app, &app.state::<AppState>(), false)).await??;
    Ok(RestoreBackupResult {
        restored_files: summary.restored_files,
        safety_backup_path: summary.safety_backup_path,
        reload,
    })
}

#[tauri::command]
async fn launch_game_cmd(game: Value, launcher: Option<Value>) -> Result<(), String> {
    blocking(move || {
        desktop::launch_game(&game, launcher.as_ref())
    }).await?
}

#[tauri::command]
async fn open_url_cmd(url: String) -> Result<(), String> {
    blocking(move || {
        desktop::open_url(&url)
    }).await?
}

#[tauri::command]
async fn open_in_folder_cmd(path: String) -> Result<(), String> {
    blocking(move || {
        desktop::open_in_folder(&path)
    }).await?
}

#[tauri::command]
async fn open_data_folder_cmd() -> Result<bool, String> {
    blocking(move || {
        screenshot::open_folder(&core::APP_DIR)
    }).await
}

#[tauri::command]
async fn read_le_profiles_cmd(le_path: String) -> Result<Vec<LeProfile>, String> {
    blocking(move || {
        desktop::read_le_profiles(&le_path)
    }).await
}

fn main_window_hwnd(app: &AppHandle) -> Option<isize> {
    #[cfg(windows)]
    {
        app.get_webview_window("main")
            .and_then(|w| w.hwnd().ok())
            .map(|h| h.0 as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        None
    }
}

#[tauri::command]
async fn pick_file_cmd(
    title: Option<String>,
    initial_dir: Option<String>,
    filters: Option<Vec<FileFilterSpec>>,
    app: AppHandle,
) -> Result<Option<String>, String> {
    let hwnd = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        desktop::pick_file(
            title.unwrap_or_default(),
            initial_dir,
            filters.unwrap_or_default(),
            hwnd,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_files_cmd(
    title: Option<String>,
    initial_dir: Option<String>,
    filters: Option<Vec<FileFilterSpec>>,
    app: AppHandle,
) -> Result<Vec<String>, String> {
    let hwnd = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        desktop::pick_files(
            title.unwrap_or_default(),
            initial_dir,
            filters.unwrap_or_default(),
            hwnd,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_folder_cmd(
    title: Option<String>,
    initial_dir: Option<String>,
    app: AppHandle,
) -> Result<Option<String>, String> {
    let hwnd = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        desktop::pick_folder(title.unwrap_or_default(), initial_dir, hwnd)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn i18n_languages_cmd() -> Vec<LanguageInfo> {
    i18n::available_languages()
}

#[tauri::command]
async fn i18n_get_language_cmd(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.i18n.language()
    }).await
}

#[tauri::command]
async fn i18n_set_language_cmd(code: String, app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let lang = state.i18n.set_language(&code);
        state.tray.refresh(&app);
        lang
    }).await
}

#[tauri::command]
async fn i18n_get_table_cmd(
    code: Option<String>,
    app: AppHandle,
) -> Result<HashMap<String, String>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.i18n.get_table(code.as_deref())
    }).await
}

#[tauri::command]
async fn i18n_reload_cmd(app: AppHandle) -> Result<usize, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let count = state.i18n.reload_locales();
        state.tray.refresh(&app);
        count
    }).await
}

#[tauri::command]
async fn i18n_tr_cmd(text: String, app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.i18n.tr(&text)
    }).await
}

// ====================== ENGINE & EMULATOR COMMANDS ======================

#[tauri::command]
async fn engine_state_cmd(app: AppHandle) -> Result<EngineStateSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.sample_clock(None);
            eng.state_snapshot()
        })
    }).await
}

#[tauri::command]
async fn engine_set_presence_enabled_cmd(
    enabled: bool,
    app: AppHandle,
) -> Result<EngineStateSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let snap = {
            state.engine_service.engine.call(move |eng| {
                eng.set_presence_enabled(enabled);
                eng.state_snapshot()
            })
        };
        state.tray.refresh(&app);
        snap
    }).await
}

#[tauri::command]
async fn engine_set_record_time_cmd(
    enabled: bool,
    app: AppHandle,
) -> Result<EngineStateSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let snap = {
            state.engine_service.engine.call(move |eng| {
                eng.set_record_time(enabled);
                eng.state_snapshot()
            })
        };
        state.texthook.on_engine_status_change(
            snap.status.as_deref(),
            snap.record_time && !snap.time_suppressed_finished,
            snap.idle_seconds,
            snap.idle_rollback_seconds,
        );
        state.tray.refresh(&app);
        snap
    }).await
}

#[tauri::command]
async fn engine_set_idle_seconds_cmd(seconds: f64, app: AppHandle) -> Result<u64, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.set_idle_seconds(seconds)
        })
    }).await
}

#[tauri::command]
async fn engine_set_pin_cmd(exe_path: Option<String>, app: AppHandle) -> Result<EngineStateSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.set_pin(exe_path);
            eng.tick();
            eng.state_snapshot()
        })
    }).await
}

#[tauri::command]
async fn engine_clear_now_cmd(app: AppHandle) -> Result<EngineStateSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.clear_now();
            eng.state_snapshot()
        })
    }).await
}

#[tauri::command]
async fn engine_reset_presence_cmd(app: AppHandle) -> Result<EngineStateSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.reset_presence();
            eng.state_snapshot()
        })
    }).await
}

#[tauri::command]
async fn engine_running_games_cmd(app: AppHandle) -> Result<Vec<RunningGameEntry>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.running_games()
        })
    }).await
}

#[tauri::command]
async fn engine_ensure_presence_cmd(app: AppHandle) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.ensure_presence()
        })
    }).await
}

#[tauri::command]
async fn engine_debug_state_cmd(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.debug_state()
        })
    }).await
}

#[tauri::command]
async fn engine_flush_open_segment_cmd(app: AppHandle) -> Result<Option<f64>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.flush_open_segment(None)
        })
    }).await
}

#[tauri::command]
async fn engine_pending_seconds_cmd(app: AppHandle) -> Result<(f64, Option<Value>), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.pending_seconds(None)
        })
    }).await
}

#[tauri::command]
async fn engine_routes_cmd(game_idx: usize, app: AppHandle) -> Result<Vec<RouteRow>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.games
                .get(game_idx)
                .map(Engine::routes)
                .unwrap_or_default()
        })
    }).await
}

#[tauri::command]
async fn engine_add_route_cmd(
    game_idx: usize,
    name: String,
    seconds: f64,
    acc: Option<f64>,
    order: Option<i64>,
    count: Option<bool>,
    category: Option<String>,
    app: AppHandle,
) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.add_route(
                game_idx,
                &name,
                seconds,
                acc,
                order,
                count.unwrap_or(true),
                category.as_deref().unwrap_or(""),
            )
        })
    }).await
}

#[tauri::command]
async fn engine_rename_route_cmd(
    game_idx: usize,
    old_name: String,
    new_name: String,
    seconds: Option<f64>,
    acc: Option<f64>,
    app: AppHandle,
) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.rename_route(game_idx, &old_name, &new_name, seconds, acc)
        })
    }).await
}

#[tauri::command]
async fn engine_set_all_routes_cmd(
    game_idx: usize,
    rows: Vec<RouteInput>,
    app: AppHandle,
) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            eng.set_all_routes(game_idx, &rows)
        })
    }).await
}

#[tauri::command]
async fn engine_routes_for_game_cmd(game: Value, app: AppHandle) -> Result<Vec<RouteRow>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            let matched = eng
                .games
                .iter()
                .find(|g| engine::same_game(g, &game))
                .unwrap_or(&game);
            Engine::routes(matched)
        })
    }).await
}

#[tauri::command]
async fn engine_set_all_routes_for_game_cmd(
    game: Value,
    rows: Vec<RouteInput>,
    app: AppHandle,
) -> Result<Option<Vec<RouteRow>>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.engine_service.engine.call(move |eng| {
            let idx = eng
                .games
                .iter()
                .position(|g| engine::same_game(g, &game))?;
            if !eng.set_all_routes(idx, &rows) {
                return None;
            }
            eng.games.get(idx).map(Engine::routes)
        })
    }).await
}

#[tauri::command]
fn normalize_title_id_cmd(emu_key: String, raw: String) -> String {
    emulators::normalize_title_id(&emu_key, &raw)
}

#[tauri::command]
async fn detect_running_emulator_cmd(emu_key: String) -> Result<DetectedEmulatorResult, String> {
    blocking(move || {
        emulators::detect_running_emulator(&emu_key)
    }).await
}

// ====================== STATS COMMANDS ======================

#[tauri::command]
async fn share_export_cmd(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<Option<String>, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("Expected binary data".into()) };
    let action = request.headers().get("x-export").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let date = request.headers().get("x-date").and_then(|v| v.to_str().ok()).unwrap_or("");
    let date = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|e| e.to_string())?;
    let bytes = bytes.clone();
    let owner = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        if action == "copy" {
            let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                .map_err(|e| e.to_string())?.into_rgba8();
            let frame = screenshot::RgbaFrame::new(img.width(), img.height(), img.into_raw())
                .ok_or("Invalid image dimensions")?;
            screenshot::copy_rgba_to_clipboard(&frame)?;
            return Ok(None);
        }
        if !matches!(action.as_str(), "png" | "csv") { return Err("Unknown export".into()); }
        #[cfg(windows)]
        return desktop::save_export(owner, format!("hygger-stats-{date}.{action}"), &action, &bytes);
        #[cfg(not(windows))]
        Err("Windows save dialog unavailable".into())
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn stats_total_cmd(
    day_from: String,
    day_to: String,
    merge_gap_minutes: Option<i64>,
    app: AppHandle,
) -> Result<TotalStat, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let (seconds, sessions) = state.stats.total(&day_from, &day_to);
        let merged_sessions = merge_gap_minutes
            .filter(|&g| g > 0)
            .map(|gap| state.stats.count_merged_sessions(&day_from, &day_to, None, None, gap) as i64);
        TotalStat {
            seconds,
            sessions,
            merged_sessions,
        }
    }).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn stats_merged_sessions_cmd(
    day_from: String,
    day_to: String,
    gap_minutes: i64,
    limit: Option<i64>,
    title: Option<String>,
    vndb_id: Option<String>,
    query: Option<String>,
    offset: Option<i64>,
    app: AppHandle,
) -> Result<MergedSessionsPage, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.merged_sessions(
            &day_from,
            &day_to,
            title.as_deref(),
            vndb_id.as_deref(),
            query.as_deref(),
            gap_minutes,
            limit,
            offset.unwrap_or(0),
        )
    }).await
}

#[tauri::command]
async fn stats_by_day_cmd(
    day_from: String,
    day_to: String,
    app: AppHandle,
) -> Result<Vec<DayStat>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.by_day(&day_from, &day_to)
    }).await
}

#[tauri::command]
async fn stats_by_day_game_cmd(
    day_from: String,
    day_to: String,
    app: AppHandle,
) -> Result<Vec<DayGameStat>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.by_day_game(&day_from, &day_to)
    }).await
}

#[tauri::command]
async fn stats_by_month_cmd(
    day_from: String,
    day_to: String,
    app: AppHandle,
) -> Result<Vec<MonthStat>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.by_month(&day_from, &day_to)
    }).await
}

#[tauri::command]
async fn stats_by_game_cmd(
    day_from: String,
    day_to: String,
    limit: Option<i64>,
    app: AppHandle,
) -> Result<Vec<GameStat>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.by_game(&day_from, &day_to, limit.unwrap_or(60))
    }).await
}

#[tauri::command]
async fn stats_sessions_cmd(
    day_from: String,
    day_to: String,
    limit: Option<i64>,
    title: Option<String>,
    vndb_id: Option<String>,
    offset: Option<i64>,
    app: AppHandle,
) -> Result<Vec<SessionRow>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.sessions(
            &day_from,
            &day_to,
            limit,
            title.as_deref(),
            vndb_id.as_deref(),
            offset.unwrap_or(0),
        )
    }).await
}

#[tauri::command]
async fn stats_count_sessions_cmd(
    day_from: String,
    day_to: String,
    title: Option<String>,
    vndb_id: Option<String>,
    app: AppHandle,
) -> Result<i64, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state
            .stats
            .count_sessions(&day_from, &day_to, title.as_deref(), vndb_id.as_deref())
    }).await
}

#[tauri::command]
async fn stats_first_day_cmd(app: AppHandle) -> Result<Option<String>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.first_day()
    }).await
}

#[tauri::command]
async fn stats_heatmap_cmd(
    day_from: String,
    day_to: String,
    today: String,
    app: AppHandle,
) -> Result<HeatmapStats, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.heatmap(&day_from, &day_to, &today)
    }).await
}

#[tauri::command]
async fn stats_last_read_cmd(app: AppHandle) -> Result<HashMap<String, String>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.last_read()
    }).await
}

#[tauri::command]
async fn stats_seconds_by_game_cmd(app: AppHandle) -> Result<HashMap<String, f64>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.seconds_by_game()
    }).await
}

#[tauri::command]
async fn stats_sum_seconds_cmd(
    title: String,
    vndb_id: String,
    app: AppHandle,
) -> Result<Option<f64>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.stats.sum_seconds(&title, &vndb_id)
    }).await
}

// Serialize both snapshots with clock updates and manual library edits.
fn delete_history(state: &AppState, remove: impl FnOnce(&StatsStore) -> usize + Send + 'static) -> Result<usize, String> {
    let stats = state.stats.clone();
    state.engine_service.engine.call(move |engine| {
        let before = stats.try_seconds_by_game()?;
        let count = remove(&stats);
        if count == 0 { return Ok(0); }
        engine.stats_changed();
        let after = stats.try_seconds_by_game()?;
        for game in &mut engine.games {
            let key = ["vndb_id","original","title"].iter().find_map(|k|
                game.get(k).and_then(Value::as_str).filter(|v| !v.is_empty())).unwrap_or("");
            let delta = before.get(key).copied().unwrap_or_default() - after.get(key).copied().unwrap_or_default();
            if delta > 0.0 {
                let old = game["total_seconds"].as_f64().unwrap_or_default();
                game["total_seconds"] = json!((old - delta).max(0.0));
            }
        }
        engine.sync_session_bounds();
        engine.sample_clock(None);
        engine.refresh_active_preview();
        store::save_games(&engine.games)?;
        Ok(count)
    })
}

#[tauri::command]
async fn stats_delete_sessions_cmd(ids: Vec<i64>, app: AppHandle) -> Result<usize,String> {
    blocking(move || {
        let state = app.state::<AppState>();
        delete_history(&state, move |stats| stats.delete_sessions(&ids))
    }).await?
}

#[tauri::command]
async fn stats_delete_range_cmd(
    day_from: String,
    day_to: String,
    app: AppHandle,
) -> Result<usize,String> {
    blocking(move || {
        let state = app.state::<AppState>();
        delete_history(&state, move |stats| stats.delete_range(&day_from, &day_to))
    }).await?
}

#[tauri::command]
async fn stats_delete_range_for_cmd(
    day_from: String,
    day_to: String,
    title: Option<String>,
    vndb_id: Option<String>,
    app: AppHandle,
) -> Result<usize,String> {
    blocking(move || {
        let state = app.state::<AppState>();
        if title.as_deref().unwrap_or("").is_empty() && vndb_id.as_deref().unwrap_or("").is_empty() { return Err("Missing game filter".into()); }
        delete_history(&state, move |stats| stats.delete_range_for(&day_from, &day_to, title.as_deref(), vndb_id.as_deref()))
    }).await?
}

// ====================== VNDB & RATINGS COMMANDS ======================

#[tauri::command]
fn vndb_parse_id_cmd(input: String) -> Option<String> {
    vndb::parse_vndb_id(&input)
}

#[tauri::command]
async fn vndb_fetch_cmd(
    vndb_id: String,
    token: Option<String>,
    include_ranks: Option<bool>,
) -> Result<Option<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        vndb::fetch_vndb(
            &vndb_id,
            token.as_deref(),
            include_ranks.unwrap_or(true),
            None,
            true,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn vndb_search_cmd(
    query: String,
    token: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        vndb::search_vndb(&query, token.as_deref(), limit.unwrap_or(15), 12)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn vndb_cover_urls_cmd(vndb_id: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || vndb::cover_urls(&vndb_id, 12))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn vndb_cover_cache_path_cmd(url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        CoverDownloader::default_instance()
            .get_or_fetch_path(&url)
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_custom_cover_cmd(request: tauri::ipc::Request<'_>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected binary image data".into());
    };
    let data = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || {
        vndb::save_custom_cover(&data).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_custom_cover_file_cmd(source_path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let src = PathBuf::from(source_path.trim());
        let bytes = std::fs::read(&src)
            .map_err(|e| format!("Failed to read selected image: {e}"))?;
        vndb::save_custom_cover(&bytes).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

// Snapshot the two options and release the engine lock before doing any I/O.
fn cover_upload_options(owner: &engine::EngineHandle) -> (Option<String>, Option<String>) {
    owner.call(move |engine| {
        let option = |key: &str| engine.config.get(key).and_then(Value::as_str).map(str::to_owned);
        (option("cover_upload_token"), option("cover_upload_url"))
    })
}

#[tauri::command]
async fn upload_custom_cover_bytes_cmd(
    state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected binary image data".into());
    };
    let data = bytes.clone();
    let filename = request
        .headers()
        .get("x-filename")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("cover.png")
        .to_string();
    let owner = state.engine_service.engine.clone();
    let (token_override, endpoint_override) = blocking(move || cover_upload_options(&owner)).await?;
    tauri::async_runtime::spawn_blocking(move || {
        vndb::upload_custom_cover(
            &data,
            &filename,
            token_override.as_deref(),
            endpoint_override.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn upload_custom_cover_cmd(
    state: State<'_, AppState>,
    local_path: String,
    filename: Option<String>,
) -> Result<String, String> {
    let owner = state.engine_service.engine.clone();
    let (token_override, endpoint_override) = blocking(move || cover_upload_options(&owner)).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let base_dir = vndb::custom_cover_dir();
        let canonical_base = std::fs::canonicalize(&base_dir)
            .map_err(|e| format!("Custom cover directory unavailable: {e}"))?;
        let target = std::fs::canonicalize(PathBuf::from(local_path.trim()))
            .map_err(|e| format!("Custom cover file not found: {e}"))?;
        if !target.starts_with(&canonical_base) {
            return Err("Refusing to upload file outside custom cover directory".to_string());
        }
        let bytes = std::fs::read(&target)
            .map_err(|e| format!("Failed to read custom cover file: {e}"))?;
        let fname = filename
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| target.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "cover.png".to_string());
        vndb::upload_custom_cover(
            &bytes,
            &fname,
            token_override.as_deref(),
            endpoint_override.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn vndb_verify_token_cmd(token: String, use_cache: Option<bool>) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        vndb::verify_token(&token, 10, use_cache.unwrap_or(false))
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn bangumi_verify_token_cmd(token: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || ratings::verify_bangumi_token(&token, 10))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn vndb_fetch_ulist_labels_cmd(
    user_id: String,
    token: String,
    use_cache: Option<bool>,
) -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        vndb::fetch_ulist_labels(&user_id, &token, 10, use_cache.unwrap_or(false))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn vndb_fetch_user_list_cmd(
    token: String,
    label_ids: Option<Vec<i64>>,
    state: State<'_, AppState>,
) -> Result<UserListResult, String> {
    let cancel = Arc::clone(&state.user_list_cancel);
    cancel.store(false, Ordering::SeqCst);
    tauri::async_runtime::spawn_blocking(move || {
        vndb::fetch_user_list(&token, label_ids.as_deref(), 15, Some(&cancel))
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn vndb_cancel_user_list_cmd(state: State<'_, AppState>) {
    state.user_list_cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn vndb_fetch_user_entry_cmd(
    vndb_id: String,
    token: String,
) -> Result<UserEntryResult, String> {
    tauri::async_runtime::spawn_blocking(move || vndb::fetch_user_entry(&vndb_id, &token, 12))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn vndb_update_user_entry_cmd(
    vndb_id: String,
    token: String,
    label_ids: Option<Vec<i64>>,
    vote: Option<u8>,
    clear_vote: Option<bool>,
    started: Option<String>,
    finished: Option<String>,
    notes: Option<String>,
) -> Result<(bool, String), String> {
    tauri::async_runtime::spawn_blocking(move || {
        vndb::update_user_entry(
            &vndb_id,
            &token,
            label_ids.as_deref(),
            vote,
            clear_vote.unwrap_or(false),
            started.as_deref(),
            finished.as_deref(),
            notes.as_deref(),
            12,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn vndb_delete_user_entry_cmd(
    vndb_id: String,
    token: String,
) -> Result<(bool, String), String> {
    tauri::async_runtime::spawn_blocking(move || vndb::delete_user_entry(&vndb_id, &token, 12))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn vndb_update_release_status_cmd(
    release_id: String,
    token: String,
    status: Option<i64>,
) -> Result<(bool, String), String> {
    tauri::async_runtime::spawn_blocking(move || {
        vndb::update_release_status(&release_id, &token, status, 12)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn vndb_mark_playing_cmd(vndb_id: String, token: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || vndb::mark_playing(&vndb_id, &token, 10))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn ratings_fetch_all_cmd(
    game: Value,
    token: Option<String>,
    bangumi_token: Option<String>,
    site: Option<String>,
    fetch_vndb_rank: Option<bool>,
    fetch_bangumi_flag: Option<bool>,
    fetch_egs_flag: Option<bool>,
    skip_egs_if_blocked: Option<bool>,
    force_refresh: Option<bool>,
    app: AppHandle,
) -> Result<Value, String> {
    let site_filter = ratings::RatingSiteFilter::from_opt(site.as_deref());
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let bgm_tok = match bangumi_token {
            Some(explicit) => explicit.trim().to_string(),
            None => state
                .engine_service
                .engine
                .call(|eng| store::extract_bangumi_token(&eng.config)),
        };
        let info = ratings::fetch_all_ratings_for_site_with_bgm(
            &game,
            token.as_deref().unwrap_or(""),
            &bgm_tok,
            site_filter,
            fetch_vndb_rank.unwrap_or(true),
            fetch_bangumi_flag.unwrap_or(true),
            fetch_egs_flag.unwrap_or(true),
            skip_egs_if_blocked.unwrap_or(true),
            force_refresh.unwrap_or(false),
            None,
            None,
        );
        {
            let mut rec = state.bgm_reconcile.lock().unwrap_or_else(|e| e.into_inner());
            record_bgm_reconcile_entries(&mut rec, &game, &info);
        }
        if info
            .get("bangumi_cleared")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let target_key = engine::game_key(&game);
            let info_clone = info.clone();
            let _ = state.engine_service.engine.call(move |eng| {
                let mut changed = false;
                for g in &mut eng.games {
                    if engine::game_key(g) == target_key && ratings::merge_vndb(g, &info_clone) {
                        changed = true;
                    }
                }
                if changed {
                    let _ = store::save_games(&eng.games);
                    eng.refresh_active_preview();
                }
            });
        }
        info
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn ratings_fetch_bulk_cmd(
    games: Vec<Value>,
    token: Option<String>,
    bangumi_token: Option<String>,
    site: Option<String>,
    fetch_vndb_rank: Option<bool>,
    fetch_bangumi_flag: Option<bool>,
    fetch_egs_flag: Option<bool>,
    force_refresh: Option<bool>,
    max_workers: Option<usize>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<BulkRatingsResult, String> {
    let cancel = Arc::clone(&state.bulk_ratings_cancel);
    cancel.store(false, Ordering::SeqCst);
    let site_filter = ratings::RatingSiteFilter::from_opt(site.as_deref());
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let bgm_tok = match bangumi_token {
            Some(explicit) => explicit.trim().to_string(),
            None => state
                .engine_service
                .engine
                .call(|eng| store::extract_bangumi_token(&eng.config)),
        };
        let progress = |done: usize, total: usize| {
            let _ = app.emit(
                "ratings://bulk-progress",
                json!({ "done": done, "total": total }),
            );
        };
        let res = ratings::fetch_bulk_ratings_for_site_with_bgm(
            &games,
            token.as_deref().unwrap_or(""),
            &bgm_tok,
            site_filter,
            fetch_vndb_rank.unwrap_or(true),
            fetch_bangumi_flag.unwrap_or(true),
            fetch_egs_flag.unwrap_or(true),
            force_refresh.unwrap_or(false),
            Some(&cancel),
            Some(&progress),
            max_workers.unwrap_or(6),
        );
        let mut heal_updates: Vec<(engine::GameKey, Value)> = Vec::new();
        {
            let mut rec = state.bgm_reconcile.lock().unwrap_or_else(|e| e.into_inner());
            for item in &res.results {
                if let Some(g) = games.get(item.index) {
                    record_bgm_reconcile_entries(&mut rec, g, &item.info);
                    if item
                        .info
                        .get("bangumi_cleared")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        || item.info.get("bangumi_checked_authed").is_some()
                    {
                        heal_updates.push((engine::game_key(g), item.info.clone()));
                    }
                }
            }
        }
        if !heal_updates.is_empty() {
            let _ = state.engine_service.engine.call(move |eng| {
                let mut changed = false;
                for (key, info) in heal_updates {
                    for g in &mut eng.games {
                        if engine::game_key(g) == key && ratings::merge_vndb(g, &info) {
                            changed = true;
                        }
                    }
                }
                if changed {
                    let _ = store::save_games(&eng.games);
                    eng.refresh_active_preview();
                }
            });
        }
        res
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn ratings_cancel_bulk_cmd(state: State<'_, AppState>) {
    state.bulk_ratings_cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn ratings_format_summary_cmd(game: Value) -> Result<String, String> {
    blocking(move || {
        ratings::format_ratings_summary(&game)
    }).await
}

#[tauri::command]
async fn folder_import_scan_cmd(
    root_dir: String,
    auto_select_single_exe: Option<bool>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<folder_import::FolderImportReport, String> {
    let cancel = Arc::clone(&state.folder_import_cancel);
    cancel.store(false, Ordering::SeqCst);

    let owner = state.engine_service.engine.clone();
    let (existing_snapshot, token) = blocking(move || owner.call(|eng| {
            let tok = eng
                .config
                .pointer("/vndb/api_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (eng.games.clone(), tok)
    })).await?;

    let auto_exe = auto_select_single_exe.unwrap_or(true);
    let root_path = PathBuf::from(root_dir.trim());
    let emit_app = app.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        folder_import::run_folder_import_live(
            &root_path,
            &existing_snapshot,
            token.as_deref(),
            auto_exe,
            Some(&cancel),
            |current, total, folder_name| {
                let _ = emit_app.emit(
                    "folder-import://progress",
                    json!({
                        "current": current,
                        "total": total,
                        "folder_name": folder_name,
                    }),
                );
            },
        )
    })
    .await
    .map_err(|e| e.to_string())??;

    // Safely append newly imported games at the end of `eng.games` on the engine queue,
    // leaving all existing games, playtime, and default add order 100% untouched.
    if !outcome.new_games.is_empty() {
        let owner = state.engine_service.engine.clone();
        blocking(move || owner.call(move |eng| {
            let mut live_index = folder_import::ExistingLibraryIndex::from_games(&eng.games);
            let mut appended = false;
            for entry in outcome.new_games {
                let vid = entry
                    .get("vndb_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let exe = entry
                    .get("exe")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !vid.is_empty() && live_index.find_by_vndb_id(vid).is_some() {
                    continue;
                }
                if !exe.is_empty() && live_index.find_by_folder(std::path::Path::new(exe)).is_some() {
                    continue;
                }
                let title = entry
                    .get("original")
                    .and_then(Value::as_str)
                    .or_else(|| entry.get("title").and_then(Value::as_str))
                    .unwrap_or("");
                live_index.insert_imported(std::path::Path::new(exe), title, vid);
                eng.games.push(entry);
                appended = true;
            }
            if appended {
                store::save_games(&eng.games)?;
                eng.sync_session_bounds();
                eng.sample_clock(None);
                eng.invalidate_scan_cache();
                eng.refresh_active_preview();
            }
            Ok::<_, String>(())
        })).await??;
    }
    Ok(outcome.report)
}

#[tauri::command]
fn folder_import_cancel_cmd(state: State<'_, AppState>) {
    state.folder_import_cancel.store(true, Ordering::SeqCst);
}

// ====================== SCREENSHOT & HOTKEY COMMANDS ======================

fn current_shot_store(state: &State<'_, AppState>) -> ScreenshotStore {
    let base_dir = {
        state.engine_service.engine.call(move |eng| {
            screenshot::CaptureOptions::from_config(&eng.config).base_dir
        })
    };
    ScreenshotStore::new(base_dir)
}

#[tauri::command]
async fn screenshot_default_dir_cmd() -> Result<String, String> {
    blocking(move || {
        screenshot::default_base_dir()
            .to_string_lossy()
            .into_owned()
    }).await
}

#[tauri::command]
async fn screenshot_games_cmd(app: AppHandle) -> Result<Vec<GameShotFolder>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let watcher = state.shot_watcher.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(watcher) = watcher {
            watcher.sync_paths();
        }
        current_shot_store(&state).games_with_shots()
    }).await
}

#[tauri::command]
async fn screenshot_list_cmd(folder: Option<String>, app: AppHandle) -> Result<Vec<ShotFileInfo>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        current_shot_store(&state).shots_info_for(folder.as_deref().unwrap_or(""))
    }).await
}

#[tauri::command]
async fn screenshot_delete_cmd(paths: Vec<String>) -> Result<usize, String> {
    blocking(move || {
        paths
            .iter()
            .filter(|p| ScreenshotStore::delete(&PathBuf::from(p)))
            .count()
    }).await
}

#[tauri::command]
async fn screenshot_copy_files_cmd(paths: Vec<String>) -> Result<(), String> {
    blocking(move || {
        let pbufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        screenshot::copy_files_to_clipboard(&pbufs)
    }).await?
}

#[tauri::command]
async fn screenshot_reveal_cmd(path: String) -> Result<bool, String> {
    blocking(move || {
        screenshot::reveal_in_explorer(&PathBuf::from(path))
    }).await
}

#[tauri::command]
async fn screenshot_open_folder_cmd(folder: Option<String>, app: AppHandle) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let store = current_shot_store(&state);
        let target = match folder.as_deref().filter(|s| !s.is_empty()) {
            Some(f) => store.root().join(f),
            None => store.root().to_path_buf(),
        };
        screenshot::open_folder(&target)
    }).await
}

#[tauri::command]
async fn screenshot_open_file_cmd(path: String) -> Result<bool, String> {
    blocking(move || {
        screenshot::open_shot(&PathBuf::from(path))
    }).await
}

#[tauri::command]
async fn screenshot_play_sound_cmd(sound_path: Option<String>) -> Result<bool, String> {
    blocking(move || {
        screenshot::beep(sound_path.as_deref().unwrap_or(""))
    }).await
}

#[tauri::command]
async fn screenshot_thumb_path_cmd(
    path: String,
    width: u32,
    height: u32,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        screenshot::cached_thumb(&PathBuf::from(path), width, height)
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn screenshot_take_cmd(app: AppHandle) -> Result<bool, String> {
    blocking(move || {
        let handle = app.clone();
        let state = handle.state::<AppState>();
        state.hotkey_service.trigger_capture(move |res| {
            if let Ok(outcome) = res {
                let _ = app.emit("screenshots://captured", &outcome);
            }
        })
    }).await
}

#[tauri::command]
fn hotkey_parse_describe_cmd(spec: String) -> Option<String> {
    hotkey::parse(&spec).map(|(mods, vk)| hotkey::describe(mods, vk))
}

#[tauri::command]
async fn hotkey_set_cmd(spec: String, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let hotkey = spec.clone();
        state.engine_service.engine.call(move |eng| {
            let spec = hotkey;
            store::update_config_section("screenshot", &json!({ "hotkey": spec }))?;
            if !eng.config.is_object() {
                eng.config = json!({});
            }
            if eng.config.get("screenshot").and_then(Value::as_object).is_none() {
                eng.config["screenshot"] = json!({});
            }
            eng.config["screenshot"]["hotkey"] = json!(spec);
            Ok::<_, String>(())
        })?;
        state.hotkey_service.set_hotkey_spec(&spec);
        Ok(())
    }).await?
}

// ====================== UPDATER COMMANDS ======================

#[tauri::command]
async fn updater_check_cmd(automatic: Option<bool>, app: AppHandle) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if automatic == Some(true) && !update_policy::preferences("app").startup() {
            return Ok(json!({"status":"disabled"}));
        }
        let state = app.state::<AppState>();
        let mut info = updater::latest_release(12)?;
        if info.get("status").and_then(Value::as_str) == Some("ok") {
            let ver = info
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("");
            let newer = updater::is_newer(ver, core::APP_VERSION);
            let exe_asset = updater::pick_exe(&info);
            let verified = exe_asset
                .as_ref()
                .and_then(|a| updater::VerifiedReleaseAsset::from_release(&info, a).ok());
            state.pending_update.set_verified_release(verified.clone());
            if let Some(map) = info.as_object_mut() {
                map.insert("is_newer".to_string(), json!(newer));
                map.insert("current_version".to_string(), json!(core::APP_VERSION));
                map.insert(
                    "can_self_update".to_string(),
                    json!(updater::can_self_update()),
                );
                if verified.is_some() {
                    if let Some(a) = exe_asset {
                        map.insert("exe_asset".to_string(), a);
                    }
                }
            }
        } else {
            state.pending_update.set_verified_release(None);
        }
        if automatic == Some(true) {
            info["outcome"] = json!(update_policy::auto_app(&state, &info));
        }
        Ok(info)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn updater_download_cmd(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<DownloadUpdateResult, String> {
    let Some(verified) = state.pending_update.get_verified_release() else {
        return Ok(DownloadUpdateResult {
            ok: false,
            message: "No verified update release available. Check for updates first.".to_string(),
            path: None,
        });
    };
    let pending = Arc::clone(&state.pending_update);
    let tray_ctl = Arc::clone(&state.tray);
    let app_done = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let progress = |received: u64, total: u64| {
            let _ = app.emit(
                "updater://download-progress",
                json!({ "received": received, "total": total }),
            );
        };
        match updater::download_verified_update(&verified, Some(&progress)) {
            Ok(downloaded) => {
                let path_str = downloaded.path.to_string_lossy().into_owned();
                let ver = (!downloaded.version.is_empty()).then(|| downloaded.version.clone());
                pending.record_verified_download(downloaded, true);
                tray_ctl.set_badge(&app_done, true, "", ver.as_deref());
                DownloadUpdateResult {
                    ok: true,
                    message: String::new(),
                    path: Some(path_str),
                }
            }
            Err(message) => DownloadUpdateResult {
                ok: false,
                message,
                path: None,
            },
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn updater_schedule_install_cmd(
    app: AppHandle,
) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        match state.pending_update.schedule_verified_download() {
            Ok(dl) => {
                let ver = (!dl.version.is_empty()).then_some(dl.version.as_str());
                state.tray.set_badge(&app, true, "", ver);
                true
            }
            Err(_) => false,
        }
    }).await
}

// ====================== WINDOW FRAME & TRAY COMMANDS ======================

#[tauri::command]
fn winframe_native_snap_enabled_cmd() -> bool {
    winframe::native_snap_enabled()
}

#[tauri::command]
fn winframe_set_title_height_cmd(height: i32) {
    winframe::set_title_height(height);
}

#[tauri::command]
fn winframe_set_skip_rects_cmd(rects: Vec<LogicalRect>) {
    winframe::set_skip_rects(rects);
}

#[tauri::command]
async fn winframe_set_dark_mode_cmd(dark: bool, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        #[cfg(windows)]
        if let Some(window) = app.get_webview_window("main") {
            if let Ok(hwnd) = window.hwnd() {
                winframe::apply_dark_title(hwnd.0 as isize, dark);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (dark, app);
        }
    }).await
}

#[tauri::command]
async fn tray_set_badge_cmd(
    enabled: bool,
    tooltip: Option<String>,
    update_version: Option<String>,
    app: AppHandle,
) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.tray.set_badge(
            &app,
            enabled,
            tooltip.as_deref().unwrap_or(""),
            update_version.as_deref(),
        );
    }).await
}

#[tauri::command]
async fn tray_refresh_cmd(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.tray.refresh(&app);
    }).await
}

#[tauri::command]
async fn tray_menu_state_cmd(app: AppHandle) -> Result<tray::TrayMenuState, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.tray.menu_state(&app)
    }).await
}

#[tauri::command]
async fn tray_menu_action_cmd(action: String, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        tray::execute_tray_action(&app, &action);
    }).await
}

#[tauri::command]
async fn tray_menu_hide_cmd(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        tray::hide_tray_menu(&app);
    }).await
}

#[tauri::command]
async fn tray_menu_resize_cmd(height: f64, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        tray::resize_tray_menu(&app, height);
    }).await
}

// ====================== TEXT HOOK COMMANDS ======================

fn select_primary_game_pid(pids: &std::collections::HashSet<u32>) -> Option<u32> {
    if pids.is_empty() {
        return None;
    }
    if pids.len() == 1 {
        return pids.iter().next().copied();
    }
    // Prefer a PID that owns a visible titled top-level window (e.g. main game window over launcher).
    let windows = winapi::enum_windows(0.5);
    for w in &windows {
        if w.visible && pids.contains(&w.pid) {
            return Some(w.pid);
        }
    }
    pids.iter().copied().min()
}

fn active_game_hook_target(
    engine: &Engine,
) -> Option<(u32, String, String, String, String, GameHookProfile)> {
    let idx = engine.active_game_index()?;
    let game = engine.games.get(idx)?;
    let pids = engine.pids_for_game(idx);
    let pid = select_primary_game_pid(&pids)?;
    let exe_lower = engine::game_str(game, "exe").to_lowercase();
    let vndb_id = engine::game_str(game, "vndb_id").to_string();
    let title = {
        let orig = engine::game_str(game, "original");
        if !orig.is_empty() {
            orig.to_string()
        } else {
            engine::game_str(game, "title").to_string()
        }
    };
    let key = if !vndb_id.is_empty() {
        vndb_id.clone()
    } else if !exe_lower.is_empty() {
        exe_lower.clone()
    } else {
        title.clone()
    };
    let profile = GameHookProfile::from_game_value(game);
    Some((pid, key, title, exe_lower, vndb_id, profile))
}

#[tauri::command]
async fn texthook_state_cmd(app: AppHandle) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.snapshot()
    }).await
}

#[tauri::command]
async fn texthook_history_page_cmd(
    game_key: Option<String>,
    before_byte_offset: Option<u64>,
    limit: Option<usize>,
    app: AppHandle,
) -> Result<HistoryPage, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state
            .texthook
            .history_page(game_key.as_deref(), before_byte_offset, limit)
    }).await?
}

#[tauri::command]
async fn texthook_set_codepage_cmd(
    codepage: u32,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let (snap, updated_global) = state.texthook.set_codepage(codepage);
        if updated_global {
            let val = snap.settings.to_value();
            store::update_config_section("texthook", &val)?;
            state.engine_service.engine.call(move |eng| eng.config["texthook"] = val);
        }
        Ok(snap)
    }).await?
}

#[tauri::command]
async fn texthook_refresh_status_cmd(app: AppHandle) -> Result<RuntimeInstallStatus, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.refresh_install_status()
    }).await
}

#[tauri::command]
async fn texthook_install_runtime_cmd(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<TextHookSnapshot, String> {
    let svc = Arc::clone(&state.texthook);
    let emit_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        svc.install_runtime(|progress| {
            let _ = emit_app.emit("texthook://install-progress", &progress);
        })
    })
    .await
    .map_err(|e| format!("Install task failed: {e}"))?
}

#[tauri::command]
async fn texthook_uninstall_runtime_cmd(
    state: State<'_, AppState>,
) -> Result<TextHookSnapshot, String> {
    let svc = Arc::clone(&state.texthook);
    let engine = state.engine_service.engine.clone();
    blocking(move || {
        let res = svc.uninstall_runtime()?;
        let val = res.settings.to_value();
        engine.call(move |eng| {
            store::update_config_section("texthook", &val)?;
            eng.config["texthook"] = val;
            Ok::<_, String>(())
        })?;
        Ok(res)
    }).await?
}

#[tauri::command]
async fn texthook_update_settings_cmd(
    settings: TextHookSettings,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let snap = state.texthook.update_settings(settings);
        let val = snap.settings.to_value();
        state.engine_service.engine.call(move |eng| {
            store::update_config_section("texthook", &val)?;
            eng.config["texthook"] = val;
            Ok::<_, String>(())
        })?;
        Ok(snap)
    }).await?
}

#[tauri::command]
async fn texthook_attach_active_cmd(
    state: State<'_, AppState>,
) -> Result<TextHookSnapshot, String> {
    let owner = state.engine_service.engine.clone();
    let svc = state.texthook.clone();
    blocking(move || {
        let (target, status_sync) = owner.call(|eng| {
            (
                active_game_hook_target(eng),
                (eng.status.clone(), eng.effective_record_time(), eng.idle_seconds),
            )
        });
        let Some((pid, key, title, exe_lower, vndb_id, profile)) = target else {
            return Err("No active tracked Visual Novel is currently running.".to_string());
        };
        svc.on_engine_status_change(status_sync.0.as_deref(), status_sync.1, status_sync.2, 0.0);
        svc.attach_pid(pid, key, title, exe_lower, vndb_id, Some(profile))
    }).await?
}

#[tauri::command]
async fn texthook_detach_cmd(app: AppHandle) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.detach();
        state.texthook.snapshot()
    }).await
}

#[tauri::command]
async fn texthook_select_thread_cmd(
    thread_id: String,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.select_thread(&thread_id)
    }).await?
}

#[tauri::command]
async fn texthook_toggle_thread_cmd(
    thread_id: String,
    selected: Option<bool>,
    remember: Option<bool>,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state
            .texthook
            .toggle_thread(&thread_id, selected, remember.unwrap_or(true))
    }).await?
}

#[tauri::command]
async fn texthook_select_all_hookcode_cmd(
    hook_code: String,
    hook_name: Option<String>,
    remember: Option<bool>,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.select_all_with_hookcode(
            &hook_code,
            hook_name.as_deref(),
            remember.unwrap_or(true),
        )
    }).await?
}

#[tauri::command]
async fn texthook_update_game_hook_settings_cmd(
    use_custom: bool,
    host_settings: Option<HookHostSettings>,
    text_filters: Option<Vec<texthook::filters::TextFilterRule>>,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state
            .texthook
            .update_game_hook_settings(use_custom, host_settings, text_filters)
    }).await?
}

#[tauri::command]
async fn texthook_validate_filter_regex_cmd(pattern: String) -> Result<(), String> {
    blocking(move || {
        texthook::filters::validate_regex_pattern(&pattern)
    }).await?
}

#[tauri::command]
async fn texthook_reset_game_hook_settings_cmd(
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.reset_game_hook_settings()
    }).await?
}

#[tauri::command]
async fn texthook_insert_hook_code_cmd(
    hook_code: String,
    remember: Option<bool>,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state
            .texthook
            .insert_hook_code(&hook_code, remember.unwrap_or(true))
    }).await?
}

#[tauri::command]
async fn texthook_remove_hook_code_cmd(
    hook_code: String,
    app: AppHandle,
) -> Result<TextHookSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.remove_saved_hook_code(&hook_code)
    }).await
}

#[tauri::command]
async fn texthook_toggle_pause_cmd(app: AppHandle) -> Result<bool, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        let paused = state.texthook.toggle_copy_paused();
        let snap = state.texthook.snapshot();
        let val = snap.settings.to_value();
        let _ = store::update_config_section("texthook", &val);
            state.engine_service.engine.call(move |eng| eng.config["texthook"] = val);
        paused
    }).await
}

#[tauri::command]
async fn texthook_copy_last_lines_cmd(
    count: usize,
    game_key: Option<String>,
    app: AppHandle,
) -> Result<usize, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.copy_last_lines(count, game_key.as_deref())
    }).await?
}

#[tauri::command]
async fn texthook_copy_text_cmd(text: String, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.copy_text(&text)
    }).await?
}

#[tauri::command]
async fn texthook_clear_history_cmd(
    game_key: Option<String>,
    app: AppHandle,
) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.clear_history(game_key.as_deref())
    }).await?
}

#[tauri::command]
async fn texthook_export_history_txt_cmd(
    app: AppHandle,
    game_key: Option<String>,
    game_title: Option<String>,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let svc = Arc::clone(&state.texthook);
    let owner = main_window_hwnd(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let (filename, content) =
            svc.export_history_txt(game_key.as_deref(), game_title.as_deref())?;
        #[cfg(windows)]
        return desktop::save_export(owner, filename, "txt", content.as_bytes());
        #[cfg(not(windows))]
        {
            let _ = (owner, filename, content);
            Err("Windows save dialog unavailable".to_string())
        }
    })
    .await
    .map_err(|e| format!("Export task failed: {e}"))?
}

#[tauri::command]
async fn texthook_open_history_folder_cmd() -> Result<(), String> {
    blocking(move || {
        let dir = default_history_dir();
        let _ = std::fs::create_dir_all(&dir);
        if screenshot::open_folder(&dir) {
            Ok(())
        } else {
            Err("Failed to open history folder".to_string())
        }
    }).await?
}

#[tauri::command]
async fn texthook_open_hook_folder_cmd() -> Result<(), String> {
    blocking(move || {
        let dir = default_hook_dir();
        let _ = std::fs::create_dir_all(&dir);
        if screenshot::open_folder(&dir) {
            Ok(())
        } else {
            Err("Failed to open hook folder".to_string())
        }
    }).await?
}

#[tauri::command]
async fn texthook_analytics_cmd(
    game_key: Option<String>,
    exe: Option<String>,
    codepage_hint: Option<u32>,
    state: State<'_, AppState>,
) -> Result<HookAnalyticsSnapshot, String> {
    let svc = state.texthook.clone();
    let engine = state.engine_service.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let key = game_key.as_deref().unwrap_or("").trim();
        if key.is_empty() || !svc.enabled() {
            return svc.snapshot().analytics;
        }
        let game = engine.engine.call({
            let key = key.to_owned();
            move |eng| {
                eng.games.iter().find(|g| {
                    let path = engine::game_str(g, "exe");
                    let id = engine::game_str(g, "vndb_id").trim();
                    let matches_key = if id.is_empty() { path.trim().to_lowercase() == key } else { id == key };
                    matches_key && exe.as_deref().filter(|s| !s.is_empty()).is_none_or(|s| {
                        detector::paths_equal(std::path::Path::new(s), std::path::Path::new(path))
                    })
                }).cloned()
            }
        });
        svc.reading_context(key, game.as_ref(), codepage_hint)
    }).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn texthook_update_progress_cmd(
    game_key: Option<String>,
    codepage_hint: Option<u32>,
    progress_mode: Option<ProgressMode>,
    cn_ratio: Option<f64>,
    custom_target_chars: Option<u64>,
    app: AppHandle,
) -> Result<HookAnalyticsSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.update_progress_config(
            game_key.as_deref(),
            codepage_hint,
            progress_mode,
            cn_ratio,
            custom_target_chars,
        )
    }).await?
}

#[tauri::command]
async fn texthook_fetch_jiten_cmd(
    game_key: String,
    vndb_id: Option<String>,
    original_title: Option<String>,
    fallback_title: Option<String>,
    codepage_hint: Option<u32>,
    force_refresh: Option<bool>,
    state: State<'_, AppState>,
) -> Result<HookAnalyticsSnapshot, String> {
    let key = game_key.trim().to_string();
    if key.is_empty() {
        return Err("No game selected for Jiten lookup.".to_string());
    }
    let svc = Arc::clone(&state.texthook);
    let force = force_refresh.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        match jiten::fetch_jiten_for_game(
            vndb_id.as_deref(),
            original_title.as_deref(),
            fallback_title.as_deref(),
            force,
        ) {
            Ok(res) => Ok(svc.apply_jiten_result(&key, codepage_hint, &res)),
            Err(err) => {
                svc.push_log("warn", "rust", format!("Jiten lookup failed: {err}"));
                Err(err)
            }
        }
    })
    .await
    .map_err(|e| format!("Jiten lookup task failed: {e}"))?
}

#[tauri::command]
async fn texthook_reset_analytics_cmd(
    game_key: Option<String>,
    codepage_hint: Option<u32>,
    app: AppHandle,
) -> Result<HookAnalyticsSnapshot, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state
            .texthook
            .reset_analytics(game_key.as_deref(), codepage_hint)
    }).await?
}

#[tauri::command]
async fn texthook_logs_cmd(app: AppHandle) -> Result<Vec<HookLogEntry>, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.logs()
    }).await
}

#[tauri::command]
async fn texthook_clear_logs_cmd(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let state = app.state::<AppState>();
        state.texthook.clear_logs();
    }).await
}

#[tauri::command]
async fn app_quit_cmd(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        tray::quit_application(&app);
    }).await
}

pub fn run() {
    // 1. Enable crash.log panic hook first (matching main.py:_enable_crash_log).
    core::install_crash_log();
    core::debug_log(&format!(
        "startup: enter run() pid={} app_dir={}",
        std::process::id(),
        core::APP_DIR.display()
    ));

    // 2. Enforce single instance via Local\HyggerPresence_SingleInstance.
    core::debug_log("startup: claiming single-instance mutex");
    let instance_guard = match single_instance::claim_single_instance() {
        SingleInstanceStatus::AlreadyExists => {
            core::debug_log("startup: another instance already exists; waking running copy");
            single_instance::wake_running_copy();
            return;
        }
        SingleInstanceStatus::Acquired(guard) => {
            core::debug_log("startup: single-instance mutex acquired");
            Some(guard)
        }
        SingleInstanceStatus::Unavailable => {
            core::debug_log("startup: single-instance mutex unavailable; continuing");
            None
        }
    };

    // 3. Parse CLI flags (--tray / --minimized).
    let launch_opts = LaunchOptions::from_env();
    core::debug_log(&format!(
        "startup: launch_opts start_in_tray={}",
        launch_opts.start_in_tray
    ));

    // 4. Load config, apply runtime debug flag, repair Startup shortcut if needed.
    core::debug_log("startup: loading config");
    let mut cfg = store::load_config();
    if let Some(dbg) = cfg.get("debug_log").and_then(Value::as_bool) {
        if dbg || !*core::DEBUG_ENV_DEFAULT {
            core::set_debug_enabled(dbg);
        }
    }
    ratings::set_runtime_bangumi_token(&store::extract_bangumi_token(&cfg));
    core::debug_log("startup: config loaded, checking startup entry");
    if std::env::var_os("HYGGER_DATA_DIR").is_none() && store::ensure_startup_entry(&mut cfg) {
        let _ = store::save_config(&cfg);
    }
    core::debug_log("startup: startup entry check complete");

    let initial_theme = cfg
        .get("theme")
        .and_then(Value::as_str)
        .unwrap_or("dark")
        .trim()
        .to_ascii_lowercase();
    let initial_dark = !matches!(initial_theme.as_str(), "light" | "m3e_light");
    let initial_title_height = if matches!(initial_theme.as_str(), "m3e_dark" | "m3e_light") {
        42
    } else {
        winframe::DEFAULT_TITLE_HEIGHT
    };
    let initial_cfg_for_window = cfg.clone();

    core::debug_log("startup: opening StatsStore");
    let stats_store = Arc::new(StatsStore::open(core::stats_file()));
    core::debug_log("startup: initializing i18n");
    let i18n_store = I18n::with_default_dir();
    let lang = cfg
        .get("language")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("en");
    i18n_store.set_language(lang);
    core::debug_log(&format!("startup: i18n ready lang={lang}"));

    // 5. Initialize Engine, load games, heal totals, and wrap in EngineService.
    let client_id = cfg
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let templates = cfg
        .get("templates")
        .cloned()
        .unwrap_or_else(engine::default_engine_templates);
    let presence_opts = cfg.get("presence").cloned().unwrap_or_else(|| json!({}));
    let idle_seconds = cfg.get("idle_seconds").and_then(Value::as_f64);
    let record_time = cfg
        .get("record_time")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    core::debug_log("startup: loading games");
    let games = store::load_games();
    // hp2.ui.Application only repairs small clock leaks here. A larger
    // discrepancy may be an intentional manual edit; Sync totals handles it.
    core::debug_log(&format!("startup: loaded {} games", games.len()));

    core::debug_log("startup: creating Engine");
    let mut eng = Engine::new(
        client_id,
        templates,
        presence_opts,
        cfg,
        Some(Arc::clone(&stats_store)),
        idle_seconds,
        record_time,
    );
    eng.games = games;
    eng.on_save = Some(Arc::new(|games_slice: &[Value]| {
        if let Err(err) = store::save_games(games_slice) {
            core::debug_log(&format!("games save failed: {err}"));
        }
    }));
    if eng.repair_leaked_totals(5.0) {
        eng.save_games_now();
    }
    core::debug_log("startup: Engine ready");

    let shot_root_init = screenshot::CaptureOptions::from_config(&eng.config)
        .base_dir
        .unwrap_or_else(screenshot::default_base_dir);

    let engine_service = EngineService::new(eng);
    let engine_service_setup = Arc::clone(&engine_service);

    let hotkey_service = HotkeyService::new(Arc::clone(&engine_service.engine));
    let hotkey_service_setup = Arc::clone(&hotkey_service);
    let hotkey_service_engine = Arc::clone(&hotkey_service);

    let initial_texthook_settings = engine_service.engine.call(|eng| TextHookSettings::from_config(&eng.config));
    let texthook_service = TextHookService::new(initial_texthook_settings);
    texthook_service.set_stats_store(Arc::clone(&stats_store));
    let texthook_setup = Arc::clone(&texthook_service);
    let texthook_engine = Arc::clone(&texthook_service);

    let pending_update = Arc::new(PendingUpdateStore::new());
    let pending_update_exit = Arc::clone(&pending_update);

    let tray_controller = Arc::new(TrayController::new());
    let window_tracker = Arc::new(WindowStateTracker::new());

    let stats_for_backup = Arc::clone(&stats_store);
    let state = AppState {
        quitting: AtomicBool::new(false),
        exit_ready: AtomicBool::new(false),
        stats: stats_store,
        i18n: i18n_store,
        engine_service,
        hotkey_service,
        texthook: texthook_service,
        shot_watcher: Mutex::new(None),
        pending_update,
        tray: tray_controller,
        window_tracker,
        bulk_ratings_cancel: Arc::new(AtomicBool::new(false)),
        user_list_cancel: Arc::new(AtomicBool::new(false)),
        folder_import_cancel: Arc::new(AtomicBool::new(false)),
        bgm_reconcile: Arc::new(Mutex::new(HashMap::new())),
        _instance_guard: instance_guard,
    };

    core::debug_log("startup: building Tauri app");
    let app = tauri::Builder::default()
        .manage(state)
        .register_asynchronous_uri_scheme_protocol(
            img_protocol::PROTOCOL_SCHEME,
            |_ctx, request, responder| {
                img_protocol::handle_protocol_async(request, responder);
            },
        )
        .setup(move |app| {
            core::debug_log("startup: enter setup()");
            // Point i18n to bundled resources/locales when running packaged.
            if let Ok(res_dir) = app.path().resource_dir() {
                let bundled = res_dir.join("resources").join("locales");
                if bundled.join("en.json").exists() {
                    let st = app.state::<AppState>();
                    let cur_lang = st.i18n.language();
                    st.i18n.set_locale_dir(bundled);
                    st.i18n.set_language(&cur_lang);
                    core::debug_log("startup: setup bundled locales loaded");
                }
            }

            // Initialize system tray icon + menu before showing/hiding window.
            core::debug_log("startup: setup_tray begin");
            if let Err(err) = tray::setup_tray(app.handle()) {
                core::debug_log(&format!("tray setup failed: {err}"));
            } else {
                core::debug_log(if app.state::<AppState>().tray.is_available() {
                    "startup: setup_tray ok"
                } else {
                    "startup: tray not registered with Explorer, keeping main window accessible"
                });
            }

            // Register AppHandle for invisible WebView2 ErogameScape lookups
            egs_webview::init(app.handle().clone());

            // Build the main window from tauri.conf.json; isolate WebView2 data directory under
            // HYGGER_DATA_DIR when testing side-by-side (`MIGRATION_CONTRACT.md` Rule 4).
            core::debug_log("startup: creating main window");
            let window = match app.get_webview_window("main") {
                Some(w) => {
                    core::debug_log("startup: main window already existed");
                    w
                }
                None => {
                    let win_cfg = app
                        .config()
                        .app
                        .windows
                        .first()
                        .ok_or_else(|| {
                            let msg = "window build failed: no window configured in tauri.conf.json";
                            core::debug_log(msg);
                            eprintln!("[hygger-presence] {msg}");
                            std::io::Error::new(std::io::ErrorKind::NotFound, msg)
                        })?;
                    let mut builder =
                        tauri::WebviewWindowBuilder::from_config(app.handle(), win_cfg).map_err(
                            |err| {
                                let msg = format!("window builder init failed: {err}");
                                core::debug_log(&msg);
                                eprintln!("[hygger-presence] {msg}");
                                err
                            },
                        )?;
                    if std::env::var("HYGGER_DATA_DIR")
                        .ok()
                        .is_some_and(|v| !v.trim().is_empty())
                    {
                        let wv_dir = core::APP_DIR.join("webview");
                        if let Err(err) = std::fs::create_dir_all(&wv_dir) {
                            let msg = format!(
                                "failed to create WebView2 data_directory {}: {err}",
                                wv_dir.display()
                            );
                            core::debug_log(&msg);
                            eprintln!("[hygger-presence] {msg}");
                            return Err(Box::new(err));
                        }
                        core::debug_log(&format!(
                            "startup: isolated WebView2 data_directory={}",
                            wv_dir.display()
                        ));
                        builder = builder.data_directory(wv_dir);
                    }
                    core::debug_log("startup: calling WebviewWindowBuilder::build()");
                    let built = builder.build().map_err(|err| {
                        let msg = format!("window build failed: {err}");
                        core::debug_log(&msg);
                        eprintln!("[hygger-presence] {msg}");
                        err
                    })?;
                    core::debug_log("startup: main window built");
                    built
                }
            };

            {
                let st = app.state::<AppState>();
                // Install chained Win32 subclasses via SetWindowSubclass / DefSubclassProc:
                // 1) single_instance broadcast wake listener (subclass ID 0x4850_1001)
                // 2) winframe Aero Snap + DWM shadow + maximized inset fix (subclass ID 0x4850_1002)
                #[cfg(windows)]
                {
                    if let Ok(hwnd) = window.hwnd() {
                        let hwnd_raw = hwnd.0 as isize;
                        screenshot::set_clipboard_owner(hwnd_raw);
                        let wake_app = app.handle().clone();
                        core::debug_log("startup: installing wake listener & winframe subclasses");
                        single_instance::install_wake_listener(hwnd_raw, move || {
                            tray::restore_async(&wake_app);
                        });
                        winframe::install_winframe(hwnd_raw, initial_title_height);
                        winframe::apply_dark_title(hwnd_raw, initial_dark);
                        core::debug_log("startup: win32 subclasses & dark title applied");
                    }
                }

                core::debug_log("startup: restoring window geometry");
                let start_maximised = winframe::restore_window_geometry(
                    &window,
                    &initial_cfg_for_window,
                    &st.window_tracker,
                );
                core::debug_log(&format!(
                    "startup: window geometry restored start_maximised={start_maximised}"
                ));

                // Track normal window geometry, maximized state changes, and close_to_tray.
                let win_events = window.clone();
                let app_events = app.handle().clone();
                let last_max = Arc::new(AtomicBool::new(start_maximised));
                window.on_window_event(move |event| match event {
                    WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                        let app_st = app_events.state::<AppState>();
                        app_st.window_tracker.update_from_window(&win_events);
                        let is_max = win_events.is_maximized().unwrap_or(false);
                        if last_max.swap(is_max, Ordering::Relaxed) != is_max {
                            let _ = app_events.emit("window://maximized", json!({ "maximized": is_max }));
                        }
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let app = app_events.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            let state = app.state::<AppState>();
                            let to_tray = state.engine_service.engine.call(|eng|
                                eng.config.get("close_to_tray").and_then(Value::as_bool).unwrap_or(true));
                            if to_tray { tray::hide_main_window(&app); }
                            else { tray::quit_application(&app); }
                        });
                    }
                    _ => {}
                });

                if !launch_opts.start_in_tray || !app.state::<AppState>().tray.is_available() {
                    core::debug_log("startup: showing main window");
                    let _ = window.show();
                    if start_maximised {
                        let _ = window.maximize();
                    }
                    // tao rewrites GWL_STYLE when showing the window. Refresh chrome only,
                    // with SWP_NOSIZE | SWP_NOMOVE, after it has applied the visibility flags.
                    #[cfg(windows)]
                    if let Ok(hwnd) = window.hwnd() {
                        winframe::apply_native_frame(hwnd.0 as isize);
                    }
                    tray::refresh_async(app.handle());
                    core::debug_log("startup: main window shown");
                } else {
                    // tao records MAXIMIZED while hidden and applies it on first show.
                    if start_maximised {
                        let _ = window.maximize();
                    }
                    core::debug_log("startup: start_in_tray=true, keeping window hidden");
                }
            }

            // Start the screenshot filesystem watcher for live gallery updates.
            core::debug_log("startup: starting ScreenshotWatcher");
            let watcher_handle = app.handle().clone();
            let watcher = ScreenshotWatcher::start(shot_root_init, move || {
                let _ = watcher_handle.emit("screenshots://changed", json!({}));
            });
            *app.state::<AppState>()
                .shot_watcher
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(watcher);

            // Start the foreground-only hotkey poller (active only while a tracked game runs).
            core::debug_log("startup: starting HotkeyService");
            let shot_handle = app.handle().clone();
            hotkey_service_setup.start(move |res| {
                if let Ok(outcome) = res {
                    let _ = shot_handle.emit("screenshots://captured", &outcome);
                }
            });

            // Wire TextHookService event emitters & per-game `games.json` profile persistence.
            // No hook worker threads or child processes while disabled.
            let th_state_handle = app.handle().clone();
            let th_hist_handle = app.handle().clone();
            let th_log_handle = app.handle().clone();
            let th_engine_arc = Arc::clone(&engine_service_setup.engine);
            texthook_setup.set_callbacks(
                Arc::new(move |snap| {
                    let _ = th_state_handle.emit("texthook://state", &snap);
                }),
                Arc::new(move |append_ev| {
                    let _ = th_hist_handle.emit("texthook://history-append", &append_ev);
                }),
                Arc::new(move |log_ev| {
                    let _ = th_log_handle.emit("texthook://log-append", &log_ev);
                }),
                Arc::new(move |_key, exe_lower, vndb_id, profile| {
                    th_engine_arc.call(move |eng| {
                        if upsert_game_profile_in_list(&mut eng.games, &exe_lower, &vndb_id, &profile) {
                            eng.save_games_now();
                        }
                    });
                }),
            );

            // Start the background engine loop + WinEvent focus hook and emit diff-checked
            // Tauri state events (`engine://state`) to the frontend, plus refresh tray on
            // meaningful status/game/toggle changes.
            core::debug_log("startup: starting EngineService");
            let handle = app.handle().clone();
            let engine_for_texthook = Arc::clone(&engine_service_setup.engine);
            let last_tray_key: Arc<Mutex<(String, String, bool, bool)>> =
                Arc::new(Mutex::new((String::new(), String::new(), true, true)));
            let last_hook_dispatch: Arc<Mutex<Option<(Option<engine::GameKey>, u64, Option<String>, bool, u64, u64)>>> =
                Arc::new(Mutex::new(None));
            let wordcount_launch = wordcount::LaunchObserver::default();
            watchdog::start(app.handle().clone());
            engine_service_setup.start(move |snapshot| {
                wordcount_launch.observe(&handle, snapshot.game.as_ref());
                hotkey_service_engine.set_game_running(snapshot.game.is_some());
                if texthook_engine.enabled() {
                    let effective_record =
                        snapshot.record_time && !snapshot.time_suppressed_finished;
                    let hook_key = (
                        snapshot.game.as_ref().map(engine::game_key),
                        snapshot.tracked_pids_sig,
                        snapshot.status.clone(),
                        effective_record,
                        snapshot.idle_seconds,
                        snapshot.idle_rollback_seconds.to_bits(),
                    );
                    let hook_changed = {
                        let mut prev = last_hook_dispatch
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if prev.as_ref() != Some(&hook_key) {
                            *prev = Some(hook_key);
                            true
                        } else {
                            false
                        }
                    };
                    if hook_changed {
                        let target = if snapshot.game.is_some() {
                            engine_for_texthook.call(|eng| active_game_hook_target(eng))
                        } else {
                            None
                        };
                        texthook_engine.dispatch_engine(&snapshot, target);
                    }
                } else {
                    let mut prev = last_hook_dispatch
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if prev.is_some() {
                        *prev = None;
                    }
                }
                let title = snapshot
                    .preview
                    .as_ref()
                    .map(|p| p.title.clone())
                    .unwrap_or_default();
                let status_key = (
                    snapshot.status.clone().unwrap_or_default(),
                    title,
                    snapshot.presence_enabled,
                    snapshot.record_time,
                );
                let changed = {
                    let mut prev = last_tray_key.lock().unwrap_or_else(|e| e.into_inner());
                    if *prev != status_key {
                        *prev = status_key;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    tray::refresh_async(&handle);
                }
                let _ = handle.emit("engine://state", &snapshot);
            });

            // Launch non-blocking daily local backup check off the main UI startup path.
            backup::spawn_daily_auto_backup(Arc::clone(&stats_for_backup));

            core::debug_log("startup: setup() complete");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            set_debug_enabled,
            format_time_cmd,
            parse_time_input_cmd,
            load_config_cmd,
            list_system_fonts_cmd,
            save_config_cmd,
            update_config_section_cmd,
            load_games_cmd,
            save_games_cmd,
            data_summary_cmd,
            import_legacy_cmd,
            import_file_cmd,
            startup_enabled_cmd,
            startup_target_cmd,
            set_startup_cmd,
            startup_status_cmd,
            reload_data_cmd,
            backup_status_cmd,
            backup_open_folder_cmd,
            backup_export_zip_cmd,
            backup_restore_zip_cmd,
            launch_game_cmd,
            open_url_cmd,
            open_in_folder_cmd,
            open_data_folder_cmd,
            read_le_profiles_cmd,
            pick_file_cmd,
            pick_files_cmd,
            pick_folder_cmd,
            i18n_languages_cmd,
            i18n_get_language_cmd,
            i18n_set_language_cmd,
            i18n_get_table_cmd,
            i18n_reload_cmd,
            i18n_tr_cmd,
            engine_state_cmd,
            engine_set_presence_enabled_cmd,
            engine_set_record_time_cmd,
            engine_set_idle_seconds_cmd,
            engine_set_pin_cmd,
            engine_clear_now_cmd,
            engine_reset_presence_cmd,
            engine_running_games_cmd,
            engine_ensure_presence_cmd,
            engine_debug_state_cmd,
            engine_flush_open_segment_cmd,
            engine_pending_seconds_cmd,
            engine_routes_cmd,
            engine_add_route_cmd,
            engine_rename_route_cmd,
            engine_set_all_routes_cmd,
            engine_routes_for_game_cmd,
            engine_set_all_routes_for_game_cmd,
            normalize_title_id_cmd,
            detect_running_emulator_cmd,
            share_export_cmd,
            stats_total_cmd,
            stats_merged_sessions_cmd,
            stats_by_day_cmd,
            stats_by_day_game_cmd,
            stats_by_month_cmd,
            stats_by_game_cmd,
            stats_sessions_cmd,
            stats_count_sessions_cmd,
            stats_first_day_cmd,
            stats_heatmap_cmd,
            stats_last_read_cmd,
            stats_seconds_by_game_cmd,
            stats_sum_seconds_cmd,
            stats_delete_sessions_cmd,
            stats_delete_range_cmd,
            stats_delete_range_for_cmd,
            vndb_parse_id_cmd,
            vndb_fetch_cmd,
            vndb_search_cmd,
            vndb_cover_urls_cmd,
            vndb_cover_cache_path_cmd,
            save_custom_cover_cmd,
            save_custom_cover_file_cmd,
            upload_custom_cover_cmd,
            upload_custom_cover_bytes_cmd,
            vndb_verify_token_cmd,
            bangumi_verify_token_cmd,
            vndb_fetch_ulist_labels_cmd,
            vndb_fetch_user_list_cmd,
            vndb_cancel_user_list_cmd,
            vndb_fetch_user_entry_cmd,
            vndb_update_user_entry_cmd,
            vndb_delete_user_entry_cmd,
            vndb_update_release_status_cmd,
            vndb_mark_playing_cmd,
            ratings_fetch_all_cmd,
            ratings_fetch_bulk_cmd,
            ratings_cancel_bulk_cmd,
            ratings_format_summary_cmd,
            folder_import_scan_cmd,
            folder_import_cancel_cmd,
            screenshot_default_dir_cmd,
            screenshot_games_cmd,
            screenshot_list_cmd,
            screenshot_delete_cmd,
            screenshot_copy_files_cmd,
            screenshot_reveal_cmd,
            screenshot_open_folder_cmd,
            screenshot_open_file_cmd,
            screenshot_play_sound_cmd,
            screenshot_thumb_path_cmd,
            screenshot_take_cmd,
            hotkey_parse_describe_cmd,
            hotkey_set_cmd,
            updater_check_cmd,
            updater_download_cmd,
            updater_schedule_install_cmd,
            winframe_native_snap_enabled_cmd,
            winframe_set_title_height_cmd,
            winframe_set_skip_rects_cmd,
            winframe_set_dark_mode_cmd,
            tray_set_badge_cmd,
            tray_refresh_cmd,
            tray_menu_state_cmd,
            tray_menu_action_cmd,
            tray_menu_hide_cmd,
            tray_menu_resize_cmd,
            wordcount::wordcount_get_status,
            wordcount::wordcount_check_update,
            tool_updates::check_tool_update,
            wordcount::wordcount_install_or_update,
            wordcount::wordcount_game_context,
            wordcount::wordcount_set_language,
            wordcount::wordcount_scan_game,
            wordcount::wordcount_vfs_scan_game,
            texthook_state_cmd,
            texthook_history_page_cmd,
            texthook_set_codepage_cmd,
            texthook_refresh_status_cmd,
            texthook_install_runtime_cmd,
            texthook_uninstall_runtime_cmd,
            texthook_update_settings_cmd,
            texthook_attach_active_cmd,
            texthook_detach_cmd,
            texthook_select_thread_cmd,
            texthook_toggle_thread_cmd,
            texthook_select_all_hookcode_cmd,
            texthook_update_game_hook_settings_cmd,
            texthook_validate_filter_regex_cmd,
            texthook_reset_game_hook_settings_cmd,
            texthook_insert_hook_code_cmd,
            texthook_remove_hook_code_cmd,
            texthook_toggle_pause_cmd,
            texthook_copy_last_lines_cmd,
            texthook_copy_text_cmd,
            texthook_clear_history_cmd,
            texthook_export_history_txt_cmd,
            texthook_open_history_folder_cmd,
            texthook_open_hook_folder_cmd,
            texthook_analytics_cmd,
            texthook_update_progress_cmd,
            texthook_fetch_jiten_cmd,
            texthook_reset_analytics_cmd,
            texthook_logs_cmd,
            texthook_clear_logs_cmd,
            app_quit_cmd,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Hygger Presence");

    core::debug_log("startup: Tauri app built, entering event loop");
    app.run(move |app_handle, event| {
        // The pump must remain alive while workers finish their final
        // UI posts. Route native exit requests through the same off-thread quit.
        if let tauri::RunEvent::ExitRequested { api, .. } = &event {
            if !app_handle.state::<AppState>().exit_ready.load(Ordering::Acquire) {
                api.prevent_exit();
                let app = app_handle.clone();
                tauri::async_runtime::spawn_blocking(move || tray::quit_application(&app));
            }
        }
        if let tauri::RunEvent::Exit = event {
            watchdog::stop();
            if let Some(verified) = pending_update_exit.take_verified_for_install() {
                let _ = updater::install_on_exit(&verified.path, None);
            }
        }
    });
}
