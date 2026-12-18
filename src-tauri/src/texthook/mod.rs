//! On-demand native LunaHook Text Hook service for Hygger Presence.
//!
//! Architecture:
//! - Zero bundled injector DLLs in `hygger-presence.exe`.
//! - On-demand download/extraction of official signed `LunaHook` binaries from
//!   `HIllya51/LunaTranslator` into `%APPDATA%\HyggerPresence\hook\`.
//! - Zero runtime overhead when disabled (0 child processes, 0 worker threads, 0 DB ticks).
//! - Isolated `--texthook-host` worker process attached to a Windows Job Object
//!   (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) for crash isolation, instant DLL unlock on
//!   uninstall/re-download, and zero orphan processes on game exit or app quit.
//! - 32-bit and 64-bit Visual Novel process support via `IsWow64Process2` / `IsWow64Process`.
//! - Rust text-cleaning pipeline: per-thread coalescing debounce, repeated-character cleanup,
//!   consecutive duplicate suppression, auto-copy with instant Pause/Resume + global hotkey,
//!   and rolling 50-line session history with one-click AI context copy (last 5 / 10 lines).

pub mod clipboard;
pub mod config;
pub mod history;
pub mod host_worker;
pub mod installer;
pub mod jiten;
pub mod pipeline;
pub mod stats;

use crate::core::debug_log;
use crate::hotkey;
use crate::stats::StatsStore;
use crate::texthook::clipboard::copy_text_to_clipboard;
use crate::texthook::config::{
    detect_process_arch, load_profiles_from, normalize_auto_copy_lines, normalize_codepage,
    profiles_file, save_profiles_to, GameHookProfile, ProcessArch, TextHookSettings,
};
use crate::texthook::history::{
    append_history_line, clear_history_file, default_history_dir, export_history_to_txt,
    extend_history_line, PersistedHistoryEntry,
    format_last_n_from_file, history_file_in, new_session_id, read_history_page_from_file,
    safe_game_id, BurstGuard, HistoryAppendEvent, HistoryPage, DEFAULT_HISTORY_PAGE_LIMIT,
};
use crate::texthook::host_worker::{HostCommand, HostEvent};
use crate::texthook::installer::{
    default_hook_dir, download_and_install_runtime, inspect_runtime_in, uninstall_runtime_in,
    InstallProgress, RuntimeInstallStatus,
};
use crate::texthook::jiten::JitenLookupResult;
use crate::texthook::pipeline::{
    clean_text_line, LineAction, LineDeduplicator, ThreadCoalescer, ThreadKey,
    ThreadSignature,
};
use crate::texthook::stats::{
    clamp_cn_ratio, HookAnalyticsSnapshot, HookLogBuffer, HookLogEntry, ProgressMode,
    ReadingAnalyticsTracker,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RECENT_TAIL_CACHE_CAP: usize = 20;
const MAX_THREAD_PREVIEW_CHARS: usize = 400;
const ANALYTICS_DB_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
const ANALYTICS_UI_EMIT_INTERVAL: Duration = Duration::from_secs(1);

fn truncate_preview(text: &str) -> String {
    if text.chars().count() <= MAX_THREAD_PREVIEW_CHARS {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(MAX_THREAD_PREVIEW_CHARS).collect();
        s.push('…');
        s
    }
}

/// Build the exact multi-line clipboard payload (oldest -> newest joined by `\n`) from
/// a trailing dialogue cache.
pub fn build_auto_copy_payload(recent_tail: &VecDeque<String>, count: usize) -> String {
    let n = normalize_auto_copy_lines(count);
    if recent_tail.is_empty() {
        return String::new();
    }
    let start = recent_tail.len().saturating_sub(n);
    recent_tail
        .iter()
        .skip(start)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookThreadInfo {
    pub id: String,
    pub pid: u32,
    pub addr: u64,
    pub ctx: u64,
    pub ctx2: u64,
    pub hook_code: String,
    pub hook_name: String,
    pub signature: String,
    pub last_text: String,
    #[serde(skip)]
    raw_preview: Arc<str>,
    pub line_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextHookSnapshot {
    pub install_status: RuntimeInstallStatus,
    pub installing: bool,
    pub settings: TextHookSettings,
    pub state: String, // "not_installed" | "idle" | "attaching" | "attached" | "error"
    pub attached_pid: Option<u32>,
    pub target_arch: Option<ProcessArch>,
    pub target_arch_label: String,
    pub target_game_title: String,
    pub target_game_key: String,
    pub target_exe_lower: String,
    pub target_vndb_id: String,
    pub threads: Vec<HookThreadInfo>,
    pub selected_thread_id: Option<String>,
    pub selected_thread_sig: Option<String>,
    pub saved_hook_codes: Vec<String>,
    pub active_codepage: u32,
    pub current_session_id: String,
    pub burst_throttled: bool,
    pub history_file_size_bytes: u64,
    pub history_count: usize,
    pub analytics: HookAnalyticsSnapshot,
    pub log_count: usize,
    pub last_error: String,
    pub error_code: String,
}

/// Optional callback invoked whenever state/history/profile changes.
pub type StateEmitter = Arc<dyn Fn(TextHookSnapshot) + Send + Sync>;
pub type HistoryAppendEmitter = Arc<dyn Fn(HistoryAppendEvent) + Send + Sync>;
pub type LogAppendEmitter = Arc<dyn Fn(HookLogEntry) + Send + Sync>;
pub type ProfileSaver =
    Arc<dyn Fn(String, String, String, GameHookProfile) + Send + Sync>;

#[cfg(windows)]
struct WinJobGuard {
    handle: isize,
}

#[cfg(windows)]
impl WinJobGuard {
    fn create_and_assign(child: &Child) -> Option<Self> {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok.is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            let proc_handle = HANDLE(child.as_raw_handle() as *mut c_void);
            if AssignProcessToJobObject(job, proc_handle).is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self {
                handle: job.0 as isize,
            })
        }
    }
}

#[cfg(windows)]
impl Drop for WinJobGuard {
    fn drop(&mut self) {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        if self.handle != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.handle as *mut c_void));
            }
            self.handle = 0;
        }
    }
}

#[cfg(not(windows))]
struct WinJobGuard;

#[cfg(not(windows))]
impl WinJobGuard {
    fn create_and_assign(_child: &Child) -> Option<Self> {
        None
    }
}

struct ActiveWorker {
    child: Child,
    stdin: ChildStdin,
    _job: Option<WinJobGuard>,
    stop_flag: Arc<AtomicBool>,
}

struct InnerState {
    install_status: RuntimeInstallStatus,
    installing: bool,
    settings: TextHookSettings,
    connected: bool,
    attaching: bool,
    attached_pid: Option<u32>,
    target_arch: Option<ProcessArch>,
    target_game_title: String,
    target_game_key: String,
    target_exe_lower: String,
    target_vndb_id: String,
    saved_profile: GameHookProfile,
    threads: HashMap<ThreadKey, HookThreadInfo>,
    thread_order: Vec<ThreadKey>,
    selected_thread: Option<ThreadKey>,
    manually_selected: bool,
    coalescer: ThreadCoalescer,
    deduplicator: LineDeduplicator,
    last_persisted: Option<PersistedHistoryEntry>,
    burst_guard: BurstGuard,
    current_session_id: String,
    recent_tail: VecDeque<String>,
    history_file_size_bytes: u64,
    analytics: ReadingAnalyticsTracker,
    reading_source: Option<(String, crate::wordcount::ReadingSource)>,
    engine_reading: bool,
    last_reading_tick: Option<Instant>,
    last_db_flush: Instant,
    last_ui_analytics_emit: Instant,
    last_burst_logged_ms: u64,
    log_buffer: HookLogBuffer,
    last_error: String,
    error_code: String,
    auto_attached_key: Option<String>,
    last_auto_attempt_pid: Option<u32>,
    epoch: Instant,
}

impl InnerState {
    fn new(hook_dir: &PathBuf, settings: TextHookSettings) -> Self {
        let now = Instant::now();
        let default_cp = settings.codepage;
        Self {
            install_status: inspect_runtime_in(hook_dir),
            installing: false,
            settings,
            connected: false,
            attaching: false,
            attached_pid: None,
            target_arch: None,
            target_game_title: String::new(),
            target_game_key: String::new(),
            target_exe_lower: String::new(),
            target_vndb_id: String::new(),
            saved_profile: GameHookProfile::default(),
            threads: HashMap::new(),
            thread_order: Vec::new(),
            selected_thread: None,
            manually_selected: false,
            coalescer: ThreadCoalescer::new(),
            deduplicator: LineDeduplicator::new(),
            last_persisted: None,
            burst_guard: BurstGuard::new(),
            current_session_id: String::new(),
            recent_tail: VecDeque::with_capacity(RECENT_TAIL_CACHE_CAP),
            history_file_size_bytes: 0,
            analytics: ReadingAnalyticsTracker::empty(default_cp),
            reading_source: None,
            engine_reading: false,
            last_reading_tick: None,
            last_db_flush: now,
            last_ui_analytics_emit: now,
            last_burst_logged_ms: 0,
            log_buffer: HookLogBuffer::default(),
            last_error: String::new(),
            error_code: String::new(),
            auto_attached_key: None,
            last_auto_attempt_pid: None,
            epoch: now,
        }
    }

