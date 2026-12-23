//! Hygger Presence - Core detection, session clock, routes, focus hook, and presence engine.
//!
//! 1:1 port of `hp2/engine.py` with native WinEvent hooks, process-exit watchers,
//! background VNDB metadata refill & `auto_mark_playing` hooks, and throttled,
//! diff-checked state emission for the Tauri frontend.

use crate::core::{debug_log, format_time, SMART_TIME_FORMAT};
use crate::detector::{path_basename_lower, Detector, FocusState, LiveSystemEnv, SystemEnv};
use crate::discord_rpc::{
    clip_text, ActivityButton, ActivityPayload, DefaultRpcConnector, RpcConnector, RpcSupervisor,
};
use crate::emulators::{is_emulator_entry, is_known_emulator_exe};
use crate::stats::StatsStore;
use crate::winapi::{self, ProcessExitWaiter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ====================== CONSTANTS (VERBATIM FROM hp2/engine.py) ======================

pub const MAX_LINE: usize = 128;
pub const RPC_CALL_TIMEOUT: f64 = 10.0;
pub const RPC_LOCK_TIMEOUT: f64 = 5.0;
pub const KEEPALIVE: f64 = 20.0;
pub const MISSING_GRACE: f64 = 2.0;
pub const EMULATOR_MISSING_GRACE: f64 = 0.5;
pub const HEAL_EVERY: f64 = 300.0;
pub const MIN_PUSH_INTERVAL: f64 = 0.8;
pub const PUSH_BURST: usize = 5;
pub const PUSH_WINDOW: f64 = 20.0;
pub const STATUS_DEBOUNCE: f64 = 1.0;
pub const RPC_STALL: f64 = 8.0;

pub const POLL_INTERVAL: f64 = 1.0;
pub const READING_CHECKPOINT_INTERVAL: f64 = 60.0;
pub const SCAN_INTERVAL: f64 = 3.0;
pub const IDLE_SCAN_INTERVAL: f64 = 2.0;
pub const SESSION_GRACE: f64 = 8.0;
pub const IDLE_SECONDS_DEFAULT: u64 = 300;
pub const IDLE_SECONDS_MIN: u64 = 10;
pub const IDLE_SECONDS_MAX: u64 = 4 * 60 * 60; // 14400
pub const IDLE_THRESHOLD: u64 = IDLE_SECONDS_DEFAULT;

pub fn default_engine_templates() -> Value {
    json!({
        "Reading": {
            "name": "{title}",
            "details": "{developer} | {year}",
            "state": "{status} \u{2022} Total {total_time}",
        },
        "Paused": {
            "name": "{title}",
            "details": "{developer} | {year}",
            "state": "{status} \u{2022} Session {session_time} \u{2022} Total {total_time}",
        },
        "Idle": {
            "name": "{title}",
            "details": "{developer} | {year}",
            "state": "{status} \u{2022} Session {session_time} \u{2022} Total {total_time}",
        },
    })
}

// ====================== PURE HELPER FUNCTIONS ======================

pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Collapse whitespace and truncate to `limit` characters with an ellipsis (`\u{2026}`).
pub fn clip(value: &str, limit: usize) -> String {
    clip_text(value, limit)
}

/// Fill every known `{token}`; unknown tokens are left untouched.
pub fn subst(text: &str, mapping: &HashMap<String, String>) -> String {
    let mut out = text.to_string();
    for (key, value) in mapping {
        let token = format!("{{{key}}}");
        if out.contains(&token) {
            out = out.replace(&token, value);
        }
    }
    out
}

/// Rating on the 0-10 scale with two decimals, or `"N/A"`.
/// Numbers `> 10` (VNDB v2 0-100 scale) are divided by `10.0`.
pub fn rating_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "N/A".to_string(),
        Some(Value::Number(n)) => {
            if let Some(mut num) = n.as_f64() {
                if num > 10.0 {
                    num /= 10.0;
                }
                format!("{num:.2}")
            } else {
                "N/A".to_string()
            }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == "N/A" {
                return "N/A".to_string();
            }
            let normalized = trimmed.replace(',', ".");
            if let Ok(mut num) = normalized.parse::<f64>() {
                if num > 10.0 {
                    num /= 10.0;
                }
                format!("{num:.2}")
            } else {
                s.clone()
            }
        }
        Some(other) => other.to_string(),
    }
}

/// Clamp idle threshold to `[IDLE_SECONDS_MIN (10), IDLE_SECONDS_MAX (14400)]`.
pub fn clamp_idle(value: Option<f64>) -> u64 {
    match value {
        Some(v) if v.is_finite() => {
            let secs = v as i64;
            secs.clamp(IDLE_SECONDS_MIN as i64, IDLE_SECONDS_MAX as i64) as u64
        }
        _ => IDLE_SECONDS_DEFAULT,
    }
}

pub type GameKey = (String, String, String, String);
pub type PushIdentity = (String, String, String);

pub fn game_str<'a>(game: &'a Value, key: &str) -> &'a str {
    game.get(key).and_then(Value::as_str).unwrap_or("")
}

/// True when `game.vndb_labels` contains the `"Finished"` status label (matching Library/Games).
pub fn is_game_finished(game: &Value) -> bool {
    game.get("vndb_labels")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|label| label.trim().eq_ignore_ascii_case("finished"))
        })
}

/// The Discord preview and the actual RPC must agree, including after a failed crop.
fn discord_covers(game: &Value) -> (&str, &str) {
    let remote = |key| {
        let url = game_str(game, key);
        (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
    };
    let fallback = remote("vndb_image")
        .or_else(|| remote("image"))
        .unwrap_or("");
    (remote("custom_cover_url").unwrap_or(fallback), fallback)
}

#[test]
fn discord_cover_never_uses_a_local_path() {
    let mut game = serde_json::json!({"image": "C:\\covers\\full.png"});
    assert_eq!(discord_covers(&game), ("", ""));
    let original = "https://t.vndb.org/cv/12/3456.jpg";
    let square = "https://kappalol.com/abc123.png";
    game["vndb_image"] = original.into();
    game["custom_cover_url"] = square.into();
    assert_eq!(discord_covers(&game), (square, original));
    game["custom_cover_url"] = "".into();
    assert_eq!(discord_covers(&game), (original, original));
}

pub fn game_f64(game: &Value, key: &str) -> f64 {
    match game.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

pub fn set_game_f64(game: &mut Value, key: &str, val: f64) {
    if let Some(map) = game.as_object_mut() {
        if let Some(num) = serde_json::Number::from_f64(val) {
            map.insert(key.to_string(), Value::Number(num));
        }
    }
}

pub fn game_key(game: &Value) -> GameKey {
    let exe = game_str(game, "exe").to_string();
    let vndb = game_str(game, "vndb_id").to_string();
    let title = {
        let t = game_str(game, "title");
        if !t.is_empty() {
            t.to_string()
        } else {
            game_str(game, "original").to_string()
        }
    };
    let emu_tid = game_str(game, "emulator_title_id").to_string();
    (exe, vndb, title, emu_tid)
}

pub fn game_folder_lower(game: &Value) -> String {
    let exe = game_str(game, "exe");
    if exe.is_empty() {
        return String::new();
    }
    Path::new(exe)
        .parent()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// True when both entries represent the same game (e.g., launcher -> engine handover).
pub fn same_game(first: &Value, second: &Value) -> bool {
    if !first.is_object() || !second.is_object() {
        return false;
    }
    if is_emulator_entry(first) || is_emulator_entry(second) {
        return game_key(first) == game_key(second);
    }
    let title_of = |g: &Value| {
        let orig = game_str(g, "original").trim();
        if !orig.is_empty() {
            orig.to_string()
        } else {
            game_str(g, "title").trim().to_string()
        }
    };
    let title_a = title_of(first);
    let title_b = title_of(second);
    if !title_a.is_empty() && title_a == title_b {
        return true;
    }
    let folder_a = game_folder_lower(first);
    let folder_b = game_folder_lower(second);
    !folder_a.is_empty() && folder_a == folder_b
}

// ====================== SERIALIZABLE PUBLIC TYPES ======================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewState {
    pub title: String,
    pub details: String,
    pub state: String,
    pub status: String,
    pub start: Option<i64>,
    pub image: String,
    pub large_image: String,
    pub small_image: String,
    pub large_text: String,
    pub small_text: String,
    pub vars: HashMap<String, String>,
    pub vndb_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteRow {
    pub name: String,
    pub seconds: f64,
    pub acc: f64,
    pub order: i64,
    pub count: bool,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteInput {
    pub name: String,
    pub seconds: f64,
    pub acc: f64,
    #[serde(default)]
    pub count: Option<bool>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub order: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunningGameEntry {
    pub game: Value,
    pub exe_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStateSnapshot {
    pub sequence: u64,
    /// Unix seconds shared by every display clock in this sample.
    pub sampled_at: f64,
    pub status_since: f64,
    pub clock_running: bool,
    pub pending_seconds: f64,
    pub stats_revision: u64,
    pub game: Option<Value>,
    pub status: Option<String>,
    pub preview: Option<PreviewState>,
    pub session_seconds: f64,
    pub total_seconds: f64,
    pub presence_enabled: bool,
    pub record_time: bool,
    #[serde(default)]
    pub time_suppressed_finished: bool,
    pub idle_seconds: u64,
    #[serde(default)]
    pub idle_rollback_seconds: f64,
    pub pinned_exe: Option<String>,
    pub last_error: String,
    pub rpc_error: String,
    pub rpc_connected: bool,
    pub card_shown: bool,
    #[serde(skip)]
    pub preview_revision: u64,
    #[serde(skip)]
    pub tracked_pids_sig: u64,
}

fn pids_signature(pids: &HashSet<u32>) -> u64 {
    if pids.is_empty() {
        return 0;
    }
    let mut sorted: Vec<u32> = pids.iter().copied().collect();
    sorted.sort_unstable();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for pid in sorted {
        h ^= pid as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Compact diff key so we only emit Tauri frontend events when visible UI state changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDiffKey {
    pub clock_running: bool,
    pub stats_revision: u64,
    pub preview_revision: u64,
    pub tracked_pids_sig: u64,
    pub game_key: Option<GameKey>,
    pub status: Option<String>,
    pub preview_title: String,
    pub preview_details: String,
    pub preview_state: String,
    pub preview_image: String,
    pub banked_total_whole_sec: u64,
    pub presence_enabled: bool,
    pub record_time: bool,
    pub time_suppressed_finished: bool,
    pub idle_seconds: u64,
    pub pinned_exe: Option<String>,
    pub last_error: String,
    pub rpc_error: String,
    pub rpc_connected: bool,
    pub card_shown: bool,
}

impl StateDiffKey {
    /// True when everything except timer-formatted preview lines (`preview_details`, `preview_state`) matches.
    pub fn structural_eq(&self, other: &Self) -> bool {
        self.clock_running == other.clock_running
            && self.stats_revision == other.stats_revision
            && self.preview_revision == other.preview_revision
            && self.tracked_pids_sig == other.tracked_pids_sig
            && self.game_key == other.game_key
            && self.status == other.status
            && self.preview_title == other.preview_title
            && self.preview_image == other.preview_image
            && self.banked_total_whole_sec == other.banked_total_whole_sec
            && self.presence_enabled == other.presence_enabled
            && self.record_time == other.record_time
            && self.time_suppressed_finished == other.time_suppressed_finished
            && self.idle_seconds == other.idle_seconds
            && self.pinned_exe == other.pinned_exe
            && self.last_error == other.last_error
            && self.rpc_error == other.rpc_error
            && self.rpc_connected == other.rpc_connected
            && self.card_shown == other.card_shown
    }
}

impl EngineStateSnapshot {
    pub fn diff_key(&self) -> StateDiffKey {
        let banked = self
            .game
            .as_ref()
            .map(|g| game_f64(g, "total_seconds").max(0.0) as u64)
            .unwrap_or(0);
        StateDiffKey {
            clock_running: self.clock_running,
            stats_revision: self.stats_revision,
            preview_revision: self.preview_revision,
            tracked_pids_sig: self.tracked_pids_sig,
            game_key: self.game.as_ref().map(game_key),
            status: self.status.clone(),
            preview_title: self
                .preview
                .as_ref()
                .map(|p| p.title.clone())
                .unwrap_or_default(),
            preview_details: self
                .preview
                .as_ref()
                .map(|p| p.details.clone())
                .unwrap_or_default(),
            preview_state: self
                .preview
                .as_ref()
                .map(|p| p.state.clone())
                .unwrap_or_default(),
            preview_image: self
                .preview
                .as_ref()
                .map(|p| p.image.clone())
                .unwrap_or_default(),
            banked_total_whole_sec: banked,
            presence_enabled: self.presence_enabled,
            record_time: self.record_time,
            time_suppressed_finished: self.time_suppressed_finished,
            idle_seconds: self.idle_seconds,
            pinned_exe: self.pinned_exe.clone(),
            last_error: self.last_error.clone(),
            rpc_error: self.rpc_error.clone(),
            rpc_connected: self.rpc_connected,
            card_shown: self.card_shown,
        }
    }
}

// ====================== HOOK CALLBACK TYPES ======================

pub type SaveCallback = Arc<dyn Fn(&[Value]) + Send + Sync>;
pub type ChangeCallback = Arc<dyn Fn(&EngineStateSnapshot) + Send + Sync>;
pub type MetaFetchFn = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;
/// Called on a background thread when a game enters `Reading`: `(game, config) -> Option<metadata_patch>`.
pub type AutoMarkPlayingFn = Arc<dyn Fn(&Value, &Value) -> Option<Value> + Send + Sync>;

/// Production metadata refill fetcher wired into `_meta_loop` (`hp2/engine.py:224-228`).
pub fn default_meta_fetcher() -> MetaFetchFn {
    Arc::new(|vndb_id: &str| {
        let info = crate::vndb::fetch_vndb(vndb_id, None, true, None, true);
        if info.is_none() {
            debug_log(&format!("vndb refresh failed: {vndb_id}"));
        }
        info
    })
}

/// Production `auto_fetch_vndb` + `auto_mark_playing` hook (`hp2/ui.py:13127-13146`).
pub fn default_auto_mark_playing_hook() -> AutoMarkPlayingFn {
    Arc::new(|game: &Value, cfg: &Value| {
        let vcfg = cfg.get("vndb").and_then(Value::as_object);
        let rcfg = cfg.get("ratings").and_then(Value::as_object);
        let token = vcfg
            .and_then(|v| v.get("api_token"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let do_fetch = cfg
            .get("auto_fetch_vndb")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let do_mark = vcfg
            .and_then(|v| v.get("auto_mark_playing"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && !token.is_empty();
        let vndb_id = game_str(game, "vndb_id").trim().to_lowercase();

        let mut info: Option<Value> = None;
        if do_fetch {
            let fetch_vndb_rank = rcfg
                .and_then(|r| r.get("fetch_vndb_rank"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let fetch_bangumi_flag = rcfg
                .and_then(|r| r.get("fetch_bangumi"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let fetch_egs_flag = rcfg
                .and_then(|r| r.get("fetch_erogamescape"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let fetched = crate::ratings::fetch_all_ratings(
                game,
                token,
                fetch_vndb_rank,
                fetch_bangumi_flag,
                fetch_egs_flag,
                true,
                None,
                None,
            );
            if fetched.as_object().is_some_and(|m| !m.is_empty()) {
                info = Some(fetched);
            }
        }

        if do_mark && !vndb_id.is_empty() && crate::vndb::mark_playing(&vndb_id, token, 10) {
            let mut target = info.unwrap_or_else(|| json!({}));
            let mut labels: Vec<String> = game
                .get("vndb_labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if !labels.iter().any(|l| l == "Playing") {
                labels.retain(|l| !matches!(l.as_str(), "Stalled" | "Dropped" | "Wishlist"));
                labels.insert(0, "Playing".to_string());
            }
            if let Some(map) = target.as_object_mut() {
                map.insert("vndb_labels".to_string(), json!(labels));
            }
            info = Some(target);
        }

        info
    })
}

struct ExitWatchEntry {
    watch_pid: u32,
    waiter: ProcessExitWaiter,
}

// ====================== FOCUS HOOK (Win32 SetWinEventHook) ======================

#[cfg(windows)]
mod focus_hook_win {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::{HANDLE, HWND, WAIT_OBJECT_0, WAIT_FAILED};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage,
        EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, MSG, MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS,
        PM_REMOVE, QS_ALLINPUT, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };

    type FocusCb = Arc<dyn Fn(Option<isize>) + Send + Sync>;

    static ACTIVE_CALLBACK: LazyLock<Mutex<Option<FocusCb>>> = LazyLock::new(|| Mutex::new(None));

    unsafe extern "system" fn win_event_proc(
        _h_win_event_hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _dw_event_thread: u32,
        _dwms_event_time: u32,
    ) {
        // EVENT_OBJECT_SHOW fires for child controls/tooltips too; only top-level windows
        // (id_object == 0 && id_child == 0) matter.
        if event == EVENT_OBJECT_SHOW && (id_object != 0 || id_child != 0) {
            return;
        }
        let cb = ACTIVE_CALLBACK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(callback) = cb {
            let arg = if event == EVENT_OBJECT_SHOW && !hwnd.0.is_null() {
                Some(hwnd.0 as isize)
            } else {
                None
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(arg)));
        }
    }

    pub struct FocusHookHandle {
        shutdown: Arc<OwnedHandle>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl FocusHookHandle {
        pub fn start<F>(on_focus: F) -> Option<Self>
        where
            F: Fn(Option<isize>) + Send + Sync + 'static,
        {
            let event = unsafe { CreateEventW(None, true, false, None) }.ok()?;
            // Keep the stop handle alive until the hook thread has left its message wait.
            let shutdown = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
            let signal = Arc::clone(&shutdown);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_clone = Arc::clone(&stop);
            {
                let mut guard = ACTIVE_CALLBACK.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(Arc::new(on_focus));
            }

            let thread = std::thread::Builder::new()
                .name("focus-hook".to_string())
                .spawn(move || {
                    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                    let handles = [HANDLE(signal.as_raw_handle())];
                    // Do NOT skip own process on EVENT_SYSTEM_FOREGROUND: clicking directly onto
                    // Hygger Presence's own window is a real focus change (Reading -> Paused).
                    let fg_hook = unsafe {
                        SetWinEventHook(
                            EVENT_SYSTEM_FOREGROUND,
                            EVENT_SYSTEM_FOREGROUND,
                            None,
                            Some(win_event_proc),
                            0,
                            0,
                            WINEVENT_OUTOFCONTEXT,
                        )
                    };
                    let show_hook = unsafe {
                        SetWinEventHook(
                            EVENT_OBJECT_SHOW,
                            EVENT_OBJECT_SHOW,
                            None,
                            Some(win_event_proc),
                            0,
                            0,
                            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                        )
                    };

                    if fg_hook.0.is_null() && show_hook.0.is_null() {
                        if com { unsafe { CoUninitialize() } }
                        return;
                    }

                    let mut msg = MSG::default();
                    while !stop_clone.load(Ordering::SeqCst) {
                        unsafe {
                            let result = MsgWaitForMultipleObjectsEx(
                                Some(&handles),
                                INFINITE,
                                QS_ALLINPUT,
                                MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0),
                            );
                            if result == WAIT_OBJECT_0 || result == WAIT_FAILED { break; }
                            while PeekMessageW(&mut msg, HWND(std::ptr::null_mut::<c_void>()), 0, 0, PM_REMOVE)
                                .as_bool()
                            {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                                if stop_clone.load(Ordering::SeqCst) {
                                    break;
                                }
                            }
                        }
                    }

                    unsafe {
                        if !fg_hook.0.is_null() {
                            let _ = UnhookWinEvent(fg_hook);
                        }
                        if !show_hook.0.is_null() {
                            let _ = UnhookWinEvent(show_hook);
                        }
                        if com { CoUninitialize(); }
                    }
                })
                .map_err(|_| {
                    *ACTIVE_CALLBACK.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }).ok()?;

            Some(Self {
                shutdown,
                stop,
                thread: Some(thread),
            })
        }

        pub fn stop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            unsafe { let _ = SetEvent(HANDLE(self.shutdown.as_raw_handle())); }
            {
                let mut guard = ACTIVE_CALLBACK.lock().unwrap_or_else(|e| e.into_inner());
                *guard = None;
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for FocusHookHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(not(windows))]
mod focus_hook_win {
    pub struct FocusHookHandle;
    impl FocusHookHandle {
        pub fn start<F>(_on_focus: F) -> Option<Self>
        where
            F: Fn(Option<isize>) + Send + Sync + 'static,
        {
            None
        }
        pub fn stop(&mut self) {}
    }
}

pub use focus_hook_win::FocusHookHandle;

// ====================== ENGINE STRUCT ======================

pub struct Engine {
    pub games: Vec<Value>,
    pub detector: Detector,
    pub idle_seconds: u64,
    pub client_id: String,
    pub templates: Value,
    pub opts: Value,
    pub config: Value,
    pub stats: Option<Arc<StatsStore>>,
    pub rpc: Arc<RpcSupervisor>,

    pub on_change: Option<ChangeCallback>,
    pub on_save: Option<SaveCallback>,
    pub meta_fetcher: Option<MetaFetchFn>,
    pub auto_mark_playing_hook: Option<AutoMarkPlayingFn>,
    pub exit_wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,

    // Scan cache
    scan_cache_key: Option<GameKey>,
    scan_cache_pids: HashSet<u32>,
    scan_cache_time: f64,

    // Metadata refill state
    vndb_retry_at: HashMap<String, f64>,
    meta_tx: Option<Sender<String>>,
    meta_rx_results: Option<Receiver<(String, Value)>>,
    auto_fetch_key: Option<(String, String)>,
    auto_mark_rx: Option<Receiver<(GameKey, Value)>>,
    auto_mark_tx: Option<Sender<(GameKey, Value)>>,

    // Stats buffer & heal
    stat_buffer: f64,
    stats_revision: u64,
    stat_end: f64,
    pending_writes: std::collections::VecDeque<(Value, f64, f64)>,
    stat_buffer_game_key: Option<GameKey>,
    stat_buffer_game_snapshot: Option<Value>,
    last_heal: f64,

    // Presence push & debounce state
    pushed_identity: Option<PushIdentity>,
    pushed_status: Option<String>,
    status_candidate: Option<(String, f64)>,
    last_push_begin: f64,
    sent_log: Vec<f64>,
    seen_rpc_state_gen: u64,
    seen_rpc_status_gen: u64,
    watchdog_busy: bool,
    missing_since: Option<f64>,
    tracked_pids: HashSet<u32>,
    status_since: f64,
    clock_log_at: i64,

    // Public live state
    pub pinned_exe: Option<String>,
    pub presence_enabled: bool,
    pub record_time: bool,
    pub stop_counting_finished_games: bool,
    preview_revision: u64,
    pub active_game_key: Option<GameKey>,
    pub status: Option<String>,
    pub preview: Option<PreviewState>,
    pub session_seconds: f64,
    pub total_seconds: f64,
    pub last_error: String,

    // Session clock & memory
    reading_start: Option<f64>,
    checkpoint_at: Option<f64>,
    last_idle_rollback: f64,
    session_accumulated: f64,
    session_memory: HashMap<GameKey, (f64, Option<f64>)>,
    session_games: HashMap<GameKey, Value>,
    session_key: Option<GameKey>,

    // Exit watchers
    exit_watch: HashMap<String, ExitWatchEntry>,
}

impl Engine {
    pub fn new(
        client_id: String,
        templates: Value,
        opts: Value,
        config: Value,
        stats: Option<Arc<StatsStore>>,
        idle_seconds: Option<f64>,
        record_time: bool,
    ) -> Self {
        let mut eng = Self::with_backends(
            client_id,
            templates,
            opts,
            config,
            stats,
            idle_seconds,
            record_time,
            Arc::new(LiveSystemEnv),
            Arc::new(DefaultRpcConnector::default()),
        );
        eng.meta_fetcher = Some(default_meta_fetcher());
        eng.auto_mark_playing_hook = Some(default_auto_mark_playing_hook());
        eng
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_backends(
        client_id: String,
        templates: Value,
        opts: Value,
        config: Value,
        stats: Option<Arc<StatsStore>>,
        idle_seconds: Option<f64>,
        record_time: bool,
        env: Arc<dyn SystemEnv>,
        rpc_connector: Arc<dyn RpcConnector>,
    ) -> Self {
        let rpc = Arc::new(RpcSupervisor::new(client_id.clone(), rpc_connector));
        let (am_tx, am_rx) = mpsc::channel();
        let stop_counting_finished_games = config
            .get("stop_counting_finished_games")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Self {
            games: Vec::new(),
            detector: Detector::new(env),
            idle_seconds: clamp_idle(idle_seconds),
            client_id,
            templates: if templates.is_object() {
                templates
            } else {
                default_engine_templates()
            },
            opts: if opts.is_object() { opts } else { json!({}) },
            config,
            stats,
            rpc,
            on_change: None,
            on_save: None,
            meta_fetcher: None,
            auto_mark_playing_hook: None,
            exit_wake_cb: None,
            scan_cache_key: None,
            scan_cache_pids: HashSet::new(),
            scan_cache_time: 0.0,
            vndb_retry_at: HashMap::new(),
            meta_tx: None,
            meta_rx_results: None,
            auto_fetch_key: None,
            auto_mark_rx: Some(am_rx),
            auto_mark_tx: Some(am_tx),
            stat_buffer: 0.0,
            stats_revision: 0,
            stat_end: 0.0,
            pending_writes: Default::default(),
            stat_buffer_game_key: None,
            stat_buffer_game_snapshot: None,
            last_heal: 0.0,
            pushed_identity: None,
            pushed_status: None,
            status_candidate: None,
            last_push_begin: 0.0,
            sent_log: Vec::new(),
            seen_rpc_state_gen: 0,
            seen_rpc_status_gen: 0,
            watchdog_busy: false,
            missing_since: None,
            tracked_pids: HashSet::new(),
            status_since: 0.0,
            clock_log_at: 0,
            pinned_exe: None,
            presence_enabled: true,
            record_time,
            stop_counting_finished_games,
            preview_revision: 0,
            active_game_key: None,
            status: None,
            preview: None,
            session_seconds: 0.0,
            total_seconds: 0.0,
            last_error: String::new(),
            reading_start: None,
            checkpoint_at: None,
            last_idle_rollback: 0.0,
            session_accumulated: 0.0,
            session_memory: HashMap::new(),
            session_games: HashMap::new(),
            session_key: None,
            exit_watch: HashMap::new(),
        }
    }

    // ====================== GAME LOOKUP HELPERS ======================

    pub fn game_index_by_key(&self, key: &GameKey) -> Option<usize> {
        // This lookup runs several times per sample. Avoid allocating four
        // Strings for each unrelated library entry.
        self.games.iter().position(|g| {
            game_str(g, "exe") == key.0 && game_str(g, "vndb_id") == key.1
                && game_str(g, "emulator_title_id") == key.3
                && match game_str(g, "title") {
                    "" => game_str(g, "original") == key.2,
                    title => title == key.2,
                }
        })
    }

    pub fn active_game(&self) -> Option<&Value> {
        let key = self.active_game_key.as_ref()?;
        self.game_index_by_key(key)
            .and_then(|idx| self.games.get(idx))
            .or_else(|| self.session_games.get(key))
    }

    pub fn active_game_index(&self) -> Option<usize> {
        let key = self.active_game_key.as_ref()?;
        self.game_index_by_key(key)
    }

    /// True when the option is enabled and `game` has the `"Finished"` status label.
    pub fn is_time_suppressed_for_game(&self, game: &Value) -> bool {
        self.stop_counting_finished_games && is_game_finished(game)
    }

    pub fn active_game_time_suppressed(&self) -> bool {
        self.active_game()
            .is_some_and(|g| self.is_time_suppressed_for_game(g))
    }

    pub fn effective_record_time(&self) -> bool {
        self.record_time && !self.active_game_time_suppressed()
    }

    pub fn effective_record_time_for_game(&self, game: &Value) -> bool {
        self.record_time && !self.is_time_suppressed_for_game(game)
    }

    pub fn state_snapshot(&self) -> EngineStateSnapshot {
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        let rpc_st = self.rpc.snapshot();
        let now = unix_now();
        let game = self.active_game();
        let suppressed = game.is_some_and(|g| self.is_time_suppressed_for_game(g));
        let eff_record = self.record_time && !suppressed;
        let open = self.open_seconds(now, None);
        let session_seconds = (self.session_accumulated + open).max(0.0);
        let total_seconds = game
            .map_or(self.total_seconds, |g| game_f64(g, "total_seconds").max(0.0) + open)
            .max(session_seconds);

        EngineStateSnapshot {
            sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
            sampled_at: now,
            status_since: self.status_since,
            clock_running: self.reading_start.is_some() && eff_record,
            pending_seconds: self.stat_buffer + open,
            stats_revision: self.stats_revision,
            game: game.cloned(),
            status: self.status.clone(),
            preview: self.preview.clone(),
            session_seconds,
            total_seconds,
            presence_enabled: self.presence_enabled,
            record_time: self.record_time,
            time_suppressed_finished: suppressed,
            idle_seconds: self.idle_seconds,
            idle_rollback_seconds: if self.status.as_deref() == Some("Idle") {
                self.last_idle_rollback
            } else {
                0.0
            },
            pinned_exe: self.pinned_exe.clone(),
            last_error: self.last_error.clone(),
            rpc_error: rpc_st.last_error,
            rpc_connected: rpc_st.connected,
            card_shown: rpc_st.card_shown,
            preview_revision: self.preview_revision,
            tracked_pids_sig: pids_signature(&self.tracked_pids),
        }
    }

    fn sync_rpc_invalidations(&mut self) {
        let st = self.rpc.snapshot();
        if st.state_invalidation_gen != self.seen_rpc_state_gen {
            self.seen_rpc_state_gen = st.state_invalidation_gen;
            self.pushed_identity = None;
            self.pushed_status = None;
        }
        if st.status_invalidation_gen != self.seen_rpc_status_gen {
            self.seen_rpc_status_gen = st.status_invalidation_gen;
            self.pushed_status = None;
        }

    }

    pub fn save_games_now(&self) {
        if let Some(ref cb) = self.on_save {
            cb(&self.games);
        }
    }

    fn notify(&self) {
        if let Some(ref cb) = self.on_change {
            let snap = self.state_snapshot();
            cb(&snap);
        }
    }

    // ====================== DETECTION & SCANNING ======================

    pub fn scan(&mut self, force: bool, now: f64) -> Option<(usize, HashSet<u32>)> {
        let mut do_force = force;
        if self.scan_cache_key.is_none() {
            if !do_force && (now - self.scan_cache_time) < IDLE_SCAN_INTERVAL {
                return None;
            }
            do_force = true;
        }
        if !do_force
            && self.scan_cache_key.is_some()
            && (now - self.scan_cache_time) < SCAN_INTERVAL
        {
            if let Some(ref key) = self.scan_cache_key {
                if let Some(idx) = self.game_index_by_key(key) {
                    if is_emulator_entry(&self.games[idx]) {
                        let still_active = self.scan_cache_pids.iter().any(|&pid| {
                            self.detector
                                .emulator_score_for_pid(&self.games[idx], pid, None, None)
                                .0
                                > 0
                        });
                        if still_active {
                            return Some((idx, self.scan_cache_pids.clone()));
                        }
                    } else {
                        return Some((idx, self.scan_cache_pids.clone()));
                    }
                }
            }
        }
        let found = self.detector.find_active_game(&self.games);
        match found {
            Some((idx, pids)) => {
                self.scan_cache_key = Some(game_key(&self.games[idx]));
                self.scan_cache_pids = pids.clone();
                self.scan_cache_time = now;
                Some((idx, pids))
            }
            None => {
                self.scan_cache_key = None;
                self.scan_cache_pids.clear();
                self.scan_cache_time = now;
                None
            }
        }
    }

    fn pids_alive(&self, pids: &HashSet<u32>) -> bool {
        pids.iter().any(|&pid| self.detector.env.pid_exists(pid))
    }

    fn names_of(game: &Value) -> HashSet<String> {
        let mut names = HashSet::new();
        let exe = game_str(game, "exe");
        if !exe.is_empty() {
            let bn = path_basename_lower(exe);
            if !bn.is_empty() {
                names.insert(bn);
            }
        }
        if let Some(arr) = game.get("process_names").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let cleaned = s.trim().to_lowercase();
                    if !cleaned.is_empty() {
                        names.insert(cleaned);
                    }
                }
            }
        }
        names
    }

    pub fn process_matches(game: &Value, name: &str, path: Option<&Path>) -> bool {
        if name.is_empty()
            || is_emulator_entry(game)
            || Detector::is_blocked_emulator_exe(game)
        {
            return false;
        }
        let lowered = name.to_lowercase();
        let exe = game_str(game, "exe");
        // A focus event tests every candidate against just one process.
        // Avoid building and discarding an entire alias set for each game.
        if path_basename_lower(exe) == lowered ||
            game.get("process_names").and_then(Value::as_array).is_some_and(|names|
                names.iter().filter_map(Value::as_str).any(|s| s.trim().to_lowercase() == lowered))
        {
            return true;
        }
        if let (Some(folder), Some(p)) = (
            (!exe.is_empty())
                .then(|| Path::new(exe).parent())
                .flatten(),
            path,
        ) {
            if let Some(pp) = p.parent() {
                return crate::detector::paths_equal(pp, folder);
            }
        }
        false
    }

    pub fn pids_for_game(&self, game_idx: usize) -> HashSet<u32> {
        self.detector.get_game_pids(&self.games, game_idx)
    }

    pub fn pids_for_exe(&self, exe_path: &str) -> HashSet<u32> {
        let Some(idx) = self
            .games
            .iter()
            .position(|g| game_str(g, "exe") == exe_path)
        else {
            return HashSet::new();
        };
        self.pids_for_game(idx)
    }

    pub fn running_games(&self) -> Vec<RunningGameEntry> {
        let rows = self.detector.env.snapshot_processes();
        let names_now: HashSet<&str> = rows
            .iter()
            .filter(|r| !r.name_lower.is_empty())
            .map(|r| r.name_lower.as_str())
            .collect();
        let mut alive = Vec::new();
        for (idx, game) in self.games.iter().enumerate() {
            if is_emulator_entry(game) || Detector::is_blocked_emulator_exe(game) {
                if !self.pids_for_game(idx).is_empty() {
                    let exe = game_str(game, "exe");
                    let hit = if !exe.is_empty() {
                        Path::new(exe)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_string()
                    } else {
                        game_str(game, "title").to_string()
                    };
                    alive.push(RunningGameEntry {
                        game: game.clone(),
                        exe_name: hit,
                    });
                }
                continue;
            }
            let names = Self::names_of(game);
            let mut hit = names
                .iter()
                .find(|n| names_now.contains(n.as_str()))
                .cloned()
                .unwrap_or_default();
            if hit.is_empty() && !self.pids_for_game(idx).is_empty() {
                let exe = game_str(game, "exe");
                hit = if !exe.is_empty() {
                    Path::new(exe)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string()
                } else {
                    game_str(game, "title").to_string()
                };
            }
            if !hit.is_empty() {
                alive.push(RunningGameEntry {
                    game: game.clone(),
                    exe_name: hit,
                });
            }
        }
        alive
    }

    pub fn set_pin(&mut self, exe_path: Option<String>) {
        self.pinned_exe = exe_path.filter(|s| !s.trim().is_empty());
        self.notify();
    }

    pub fn game_of_window(&self, hwnd: isize) -> Option<usize> {
        let pid = winapi::get_window_pid(hwnd)?;
        let path = self.detector.proc_exe(pid);
        let name = path
            .as_ref()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()))
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| self.detector.env.cached_proc_name(pid));
        if name.is_empty() {
            return None;
        }
        if is_known_emulator_exe(&name) {
            return self.detector.emulator_game_for_pid(&self.games, pid, Some(&name));
        }
        self.games
            .iter()
            .position(|g| Self::process_matches(g, &name, path.as_deref()))
    }

    pub fn focused_library_game(&self) -> Option<usize> {
        let pid = self.detector.env.get_foreground_pid()?;
        let path = self.detector.proc_exe(pid);
        let name = path
            .as_ref()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()))
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| self.detector.env.cached_proc_name(pid));
        if name.is_empty() {
            return None;
        }
        if is_known_emulator_exe(&name) {
            return self.detector.emulator_game_for_pid(&self.games, pid, Some(&name));
        }
        self.games
            .iter()
            .position(|g| Self::process_matches(g, &name, path.as_deref()))
    }

    fn status_for(&mut self, game_idx: usize, pids: &HashSet<u32>) -> (&'static str, f64) {
        if pids.is_empty() {
            return ("Idle", 0.0);
        }
        let (focus, _why) = self.detector.resolve_focus(&self.games, game_idx, pids);
        if focus == FocusState::Paused {
            return ("Paused", 0.0);
        }
        let idle = self.detector.env.effective_idle_seconds();
        if idle >= self.idle_seconds as f64 {
            return ("Idle", 0.0);
        }
        ("Reading", idle)
    }

    // ====================== METADATA REFILL & AUTO MARK PLAYING ======================

    fn ensure_metadata(&mut self, game_idx: usize, now: f64) {
        let Some(ref fetcher) = self.meta_fetcher else {
            return;
        };
        let Some(game) = self.games.get(game_idx) else {
            return;
        };
        let dev = game_str(game, "developer");
        let rating = game_str(game, "rating_average");
        let romanized = game_str(game, "romanized");
        let needs = dev.is_empty()
            || dev == "Unknown"
            || rating.is_empty()
            || rating == "N/A"
            || romanized.is_empty();
        let vndb_id = game_str(game, "vndb_id").trim().to_string();
        if !needs || vndb_id.is_empty() {
            return;
        }
        if now < *self.vndb_retry_at.get(&vndb_id).unwrap_or(&0.0) {
            return;
        }
        if self.meta_tx.is_none() {
            let (req_tx, req_rx) = mpsc::channel::<String>();
            let (res_tx, res_rx) = mpsc::channel::<(String, Value)>();
            let fetcher_clone = Arc::clone(fetcher);
            let _ = std::thread::Builder::new()
                .name("hp-vndb".to_string())
                .spawn(move || {
                    while let Ok(vid) = req_rx.recv() {
                        if let Some(info) = fetcher_clone(&vid) {
                            let _ = res_tx.send((vid, info));
                        }
                    }
                });
            self.meta_tx = Some(req_tx);
            self.meta_rx_results = Some(res_rx);
        }
        self.vndb_retry_at.insert(vndb_id.clone(), now + 300.0);
        if let Some(ref tx) = self.meta_tx {
            let _ = tx.send(vndb_id);
        }
    }

    fn drain_metadata_results(&mut self) {
        let mut received = Vec::new();
        if let Some(ref rx) = self.meta_rx_results {
            while let Ok(item) = rx.try_recv() {
                received.push(item);
            }
        }
        if !received.is_empty() {
            let mut changed = false;
            for (vid, info) in received {
                self.vndb_retry_at.remove(&vid);
                for game in &mut self.games {
                    if game_str(game, "vndb_id") == vid {
                        Self::apply_metadata(game, &info);
                        changed = true;
                    }
                }
            }
            if changed {
                self.save_games_now();
            }
        }

        let mut mark_updates = Vec::new();
        if let Some(ref rx) = self.auto_mark_rx {
            while let Ok(item) = rx.try_recv() {
                mark_updates.push(item);
            }
        }
        if !mark_updates.is_empty() {
            let mut changed = false;
            for (key, patch) in mark_updates {
                // Multiple titles can share a launcher or emulator executable.
                if let Some(index) = self.game_index_by_key(&key) {
                    changed |= crate::ratings::merge_vndb(&mut self.games[index], &patch);
                }
            }
            if changed {
                self.save_games_now();
                self.refresh_active_preview();
            }
        }
    }

    pub fn apply_metadata(game: &mut Value, info: &Value) {
        let Some(map) = game.as_object_mut() else {
            return;
        };
        let info_str = |k: &str| {
            info.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        map.insert(
            "developer".to_string(),
            Value::String(info_str("developer").unwrap_or("Unknown").to_string()),
        );
        map.insert(
            "year".to_string(),
            Value::String(info_str("year").unwrap_or("????").to_string()),
        );
        if let Some(img) = info_str("image") {
            map.insert("image".to_string(), Value::String(img.to_string()));
        }
        if let Some(orig) = info_str("original") {
            map.insert("original".to_string(), Value::String(orig.to_string()));
            map.insert("title".to_string(), Value::String(orig.to_string()));
        }
        if let Some(rom) = info_str("romanized") {
            map.insert("romanized".to_string(), Value::String(rom.to_string()));
        } else if !map.contains_key("romanized") {
            map.insert("romanized".to_string(), Value::String(String::new()));
        }

        for key in ["rating_average", "rating_weighted"] {
            if let Some(val) = info.get(key) {
                let text = rating_text(Some(val));
                if !text.is_empty() && text != "N/A" {
                    map.insert(key.to_string(), Value::String(text));
                }
            }
        }
        for key in [
            "vndb_rank",
            "vndb_popularity",
            "vndb_votes",
            "bangumi_id",
            "bangumi_rating",
            "bangumi_rank",
            "bangumi_votes",
            "egs_id",
            "egs_median",
            "egs_average",
            "egs_rank",
            "egs_votes",
        ] {
            if let Some(val) = info.get(key) {
                let s = match val {
                    Value::String(st) => st.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                };
                if !s.is_empty() && (s != "N/A" || !map.contains_key(key)) {
                    map.insert(key.to_string(), Value::String(s));
                }
            }
        }
    }

    fn maybe_trigger_auto_mark_playing(&mut self) {
        let key = self.active_game_key.as_ref()
            .filter(|key| self.status.as_deref() == Some("Reading") && !key.0.is_empty());
        if key.map(|k| (&k.0, &k.3)) == self.auto_fetch_key.as_ref().map(|k| (&k.0, &k.1)) {
            return;
        }
        self.auto_fetch_key = key.map(|k| (k.0.clone(), k.3.clone()));
        let Some(request_key) = key.cloned() else {
            return;
        };
        let Some(ref hook) = self.auto_mark_playing_hook else {
            return;
        };
        let Some(game) = self.active_game().cloned() else {
            return;
        };
        let cfg = self.config.clone();
        let vcfg = cfg.get("vndb").and_then(Value::as_object);
        let do_fetch = cfg
            .get("auto_fetch_vndb")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let do_mark = vcfg
            .and_then(|v| v.get("auto_mark_playing"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && vcfg
                .and_then(|v| v.get("api_token"))
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
        if !do_fetch && !do_mark {
            return;
        }
        let vndb_id = game_str(&game, "vndb_id").trim().to_lowercase();
        if vndb_id.is_empty() && !do_fetch {
            return;
        }
        let hook_clone = Arc::clone(hook);
        let tx = self.auto_mark_tx.clone();
        let _ = std::thread::Builder::new()
            .name("hp-auto-mark".to_string())
            .spawn(move || {
                if let Some(patch) = hook_clone(&game, &cfg) {
                    if let Some(sender) = tx {
                        let _ = sender.send((request_key, patch));
                    }
                }
            });
    }

    // ====================== CLOCK ACCOUNTING ======================

    pub fn open_seconds(&self, now: f64, status_override: Option<&str>) -> f64 {
        let Some(start) = self.reading_start else {
            return 0.0;
        };
        let eff_status = status_override.or(self.status.as_deref());
        if eff_status == Some("Idle") {
            ((now - self.detector.env.effective_idle_seconds()) - start).max(0.0)
        } else {
            (now - start).max(0.0)
        }
    }

    /// Keep in-memory session accumulators synchronized when a game's persisted `total_seconds`
    /// is edited or reduced (e.g., session deletion or manual edit) so `session` never exceeds `total`.
    pub fn sync_session_bounds(&mut self) {
        if let Some(updated) = self.active_game().cloned() {
            let stored = game_f64(&updated, "total_seconds").max(0.0);
            if self.session_accumulated > stored {
                self.session_accumulated = stored;
            }
            if let Some(ref key) = self.active_game_key {
                self.session_games.insert(key.clone(), updated);
            }
        }
        let keys: Vec<GameKey> = self.session_memory.keys().cloned().collect();
        for key in keys {
            if let Some(idx) = self.game_index_by_key(&key) {
                let stored = game_f64(&self.games[idx], "total_seconds").max(0.0);
                if let Some((secs, _)) = self.session_memory.get_mut(&key) {
                    if *secs > stored {
                        *secs = stored;
                    }
                }
            }
        }
    }

    /// Stamp `session_seconds` and `total_seconds` from one time sample (`hp2/engine.py:sample_clock`).
    pub fn sample_clock(&mut self, now: Option<f64>) -> f64 {
        let t = now.unwrap_or_else(unix_now);
        let Some(game) = self.active_game() else {
            return t;
        };
        let stored_total = game_f64(game, "total_seconds").max(0.0);
        let current = self.open_seconds(t, None);
        self.session_seconds = (self.session_accumulated + current).max(0.0);
        // Deliberately excludes stat_buffer (already counted in game["total_seconds"]).
        self.total_seconds = (stored_total + current).max(self.session_seconds);
        t
    }

    /// Played seconds for the current game: `game["total_seconds"] + open_seconds(now)`.
    pub fn live_total(&self, now: Option<f64>) -> f64 {
        let Some(game) = self.active_game() else {
            return self.total_seconds.max(self.session_seconds);
        };
        let t = now.unwrap_or_else(unix_now);
        let current = self.open_seconds(t, None);
        let session = (self.session_accumulated + current).max(0.0);
        (game_f64(game, "total_seconds").max(0.0) + current).max(session)
    }

    /// Seconds not yet in `stats.db`: `_stat_buffer + open_seconds(now)` plus the owning game.
    pub fn pending_seconds(&self, now: Option<f64>) -> (f64, Option<Value>) {
        let t = now.unwrap_or_else(unix_now);
        let total = self.stat_buffer + self.open_seconds(t, None);
        let game = if self.stat_buffer_game_snapshot.is_some() {
            self.stat_buffer_game_snapshot.clone()
        } else if self.reading_start.is_some() {
            self.active_game().cloned()
        } else {
            None
        };
        (total, game)
    }

    fn session_store(&mut self, key: Option<GameKey>, seconds: f64, missing_since: Option<f64>) {
        if let Some(k) = key {
            self.session_memory.insert(k, (seconds, missing_since));
        }
    }

    fn session_forget(&mut self, key: &GameKey) {
        self.session_memory.remove(key);
        self.session_games.remove(key);
    }

    pub fn expire_sessions(&mut self, now: f64) {
        let keys: Vec<GameKey> = self.session_memory.keys().cloned().collect();
        for key in keys {
            let Some(&(secs, missing_since)) = self.session_memory.get(&key) else {
                continue;
            };
            let mut ms = missing_since;
            if ms.is_none() {
                let idx = self.game_index_by_key(&key);
                let Some(game_idx) = idx else {
                    self.session_forget(&key);
                    continue;
                };
                if !self.pids_for_game(game_idx).is_empty() {
                    continue;
                }
                ms = Some(now);
                self.session_memory.insert(key.clone(), (secs, ms));
            }
            if let Some(since) = ms {
                if now - since > SESSION_GRACE {
                    debug_log(&format!(
                        "session dropped: {} after {:.1}s closed",
                        key.0,
                        now - since
                    ));
                    self.session_forget(&key);
                }
            }
        }
    }

    /// Move the session clock to `games[game_idx]`, banking what the previous game earned.
    pub fn apply_clock(&mut self, game_idx: usize, status: &str, now: f64) {
        let key = game_key(&self.games[game_idx]);
        if self.session_key.as_ref() != Some(&key) {
            let previous_key = self.session_key.clone();
            let previous_idx = previous_key
                .as_ref()
                .and_then(|pk| self.game_index_by_key(pk));
            let previous_snapshot = previous_idx
                .map(|i| self.games[i].clone())
                .or_else(|| {
                    previous_key
                        .as_ref()
                        .and_then(|pk| self.session_games.get(pk).cloned())
                });

            if let Some(start) = self.reading_start.take() {
                let segment = (now - start).max(0.0);
                self.session_accumulated += segment;
                if let Some(pidx) = previous_idx {
                    let prev_total = game_f64(&self.games[pidx], "total_seconds");
                    set_game_f64(&mut self.games[pidx], "total_seconds", prev_total + segment);
                    let snap = self.games[pidx].clone();
                    let pkey = game_key(&snap);
                    self.record_segment(&pkey, &snap, start, now);
                } else if let Some(mut snap) = previous_snapshot.clone() {
                    let prev_total = game_f64(&snap, "total_seconds");
                    set_game_f64(&mut snap, "total_seconds", prev_total + segment);
                    let pkey = game_key(&snap);
                    self.record_segment(&pkey, &snap, start, now);
                }
            }

            if previous_key.is_some() {
                self.write_buffer(now);
                self.save_games_now();
            }
            let mut handover = false;
            if let Some(ref pk) = previous_key {
                if *pk != key {
                    let previous_gone = match previous_idx {
                        None => true,
                        Some(pidx) => self.pids_for_game(pidx).is_empty(),
                    };
                    if let Some(ref prev_g) = previous_snapshot {
                        handover = previous_gone && same_game(prev_g, &self.games[game_idx]);
                    }
                }
            }

            let seconds_opt: Option<f64> = if handover {
                let secs = self.session_accumulated;
                if let Some(ref pk) = previous_key {
                    self.session_forget(pk);
                    debug_log(&format!(
                        "session handover: {} -> {} secs={secs:.1}",
                        pk.0,
                        game_str(&self.games[game_idx], "exe")
                    ));
                }
                Some(secs)
            } else if let Some(pk) = previous_key {
                let still_open = previous_idx
                    .is_some_and(|pidx| !self.pids_for_game(pidx).is_empty());
                self.session_store(
                    Some(pk),
                    self.session_accumulated,
                    if still_open { None } else { Some(now) },
                );
                None
            } else {
                None
            };

            self.session_key = Some(key.clone());
            self.session_games
                .insert(key.clone(), self.games[game_idx].clone());
            let stored_total = game_f64(&self.games[game_idx], "total_seconds").max(0.0);
            let seconds = match seconds_opt {
                Some(s) => s,
                None => match self.session_memory.remove(&key) {
                    Some((secs, None)) => secs.min(stored_total),
                    Some((secs, Some(since))) if now - since <= SESSION_GRACE => {
                        secs.min(stored_total)
                    }
                    _ => 0.0,
                },
            };
            self.session_accumulated = seconds.max(0.0);
            self.reading_start = None;
            self.session_seconds = self.session_accumulated;
            self.total_seconds = stored_total.max(self.session_seconds);
        }

        if !self.effective_record_time_for_game(&self.games[game_idx]) {
            if self.reading_start.is_some() {
                self.flush(now);
                self.reading_start = None;
            }
            self.last_idle_rollback = 0.0;
            return;
        }
        if status == "Reading" {
            self.last_idle_rollback = 0.0;
            if self.reading_start.is_none() {
                self.reading_start = Some(now);
                self.checkpoint_at = Some(now + READING_CHECKPOINT_INTERVAL);
            }
            return;
        }
        let Some(start) = self.reading_start.take() else {
            if status != "Idle" {
                self.last_idle_rollback = 0.0;
            }
            return;
        };
        let stop = if status == "Idle" {
            let s = (now - self.detector.env.effective_idle_seconds()).max(start);
            self.last_idle_rollback = (now - s).max(0.0);
            s
        } else {
            self.last_idle_rollback = 0.0;
            now
        };
        let segment = (stop - start).max(0.0);
        self.session_accumulated += segment;
        let cur_total = game_f64(&self.games[game_idx], "total_seconds").max(0.0);
        let next_total = (cur_total + segment).max(self.session_accumulated);
        set_game_f64(&mut self.games[game_idx], "total_seconds", next_total);
        self.session_seconds = self.session_accumulated;
        self.total_seconds = next_total;
        let snap = self.games[game_idx].clone();
        self.session_games.insert(key.clone(), snap.clone());
        self.record_segment(&key, &snap, start, stop);
    }

    // ====================== STATS BUFFERING & REPAIR ======================

    fn record_segment(&mut self, key: &GameKey, game: &Value, start: f64, end: f64) {
        let length = (end - start).max(0.0);
        if length <= 0.0 || self.stats.is_none() {
            return;
        }
        if self.stat_buffer > 0.0 && self.stat_buffer_game_key.as_ref() != Some(key) {
            self.write_buffer(end);
        }
        self.stat_buffer_game_key = Some(key.clone());
        self.stat_buffer_game_snapshot = Some(game.clone());
        self.stat_end = end;
        self.stat_buffer += length;
        if self.stat_buffer >= 5.0 {
            self.write_buffer(end);
        }
    }

    pub fn write_buffer(&mut self, _now: f64) {
        if let Some(game) = self.stat_buffer_game_snapshot.take() {
            self.pending_writes.push_back((game, self.stat_end, self.stat_buffer));
            self.stat_buffer = 0.0;
            self.stat_buffer_game_key = None;
        }
        self.retry_stats();
    }

    fn retry_stats(&mut self) {
        while let Some((game, end, length)) = self.pending_writes.front() {
            let Some(stats) = self.stats.as_ref() else { return };
            let orig = game_str(game, "original");
            let title = if orig.is_empty() { game_str(game, "title") } else { orig };
            let exe = Path::new(game_str(game, "exe")).file_name()
                .and_then(|n| n.to_str()).unwrap_or("");
            if !stats.add(game_str(game, "vndb_id"), title, exe,
                          (end - length) as i64, *end as i64, *length, 0.0) {
                // Keep both identity and original timestamps across a transient SQLite failure.
                break;
            }
            self.pending_writes.pop_front();
            self.stats_changed();
        }
    }

    pub fn stats_changed(&mut self) {
        self.stats_revision = self.stats_revision.wrapping_add(1);
    }

    pub fn flush(&mut self, now: f64) {
        if let Some(start) = self.reading_start.take() {
            let segment = (now - start).max(0.0);
            self.session_accumulated += segment;
            if let Some(idx) = self.active_game_index() {
                let cur = game_f64(&self.games[idx], "total_seconds").max(0.0);
                let next_total = (cur + segment).max(self.session_accumulated);
                set_game_f64(&mut self.games[idx], "total_seconds", next_total);
                self.session_seconds = self.session_accumulated;
                self.total_seconds = next_total;
                let snap = self.games[idx].clone();
                let key = game_key(&snap);
                self.session_games.insert(key.clone(), snap.clone());
                self.record_segment(&key, &snap, start, now);
            } else if let Some(mut snap) = self.active_game().cloned() {
                let cur = game_f64(&snap, "total_seconds").max(0.0);
                let next_total = (cur + segment).max(self.session_accumulated);
                set_game_f64(&mut snap, "total_seconds", next_total);
                self.session_seconds = self.session_accumulated;
                self.total_seconds = next_total;
                let key = game_key(&snap);
                self.record_segment(&key, &snap, start, now);
            }
        }
        // Focus often leaves first. Paused/Idle can still own a sub-five-second tail.
        self.write_buffer(now);
        self.save_games_now();
    }

    /// Write the open Reading segment to `stats.db` without stopping the clock.
    pub fn flush_open_segment(&mut self, now: Option<f64>) -> Option<f64> {
        let Some(start) = self.reading_start else {
            if self.stat_buffer > 0.0 || !self.pending_writes.is_empty() {
                self.write_buffer(now.unwrap_or_else(unix_now));
                self.save_games_now();
            }
            return None;
        };
        let idx = self.active_game_index()?;
        let t = now.unwrap_or_else(unix_now);
        let segment = (t - start).max(0.0);
        self.reading_start = Some(t);
        self.checkpoint_at = Some(t + READING_CHECKPOINT_INTERVAL);
        self.session_accumulated += segment;
        let cur = game_f64(&self.games[idx], "total_seconds").max(0.0);
        let next_total = (cur + segment).max(self.session_accumulated);
        set_game_f64(&mut self.games[idx], "total_seconds", next_total);
        self.session_seconds = self.session_accumulated;
        self.total_seconds = self.live_total(Some(t));
        let snap = self.games[idx].clone();
        let key = game_key(&snap);
        self.session_games.insert(key.clone(), snap.clone());
        self.record_segment(&key, &snap, start, t);
        self.write_buffer(t);
        self.save_games_now();
        Some(t)
    }

    /// Reconcile drift up to `limit` (5.0s) in either direction without ever reducing totals.
    pub fn repair_leaked_totals(&mut self, limit: f64) -> bool {
        let Some(ref stats) = self.stats else {
            return false;
        };
        let mut fixed: Vec<(String, f64)> = Vec::new();
        let mut recovered: Vec<(String, f64)> = Vec::new();
        let Some(mut totals) = stats.repair_totals() else { return false };
        self.last_heal = unix_now();

        for game in &mut self.games {
            if !game.is_object() {
                continue;
            }
            let title = {
                let orig = game_str(game, "original");
                if !orig.is_empty() {
                    orig.to_string()
                } else {
                    game_str(game, "title").to_string()
                }
            };
            let vndb_id = game_str(game, "vndb_id").to_string();
            let stored = game_f64(game, "total_seconds");
            let key = (title, vndb_id);
            let Some(&recorded) = totals.get(&key) else {
                continue;
            };
            let gap = recorded - stored;
            if gap > 0.0 && gap <= limit {
                set_game_f64(game, "total_seconds", stored + gap);
                let label = {
                    let t = game_str(game, "title");
                    if !t.is_empty() {
                        t.to_string()
                    } else {
                        game_str(game, "exe").to_string()
                    }
                };
                fixed.push((label, gap));
            } else if recorded > 0.0 && gap < 0.0 && gap >= -limit {
                let now = unix_now();
                let exe_name = Path::new(game_str(game, "exe"))
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                if !stats.add(
                    &key.1,
                    &key.0,
                    exe_name,
                    (now + gap) as i64,
                    now as i64,
                    -gap,
                    0.0,
                ) { continue; }
                // An alias may use the same pair later in this pass.
                totals.insert(key, stored);
                let label = {
                    let t = game_str(game, "title");
                    if !t.is_empty() {
                        t.to_string()
                    } else {
                        game_str(game, "exe").to_string()
                    }
                };
                recovered.push((label, -gap));
            }
        }

        if !fixed.is_empty() {
            let desc = fixed
                .iter()
                .map(|(n, g)| format!("{n} +{g:.2}s"))
                .collect::<Vec<_>>()
                .join(", ");
            debug_log(&format!("totals repaired from stats.db: {desc}"));
        }
        if !recovered.is_empty() {
            self.stats_changed();
            let desc = recovered
                .iter()
                .map(|(n, g)| format!("{n} +{g:.2}s"))
                .collect::<Vec<_>>()
                .join(", ");
            debug_log(&format!("stats.db completed from totals: {desc}"));
        }
        !fixed.is_empty() || !recovered.is_empty()
    }

    // Only bank through the latest actual input. A later Idle transition
    // must still be able to discard the entire unconfirmed tail, even when
    // the idle threshold spans several checkpoints. Keep cadence separate
    // from reading_start so a long idle tail never triggers per-tick writes.
    fn checkpoint_reading(&mut self, now: f64, idle: f64) {
        if !self.effective_record_time() || self.status.as_deref() != Some("Reading")
            || !self.checkpoint_at.is_some_and(|due| now >= due) {
            return;
        }
        let Some(start) = self.reading_start else { return };
        let confirmed = now - idle.max(0.0);
        if confirmed > start {
            crate::watchdog::engine_stage("checkpoint");
            self.flush_open_segment(Some(confirmed));
            self.sample_clock(Some(now));
        }
        self.checkpoint_at = Some(now + READING_CHECKPOINT_INTERVAL);
    }

    fn maybe_heal(&mut self, now: f64) {
        if self.reading_start.is_some() || self.stat_buffer > 0.0 || !self.pending_writes.is_empty() {
            return;
        }
        if now - self.last_heal < HEAL_EVERY {
            return;
        }
        if self.repair_leaked_totals(5.0) {
            self.save_games_now();
        }
        self.last_heal = now;
    }

    // ====================== ROUTES MANAGEMENT ======================

    fn route_order_of(entry: &Value, fallback: i64) -> i64 {
        let parsed = match entry.get("order") {
            Some(Value::Number(n)) => n.as_i64(),
            Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
            _ => None,
        };
        match parsed {
            Some(o) if o > 0 => o,
            _ => fallback,
        }
    }

    /// Compute the game's routes with accumulative totals walked in read `order`.
    /// Duplicate `order` numbers are preserved; list position breaks ties.
    pub fn routes(game: &Value) -> Vec<RouteRow> {
        let Some(entries) = game.get("routes").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut rows: Vec<RouteRow> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let name = game_str(entry, "name").trim().to_string();
            if name.is_empty() {
                continue;
            }
            let seconds = game_f64(entry, "seconds").max(0.0);
            let order = Self::route_order_of(entry, (index + 1) as i64);
            let count = entry.get("count").and_then(Value::as_bool).unwrap_or(true);
            let category = game_str(entry, "category").trim().to_string();
            rows.push(RouteRow {
                name,
                seconds,
                acc: 0.0,
                order,
                count,
                category,
            });
        }

        let mut sequence: Vec<usize> = (0..rows.len()).collect();
        sequence.sort_by_key(|&i| (rows[i].order, i));
        let mut acc = 0.0;
        for idx in sequence {
            if rows[idx].count {
                acc += rows[idx].seconds;
            }
            rows[idx].acc = acc;
        }
        rows
    }

    pub fn route_names(game: &Value) -> Vec<String> {
        Self::routes(game).into_iter().map(|r| r.name).collect()
    }

    pub fn route_seconds(game: &Value, name: &str) -> f64 {
        if name.is_empty() {
            return 0.0;
        }
        game.get("routes")
            .and_then(Value::as_array)
            .and_then(|arr| arr.iter().find(|e| game_str(e, "name") == name))
            .map(|e| game_f64(e, "seconds"))
            .unwrap_or(0.0)
    }

    pub fn route_total(game: &Value) -> f64 {
        Self::routes(game)
            .into_iter()
            .map(|r| r.acc)
            .fold(0.0f64, f64::max)
    }

    pub fn add_route(
        &mut self,
        game_idx: usize,
        name: &str,
        seconds: f64,
        acc: Option<f64>,
        order: Option<i64>,
        count: bool,
        category: &str,
    ) -> bool {
        let clean_name = name.trim();
        let Some(game) = self.games.get_mut(game_idx) else {
            return false;
        };
        if clean_name.is_empty() {
            return false;
        }
        let existing_rows = Self::routes(game);
        if existing_rows.iter().any(|r| r.name == clean_name) {
            return false;
        }
        let secs = seconds.max(0.0);
        let acc_val = acc
            .unwrap_or_else(|| {
                existing_rows
                    .iter()
                    .map(|r| r.acc)
                    .fold(0.0f64, f64::max)
                    + secs
            })
            .max(0.0);
        let next_order = existing_rows
            .iter()
            .map(|r| r.order)
            .max()
            .map(|m| m + 1)
            .unwrap_or(1);
        let ord = order.map(|o| o.max(1)).unwrap_or(next_order);

        let Some(map) = game.as_object_mut() else {
            return false;
        };
        let routes_val = map
            .entry("routes".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !routes_val.is_array() {
            *routes_val = Value::Array(Vec::new());
        }
        routes_val.as_array_mut().unwrap().push(json!({
            "name": clean_name,
            "seconds": secs,
            "acc_seconds": acc_val,
            "order": ord,
            "count": count,
            "category": category.trim(),
        }));
        self.save_games_now();
        true
    }

    pub fn rename_route(
        &mut self,
        game_idx: usize,
        old_name: &str,
        new_name: &str,
        seconds: Option<f64>,
        acc: Option<f64>,
    ) -> bool {
        let old = old_name.trim();
        let new = new_name.trim();
        let Some(game) = self.games.get_mut(game_idx) else {
            return false;
        };
        if old.is_empty() || new.is_empty() {
            return false;
        }
        let Some(arr) = game.get_mut("routes").and_then(Value::as_array_mut) else {
            return false;
        };
        let Some(pos) = arr.iter().position(|e| game_str(e, "name") == old) else {
            return false;
        };
        if new != old && arr.iter().any(|e| game_str(e, "name") == new) {
            return false;
        }
        if let Some(entry_map) = arr[pos].as_object_mut() {
            entry_map.insert("name".to_string(), Value::String(new.to_string()));
            if let Some(s) = seconds {
                if let Some(n) = serde_json::Number::from_f64(s.max(0.0)) {
                    entry_map.insert("seconds".to_string(), Value::Number(n));
                }
            }
            if let Some(a) = acc {
                if let Some(n) = serde_json::Number::from_f64(a.max(0.0)) {
                    entry_map.insert("acc_seconds".to_string(), Value::Number(n));
                }
            }
        }
        self.save_games_now();
        true
    }

    pub fn set_all_routes(&mut self, game_idx: usize, rows: &[RouteInput]) -> bool {
        let Some(game) = self.games.get_mut(game_idx) else {
            return false;
        };
        let Some(map) = game.as_object_mut() else {
            return false;
        };
        let existing = map
            .get("routes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut by_name: HashMap<String, Value> = existing
            .into_iter()
            .filter_map(|e| {
                let n = game_str(&e, "name").to_string();
                if n.is_empty() {
                    None
                } else {
                    Some((n, e))
                }
            })
            .collect();

        let has_any_order = rows.iter().any(|r| r.order.is_some());
        let mut wanted: Vec<Value> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();

        for row in rows {
            let name = row.name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            if !seen_names.insert(name.clone()) {
                return false;
            }
            let mut entry = by_name
                .remove(&name)
                .unwrap_or_else(|| json!({ "name": name }));
            if let Some(em) = entry.as_object_mut() {
                em.insert("name".to_string(), Value::String(name));
                if let Some(n) = serde_json::Number::from_f64(row.seconds.max(0.0)) {
                    em.insert("seconds".to_string(), Value::Number(n));
                }
                if let Some(n) = serde_json::Number::from_f64(row.acc.max(0.0)) {
                    em.insert("acc_seconds".to_string(), Value::Number(n));
                }
                if let Some(c) = row.count {
                    em.insert("count".to_string(), Value::Bool(c));
                } else {
                    em.entry("count".to_string()).or_insert(Value::Bool(true));
                }
                if let Some(ref cat) = row.category {
                    em.insert("category".to_string(), Value::String(cat.trim().to_string()));
                } else {
                    em.entry("category".to_string())
                        .or_insert_with(|| Value::String(String::new()));
                }
                if let Some(ord) = row.order {
                    em.insert("order".to_string(), json!(ord.max(1)));
                }
            }
            wanted.push(entry);
        }

        if !has_any_order {
            for (pos, entry) in wanted.iter_mut().enumerate() {
                if let Some(em) = entry.as_object_mut() {
                    em.insert("order".to_string(), json!((pos + 1) as i64));
                }
            }
        }
        map.insert("routes".to_string(), Value::Array(wanted));
        self.save_games_now();
        true
    }

    // ====================== TEMPLATE VARIABLES & PREVIEW ======================

    /// All 19 template variables matching `hp2/engine.py:_var_map`.
    pub fn var_map(&self, game: &Value, status: &str) -> HashMap<String, String> {
        let average_text = rating_text(game.get("rating_average"));
        let mut weighted_text = rating_text(game.get("rating_weighted"));
        if weighted_text == "N/A" && average_text != "N/A" {
            weighted_text = average_text.clone();
        }
        let label_text = game
            .get("vndb_labels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| match v {
                        Value::String(s) if !s.is_empty() => Some(s.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "N/A".to_string());

        let sess_fmt = self
            .opts
            .get("session_time_format")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(SMART_TIME_FORMAT);
        let total_fmt = self
            .opts
            .get("total_time_format")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(SMART_TIME_FORMAT);

        let title = {
            let o = game_str(game, "original");
            if !o.is_empty() {
                o
            } else {
                game_str(game, "title")
            }
        };
        let romanized_title = {
            let r = game_str(game, "romanized");
            if !r.is_empty() {
                r
            } else {
                game_str(game, "title")
            }
        };
        let or_na = |k: &str| {
            let v = match game.get(k) {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            if v.is_empty() {
                "N/A".to_string()
            } else {
                v
            }
        };

        let mut map = HashMap::with_capacity(19);
        map.insert("title".to_string(), title.to_string());
        map.insert("romanized_title".to_string(), romanized_title.to_string());
        map.insert(
            "developer".to_string(),
            match game_str(game, "developer") {
                "" => "Unknown".to_string(),
                d => d.to_string(),
            },
        );
        map.insert(
            "year".to_string(),
            match game_str(game, "year") {
                "" => "????".to_string(),
                y => y.to_string(),
            },
        );
        map.insert("status".to_string(), status.to_string());
        let eff_session = self.session_seconds.max(0.0);
        let eff_total = self.total_seconds.max(eff_session);
        map.insert(
            "session_time".to_string(),
            format_time(eff_session, Some(sess_fmt)),
        );
        map.insert(
            "total_time".to_string(),
            format_time(eff_total, Some(total_fmt)),
        );
        map.insert("rating_average".to_string(), average_text);
        map.insert("rating_weighted".to_string(), weighted_text);
        map.insert("vndb".to_string(), game_str(game, "vndb_id").to_string());
        map.insert("vndb_rank".to_string(), or_na("vndb_rank"));
        map.insert("vndb_popularity".to_string(), or_na("vndb_popularity"));
        map.insert("bangumi_rating".to_string(), or_na("bangumi_rating"));
        map.insert("bangumi_rank".to_string(), or_na("bangumi_rank"));
        map.insert("egs_median".to_string(), or_na("egs_median"));
        map.insert("egs_average".to_string(), or_na("egs_average"));
        map.insert("egs_rank".to_string(), or_na("egs_rank"));
        map.insert("vndb_user_vote".to_string(), or_na("vndb_vote"));
        map.insert("vndb_label".to_string(), label_text);
        map
    }

    pub fn build_preview(&self, game: &Value, status: &str, now: f64) -> PreviewState {
        let mapping = self.var_map(game, status);
        let default_tmpls = default_engine_templates();
        let tmpl = self
            .templates
            .get(status)
            .and_then(Value::as_object)
            .or_else(|| default_tmpls.get(status).and_then(Value::as_object));

        let tmpl_str = |k: &str, fallback: &str| -> String {
            tmpl.and_then(|m| m.get(k))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback)
                .to_string()
        };
        let tmpl_bool = |k: &str, fallback: bool| {
            tmpl.and_then(|m| m.get(k))
                .and_then(Value::as_bool)
                .unwrap_or(fallback)
        };

        let details = if tmpl_bool("details_enabled", true) {
            subst(&tmpl_str("details", ""), &mapping)
        } else {
            String::new()
        };
        let state = if tmpl_bool("state_enabled", true) {
            subst(&tmpl_str("state", ""), &mapping)
        } else {
            String::new()
        };

        let custom_large = self
            .opts
            .get("custom_large_image")
            .and_then(Value::as_str)
            .unwrap_or("");
        let use_custom_large = self
            .opts
            .get("large_image_mode")
            .and_then(Value::as_str)
            == Some("custom")
            && !custom_large.is_empty();
        let small = if self
            .opts
            .get("small_image_mode")
            .and_then(Value::as_str)
            == Some("custom")
        {
            self.opts
                .get("custom_small_image")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        };

        let large_text_tmpl = self
            .opts
            .get("large_text")
            .and_then(Value::as_str)
            .unwrap_or("");
        let small_text_tmpl = self
            .opts
            .get("small_text")
            .and_then(Value::as_str)
            .unwrap_or("");

        PreviewState {
            title: clip(&subst(&tmpl_str("name", "{title}"), &mapping), MAX_LINE),
            details: clip(&details, MAX_LINE),
            state: clip(&state, MAX_LINE),
            status: status.to_string(),
            start: if status == "Reading" && self.effective_record_time_for_game(game) {
                Some((now - self.session_seconds) as i64)
            } else {
                None
            },
            image: if use_custom_large {
                custom_large.to_string()
            } else {
                game_str(game, "image").to_string()
            },
            large_image: if use_custom_large {
                custom_large.to_string()
            } else {
                discord_covers(game).0.to_string()
            },
            small_image: small,
            large_text: clip(&subst(large_text_tmpl, &mapping), MAX_LINE),
            small_text: clip(&subst(small_text_tmpl, &mapping), MAX_LINE),
            vars: mapping,
            vndb_id: game_str(game, "vndb_id").to_string(),
        }
    }

    pub fn refresh_active_preview(&mut self) {
        self.refresh_active_preview_at(unix_now());
    }

    pub fn refresh_active_preview_at(&mut self, now: f64) {
        if let (Some(game), Some(status)) = (self.active_game().cloned(), self.status.clone()) {
            self.preview_revision = self.preview_revision.wrapping_add(1);
            self.preview = Some(self.build_preview(&game, &status, now));
            self.pushed_identity = None;
            self.notify();
        }
    }

    // ====================== PUSHING & CONTROLS ======================

    fn push(&mut self, game: &Value, status: &str, now: f64) -> bool {
        let Some(ref preview) = self.preview else {
            return false;
        };
        let rpc_st = self.rpc.snapshot();
        if now < rpc_st.next_push_at {
            return false;
        }
        if rpc_st.last_sent > 0.0 && (now - rpc_st.last_sent) < MIN_PUSH_INTERVAL {
            debug_log(&format!(
                "push throttled: {:.2}s since the last send",
                now - rpc_st.last_sent
            ));
            return false;
        }
        if (now - self.last_push_begin) < 0.3 {
            return false;
        }
        self.sent_log.retain(|&stamp| (now - stamp) < PUSH_WINDOW);
        if self.sent_log.len() >= PUSH_BURST {
            debug_log(&format!(
                "push throttled: {} updates in the last {:.0}s",
                self.sent_log.len(),
                PUSH_WINDOW
            ));
            return false;
        }
        self.last_push_begin = now;

        let mapping = if !preview.vars.is_empty() {
            preview.vars.clone()
        } else {
            self.var_map(game, status)
        };

        let mode = self
            .opts
            .get("large_image_mode")
            .and_then(Value::as_str)
            .unwrap_or("vndb");
        let custom_large = self
            .opts
            .get("custom_large_image")
            .and_then(Value::as_str)
            .unwrap_or("");
        let (rpc_cover, vndb_fallback) = discord_covers(game);
        let large_image = if mode == "custom" && !custom_large.is_empty() {
            Some(custom_large.to_string())
        } else if !rpc_cover.is_empty() {
            Some(rpc_cover.to_string())
        } else {
            None
        };

        let large_text_raw = self
            .opts
            .get("large_text")
            .and_then(Value::as_str)
            .unwrap_or("");
        let large_text = {
            let t = clip(&subst(large_text_raw, &mapping), MAX_LINE);
            if t.is_empty() { None } else { Some(t) }
        };

        let small_image = if self
            .opts
            .get("small_image_mode")
            .and_then(Value::as_str)
            == Some("custom")
        {
            self.opts
                .get("custom_small_image")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let small_text_raw = self
            .opts
            .get("small_text")
            .and_then(Value::as_str)
            .unwrap_or("");
        let small_text = {
            let t = clip(&subst(small_text_raw, &mapping), MAX_LINE);
            if t.is_empty() { None } else { Some(t) }
        };

        let mut buttons = Vec::new();
        let btn_enabled = self
            .opts
            .get("button_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let vndb_id = game_str(game, "vndb_id");
        if btn_enabled && !vndb_id.is_empty() {
            let label_tmpl = self
                .opts
                .get("button_label")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("View on VNDB");
            let url_tmpl = self
                .opts
                .get("button_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("https://vndb.org/{vndb}");
            let label = clip(&subst(label_tmpl, &mapping), 32);
            let url = subst(url_tmpl, &mapping);
            if url.starts_with("http://") || url.starts_with("https://") {
                buttons.push(ActivityButton { label, url });
            }
        }

        let show_timer = self
            .opts
            .get("show_timer")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let start = if show_timer { preview.start } else { None };

        let payload = ActivityPayload {
            name: Some(clip(&preview.title, MAX_LINE)),
            details: {
                let d = clip(&preview.details, MAX_LINE);
                if d.is_empty() { None } else { Some(d) }
            },
            state: {
                let s = clip(&preview.state, MAX_LINE);
                if s.is_empty() { None } else { Some(s) }
            },
            start,
            large_image,
            large_text,
            small_image,
            small_text,
            buttons,
        };

        self.sent_log.push(now);
        let fallback_opt = if !vndb_fallback.is_empty() && vndb_fallback != rpc_cover {
            Some(vndb_fallback.to_string())
        } else if !rpc_cover.is_empty() {
            Some(rpc_cover.to_string())
        } else {
            None
        };
        self.rpc.submit_push(payload, fallback_opt);
        true
    }

    pub fn clear_now(&mut self) {
        self.rpc.submit_clear();
        self.status = None;
        self.rpc.set_last_sent(0.0);
        self.notify();
    }

    pub fn set_presence_enabled(&mut self, enabled: bool) {
        self.presence_enabled = enabled;
        if !self.presence_enabled {
            self.rpc.submit_disable();
            self.status = None;
        } else {
            self.rpc.set_last_sent(0.0);
        }
        self.notify();
    }

    pub fn set_record_time(&mut self, enabled: bool) -> bool {
        if enabled == self.record_time {
            return enabled;
        }
        let now = unix_now();
        let was_effective = self.effective_record_time();
        self.record_time = enabled;
        let now_effective = self.effective_record_time();
        self.reconcile_effective_record_time_change(was_effective, now_effective, now);
        enabled
    }

    pub fn set_stop_counting_finished_games(&mut self, enabled: bool) -> bool {
        self.set_stop_counting_finished_games_at(enabled, unix_now())
    }

    pub fn set_stop_counting_finished_games_at(&mut self, enabled: bool, now: f64) -> bool {
        if enabled == self.stop_counting_finished_games {
            return enabled;
        }
        let was_effective = self.effective_record_time();
        self.stop_counting_finished_games = enabled;
        let now_effective = self.effective_record_time();
        self.reconcile_effective_record_time_change(was_effective, now_effective, now);
        enabled
    }

    fn reconcile_effective_record_time_change(
        &mut self,
        was_effective: bool,
        now_effective: bool,
        now: f64,
    ) {
        if was_effective && !now_effective {
            self.flush(now);
            self.reading_start = None;
        }
        if !was_effective
            && now_effective
            && self.status.as_deref() == Some("Reading")
            && self.missing_since.is_none()
            && self.active_game_key.is_some()
        {
            self.reading_start = Some(now);
            self.checkpoint_at = Some(now + READING_CHECKPOINT_INTERVAL);
        }
        self.status_since = now;
        self.sample_clock(Some(now));
        self.refresh_active_preview_at(now);
        self.pushed_status = None;
        self.rpc.set_last_sent(0.0);
        self.notify();
    }

    /// Call before replacing `self.games` so any open active reading segment is flushed cleanly
    /// if the active game just became `Finished` while `stop_counting_finished_games` is ON.
    /// Returns `was_effective` for pairing with `reconcile_after_games_update`.
    pub fn flush_before_games_update(&mut self, next_games: &[Value], now: f64) -> bool {
        let was_effective = self.effective_record_time();
        if was_effective && self.stop_counting_finished_games {
            let next_finished = self.active_game_key.as_ref().is_some_and(|key| {
                next_games
                    .iter()
                    .find(|g| game_key(g) == *key)
                    .is_some_and(is_game_finished)
            });
            if next_finished {
                self.flush(now);
                self.reading_start = None;
            }
        }
        was_effective
    }

    /// Call after replacing `self.games` to start/stop counting cleanly if the active game's
    /// `Finished` status changed mid-session.
    pub fn reconcile_after_games_update(&mut self, was_effective: bool, now: f64) {
        let now_effective = self.effective_record_time();
        if was_effective != now_effective {
            self.reconcile_effective_record_time_change(was_effective, now_effective, now);
        }
    }

    /// Convenience helper for updating `games` with clean mid-session Finished suppression sync.
    pub fn update_games_at(&mut self, mut next_games: Vec<Value>, now: f64) {
        let was_effective = self.flush_before_games_update(&next_games, now);
        if let Some(ref key) = self.active_game_key {
            if let Some(cur_idx) = self.game_index_by_key(key) {
                let flushed_total = game_f64(&self.games[cur_idx], "total_seconds");
                if let Some(next_g) = next_games.iter_mut().find(|g| game_key(g) == *key) {
                    if flushed_total > game_f64(next_g, "total_seconds") {
                        set_game_f64(next_g, "total_seconds", flushed_total);
                    }
                }
            }
        }
        self.games = next_games;
        self.sync_session_bounds();
        self.sample_clock(Some(now));
        self.invalidate_scan_cache();
        self.reconcile_after_games_update(was_effective, now);
    }

    pub fn set_idle_seconds(&mut self, value: f64) -> u64 {
        let seconds = clamp_idle(Some(value));
        if seconds == self.idle_seconds {
            return seconds;
        }
        self.idle_seconds = seconds;
        debug_log(&format!("idle threshold now {seconds}s"));
        self.pushed_status = None;
        self.wake_for_new_settings();
        self.notify();
        seconds
    }

    pub fn wake_for_new_settings(&self) {
        self.rpc.wake();
    }

    pub fn reset_presence(&mut self) {
        self.pushed_identity = None;
        self.pushed_status = None;
        self.status_candidate = None;
        self.last_error.clear();
        self.rpc.reset_presence();
        self.notify();
    }

    pub fn ensure_presence(&mut self) -> bool {
        if !self.presence_enabled || self.active_game_key.is_none() || self.status.is_none() {
            return false;
        }
        let now = unix_now();
        let rpc_st = self.rpc.snapshot();
        if (now - rpc_st.last_sent) < (KEEPALIVE + 15.0) || self.watchdog_busy {
            return false;
        }
        self.watchdog_busy = true;
        debug_log(&format!(
            "watchdog: last_sent {:.0}s ago, rpc={}",
            now - rpc_st.last_sent,
            if rpc_st.connected { "open" } else { "closed" }
        ));
        if !rpc_st.connected {
            self.rpc.set_last_sent(0.0);
        }
        if let (Some(game), Some(status)) = (self.active_game().cloned(), self.status.clone()) {
            let _ = self.push(&game, &status, now);
        }
        self.watchdog_busy = false;
        true
    }

    /// Single-line live diagnostic state for debug UI (`hp2/ui.py:3299`).
    /// Returns an empty string when debug logging is disabled.
    pub fn debug_state(&self) -> String {
        if !crate::core::is_debug_enabled() {
            return String::new();
        }
        self.debug_state_details()
    }

    /// Unconditional diagnostic snapshot string for inspection and tests.
    pub fn debug_state_details(&self) -> String {
        let rpc_st = self.rpc.snapshot();
        let game_label = self
            .active_game()
            .map(|g| {
                let t = game_str(g, "title");
                if !t.is_empty() {
                    t
                } else {
                    game_str(g, "exe")
                }
            })
            .unwrap_or("none");
        let pin_part = self
            .pinned_exe
            .as_deref()
            .map(|p| format!(" | pin={p}"))
            .unwrap_or_default();
        format!(
            "st={} | pushed={} | rpc={} | card={} | sess={:.0}s | total={:.0}s | game={}{}",
            self.status.as_deref().unwrap_or("none"),
            self.pushed_status.as_deref().unwrap_or("none"),
            if rpc_st.connected { "open" } else { "closed" },
            if rpc_st.card_shown { "shown" } else { "hidden" },
            self.session_seconds,
            self.total_seconds,
            game_label,
            pin_part,
        )
    }

    // ====================== EXIT WATCHERS ======================

    fn arm_exit_watch(&mut self, game_idx: usize, pids: &HashSet<u32>) {
        let key = game_str(&self.games[game_idx], "exe").to_string();
        if key.is_empty() || pids.is_empty() {
            return;
        }
        let Some(&watch_pid) = pids.iter().min() else {
            return;
        };
        if let Some(entry) = self.exit_watch.get(&key) {
            if entry.watch_pid == watch_pid {
                return;
            }
            entry.waiter.cancel();
        }
        let wake_cb = self.exit_wake_cb.clone();
        let key_log = key.clone();
        if let Some(waiter) = winapi::wait_for_process_exit(
            watch_pid,
            move || {
                // Always re-scan when the watched process ends. A surviving
                // child needs a fresh waiter even if the launcher exited first.
                winapi::expire_process_snapshot(0.0);
                debug_log(&format!("exit watch: {key_log} closed"));
                if let Some(cb) = wake_cb {
                    cb();
                }
            },
            None,
        ) {
            self.exit_watch.insert(
                key,
                ExitWatchEntry {
                    watch_pid,
                    waiter,
                },
            );
        }
    }

    pub fn disarm_exit_watch(&mut self) {
        for (_, entry) in self.exit_watch.drain() {
            entry.waiter.cancel();
        }
    }

    pub fn invalidate_scan_cache(&mut self) {
        self.scan_cache_key = None;
        self.scan_cache_time = 0.0;
    }

    // ====================== MAIN TICK ======================

    pub fn tick(&mut self) {
        self.tick_at(unix_now());
    }

    /// Deterministic tick entrypoint accepting an explicit timestamp `now` (used by unit tests
    /// and production `tick()`).
    pub fn tick_at(&mut self, now: f64) {
        self.sync_rpc_invalidations();
        self.drain_metadata_results();
        self.expire_sessions(now);
        crate::watchdog::engine_stage("detection");
        let scanned = self.scan(self.missing_since.is_some(), now);
        let valid_scan = match scanned {
            Some((idx, pids)) if !pids.is_empty() && self.pids_alive(&pids) => Some((idx, pids)),
            _ => None,
        };

        let Some((mut game_idx, mut pids)) = valid_scan else {
            if self.active_game_key.is_some() {
                self.missing_since.get_or_insert(now);
                let is_emu = self
                    .active_game()
                    .map(is_emulator_entry)
                    .unwrap_or(false);
                let grace = if is_emu {
                    EMULATOR_MISSING_GRACE
                } else {
                    MISSING_GRACE
                };
                let missing_elapsed = now - self.missing_since.unwrap_or(now);
                // Preserve the launcher's handover window, but never bill that
                // window as reading once every previously tracked PID has exited.
                if !self.tracked_pids.is_empty() && !self.pids_alive(&self.tracked_pids) {
                    self.tracked_pids.clear();
                    self.flush(now);
                    self.sample_clock(Some(now));
                }
                if missing_elapsed < grace {
                    debug_log(&format!(
                        "game missing for {missing_elapsed:.1}s, waiting for {grace:.1}s"
                    ));
                    return;
                }
                if !self.tracked_pids.is_empty() {
                    self.flush(now);
                    self.tracked_pids.clear();
                }
                let sk = self.session_key.take();
                let acc = self.session_accumulated;
                self.session_store(sk, acc, Some(now));
                self.session_accumulated = 0.0;
                self.reading_start = None;
                self.session_seconds = 0.0;
                self.active_game_key = None;
                self.missing_since = None;
                self.status = None;
                self.preview = None;
                self.rpc.submit_clear();
                self.maybe_trigger_auto_mark_playing();
                self.notify();
            } else if self.rpc.snapshot().card_shown && self.presence_enabled {
                self.rpc.submit_clear();
            }
            return;
        };

        // Resolve pinned game or foreground-focused library game
        if let Some(ref pinned_exe) = self.pinned_exe.clone() {
            if let Some(pidx) = self
                .games
                .iter()
                .position(|g| game_str(g, "exe") == pinned_exe)
            {
                let ppids = self.pids_for_game(pidx);
                if !ppids.is_empty() {
                    game_idx = pidx;
                    pids = ppids;
                } else {
                    self.pinned_exe = None;
                }
            } else {
                self.pinned_exe = None;
            }
        } else {
            let focused = self.focused_library_game();
            if let Some(fidx) = focused {
                if fidx != game_idx {
                    let fpids = self.pids_for_game(fidx);
                    if !fpids.is_empty() {
                        game_idx = fidx;
                        pids = fpids;
                    }
                }
            } else if let Some(cur_idx) = self.active_game_index() {
                let cpids = self.pids_for_game(cur_idx);
                if !cpids.is_empty() {
                    game_idx = cur_idx;
                    pids = cpids;
                }
            }
        }

        let (status, idle) = self.status_for(game_idx, &pids);
        self.ensure_metadata(game_idx, now);
        self.missing_since = None;
        crate::watchdog::engine_stage("clock");
        if self.effective_record_time_for_game(&self.games[game_idx]) && status == "Reading" {
            self.retry_stats();
            self.maybe_heal(now);
        }
        self.apply_clock(game_idx, status, now);
        self.arm_exit_watch(game_idx, &pids);
        self.tracked_pids = pids;

        let current = self.open_seconds(now, Some(status));
        self.session_seconds = (self.session_accumulated + current).max(0.0);
        self.total_seconds = (game_f64(&self.games[game_idx], "total_seconds").max(0.0) + current)
            .max(self.session_seconds);
        let active_key = game_key(&self.games[game_idx]);
        if self.status.as_deref() != Some(status) || self.active_game_key.as_ref() != Some(&active_key) {
            self.status_since = now;
        }
        self.active_game_key = Some(active_key);
        let previous_status = self.status.replace(status.to_owned());
        self.checkpoint_reading(now, idle);

        let game = &self.games[game_idx];
        let identity: PushIdentity = (
            game_str(game, "exe").to_string(),
            game_str(game, "vndb_id").to_string(),
            game_str(game, "emulator_title_id").to_string(),
        );

        let cand = match &self.status_candidate {
            Some((prev_st, since)) if prev_st == status => (status.to_string(), *since),
            _ => {
                let c = (status.to_string(), now);
                self.status_candidate = Some(c.clone());
                c
            }
        };

        let first_push = self.pushed_identity.is_none() && self.pushed_status.is_none();
        let stable = (now - cand.1) >= STATUS_DEBOUNCE;
        let identity_changed = self.pushed_identity.as_ref() != Some(&identity);
        let status_changed = self.pushed_status.as_deref() != Some(status);

        if previous_status.as_deref() != Some(status) {
            debug_log(&format!(
                "status {:?} -> {status} (candidate, push in {:.1}s)",
                previous_status,
                (STATUS_DEBOUNCE - (now - cand.1)).max(0.0)
            ));
        }
        crate::watchdog::engine_stage("presence");
        self.preview = Some(self.build_preview(game, status, now));

        let now_i = now as i64;
        if now_i - self.clock_log_at >= 5 {
            self.clock_log_at = now_i;
            debug_log(&format!(
                "clock st={status} sess={:.0} acc={:.0} reading_start={} key={} pushed_st={:?}",
                self.session_seconds,
                self.session_accumulated,
                if self.reading_start.is_some() { "yes" } else { "no" },
                self.session_key
                    .as_ref()
                    .map(|k| k.0.as_str())
                    .unwrap_or(""),
                self.pushed_status
            ));
        }

        if status_changed && !(stable || first_push) {
            debug_log(&format!(
                "status {status} waiting: {:.1}s of {:.1}s settled",
                now - cand.1,
                STATUS_DEBOUNCE
            ));
        }

        let rpc_st = self.rpc.snapshot();
        let should_push = identity_changed
            || !rpc_st.card_shown
            || (status_changed && (stable || first_push))
            || (now - rpc_st.last_sent) >= KEEPALIVE;

        if should_push && !(status_changed && !(stable || first_push)) && self.presence_enabled {
            let game = self.games[game_idx].clone();
            let sent = self.push(&game, status, now);
            if sent {
                debug_log(&format!(
                    "status {status} pushed after {:.1}s",
                    now - cand.1
                ));
                self.pushed_identity = Some(identity);
                self.pushed_status = Some(status.to_string());
            } else {
                self.pushed_status = None;
            }
        }

        self.maybe_trigger_auto_mark_playing();
        self.notify();
    }

    pub fn close(&mut self) {
        let now = unix_now();
        self.flush(now);
        self.disarm_exit_watch();
        self.rpc.close();
    }
}

// ====================== BACKGROUND ENGINE RUNNER (TAURI SERVICE) ======================

struct WakeSignal {
    pending: bool,
    window_hwnd: Option<isize>,
    had_fg_event: bool,
    process_exit: Option<Instant>,
}

/// Commands and the poller submit work to one owner. Engine methods may
/// enumerate windows, transact with SQLite and persist JSON without a
/// shared Engine mutex. UI, tray and hook callbacks run outside the owner.
pub struct EngineHandle(crate::serial::Serial<Engine>);

pub struct LibrarySnapshot {
    pub games: Vec<Value>,
    pub config: Value,
    active: Option<Value>,
    owner: Arc<EngineHandle>,
}

impl LibrarySnapshot {
    pub fn active_game(&self) -> Option<&Value> { self.active.as_ref() }

    pub fn pids_for_exe(&self, exe: &str) -> HashSet<u32> {
        let path = exe.to_owned();
        self.owner.call(move |eng| eng.pids_for_exe(&path))
    }
}

impl EngineHandle {
    pub fn call<R: Send + 'static>(&self, job: impl FnOnce(&mut Engine) -> R + Send + 'static) -> R {
        self.0.call(job)
    }

    // Read compatibility for wordcount and update policy. An owned snapshot
    // cannot keep the engine locked during path matching or VFS inspection.
    pub fn lock(self: &Arc<Self>) -> std::sync::LockResult<LibrarySnapshot> {
        let owner = self.clone();
        Ok(self.call(move |eng| LibrarySnapshot {
            games: eng.games.clone(), config: eng.config.clone(),
            active: eng.active_game().cloned(), owner,
        }))
    }
}

/// Manages the background poll loop (`POLL_INTERVAL` /
/// `IDLE_SCAN_INTERVAL`), `SetWinEventHook` focus bridge (one frame of coalescing),
/// 20 s presence watchdog, and throttled diff-checked event emission to Tauri.
pub struct EngineService {
    pub engine: Arc<EngineHandle>,
    wake: Arc<(Mutex<WakeSignal>, Condvar)>,
    stop: Arc<AtomicBool>,
    focus_hook: Mutex<Option<FocusHookHandle>>,
    loop_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl EngineService {
    pub fn new(engine: Engine) -> Arc<Self> {
        let wake = Arc::new((
            Mutex::new(WakeSignal {
                pending: false,
                window_hwnd: None,
                had_fg_event: false,
                process_exit: None,
            }),
            Condvar::new(),
        ));
        let mut eng = engine;

        // Wire exit-watch wakeup into Engine
        {
            let wake_clone = Arc::clone(&wake);
            eng.exit_wake_cb = Some(Arc::new(move || {
                let (lock, cvar) = &*wake_clone;
                let mut w = lock.lock().unwrap_or_else(|e| e.into_inner());
                w.pending = true;
                w.process_exit.get_or_insert_with(Instant::now);
                cvar.notify_one();
            }));
        }

        Arc::new(Self {
            engine: Arc::new(EngineHandle(crate::serial::Serial::new("hp-engine", eng))),
            wake,
            stop: Arc::new(AtomicBool::new(false)),
            focus_hook: Mutex::new(None),
            loop_thread: Mutex::new(None),
        })
    }

    pub fn notify_wakeup(&self, hwnd: Option<isize>) {
        let (lock, cvar) = &*self.wake;
        let mut w = lock.lock().unwrap_or_else(|e| e.into_inner());
        w.pending = true;
        if hwnd.is_none() {
            w.had_fg_event = true;
            w.window_hwnd = None;
        } else if !w.had_fg_event && w.window_hwnd.is_none() {
            w.window_hwnd = hwnd;
        }
        cvar.notify_one();
    }

    /// Start the background tick loop + WinEvent focus hook + diff-checked emitter.
    pub fn start<E>(self: &Arc<Self>, emit_state: E)
    where
        E: Fn(EngineStateSnapshot) + Send + Sync + 'static,
    {
        self.stop.store(false, Ordering::SeqCst);

        // Start WinEvent focus hook (EVENT_SYSTEM_FOREGROUND + EVENT_OBJECT_SHOW)
        let svc_for_hook = Arc::clone(self);
        if let Some(hook) = FocusHookHandle::start(move |hwnd| {
            svc_for_hook.notify_wakeup(hwnd);
        }) {
            *self.focus_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
        }

        let engine_arc = Arc::clone(&self.engine);
        let wake_arc = Arc::clone(&self.wake);
        let stop_arc = Arc::clone(&self.stop);

        if let Ok(handle) = std::thread::Builder::new()
            .name("hp-engine-loop".to_string())
            .spawn(move || {
                let mut last_watchdog = Instant::now();

                crate::watchdog::beat("initial tick");
                let init_snap = engine_arc.call(|eng| {
                    eng.tick();
                    eng.state_snapshot()
                });
                let init_diff = init_snap.diff_key();
                crate::watchdog::publish(&init_snap);
                emit_state(init_snap);
                let mut last_diff: Option<StateDiffKey> = Some(init_diff);
                let mut last_emit = Instant::now();

                while !stop_arc.load(Ordering::SeqCst) {
                    crate::watchdog::beat("waiting");
                    let busy = engine_arc.call(|eng| eng.active_game_key.is_some());
                    let wait_dur = if busy {
                        Duration::from_millis((POLL_INTERVAL * 1000.0) as u64)
                    } else {
                        Duration::from_millis((IDLE_SCAN_INTERVAL * 1000.0) as u64)
                    };

                    let (woke_early, hwnd_hint, had_fg, exited) = {
                        let (lock, cvar) = &*wake_arc;
                        let mut w = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if !w.pending {
                            let (nw, _) = cvar
                                .wait_timeout(w, wait_dur)
                                .unwrap_or_else(|e| e.into_inner());
                            w = nw;
                        }
                        // Coalesce focus bursts without delaying process-exit notifications.
                        if w.pending && w.process_exit.is_none() {
                            let (nw, _) = cvar.wait_timeout_while(w, Duration::from_millis(16),
                                |signal| signal.process_exit.is_none() && !stop_arc.load(Ordering::SeqCst))
                                .unwrap_or_else(|e| e.into_inner());
                            w = nw;
                        }
                        let p = w.pending;
                        let exited = std::mem::take(&mut w.process_exit);
                        let h = w.window_hwnd.take();
                        let fg = w.had_fg_event;
                        w.pending = false;
                        w.had_fg_event = false;
                        (p, h, fg, exited)
                    };

                    if stop_arc.load(Ordering::SeqCst) {
                        break;
                    }

                    crate::watchdog::beat("tick");
                    let check_presence = last_watchdog.elapsed() >= Duration::from_secs(20);
                    let Some(snap) = engine_arc.call(move |eng| {
                        if exited.is_some() {
                            eng.invalidate_scan_cache();
                        } else if woke_early {
                            let candidate = if let Some(h) = hwnd_hint {
                                eng.game_of_window(h)
                            } else if had_fg {
                                eng.focused_library_game()
                            } else {
                                None
                            };
                            if candidate.is_some() && (!busy || eng.missing_since.is_some()
                                || candidate != eng.active_game_index()) {
                                // A newly shown game may not exist in the 2.5 s
                                // Toolhelp snapshot even after clearing the match cache.
                                winapi::expire_process_snapshot(0.0);
                                eng.invalidate_scan_cache();
                            } else if !busy && unix_now() - eng.scan_cache_time < IDLE_SCAN_INTERVAL {
                                return None;
                            }
                        }
                        if !busy {
                            // Do not let the two-second safety scan reuse the
                            // *previous* idle scan's empty process list.
                            winapi::expire_process_snapshot(IDLE_SCAN_INTERVAL);
                        }
                        let prior_revision = eng.stats_revision;
                        eng.tick();
                        if let Some(when) = exited {
                            debug_log(&format!("exit wake handled in {:.2} ms, stats committed={}",
                                when.elapsed().as_secs_f64() * 1000.0, eng.stats_revision != prior_revision));
                        }
                        if check_presence {
                            eng.ensure_presence();
                        }
                        Some(eng.state_snapshot())
                    }) else { continue };
                    if check_presence { last_watchdog = Instant::now(); }
                    crate::watchdog::publish(&snap);

                    let key = snap.diff_key();
                    let min_gap = Duration::from_millis(120);
                    let timer_keepalive = Duration::from_secs(KEEPALIVE as u64);
                    let structural_changed = last_diff
                        .as_ref()
                        .is_none_or(|old| !old.structural_eq(&key));
                    let preview_text_changed =
                        last_diff.as_ref().is_some_and(|old| old != &key);
                    let transition = last_diff.as_ref().is_some_and(|old| {
                        old.game_key != key.game_key
                            || old.status != key.status
                            || old.clock_running != key.clock_running
                            || old.stats_revision != key.stats_revision
                            || old.time_suppressed_finished != key.time_suppressed_finished
                            || old.tracked_pids_sig != key.tracked_pids_sig
                    });
                    if (structural_changed
                        && (transition || last_emit.elapsed() >= min_gap || !woke_early))
                        || (preview_text_changed && last_emit.elapsed() >= timer_keepalive)
                    {
                        last_diff = Some(key);
                        last_emit = Instant::now();
                        emit_state(snap);
                    }
                }
            })
        {
            *self.loop_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }
    }

    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::SeqCst) { return; }
        self.notify_wakeup(None);
        let hook = self.focus_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut hook) = hook { hook.stop(); }
        let thread = self.loop_thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = thread { let _ = thread.join(); }
        self.engine.call(Engine::close);
    }
}