    /// Sample and accrue isolated hooked reading time up to `now` if actively attached & Reading.
    fn sample_reading_time(&mut self, now: Instant) -> bool {
        let active_reading = self.connected
            && self.attached_pid.is_some()
            && self.engine_reading
            && !self.analytics.row.game_key.is_empty();
        if !active_reading {
            self.last_reading_tick = None;
            return false;
        }
        let now_ms = self.now_ms();
        if let Some(prev) = self.last_reading_tick.replace(now) {
            let dt = now.saturating_duration_since(prev).as_secs_f64();
            if dt > 0.0 && !self.analytics.is_skipping(now_ms) {
                self.analytics.advance_reading_time(dt, true, now_ms);
                return true;
            }
        } else {
            self.last_reading_tick = Some(now);
        }
        false
    }

    fn effective_codepage(&self) -> u32 {
        normalize_codepage(self.saved_profile.codepage.unwrap_or(self.settings.codepage))
    }

    fn push_recent_tail(&mut self, line: String) {
        if self.recent_tail.len() >= RECENT_TAIL_CACHE_CAP {
            self.recent_tail.pop_front();
        }
        self.recent_tail.push_back(line);
    }

    fn consider_saved_thread(&mut self, key: ThreadKey, sig: &ThreadSignature) {
        let Some(saved) = self.saved_profile.selected_thread_sig.as_deref() else {
            return;
        };
        if self.manually_selected {
            return;
        }
        let Some(candidate) = sig.selection_rank(saved) else {
            return;
        };
        let current = self.selected_thread.and_then(|k| self.threads.get(&k))
            .and_then(|info| ThreadSignature::new(
                &info.hook_name, &info.hook_code, info.ctx, info.ctx2,
            ).selection_rank(saved));
        if current.is_none_or(|rank| candidate > rank) {
            self.selected_thread = Some(key);
            self.deduplicator.reset_stream();
        }
    }

    fn clear_thread_previews(&mut self) {
        for info in self.threads.values_mut() {
            info.last_text.clear();
            info.raw_preview = Arc::default();
        }
        self.coalescer.clear();
        self.deduplicator.reset();
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn analytics_snapshot(&self) -> HookAnalyticsSnapshot {
        let source = self.reading_source.as_ref()
            .filter(|(key, _)| *key == self.analytics.row.game_key)
            .map(|(_, s)| s);
        self.analytics.snapshot_for(self.now_ms(), Some(self.effective_codepage()), source)
    }

    fn snapshot(&self) -> TextHookSnapshot {
        let state = if !self.install_status.is_ready() {
            if !self.last_error.is_empty() {
                "error"
            } else {
                "not_installed"
            }
        } else if self.connected && self.attached_pid.is_some() {
            "attached"
        } else if self.attaching && self.attached_pid.is_some() {
            "attaching"
        } else if !self.last_error.is_empty() {
            "error"
        } else {
            "idle"
        };

        let threads: Vec<HookThreadInfo> = self
            .thread_order
            .iter()
            .filter_map(|k| self.threads.get(k).cloned())
            .collect();

        let selected_thread_id = self.selected_thread.map(|k| k.id_string());
        let selected_thread_sig = self
            .selected_thread
            .and_then(|k| self.threads.get(&k))
            .map(|t| t.signature.clone())
            .or_else(|| self.saved_profile.selected_thread_sig.clone());

        let now_ms = self.now_ms();
        TextHookSnapshot {
            install_status: self.install_status.clone(),
            installing: self.installing,
            settings: self.settings.clone(),
            state: state.to_string(),
            attached_pid: self.attached_pid,
            target_arch: self.target_arch,
            target_arch_label: self
                .target_arch
                .map(|a| a.label().to_string())
                .unwrap_or_default(),
            target_game_title: self.target_game_title.clone(),
            target_game_key: self.target_game_key.clone(),
            target_exe_lower: self.target_exe_lower.clone(),
            target_vndb_id: self.target_vndb_id.clone(),
            threads,
            selected_thread_id,
            selected_thread_sig,
            saved_hook_codes: self.saved_profile.custom_hook_codes.clone(),
            active_codepage: self.effective_codepage(),
            current_session_id: self.current_session_id.clone(),
            burst_throttled: self.burst_guard.is_throttled(now_ms),
            history_file_size_bytes: self.history_file_size_bytes,
            history_count: self.recent_tail.len(),
            analytics: self.analytics_snapshot(),
            log_count: self.log_buffer.len(),
            last_error: self.last_error.clone(),
            error_code: self.error_code.clone(),
        }
    }
}

/// Top-level Text Hook service managed inside Tauri `AppState`.
pub struct TextHookService {
    hook_dir: PathBuf,
    history_dir: PathBuf,
    stats_store: Mutex<Option<Arc<StatsStore>>>,
    source_refresh: Mutex<()>,
    inner: Arc<Mutex<InnerState>>,
    worker: Arc<Mutex<Option<ActiveWorker>>>,
    emit_state: Mutex<Option<StateEmitter>>,
    emit_history_append: Mutex<Option<HistoryAppendEmitter>>,
    emit_log_append: Mutex<Option<LogAppendEmitter>>,
    profile_saver: Mutex<Option<ProfileSaver>>,
}

impl TextHookService {
    pub fn new(initial_settings: TextHookSettings) -> Arc<Self> {
        Self::with_dirs(default_hook_dir(), default_history_dir(), initial_settings)
    }

    pub fn with_hook_dir(hook_dir: PathBuf, initial_settings: TextHookSettings) -> Arc<Self> {
        Self::with_dirs(hook_dir, default_history_dir(), initial_settings)
    }

    pub fn with_dirs(
        hook_dir: PathBuf,
        history_dir: PathBuf,
        initial_settings: TextHookSettings,
    ) -> Arc<Self> {
        let inner = InnerState::new(&hook_dir, initial_settings);
        Arc::new(Self {
            hook_dir,
            history_dir,
            stats_store: Mutex::new(None),
            source_refresh: Mutex::new(()),
            inner: Arc::new(Mutex::new(inner)),
            worker: Arc::new(Mutex::new(None)),
            emit_state: Mutex::new(None),
            emit_history_append: Mutex::new(None),
            emit_log_append: Mutex::new(None),
            profile_saver: Mutex::new(None),
        })
    }

    pub fn set_stats_store(&self, store: Arc<StatsStore>) {
        *self.stats_store.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
    }

    fn stats_store(&self) -> Option<Arc<StatsStore>> {
        self.stats_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn history_dir(&self) -> &Path {
        &self.history_dir
    }

    pub fn set_callbacks(
        &self,
        on_state: StateEmitter,
        on_history_append: HistoryAppendEmitter,
        on_log_append: LogAppendEmitter,
        on_save_profile: ProfileSaver,
    ) {
        *self.emit_state.lock().unwrap_or_else(|e| e.into_inner()) = Some(on_state);
        *self
            .emit_history_append
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(on_history_append);
        *self
            .emit_log_append
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(on_log_append);
        *self.profile_saver.lock().unwrap_or_else(|e| e.into_inner()) = Some(on_save_profile);
    }

    fn notify_log_append(&self, entry: HookLogEntry) {
        if let Some(cb) = self
            .emit_log_append
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(entry);
        }
    }

    /// Append a bounded in-memory log entry (zero disk writes) and stream it to the frontend.
    pub fn push_log(&self, level: &str, source: &str, message: impl Into<String>) {
        let msg = message.into();
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            return;
        }
        let ts = Utc::now().timestamp_millis();
        let entry = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.log_buffer.push(ts, level, source, trimmed.to_string())
        };
        self.notify_log_append(entry);
    }

    pub fn logs(&self) -> Vec<HookLogEntry> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .log_buffer
            .entries()
    }

    pub fn clear_logs(&self) {
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.log_buffer.clear();
        }
        self.notify_state();
    }

    /// Flush any dirty per-game reading analytics & new unique line hashes to `stats.db`.
    /// No-op when clean (strictly 0/sec idle DB ticks).
    pub fn flush_analytics_now(&self) {
        let batch = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            st.sample_reading_time(now);
            st.last_db_flush = now;
            st.analytics.take_flush_batch()
        };
        if let (Some((row, hashes, removed)), Some(store)) = (batch, self.stats_store()) {
            let _ = store.save_hook_game_changes(&row, &hashes, &removed);
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).settings.enabled
    }

    // Called only on game/source changes. Keep filesystem work out of the
    // hook reader, the state mutex and the frequent analytics snapshot path.
    pub(crate) fn reading_context(
        &self, key: &str, game: Option<&serde_json::Value>, codepage_hint: Option<u32>,
    ) -> HookAnalyticsSnapshot {
        // Serialize overlapping scan and preference notifications, independent of hook input.
        let _refresh = self.source_refresh.lock().unwrap_or_else(|e| e.into_inner());
        let source = game.and_then(crate::wordcount::pc_exe)
            .and_then(crate::wordcount::ReadingSource::load);
        let (cp, changed) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !st.settings.enabled || (st.attached_pid.is_some() && st.target_game_key != key) {
                return st.analytics_snapshot();
            }
            let previous_cp = st.effective_codepage();
            let changed_game = st.target_game_key != key;
            if let Some(g) = game {
                if st.attached_pid.is_none() {
                    st.target_game_key = key.into();
                    st.target_exe_lower = crate::engine::game_str(g, "exe").to_lowercase();
                    st.target_vndb_id = crate::engine::game_str(g, "vndb_id").into();
                    let original = crate::engine::game_str(g, "original");
                    st.target_game_title = if original.is_empty() { crate::engine::game_str(g, "title") } else { original }.into();
                    st.saved_profile = GameHookProfile::from_game_value(g);
                }
                st.reading_source = source.map(|s| (key.to_owned(), s));
            }
            let cp = if st.target_game_key == key { Some(st.effective_codepage()) } else { codepage_hint };
            (cp, changed_game || st.effective_codepage() != previous_cp)
        };
        let snapshot = self.ensure_analytics_loaded_for(key, cp);
        if changed {
            self.notify_state();
        }
        snapshot
    }

    /// Load or switch the active analytics tracker to `game_key` (flushing previous dirty state first).
    pub fn ensure_analytics_loaded_for(
        &self,
        game_key: &str,
        codepage_hint: Option<u32>,
    ) -> HookAnalyticsSnapshot {
        let key = game_key.trim();
        if key.is_empty() {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            return st.analytics_snapshot();
        }
        let already_loaded = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.analytics.row.game_key == key
        };
        if already_loaded {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.sample_reading_time(Instant::now());
            return st.analytics_snapshot();
        }

        // Flush previous game's dirty stats before switching.
        self.flush_analytics_now();

        let cp = codepage_hint.unwrap_or_else(|| {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.effective_codepage()
        });
        let (row, seen) = if let Some(store) = self.stats_store() {
            store.load_hook_game_state(key, cp)
        } else {
            (
                crate::texthook::stats::HookGameStatsRow::new_for_game(key, cp),
                std::collections::HashSet::new(),
            )
        };
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // A concurrent attach can finish while the database is being read.
        // Keep its live tracker and any lines already accepted by it.
        if st.analytics.row.game_key != key && (st.attached_pid.is_none() || st.target_game_key == key) {
            st.analytics = ReadingAnalyticsTracker::new(row, seen);
        }
        st.analytics_snapshot()
    }

    /// Reload current game's analytics cleanly from `stats.db` (e.g. after backup restore).
    pub fn reload_analytics_from_db(&self) {
        let (key, cp) = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (st.analytics.row.game_key.clone(), st.effective_codepage())
        };
        if key.is_empty() {
            return;
        }
        if let Some(store) = self.stats_store() {
            let (row, seen) = store.load_hook_game_state(&key, cp);
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.analytics = ReadingAnalyticsTracker::new(row, seen);
        }
        self.notify_state();
    }

    /// Update per-game progress mode, CN ratio (`0.35..=0.75`), or custom target chars and persist to SQLite.
    pub fn update_progress_config(
        &self,
        game_key: Option<&str>,
        codepage_hint: Option<u32>,
        progress_mode: Option<ProgressMode>,
        cn_ratio: Option<f64>,
        custom_target_chars: Option<u64>,
    ) -> Result<HookAnalyticsSnapshot, String> {
        let key = self.resolve_game_key(game_key);
        if key.is_empty() {
            return Err("No game selected for reading progress settings.".to_string());
        }
        let _ = self.ensure_analytics_loaded_for(&key, codepage_hint);
        let snap = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.analytics.row.game_key != key {
                return Err("No game selected for reading progress settings.".into());
            }
            // A ratio/target edit must never pin the current automatic mode.
            if let Some(mode) = progress_mode {
                st.analytics.row.progress_mode = mode;
                st.analytics.row.progress_mode_explicit = Some(true);
            } else if cn_ratio.is_none() && custom_target_chars.is_none() {
                st.analytics.row.progress_mode = ProgressMode::default_for_codepage(st.effective_codepage());
                st.analytics.row.progress_mode_explicit = Some(false);
            }
            if let Some(r) = cn_ratio {
                st.analytics.row.cn_ratio = clamp_cn_ratio(r);
            }
            if let Some(target) = custom_target_chars {
                st.analytics.row.custom_target_chars = target;
            }
            st.analytics.mark_dirty();
            st.analytics_snapshot()
        };
        self.flush_analytics_now();
        self.notify_state();
        Ok(snap)
    }

    /// Persist a freshly fetched Jiten lookup result for `game_key` in SQLite and emit updated analytics.
    pub fn apply_jiten_result(
        &self,
        game_key: &str,
        codepage_hint: Option<u32>,
        res: &JitenLookupResult,
    ) -> HookAnalyticsSnapshot {
        let key = game_key.trim();
        let _ = self.ensure_analytics_loaded_for(key, codepage_hint);
        let snap = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.analytics.row.game_key != key {
                return st.analytics_snapshot();
            }
            st.analytics.row.jiten_chars = res.character_count;
            st.analytics.row.jiten_url = res.url.clone();
            st.analytics.row.jiten_title = res.title.clone();
            st.analytics.row.jiten_fetched_at = res.fetched_at;
            st.analytics.mark_dirty();
            st.analytics_snapshot()
        };
        self.flush_analytics_now();
        self.push_log(
            "info",
            "rust",
            format!(
                "Jiten match: {} ({} chars){}",
                res.title,
                res.character_count,
                if res.from_cache { " [cached]" } else { "" }
            ),
        );
        self.notify_state();
        snap
    }

    /// Reset all reading analytics counters & seen-line hashes for `game_key` (useful after
    /// switching encoding from mojibake), preserving Jiten metadata and progress mode.
    pub fn reset_analytics(
        &self,
        game_key: Option<&str>,
        codepage_hint: Option<u32>,
    ) -> Result<HookAnalyticsSnapshot, String> {
        let key = self.resolve_game_key(game_key);
        if key.is_empty() {
            return Err("No game selected for resetting reading stats.".to_string());
        }
        let _ = self.ensure_analytics_loaded_for(&key, codepage_hint);
        let (row_for_db, snap) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.analytics.row.game_key != key {
                return Err("No game selected for reading progress settings.".into());
            }
            st.analytics.reset_counters();
            st.last_reading_tick = if st.engine_reading && st.connected {
                Some(Instant::now())
            } else {
                None
            };
            st.last_db_flush = Instant::now();
            (st.analytics.row.clone(), st.analytics_snapshot())
        };
        if let Some(store) = self.stats_store() {
            if !store.reset_hook_game_stats(&row_for_db) {
                return Err("Failed resetting reading stats in stats.db.".to_string());
            }
        }
        self.push_log(
            "info",
            "rust",
            format!("Reset reading analytics & seen hashes for {key}"),
        );
        self.notify_state();
        Ok(snap)
    }

    /// Track Engine's `Reading` / `Paused` / `Idle` status and `record_time` master switch for
    /// isolated `hook_reading_seconds`:
    /// - Freezes immediately when `record_time == false` (reading speed never drops while recording is off).
    /// - Retroactively uncounts AFK idle time (respecting the configured `Idle after` duration)
    ///   when transitioning from active recording `Reading` into `Idle`, matching session time 1:1.
    /// Zero-cost no-op when not attached.
    pub fn on_engine_status_change(
        &self,
        status: Option<&str>,
        record_time: bool,
        idle_after_seconds: u64,
        idle_rollback_seconds: f64,
    ) {
        let is_reading = matches!(status, Some("Reading")) && record_time;
        let is_idle = matches!(status, Some("Idle"));

        let (should_notify, should_flush) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.attached_pid.is_none() {
                st.engine_reading = is_reading;
                st.last_reading_tick = None;
                return;
            }
            let now = Instant::now();
            let was_reading = st.engine_reading;
            // Sample exact reading delta up to this moment before changing state.
            st.sample_reading_time(now);

            let mut rolled_back = 0.0;
            if was_reading && !is_reading {
                if is_idle {
                    let rollback = if idle_rollback_seconds.is_finite()
                        && idle_rollback_seconds > 0.0
                    {
                        idle_rollback_seconds
                    } else {
                        idle_after_seconds as f64
                    };
                    rolled_back = st.analytics.rollback_idle_time(rollback);
                } else {
                    st.analytics.end_reading_segment();
                }
            } else if !was_reading && is_reading {
                st.analytics.end_reading_segment();
            }

            st.engine_reading = is_reading;
            st.last_reading_tick = if is_reading && st.connected {
                Some(now)
            } else {
                None
            };
            (was_reading != is_reading || rolled_back > 0.0, rolled_back > 0.0)
        };

        if should_flush {
            self.flush_analytics_now();
        }
        if should_notify {
            self.notify_state();
        }
    }

    fn notify_state(&self) {
        let snap = self.snapshot();
        if let Some(cb) = self
            .emit_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(snap);
        }
    }

    fn notify_history_append(&self, event: HistoryAppendEvent) {
        if let Some(cb) = self
            .emit_history_append
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(event);
        }
    }

    fn persist_active_profile(&self, key: String, exe_lower: String, vndb_id: String, profile: GameHookProfile) {
        // Persist in standalone fallback profiles file immediately.
        if !key.is_empty() {
            let pfile = profiles_file();
            let mut all = load_profiles_from(&pfile);
            if profile.is_empty() {
                all.remove(&key);
            } else {
                all.insert(key.clone(), profile.clone());
            }
            let _ = save_profiles_to(&pfile, &all);
        }
        // Also invoke parent hook to update `games.json` + in-memory `engine.games`.
        if let Some(cb) = self
            .profile_saver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb(key, exe_lower, vndb_id, profile);
        }
    }

    pub fn snapshot(&self) -> TextHookSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }

    /// Resolve the game key to operate on (explicitly provided, or active attached/targeted game).
    fn resolve_game_key(&self, explicit: Option<&str>) -> String {
        if let Some(k) = explicit {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .target_game_key
            .clone()
    }

    /// Paginated reverse tail-read for `game_key` (or the active game if omitted).
    pub fn history_page(
        &self,
        game_key: Option<&str>,
        before_byte_offset: Option<u64>,
        limit: Option<usize>,
    ) -> Result<HistoryPage, String> {
        let key = self.resolve_game_key(game_key);
        if key.is_empty() {
            return Ok(HistoryPage {
                game_key: String::new(),
                entries: Vec::new(),
                file_size_bytes: 0,
                total_lines: 0,
                total_lines_exact: true,
                has_more: false,
                next_before_offset: 0,
            });
        }
        let path = history_file_in(&self.history_dir, &key);
        let page = read_history_page_from_file(
            &path,
            &key,
            before_byte_offset,
            limit.unwrap_or(DEFAULT_HISTORY_PAGE_LIMIT).clamp(1, 500),
        )?;
        Ok(page)
    }

    pub fn refresh_install_status(&self) -> RuntimeInstallStatus {
        let status = inspect_runtime_in(&self.hook_dir);
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.install_status = status.clone();
        }
        self.notify_state();
        status
    }

    pub fn update_settings(&self, mut next: TextHookSettings) -> TextHookSnapshot {
        next.auto_copy_lines = normalize_auto_copy_lines(next.auto_copy_lines);
        next.codepage = normalize_codepage(next.codepage);

        let should_detach;
        let worker_update: Option<(u64, u32)>;
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev_effective_cp = st.effective_codepage();
            let prev_delay = st.settings.flush_delay_ms;
            should_detach = !next.enabled && st.attached_pid.is_some();
            let reformat = st.settings.dedup_repeated_chars != next.dedup_repeated_chars
                || st.settings.merge_line_breaks != next.merge_line_breaks
                || st.settings.remove_spaces != next.remove_spaces;
            st.settings = next.clone();
            let next_effective_cp = st.effective_codepage();
            if next_effective_cp != prev_effective_cp {
                st.clear_thread_previews();
            } else if reformat {
                let cfg = next.pipeline_config();
                let selected = st.selected_thread;
                let mut current = None;
                for (key, info) in &mut st.threads {
                    let text = clean_text_line(&info.raw_preview, &cfg);
                    info.last_text = truncate_preview(&text);
                    if Some(*key) == selected {
                        current = Some(text);
                    }
                }
                if let Some(text) = current {
                    st.deduplicator.reformat_preview(text);
                }
            }
            worker_update = if next.enabled
                && st.attached_pid.is_some()
                && (prev_delay != next.flush_delay_ms || prev_effective_cp != next_effective_cp)
            {
                Some((next.flush_delay_ms, next_effective_cp))
            } else {
                None
            };
            if !next.enabled {
                st.auto_attached_key = None;
                st.last_auto_attempt_pid = None;
            }
        }
        if should_detach {
            self.detach();
        } else if let Some((flush_delay_ms, codepage)) = worker_update {
            self.send_worker_command(&HostCommand::UpdateSettings {
                flush_delay_ms,
                codepage,
            });
        }
        self.notify_state();
        self.snapshot()
    }

    /// Update the active encoding / codepage live (persisted per game when a game is active,
    /// or as global default otherwise). Immediately updates `Luna_Settings` and clears stale
    /// mojibake thread previews without requiring a game restart.
    pub fn set_codepage(&self, codepage: u32) -> (TextHookSnapshot, bool) {
        let cp = normalize_codepage(codepage);
        let (save_profile_args, worker_update, updated_global) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let has_game = !st.target_game_key.is_empty();
            let save_args = if has_game {
                st.saved_profile.codepage = Some(cp);
                Some((
                    st.target_game_key.clone(),
                    st.target_exe_lower.clone(),
                    st.target_vndb_id.clone(),
                    st.saved_profile.clone(),
                ))
            } else {
                st.settings.codepage = cp;
                None
            };
            st.clear_thread_previews();
            if st.analytics.row.progress_mode_explicit == Some(false) {
                st.analytics.row.progress_mode = ProgressMode::default_for_codepage(cp);
            }
            let wu = if st.attached_pid.is_some() {
                Some((st.settings.flush_delay_ms, cp))
            } else {
                None
            };
            (save_args, wu, !has_game)
        };

        if let Some((k, exe, vndb, prof)) = save_profile_args {
            self.persist_active_profile(k, exe, vndb, prof);
        }
        if let Some((flush_delay_ms, codepage)) = worker_update {
            self.send_worker_command(&HostCommand::UpdateSettings {
                flush_delay_ms,
                codepage,
            });
        }
        self.push_log("info", "rust", format!("Codepage changed to {cp}"));
        self.notify_state();
        (self.snapshot(), updated_global)
    }

    pub fn toggle_copy_paused(&self) -> bool {
        let paused = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.settings.copy_paused = !st.settings.copy_paused;
            st.settings.copy_paused
        };
        self.notify_state();
        paused
    }

    pub fn set_copy_paused(&self, paused: bool) -> bool {
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.settings.copy_paused = paused;
        }
        self.notify_state();
        paused
    }

    pub(crate) fn runtime_busy(&self) -> bool {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.attached_pid.is_some() || st.attaching || st.installing
    }

    /// Download and install the official LunaHook runtime on demand.
    pub fn install_runtime<F>(self: &Arc<Self>, on_progress: F) -> Result<TextHookSnapshot, String>
    where
        F: FnMut(InstallProgress),
    {
        self.install_checked(None, on_progress)
    }

    pub(crate) fn install_checked<F>(
        self: &Arc<Self>,
        expected: Option<&str>,
        on_progress: F,
    ) -> Result<TextHookSnapshot, String>
    where
        F: FnMut(InstallProgress),
    {
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.attached_pid.is_some() || st.attaching {
                return Err("hook".into());
            }
            if st.installing {
                return Err("LunaHook installation is already in progress".to_string());
            }
            st.installing = true;
            st.last_error.clear();
            st.error_code.clear();
        }
        self.notify_state();

        let res = download_and_install_runtime(&self.hook_dir, expected, on_progress);
        let fresh_status = inspect_runtime_in(&self.hook_dir);
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.installing = false;
            st.install_status = fresh_status;
            if let (Err(err), None) = (&res, expected) {
                st.last_error = err.clone();
                st.error_code = "install_failed".to_string();
            } else {
                st.last_error.clear();
                st.error_code.clear();
            }
        }
        self.notify_state();
        res.map(|_| self.snapshot())
    }

    /// Cleanly detach and uninstall all LunaHook runtime binaries from `%APPDATA%\HyggerPresence\hook\`.
    pub fn uninstall_runtime(&self) -> Result<TextHookSnapshot, String> {
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.installing { return Err("hook".into()); }
            st.installing = true;
        }
        self.detach();
        // Give OS a brief moment to release DLL handles after child exit.
        std::thread::sleep(Duration::from_millis(80));
        let res = uninstall_runtime_in(&self.hook_dir);
        let fresh = inspect_runtime_in(&self.hook_dir);
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.installing = false;
            st.install_status = fresh;
            st.settings.enabled = false;
            st.last_error.clear();
            st.error_code.clear();
        }
        self.notify_state();
        res.map(|_| self.snapshot())
    }

    fn send_worker_command(&self, cmd: &HostCommand) -> bool {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut w) = *guard else {
            return false;
        };
        let Ok(line) = serde_json::to_string(cmd) else {
            return false;
        };
        let ok = w.stdin.write_all(line.as_bytes()).is_ok()
            && w.stdin.write_all(b"\n").is_ok()
            && w.stdin.flush().is_ok();
        ok
    }

    fn stop_worker(&self) {
        let active = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut w) = active else {
            return;
        };
        w.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(line) = serde_json::to_string(&HostCommand::DetachAll) {
            let _ = w.stdin.write_all(line.as_bytes());
            let _ = w.stdin.write_all(b"\n");
        }
        if let Ok(line) = serde_json::to_string(&HostCommand::Shutdown) {
            let _ = w.stdin.write_all(line.as_bytes());
            let _ = w.stdin.write_all(b"\n");
            let _ = w.stdin.flush();
        }
        drop(w.stdin);

        let deadline = Instant::now() + Duration::from_millis(450);
        while Instant::now() < deadline {
            match w.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
        let _ = w.child.kill();
        let _ = w.child.wait();
        // Dropping `w._job` also guarantees termination of any nested children.
    }

    /// Attach LunaHook to a running target Visual Novel PID.
    pub fn attach_pid(
        self: &Arc<Self>,
        pid: u32,
        game_key: String,
        game_title: String,
        exe_lower: String,
        vndb_id: String,
        game_profile: Option<GameHookProfile>,
    ) -> Result<TextHookSnapshot, String> {
        // Verify runtime installation before spawning anything.
        let install_status = inspect_runtime_in(&self.hook_dir);
        if !install_status.is_ready() {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.install_status = install_status.clone();
            let (code, msg) = match install_status {
                RuntimeInstallStatus::NotInstalled { .. } => (
                    "not_installed",
                    "LunaHook runtime is not installed. Click Download / Enable Text Hook first.",
                ),
                RuntimeInstallStatus::CorruptedOrBlocked { .. } => (
                    "antivirus_blocked",
                    "Some LunaHook runtime files are missing or blocked by antivirus. Click Re-download / Repair.",
                ),
                RuntimeInstallStatus::Installed { .. } => unreachable!(),
            };
            st.error_code = code.to_string();
            st.last_error = msg.to_string();
            drop(st);
            self.push_log("error", "rust", msg);
            self.notify_state();
            return Err(msg.to_string());
        }

        // Detect target process bitness (32-bit vs 64-bit) via IsWow64Process2 / IsWow64Process.
        let arch = match detect_process_arch(pid) {
            Ok(a) => a,
            Err(e) => {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                st.error_code = "access_denied".to_string();
                st.last_error = format!("Could not inspect target PID {pid}: {e}");
                drop(st);
                self.push_log("error", "rust", format!("Bitness detection failed for PID {pid}: {e}"));
                self.notify_state();
                return Err(e);
            }
        };

        // Tear down any previous session and flush dirty analytics cleanly before attaching.
        self.flush_analytics_now();
        self.stop_worker();

        // Merge per-game profile from `games.json` and fallback profiles file.
        let profile = game_profile
            .filter(|p| !p.is_empty())
            .or_else(|| {
                if game_key.is_empty() {
                    None
                } else {
                    load_profiles_from(&profiles_file()).remove(&game_key)
                }
            })
            .unwrap_or_default();

        // Preload the trailing 20 lines from disk so multi-line auto-copy immediately
        // works across session boundaries on the very first new line.
        let (seed_tail, seed_file_size) = if !game_key.is_empty() {
            let path = history_file_in(&self.history_dir, &game_key);
            match read_history_page_from_file(&path, &game_key, None, RECENT_TAIL_CACHE_CAP) {
                Ok(page) => (
                    page.entries.into_iter().map(|e| e.text).collect::<VecDeque<_>>(),
                    page.file_size_bytes,
                ),
                Err(_) => (VecDeque::new(), 0),
            }
        } else {
            (VecDeque::new(), 0)
        };

        // Load per-game reading analytics + seen line hashes from `stats.db` for the target game.
        let effective_cp_for_game = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            normalize_codepage(profile.codepage.unwrap_or(st.settings.codepage))
        };
        let loaded_analytics = if !game_key.is_empty() {
            if let Some(store) = self.stats_store() {
                let (row, seen) = store.load_hook_game_state(&game_key, effective_cp_for_game);
                ReadingAnalyticsTracker::new(row, seen)
            } else {
                ReadingAnalyticsTracker::new(
                    crate::texthook::stats::HookGameStatsRow::new_for_game(
                        &game_key,
                        effective_cp_for_game,
                    ),
                    std::collections::HashSet::new(),
                )
            }
        } else {
            ReadingAnalyticsTracker::empty(effective_cp_for_game)
        };

        let log_title = game_title.clone();
        let saved_codes_count = profile.custom_hook_codes.len();

        let (codepage, flush_delay_ms) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.installing { return Err("LunaHook installation is already in progress".into()); }
            st.install_status = install_status;
            st.connected = false;
            st.attaching = true;
            st.attached_pid = Some(pid);
            st.target_arch = Some(arch);
            st.target_game_title = game_title;
            st.target_game_key = game_key.clone();
            st.target_exe_lower = exe_lower;
            st.target_vndb_id = vndb_id;
            st.saved_profile = profile.clone();
            st.manually_selected = false;
            st.threads.clear();
            st.thread_order.clear();
            st.selected_thread = None;
            st.coalescer.clear();
            st.deduplicator.reset();
            st.burst_guard.reset();
            st.current_session_id = new_session_id();
            st.last_persisted = None;
            st.recent_tail = seed_tail;
            st.history_file_size_bytes = seed_file_size;
            st.analytics = loaded_analytics;
            st.last_reading_tick = None;
            st.last_db_flush = Instant::now();
            st.last_ui_analytics_emit = Instant::now();
            st.last_burst_logged_ms = 0;
            st.last_error.clear();
            st.error_code.clear();
            let cp = st.effective_codepage();
            (cp, st.settings.flush_delay_ms)
        };

        self.push_log(
            "info",
            "rust",
            format!(
                "Attaching PID {pid} ({}, {}) — {} (codepage {codepage}, {} saved H-code(s))",
                arch.label(),
                arch.short_badge(),
                if log_title.is_empty() { &game_key } else { &log_title },
                saved_codes_count
            ),
        );

        // Spawn isolated child host worker (`hygger-presence.exe --texthook-host <hook_dir>`).
        let current_exe = std::env::current_exe()
            .map_err(|e| format!("Failed resolving executable path: {e}"))?;

        let mut cmd = Command::new(current_exe);
        cmd.arg("--texthook-host")
            .arg(&self.hook_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed starting TextHook worker process: {e}"))?;
        let job = WinJobGuard::create_and_assign(&child);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed opening worker stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed opening worker stdout pipe".to_string())?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        {
            let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ActiveWorker {
                child,
                stdin,
                _job: job,
                stop_flag: Arc::clone(&stop_flag),
            });
        }

        // Spawn stdout event reader thread (exits automatically when worker closes stdout).
        let svc_reader = Arc::clone(self);
        let stop_reader = Arc::clone(&stop_flag);
        let _ = std::thread::Builder::new()
            .name("hp-texthook-reader".to_string())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line_res in reader.lines() {
                    if stop_reader.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(line) = line_res else {
                        break;
                    };
                    if let Ok(ev) = serde_json::from_str::<HostEvent>(line.trim()) {
                        svc_reader.handle_worker_event(ev);
                    }
                }
                if !stop_reader.load(Ordering::Relaxed) {
                    // Worker exited unexpectedly or finished after game closed.
                    let mut st = svc_reader.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.connected = false;
                    st.attaching = false;
                    st.attached_pid = None;
                    drop(st);
                    svc_reader.notify_state();
                }
            });

        // Spawn debounce-flush + pause-hotkey loop thread (exists ONLY while attached!).
        let svc_tick = Arc::clone(self);
        let stop_tick = Arc::clone(&stop_flag);
        let _ = std::thread::Builder::new()
            .name("hp-texthook-flush".to_string())
            .spawn(move || {
                let mut prev_hotkey_down = false;
                while !stop_tick.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(25));
                    if stop_tick.load(Ordering::Relaxed) {
                        break;
                    }
                    svc_tick.flush_due_chunks(copy_text_to_clipboard);
                    svc_tick.poll_pause_hotkey(&mut prev_hotkey_down);
                }
            });

        // Send Attach command to worker.
        debug_log(&format!(
            "texthook: attaching PID {pid} ({}) with {} saved H-codes",
            arch.label(),
            profile.custom_hook_codes.len()
        ));
        self.send_worker_command(&HostCommand::Attach {
            pid,
            arch,
            codepage,
            flush_delay_ms,
            custom_hook_codes: profile.custom_hook_codes,
        });

        self.notify_state();
        Ok(self.snapshot())
    }

    /// Cleanly detach from the current process and terminate the child host worker.
    pub fn detach(&self) {
        let prev_pid = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.attached_pid
        };
        self.flush_analytics_now();
        self.stop_worker();
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.connected = false;
            st.attaching = false;
            st.attached_pid = None;
            st.target_arch = None;
            st.threads.clear();
            st.thread_order.clear();
            st.selected_thread = None;
            st.coalescer.clear();
            st.deduplicator.reset();
            st.last_persisted = None;
            st.last_reading_tick = None;
            st.analytics.reset_skip_detector();
        }
        if let Some(pid) = prev_pid {
            self.push_log("info", "rust", format!("Detached from PID {pid}"));
        }
        self.notify_state();
    }

    /// Clean shutdown on app quit (flushes dirty analytics, detaches, zero orphan processes).
    pub fn shutdown(&self) {
        self.flush_analytics_now();
        self.stop_worker();
    }

    fn handle_worker_event(&self, ev: HostEvent) {
        match ev {
            HostEvent::Ready => {}
            HostEvent::ProcessConnected { pid } => {
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if st.attached_pid == Some(pid) {
                        st.connected = true;
                        st.attaching = false;
                        st.last_error.clear();
                        st.error_code.clear();
                        if st.engine_reading {
                            st.last_reading_tick = Some(Instant::now());
                        }
                    }
                }
                self.push_log("info", "lunahook", format!("Process connected (PID {pid})"));
                self.notify_state();
            }
            HostEvent::ProcessDisconnected { pid } => {
                let is_current = {
                    let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.attached_pid == Some(pid)
                };
                self.push_log("info", "lunahook", format!("Process disconnected (PID {pid})"));
                if is_current {
                    self.detach();
                }
            }
            HostEvent::ThreadCreated {
                pid,
                addr,
                ctx,
                ctx2,
                hook_code,
                hook_name,
            } => {
                let key = ThreadKey {
                    pid,
                    addr,
                    ctx,
                    ctx2,
                };
                let sig = ThreadSignature::new(&hook_name, &hook_code, ctx, ctx2);
                let sig_str = sig.canonical();
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let info = HookThreadInfo {
                        id: key.id_string(),
                        pid,
                        addr,
                        ctx,
                        ctx2,
                        hook_code: hook_code.clone(),
                        hook_name: hook_name.clone(),
                        signature: sig_str,
                        last_text: String::new(),
                        raw_preview: Arc::default(),
                        line_count: 0,
                    };
                    if !st.threads.contains_key(&key) {
                        st.thread_order.push(key);
                    }
                    st.threads.insert(key, info);

                    st.consider_saved_thread(key, &sig);
                }
                self.notify_state();
            }
            HostEvent::ThreadDestroyed {
                pid,
                addr,
                ctx,
                ctx2,
            } => {
                let key = ThreadKey {
                    pid,
                    addr,
                    ctx,
                    ctx2,
                };
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.threads.remove(&key);
                    st.thread_order.retain(|k| k != &key);
                    st.coalescer.remove_thread(&key);
                    if st.selected_thread == Some(key) {
                        st.selected_thread = None;
                        st.manually_selected = false;
                        st.deduplicator.reset_stream();
                    }
                }
                self.notify_state();
            }
            HostEvent::TextOutput {
                pid,
                addr,
                ctx,
                ctx2,
                hook_code,
                hook_name,
                text,
            } => {
                let key = ThreadKey {
                    pid,
                    addr,
                    ctx,
                    ctx2,
                };
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let now_ms = st.now_ms();
                if !st.threads.contains_key(&key) {
                    let sig = ThreadSignature::new(&hook_name, &hook_code, ctx, ctx2);
                    st.thread_order.push(key);
                    st.threads.insert(
                        key,
                        HookThreadInfo {
                            id: key.id_string(),
                            pid,
                            addr,
                            ctx,
                            ctx2,
                            hook_code,
                            hook_name,
                            signature: sig.canonical(),
                            last_text: String::new(),
                            raw_preview: Arc::default(),
                            line_count: 0,
                        },
                    );
                    st.consider_saved_thread(key, &sig);
                }
                st.coalescer.push_chunk(key, &text, now_ms);
            }
            HostEvent::HostInfo { kind, message } => {
                debug_log(&format!("texthook host: {message}"));
                let lower = message.to_ascii_lowercase();
                let level = if lower.contains("error")
                    || lower.contains("fail")
                    || lower.contains("denied")
                    || lower.contains("quarantine")
                {
                    "error"
                } else if kind == 0 || lower.contains("warn") {
                    "warn"
                } else {
                    "info"
                };
                self.push_log(level, "lunahook", message);
            }
            HostEvent::HookInserted {
                pid,
                addr,
                hook_code,
            } => {
                let msg = format!("Hook inserted: {hook_code} (PID {pid}, 0x{addr:x})");
                debug_log(&format!("texthook: {msg}"));
                self.push_log("info", "lunahook", msg);
            }
            HostEvent::Error { code, message } => {
                debug_log(&format!("texthook error [{code}]: {message}"));
                self.push_log("error", "rust", format!("[{code}] {message}"));
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.attaching = false;
                    st.error_code = code;
                    st.last_error = message;
                }
                self.notify_state();
            }
        }
    }

    fn flush_due_chunks(&self, copy: impl FnOnce(&str) -> Result<(), String>) {
        let mut to_copy: Option<String> = None;
        let mut state_dirty = false;
        // Only one selected thread can flush per tick.
        let mut pending_write = None;
        let mut replay_suppressed = false;
        let mut db_flush_batch = None;
        let mut burst_warn_to_log: Option<String> = None;

        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let now_inst = Instant::now();
            let reading_advanced = st.sample_reading_time(now_inst);
            if reading_advanced
                && now_inst.saturating_duration_since(st.last_ui_analytics_emit)
                    >= ANALYTICS_UI_EMIT_INTERVAL
            {
                st.last_ui_analytics_emit = now_inst;
                state_dirty = true;
            }

            if st.coalescer.pending_count() > 0 {
                let now_ms = st.now_ms();
                let pipe_cfg = st.settings.pipeline_config();
                let due = st.coalescer.collect_due(now_ms, pipe_cfg.flush_delay_ms);

                if !due.is_empty() {
                    for (key, raw_chunk) in due {
                        let text = clean_text_line(&raw_chunk, &pipe_cfg);
                        if text.is_empty() {
                            continue;
                        }
                        if st.selected_thread != Some(key) {
                            if let Some(info) = st.threads.get_mut(&key) {
                                info.last_text = truncate_preview(&text);
                                info.raw_preview = raw_chunk.into();
                                info.line_count += 1;
                                state_dirty = true;
                            }
                            continue;
                        }

                        let replace = match st.deduplicator.classify(&text, &pipe_cfg) {
                            LineAction::Replay => {
                                replay_suppressed = true;
                                continue;
                            }
                            LineAction::Duplicate => continue,
                            LineAction::Replace => true,
                            LineAction::Append => false,
                        };
                        if !st.burst_guard.allow_write(now_ms) {
                            state_dirty = true;
                            if now_ms.saturating_sub(st.last_burst_logged_ms) >= 3500 {
                                st.last_burst_logged_ms = now_ms;
                                burst_warn_to_log = Some(
                                    "Burst guard triggered (>20 lines/sec): throttling disk writes; check selected dialogue thread.".to_string(),
                                );
                            }
                            continue;
                        }

                        st.deduplicator.remember(&text, replace);
                        if let Some(info) = st.threads.get_mut(&key) {
                            info.last_text = truncate_preview(&text);
                            info.raw_preview = raw_chunk.into();
                            if !replace {
                                info.line_count += 1;
                            }
                        }
                        let count_skipped = st.settings.count_skipped_in_progress;
                        if replace {
                            st.analytics.replace_last_line(&text, now_ms, count_skipped);
                            st.recent_tail.pop_back();
                        } else {
                            st.analytics.observe_line(&text, now_ms, count_skipped);
                        }
                        st.push_recent_tail(text.clone());
                        state_dirty = true;
                        st.last_ui_analytics_emit = now_inst;
                        if st.settings.auto_copy && !st.settings.copy_paused {
                            to_copy = Some(build_auto_copy_payload(
                                &st.recent_tail, st.settings.auto_copy_lines,
                            ));
                        }
                        if !st.target_game_key.is_empty() {
                            if st.current_session_id.is_empty() {
                                st.current_session_id = new_session_id();
                            }
                            let previous = st.last_persisted.take().filter(|_| replace);
                            pending_write = Some((
                                st.target_game_key.clone(), st.current_session_id.clone(),
                                text, previous,
                            ));
                        }
                    }
                }
            }

            // Periodic batched SQLite dirty flush (strictly skipped when clean -> 0/sec idle DB ticks).
            if st.analytics.is_dirty()
                && now_inst.saturating_duration_since(st.last_db_flush)
                    >= ANALYTICS_DB_FLUSH_INTERVAL
            {
                st.last_db_flush = now_inst;
                db_flush_batch = st.analytics.take_flush_batch();
            }
        }

        if let Some(msg) = burst_warn_to_log {
            self.push_log("warn", "rust", msg);
        }

        if replay_suppressed {
            self.push_log("debug", "rust", "Suppressed LOG replay from recent dialogue");
        }
        if let (Some((row, hashes, removed)), Some(store)) = (db_flush_batch, self.stats_store()) {
            let _ = store.save_hook_game_changes(&row, &hashes, &removed);
        }

        // Tail-only history I/O outside the state lock.
        if let Some((game_key, session_id, text, previous)) = pending_write {
            let path = history_file_in(&self.history_dir, &game_key);
            let result = match &previous {
                Some(last) => extend_history_line(&path, last, &text),
                None => append_history_line(&path, Utc::now().timestamp_millis(), &session_id, &text),
            };
            match result {
                Ok((entry, new_size)) => {
                    {
                        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if st.target_game_key == game_key && st.current_session_id == session_id {
                            st.last_persisted = Some(entry.clone());
                            st.history_file_size_bytes = new_size;
                        }
                    }
                    self.notify_history_append(HistoryAppendEvent {
                        replaces_tail: previous.is_some(),
                        game_key,
                        entry,
                        file_size_bytes: new_size,
                    });
                }
                Err(err) => {
                    debug_log(&format!("texthook history append failed: {err}"));
                }
            }
        }

        if let Some(text) = to_copy {
            if let Err(err) = copy(&text) {
                debug_log(&format!("texthook clipboard copy failed: {err}"));
            }
        }
        if state_dirty {
            self.notify_state();
        }
    }

    fn poll_pause_hotkey(&self, prev_down: &mut bool) {
        let spec = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.settings.pause_hotkey.clone()
        };
        let Some((mods, vk)) = hotkey::parse(&spec) else {
            *prev_down = false;
            return;
        };
        let down = is_global_combo_pressed(mods, vk);
        if down && !*prev_down {
            let paused = self.toggle_copy_paused();
            debug_log(&format!("texthook: clipboard auto-copy paused={paused} via hotkey"));
        }
        *prev_down = down;
    }

    /// Select a live dialogue thread by its `id` string and persist its signature for the active game.
    pub fn select_thread(&self, thread_id: &str) -> Result<TextHookSnapshot, String> {
        let save_args = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let found = st
                .threads
                .iter()
                .find(|(_, info)| info.id == thread_id)
                .map(|(k, info)| (*k, info.signature.clone()));
            let Some((key, sig)) = found else {
                return Err(format!("Thread {thread_id} not found"));
            };
            st.selected_thread = Some(key);
            st.manually_selected = true;
            st.deduplicator.reset_stream();
            st.burst_guard.reset();
            st.analytics.reset_skip_detector();
            st.saved_profile.selected_thread_sig = Some(sig.clone());
            (
                st.target_game_key.clone(),
                st.target_exe_lower.clone(),
                st.target_vndb_id.clone(),
                st.saved_profile.clone(),
                sig,
            )
        };
        self.persist_active_profile(save_args.0, save_args.1, save_args.2, save_args.3);
        self.push_log("info", "rust", format!("Selected thread: {}", save_args.4));
        self.notify_state();
        Ok(self.snapshot())
    }

    /// Insert a custom H-code / hook code into the currently attached game and optionally remember it.
    pub fn insert_hook_code(
        &self,
        hook_code: &str,
        remember: bool,
    ) -> Result<TextHookSnapshot, String> {
        let trimmed = hook_code.trim();
        if trimmed.is_empty() {
            return Err("Hook code cannot be empty".to_string());
        }
        let (pid, save_args) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pid) = st.attached_pid else {
                return Err("Not attached to any game process".to_string());
            };
            let save = if remember && st.saved_profile.add_hook_code(trimmed) {
                Some((
                    st.target_game_key.clone(),
                    st.target_exe_lower.clone(),
                    st.target_vndb_id.clone(),
                    st.saved_profile.clone(),
                ))
            } else {
                None
            };
            (pid, save)
        };

        self.send_worker_command(&HostCommand::InsertHookCode {
            pid,
            hook_code: trimmed.to_string(),
        });
        self.push_log(
            "info",
            "rust",
            format!("Inserted custom H-code: {trimmed} (remember={remember})"),
        );
        if let Some((k, exe, vndb, prof)) = save_args {
            self.persist_active_profile(k, exe, vndb, prof);
        }
        self.notify_state();
        Ok(self.snapshot())
    }

    pub fn remove_saved_hook_code(&self, hook_code: &str) -> TextHookSnapshot {
        let save_args = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.saved_profile.remove_hook_code(hook_code) {
                Some((
                    st.target_game_key.clone(),
                    st.target_exe_lower.clone(),
                    st.target_vndb_id.clone(),
                    st.saved_profile.clone(),
                ))
            } else {
                None
            }
        };
        if let Some((k, exe, vndb, prof)) = save_args {
            self.persist_active_profile(k, exe, vndb, prof);
        }
        self.notify_state();
        self.snapshot()
    }

    /// Copy the last `count` lines (e.g. 1, 5, or 10) from the game's persistent `.jsonl`
    /// history to the clipboard (works immediately across restarts and session boundaries).
    pub fn copy_last_lines(&self, count: usize, game_key: Option<&str>) -> Result<usize, String> {
        let key = self.resolve_game_key(game_key);
        let (text, actual_count) = if !key.is_empty() {
            let path = history_file_in(&self.history_dir, &key);
            format_last_n_from_file(&path, count)?
        } else {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let actual = st.recent_tail.len().min(count);
            let start = st.recent_tail.len().saturating_sub(count);
            let joined = st
                .recent_tail
                .iter()
                .skip(start)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            (joined, actual)
        };
        if text.is_empty() {
            return Err("No captured dialogue lines to copy yet".to_string());
        }
        copy_text_to_clipboard(&text)?;
        Ok(actual_count)
    }

    /// Copy arbitrary dialogue line text directly to the Windows clipboard.
    pub fn copy_text(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Err("Nothing to copy".to_string());
        }
        copy_text_to_clipboard(text)
    }

    /// Clear persistent `.jsonl` history for `game_key` (or the active game) and reset state.
    pub fn clear_history(&self, game_key: Option<&str>) -> Result<(), String> {
        let key = self.resolve_game_key(game_key);
        if !key.is_empty() {
            let path = history_file_in(&self.history_dir, &key);
            clear_history_file(&path)?;
        }
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if key.is_empty() || st.target_game_key == key {
                st.recent_tail.clear();
                st.last_persisted = None;
                st.history_file_size_bytes = 0;
                st.deduplicator.reset();
                st.burst_guard.reset();
            }
        }
        self.notify_state();
        Ok(())
    }

    /// Build a timestamped, session-grouped `.txt` export for `game_key`.
    /// Returns `(suggested_filename, txt_contents)`.
    pub fn export_history_txt(
        &self,
        game_key: Option<&str>,
        game_title: Option<&str>,
    ) -> Result<(String, String), String> {
        let key = self.resolve_game_key(game_key);
        if key.is_empty() {
            return Err("No game selected for history export".to_string());
        }
        let title = game_title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if st.target_game_key == key && !st.target_game_title.is_empty() {
                    st.target_game_title.clone()
                } else {
                    key.clone()
                }
            });
        let path = history_file_in(&self.history_dir, &key);
        let content = export_history_to_txt(&path, &title)?;
        let stem = safe_game_id(&title);
        let filename = format!("{stem}_dialogue.txt");
        Ok((filename, content))
    }

    /// Called by `EngineService` when the tracked game state updates.
    /// Zero-cost early return when Text Hook is disabled!
    pub fn on_engine_game_change(
        self: &Arc<Self>,
        active_game: Option<(String, String, String, String, GameHookProfile)>,
        primary_pid: Option<u32>,
    ) {
        // Fast path: check settings without spawning or touching disk when disabled.
        let (enabled, auto_attach, is_ready, current_attached, last_auto_key, last_attempt_pid) = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.settings.enabled,
                st.settings.auto_attach,
                st.install_status.is_ready() && !st.installing,
                st.attached_pid,
                st.auto_attached_key.clone(),
                st.last_auto_attempt_pid,
            )
        };

        if !enabled {
            return;
        }

        match (active_game, primary_pid) {
            (None, _) | (_, None) => {
                // Game exited: detach cleanly if we were attached.
                if current_attached.is_some() || last_auto_key.is_some() {
                    {
                        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        st.auto_attached_key = None;
                        st.last_auto_attempt_pid = None;
                    }
                    if current_attached.is_some() {
                        self.detach();
                    }
                }
            }
            (Some((game_key, title, exe_lower, vndb_id, profile)), Some(pid)) => {
                if !auto_attach || !is_ready {
                    return;
                }
                if current_attached == Some(pid) && last_auto_key.as_deref() == Some(&game_key) {
                    return;
                }
                if last_attempt_pid == Some(pid) {
                    return;
                }
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.auto_attached_key = Some(game_key.clone());
                    st.last_auto_attempt_pid = Some(pid);
                }
                let svc = Arc::clone(self);
                let _ = std::thread::Builder::new()
                    .name("hp-texthook-auto".to_string())
                    .spawn(move || {
                        let _ = svc.attach_pid(pid, game_key, title, exe_lower, vndb_id, Some(profile));
                    });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updating_never_detaches_an_active_hook() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"), dir.path().to_owned(), TextHookSettings::default(),
        );
        svc.inner.lock().unwrap().attached_pid = Some(123);
        assert!(svc.runtime_busy());
        assert_eq!(svc.install_checked(Some("2"), |_| panic!()).unwrap_err(), "hook");
        assert_eq!(svc.snapshot().attached_pid, Some(123));
        assert!(!svc.snapshot().installing);
    }

    #[test]
    fn progress_choice_persists_even_when_identical_to_default_and_can_return_to_auto() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let store = Arc::new(StatsStore::open(dir.path().join("stats.db")));
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"), dir.path().to_owned(),
            TextHookSettings { enabled: true, codepage: 936, ..Default::default() },
        );
        svc.set_stats_store(store.clone());
        let change = |mode, ratio| svc.update_progress_config(Some("game"), Some(936), mode, ratio, None).unwrap();
        assert!(change(Some(ProgressMode::ChineseCharsOnly), None).progress_mode_explicit);
        assert_eq!(store.load_hook_game_state("game", 936).0.progress_mode_explicit, Some(true));
        assert!(!change(None, None).progress_mode_explicit);
        assert!(!change(None, Some(0.61)).progress_mode_explicit);
        let loaded = store.load_hook_game_state("game", 936).0;
        assert_eq!(loaded.progress_mode_explicit, Some(false));
        assert_eq!(loaded.cn_ratio, 0.61);
        assert!(change(Some(ProgressMode::LocalScan), None).progress_mode_explicit);
        assert_eq!(store.load_hook_game_state("game", 936).0.progress_mode, ProgressMode::LocalScan);
    }

    #[test]
    fn embed_redraw_is_cleaned_once_after_coalescing_for_all_outputs() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                auto_copy: true,
                merge_line_breaks: true,
                remove_spaces: true,
                ..Default::default()
            },
        );
        let key = ThreadKey { pid: 1, addr: 0x2188, ctx: 0, ctx2: 0 };
        let chunks = ["「こちらへよ", " よよ\nうう", "ここそそ！！」」"];
        for chunk in chunks {
            svc.handle_worker_event(HostEvent::TextOutput {
                pid: key.pid,
                addr: key.addr,
                ctx: key.ctx,
                ctx2: key.ctx2,
                hook_name: "EmbedKrkrZ".into(),
                hook_code: "ENHVXN-8@2188".into(),
                text: chunk.into(),
            });
        }
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "game".into();
            st.selected_thread = Some(key);
            st.epoch = Instant::now() - Duration::from_secs(3);
        }
        let mut copied = Vec::new();
        svc.flush_due_chunks(|text| {
            copied.push(text.to_owned());
            Ok(())
        });
        let expected = "「こちらへようこそ！」";
        let snap = svc.snapshot();
        assert_eq!(copied, [expected]);
        assert_eq!(snap.threads[0].last_text, expected);
        assert_eq!(snap.analytics.total_chars_read, stats::count_jiten_chars(expected));
        let raw = svc.update_settings(TextHookSettings {
            dedup_repeated_chars: false,
            ..snap.settings.clone()
        });
        assert_eq!(raw.threads[0].last_text, "「こちらへよよよううここそそ！！」」");
        let restored = svc.update_settings(snap.settings);
        assert_eq!(restored.threads[0].last_text, expected);
        assert_eq!(restored.analytics.total_chars_read, snap.analytics.total_chars_read);
        let history = svc.history_page(Some("game"), None, None).unwrap();
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].text, expected);
    }

    #[test]
    fn selected_flush_guards_every_output_and_replaces_prefixes() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                auto_copy: true,
                auto_copy_lines: 5,
                ..Default::default()
            },
        );
        let key = ThreadKey { pid: 1, addr: 42, ctx: 1, ctx2: 0 };
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: key.pid, addr: key.addr, ctx: key.ctx, ctx2: key.ctx2,
            hook_code: "H".into(), hook_name: "TextOutW".into(),
        });
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "game".into();
            st.selected_thread = Some(key);
        }
        let flush = |chunks: &[&str], seconds| {
            {
                let mut st = svc.inner.lock().unwrap();
                st.epoch = Instant::now() - Duration::from_secs(seconds);
                for chunk in chunks {
                    st.coalescer.push_chunk(key, chunk, 0);
                }
            }
            let mut copied = None;
            svc.flush_due_chunks(|text| {
                copied = Some(text.to_string());
                Ok(())
            });
            copied
        };
        let a = "こんにちは、今日はいい天気ですね。";
        let b = "また明日ここで会いましょう。";
        assert_eq!(flush(&["ここんん", "ににちちはは"], 1).unwrap(), "こんにちは");
        assert_eq!(flush(&[a], 2).unwrap(), a);
        assert_eq!(flush(&[b], 3).unwrap(), format!("{a}\n{b}"));
        let path = history_file_in(dir.path(), "game");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes).lines().count(), 2);
        for burst in [format!("{a}{b}"), format!("{b}{a}")] {
            assert_eq!(flush(&[&burst], 4), None);
            let snap = svc.snapshot();
            assert_eq!(snap.threads[0].last_text, b);
            assert_eq!(snap.threads[0].line_count, 2);
            assert_eq!(snap.history_count, 2);
            let n = stats::count_jiten_chars(a) + stats::count_jiten_chars(b);
            assert_eq!(snap.analytics.total_chars_read, n);
            assert_eq!(snap.analytics.unique_chars_read, n);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        assert_eq!(svc.logs().iter().filter(|log| log.level == "debug").count(), 2);
        assert!(flush(&["「うん」"], 5).is_some());
        assert_eq!(flush(&["「うん」"], 6).unwrap(), format!("{a}\n{b}\n「うん」\n「うん」"));

        let raw = "夏 の\n午後";
        assert!(flush(&[raw], 7).is_some());
        let before = svc.snapshot();
        let bytes = std::fs::read(&path).unwrap();
        let cleaned = svc.update_settings(TextHookSettings {
            merge_line_breaks: true, remove_spaces: true, ..before.settings.clone()
        });
        assert_eq!(cleaned.threads[0].last_text, "夏の午後");
        assert_eq!(cleaned.analytics.total_chars_read, before.analytics.total_chars_read);
        assert_eq!(flush(&[raw], 8), None);
        assert_eq!(flush(&[" \t　\n"], 9), None);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(flush(&["雨 の\n朝"], 10).unwrap().ends_with("雨の朝"));
        assert_eq!(svc.snapshot().analytics.total_chars_read, before.analytics.total_chars_read + 3);
        assert!(std::fs::read_to_string(&path).unwrap().contains("雨の朝"));
        assert_eq!(svc.update_settings(before.settings).threads[0].last_text, "雨 の\n朝");
    }
}

#[cfg(windows)]
fn is_global_combo_pressed(modifiers: u32, key: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let down = |vk: u32| unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 };
    if !down(key) {
        return false;
    }
    if (modifiers & hotkey::MOD_CONTROL) != 0 && !down(0x11) {
        return false;
    }
    if (modifiers & hotkey::MOD_ALT) != 0 && !down(0x12) {
        return false;
    }
    if (modifiers & hotkey::MOD_SHIFT) != 0 && !down(0x10) {
        return false;
    }
    if (modifiers & hotkey::MOD_WIN) != 0 && !(down(0x5B) || down(0x5C)) {
        return false;
    }
    true
}

#[cfg(not(windows))]
fn is_global_combo_pressed(_modifiers: u32, _key: u32) -> bool {
    false
}
