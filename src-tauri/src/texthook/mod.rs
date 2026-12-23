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
pub mod filters;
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
    profiles_file, save_profiles_to, GameHookProfile, HookHostSettings, ProcessArch,
    SavedThreadMatcher, TextHookSettings,
};
use crate::texthook::filters::{normalize_filter_chain, TextFilterRule};
use crate::texthook::history::{
    append_history_line, clear_history_file, default_history_dir, export_history_to_txt,
    extend_history_line, format_last_n_from_file, history_file_in, new_session_id,
    read_history_page_from_file, safe_game_id, BurstGuard, HistoryAppendEvent, HistoryPage,
    PersistedHistoryEntry, DEFAULT_HISTORY_PAGE_LIMIT,
};
use crate::texthook::host_worker::{HostCommand, HostEvent};
use crate::texthook::installer::{
    default_hook_dir, download_and_install_runtime, inspect_runtime_in, uninstall_runtime_in,
    InstallProgress, RuntimeInstallStatus,
};
use crate::texthook::jiten::JitenLookupResult;
use crate::texthook::pipeline::{
    clean_text_line, exceeds_max_output_len, pre_cleanup_hard_cap, truncate_tail_chars, LineAction,
    LineDeduplicator, ThreadCoalescer, ThreadKey, ThreadSignature,
};
use crate::texthook::stats::{
    clamp_cn_ratio, HookAnalyticsSnapshot, HookLogBuffer, HookLogEntry, ProgressMode,
    ReadingAnalyticsTracker,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use crate::serial::Serial;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RECENT_TAIL_CACHE_CAP: usize = 20;
const MAX_TRACKED_THREADS: usize = 256;
const ANALYTICS_DB_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
const ANALYTICS_UI_EMIT_INTERVAL: Duration = Duration::from_secs(3);
const UNSELECTED_THREAD_UI_THROTTLE: Duration = Duration::from_millis(500);

/// Cancellable generation gate for `inject_delay_ms` during auto-attach.
/// Invalidated immediately if the game exits, PID changes, or the user detaches manually.
#[derive(Debug, Default)]
pub struct InjectDelayGate {
    generation: u64,
    pending: Option<(u64, u32, String)>,
}

impl InjectDelayGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(&mut self, pid: u32, game_key: String) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.pending = Some((self.generation, pid, game_key));
        self.generation
    }

    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.pending = None;
    }

    pub fn is_valid(&self, generation: u64, pid: u32, game_key: &str) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(g, p, k)| *g == generation && *p == pid && k == game_key)
    }

    pub fn finish(&mut self, generation: u64, pid: u32, game_key: &str) -> bool {
        if self.is_valid(generation, pid, game_key) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    pub fn pending_pid(&self) -> Option<u32> {
        self.pending.as_ref().map(|(_, p, _)| *p)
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
    pub handle: u64,
    pub id: String,
    pub pid: u32,
    pub addr: u64,
    pub ctx: u64,
    pub ctx2: u64,
    pub hook_code: String,
    pub hook_name: String,
    pub is_embed: bool,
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
    pub selected_thread_ids: Vec<String>,
    pub selected_handles: Vec<u64>,
    pub selected_thread_sig: Option<String>,
    pub saved_selected_threads: Vec<SavedThreadMatcher>,
    pub saved_hook_codes: Vec<String>,
    pub active_codepage: u32,
    pub has_codepage_override: bool,
    pub use_custom_hook_settings: bool,
    pub effective_host_settings: HookHostSettings,
    pub effective_text_filters: Vec<TextFilterRule>,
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
pub type HistoryAppendEmitter = Arc<dyn Fn(Vec<HistoryAppendEvent>) + Send + Sync>;
pub type LogAppendEmitter = Arc<dyn Fn(Vec<HookLogEntry>) + Send + Sync>;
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

// Exactly one owner per pipe. Never lend either handle to service callers.
fn write_commands(mut pipe: impl Write, commands: mpsc::Receiver<Vec<u8>>) {
    for line in commands {
        if pipe.write_all(&line).and_then(|_| pipe.flush()).is_err() { return; }
    }
}

fn enqueue_command(tx: &mpsc::SyncSender<Vec<u8>>, cmd: &HostCommand) -> bool {
    let Ok(mut line) = serde_json::to_vec(cmd) else { return false };
    line.push(b'\n');
    tx.try_send(line).is_ok()
}

// No callbacks, service locks, IPC or persistence on the pipe reader.
// The FIFO preserves order including thread creation, replacement and EOF.
fn drain_events(pipe: impl BufRead, tx: mpsc::Sender<HostEvent>) {
    for line in pipe.lines().map_while(Result::ok) {
        if let Ok(event) = serde_json::from_str(line.trim()) {
            if tx.send(event).is_err() { break; }
        }
    }
}

#[derive(Default)]
struct UiBatch {
    dirty: bool,
    history: Vec<HistoryAppendEvent>,
    logs: Vec<HookLogEntry>,
}

struct ActiveWorker {
    child: Child,
    commands: mpsc::SyncSender<Vec<u8>>,
    clipboard: mpsc::SyncSender<String>,
    events: mpsc::Receiver<HostEvent>,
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
    next_thread_handle: u64,
    threads: HashMap<ThreadKey, HookThreadInfo>,
    thread_order: Vec<ThreadKey>,
    selected_threads: HashSet<ThreadKey>,
    deselected_by_user: HashSet<ThreadKey>,
    coalescer: ThreadCoalescer,
    deduplicator: LineDeduplicator,
    last_output_thread: Option<ThreadKey>,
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
    last_unselected_ui_emit: Instant,
    last_burst_logged_ms: u64,
    log_buffer: HookLogBuffer,
    last_error: String,
    error_code: String,
    auto_attached_key: Option<String>,
    last_auto_attempt_pid: Option<u32>,
    inject_delay_gate: InjectDelayGate,
    epoch: Instant,
}

impl InnerState {
    fn new(hook_dir: &PathBuf, settings: TextHookSettings) -> Self {
        let mut settings = settings.normalized();
        settings.sync_flags_from_filters();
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
            next_thread_handle: 1,
            threads: HashMap::new(),
            thread_order: Vec::new(),
            selected_threads: HashSet::new(),
            deselected_by_user: HashSet::new(),
            coalescer: ThreadCoalescer::new(),
            deduplicator: LineDeduplicator::new(),
            last_output_thread: None,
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
            last_unselected_ui_emit: now,
            last_burst_logged_ms: 0,
            log_buffer: HookLogBuffer::default(),
            last_error: String::new(),
            error_code: String::new(),
            auto_attached_key: None,
            last_auto_attempt_pid: None,
            inject_delay_gate: InjectDelayGate::new(),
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

    fn effective_host_settings(&self) -> HookHostSettings {
        self.saved_profile.effective_host_settings(&self.settings)
    }

    fn effective_text_filters(&self) -> Vec<TextFilterRule> {
        self.saved_profile.effective_text_filters(&self.settings)
    }

    fn effective_codepage(&self) -> u32 {
        self.effective_host_settings().codepage
    }

    fn push_recent_tail(&mut self, line: String) {
        if self.recent_tail.len() >= RECENT_TAIL_CACHE_CAP {
            self.recent_tail.pop_front();
        }
        self.recent_tail.push_back(line);
    }

    fn register_thread(
        &mut self,
        key: ThreadKey,
        hook_name: String,
        hook_code: String,
    ) -> bool {
        if self.threads.contains_key(&key) {
            return false;
        }
        // Keep tracked threads strictly bounded over 8+ hour sessions (never evict selected threads).
        if self.thread_order.len() >= MAX_TRACKED_THREADS {
            if let Some(pos) = self
                .thread_order
                .iter()
                .position(|k| !self.selected_threads.contains(k))
            {
                let evicted = self.thread_order.remove(pos);
                self.threads.remove(&evicted);
                self.deselected_by_user.remove(&evicted);
                if self.last_output_thread == Some(evicted) {
                    self.last_output_thread = None;
                }
            }
        }
        let handle = self.next_thread_handle;
        self.next_thread_handle = self.next_thread_handle.saturating_add(1);
        let sig = ThreadSignature::new(&hook_name, &hook_code, key.ctx, key.ctx2);
        let is_embed = hook_code.starts_with('E');
        let info = HookThreadInfo {
            handle,
            id: key.id_string(),
            pid: key.pid,
            addr: key.addr,
            ctx: key.ctx,
            ctx2: key.ctx2,
            hook_code: hook_code.clone(),
            hook_name: hook_name.clone(),
            is_embed,
            signature: sig.canonical(),
            last_text: String::new(),
            raw_preview: Arc::default(),
            line_count: 0,
        };
        self.thread_order.push(key);
        self.threads.insert(key, info);
        self.consider_saved_thread(key, &hook_name, &hook_code, key.ctx, key.ctx2);
        true
    }

    fn consider_saved_thread(
        &mut self,
        key: ThreadKey,
        hook_name: &str,
        hook_code: &str,
        ctx: u64,
        ctx2: u64,
    ) {
        if self.deselected_by_user.contains(&key) {
            return;
        }
        if self.saved_profile.matches_thread(
            hook_name,
            hook_code,
            ctx,
            ctx2,
            self.settings.auto_select_matching_contexts,
        ) {
            self.selected_threads.insert(key);
        }
    }

    fn sync_saved_threads_from_selection(&mut self) {
        // Keep rules for contexts that have not appeared yet. A remembered
        // deselection narrows a wildcard to the remaining live selections.
        let mut next_matchers: Vec<SavedThreadMatcher> = Vec::new();
        let selected_infos: Vec<HookThreadInfo> = self
            .thread_order
            .iter()
            .filter(|k| self.selected_threads.contains(k))
            .filter_map(|k| self.threads.get(k).cloned())
            .collect();

        for existing in &self.saved_profile.selected_threads {
            if !self.deselected_by_user.iter().filter_map(|key| self.threads.get(key))
                .any(|info| {
                    existing.matches(&info.hook_name, &info.hook_code, info.ctx, info.ctx2, false)
                })
            {
                next_matchers.push(existing.clone());
            }
        }

        for info in &selected_infos {
            let covered = next_matchers.iter().any(|m| {
                m.matches(&info.hook_name, &info.hook_code, info.ctx, info.ctx2, false)
            });
            if !covered {
                next_matchers.push(SavedThreadMatcher {
                    hookname: info.hook_name.clone(),
                    hookcode: info.hook_code.clone(),
                    ctx: info.ctx,
                    ctx2: info.ctx2,
                    match_any_ctx: false,
                });
            }
        }

        self.saved_profile.selected_threads = next_matchers;
        self.saved_profile.selected_thread_sig = selected_infos.first().map(|i| i.signature.clone());
    }

    fn retruncate_thread_previews(&mut self, max_cache_len: usize) {
        for info in self.threads.values_mut() {
            let capped_last = truncate_tail_chars(&info.last_text, max_cache_len);
            info.last_text = capped_last;
            let capped_raw = truncate_tail_chars(&info.raw_preview, max_cache_len);
            info.raw_preview = capped_raw.into();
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
        } else if (self.attaching && self.attached_pid.is_some())
            || self.inject_delay_gate.pending_pid().is_some()
        {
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

        let selected_infos: Vec<&HookThreadInfo> = threads
            .iter()
            .filter(|info| {
                let key = ThreadKey {
                    pid: info.pid,
                    addr: info.addr,
                    ctx: info.ctx,
                    ctx2: info.ctx2,
                };
                self.selected_threads.contains(&key)
            })
            .collect();

        let selected_thread_ids: Vec<String> =
            selected_infos.iter().map(|t| t.id.clone()).collect();
        let selected_handles: Vec<u64> = selected_infos.iter().map(|t| t.handle).collect();
        let selected_thread_id = selected_thread_ids.first().cloned();
        let selected_thread_sig = selected_infos
            .first()
            .map(|t| t.signature.clone())
            .or_else(|| self.saved_profile.selected_thread_sig.clone());

        let effective_host = self.effective_host_settings();
        let effective_filters = self.effective_text_filters();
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
            selected_thread_ids,
            selected_handles,
            selected_thread_sig,
            saved_selected_threads: self.saved_profile.selected_threads.clone(),
            saved_hook_codes: self.saved_profile.custom_hook_codes.clone(),
            active_codepage: effective_host.codepage,
            has_codepage_override: self.saved_profile.codepage.is_some(),
            use_custom_hook_settings: self.saved_profile.use_custom_hook_settings,
            effective_host_settings: effective_host,
            effective_text_filters: effective_filters,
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
    // The session queue serializes transitions and JSONL tail replacement.
    // Its mutex protects only the optional sender. No jobs run under it.
    session: Mutex<Option<Arc<Serial<()>>>>,
    ui: Mutex<UiBatch>,
    streaming: AtomicBool,
    enabled: AtomicBool,
    hook_dir: PathBuf,
    history_dir: PathBuf,
    stats_store: Mutex<Option<Arc<StatsStore>>>,
    source_generation: std::sync::atomic::AtomicU64,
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
            session: Mutex::new(None),
            ui: Mutex::new(UiBatch::default()),
            streaming: AtomicBool::new(false),
            enabled: AtomicBool::new(inner.settings.enabled),
            hook_dir,
            history_dir,
            stats_store: Mutex::new(None),
            source_generation: std::sync::atomic::AtomicU64::new(0),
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

    fn session(&self) -> Option<Arc<Serial<()>>> {
        let mut slot = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if !self.enabled() { return None; }
        Some(slot.get_or_insert_with(|| Arc::new(Serial::new("hp-hook-session", ()))).clone())
    }

    fn notify_log_append(&self, entry: HookLogEntry) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).logs.push(entry);
        self.publish_if_detached();
    }

    fn publish_if_detached(&self) {
        if !self.streaming.load(Ordering::Acquire) { self.publish_batch(); }
    }

    fn publish_batch(&self) {
        let batch = std::mem::take(&mut *self.ui.lock().unwrap_or_else(|e| e.into_inner()));
        if !batch.history.is_empty() {
            let cb = self.emit_history_append.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(cb) = cb { cb(batch.history); }
        }
        if !batch.logs.is_empty() {
            let cb = self.emit_log_append.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(cb) = cb { cb(batch.logs); }
        }
        if batch.dirty {
            let cb = self.emit_state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(cb) = cb { cb(self.snapshot()); }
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
            crate::watchdog::hook_stage("analytics");
            let _ = store.save_hook_game_changes(&row, &hashes, &removed);
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    // Called only on game/source changes. Keep filesystem work out of the
    // hook reader, the state mutex and the frequent analytics snapshot path.
    pub(crate) fn reading_context(
        &self, key: &str, game: Option<&serde_json::Value>, codepage_hint: Option<u32>,
    ) -> HookAnalyticsSnapshot {
        // Serialize overlapping scan and preference notifications, independent of hook input.
        let generation = self.source_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let source = game.and_then(crate::wordcount::pc_exe)
            .and_then(crate::wordcount::ReadingSource::load);
        let (cp, changed) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if self.source_generation.load(Ordering::Acquire) != generation
                || !st.settings.enabled || (st.attached_pid.is_some() && st.target_game_key != key) {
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
            (was_reading != is_reading || rolled_back > 0.0, was_reading && !is_reading)
        };

        if should_flush {
            self.flush_analytics_now();
        }
        if should_notify {
            self.notify_state();
        }
    }

    fn notify_state(&self) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
        self.publish_if_detached();
    }

    fn notify_history_append(&self, event: HistoryAppendEvent) {
        self.ui.lock().unwrap_or_else(|e| e.into_inner()).history.push(event);
        self.publish_if_detached();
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
        let cb = self.profile_saver.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cb) = cb { cb(key, exe_lower, vndb_id, profile); }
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

    pub fn update_settings(self: &Arc<Self>, next: TextHookSettings) -> TextHookSnapshot {
        let mut next = next.normalized();

        let worker_update: Option<HookHostSettings>;
        let insert_pc_hooks_pid: Option<u32>;
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev_host = st.effective_host_settings();
            let prev_filters = st.effective_text_filters();

            // Seamless bidirectional sync between ordered filter chain and legacy quick toggles.
            if next.text_filters != st.settings.text_filters && !next.text_filters.is_empty() {
                next.sync_flags_from_filters();
            } else if !next.text_filters.is_empty() {
                next.sync_filters_from_flags();
            }

            let auto_select_turned_on =
                !st.settings.auto_select_matching_contexts && next.auto_select_matching_contexts;
            st.settings = next.clone();
            self.enabled.store(next.enabled, Ordering::Release);
            let next_host = st.effective_host_settings();
            let next_filters = st.effective_text_filters();
            let reformat = prev_filters != next_filters;

            if auto_select_turned_on {
                let keys: Vec<(ThreadKey, String, String)> = st
                    .thread_order
                    .iter()
                    .filter_map(|k| {
                        st.threads
                            .get(k)
                            .map(|info| (*k, info.hook_name.clone(), info.hook_code.clone()))
                    })
                    .collect();
                for (key, hn, hc) in keys {
                    st.consider_saved_thread(key, &hn, &hc, key.ctx, key.ctx2);
                }
            }

            if next_host.codepage != prev_host.codepage {
                st.clear_thread_previews();
                if st.analytics.row.progress_mode_explicit == Some(false) {
                    st.analytics.row.progress_mode = ProgressMode::default_for_codepage(next_host.codepage);
                }
            } else if reformat {
                let cfg = st
                    .settings
                    .pipeline_config_with_effective(next_host, next_filters);
                let last = st.last_output_thread;
                let mut current = None;
                for (key, info) in &mut st.threads {
                    let text = clean_text_line(&info.raw_preview, &cfg);
                    info.last_text = truncate_tail_chars(&text, next_host.max_cache_len);
                    if last == Some(*key) {
                        current = Some(text);
                    }
                }
                if let Some(text) = current {
                    st.deduplicator.reformat_preview(text);
                }
            }
            if next_host.max_cache_len < prev_host.max_cache_len {
                st.retruncate_thread_previews(next_host.max_cache_len);
            }

            let host_params_changed = prev_host.flush_delay_ms != next_host.flush_delay_ms
                || prev_host.codepage != next_host.codepage
                || prev_host.max_buffer_size != next_host.max_buffer_size
                || prev_host.max_cache_len != next_host.max_cache_len;
            worker_update = if next.enabled && st.attached_pid.is_some() && host_params_changed {
                Some(next_host)
            } else {
                None
            };
            insert_pc_hooks_pid = if next.enabled
                && !prev_host.win32_generic_hooks
                && next_host.win32_generic_hooks
            {
                st.attached_pid
            } else {
                None
            };
            if !next.enabled || !next.auto_attach {
                if st.inject_delay_gate.pending_pid().is_some() {
                    st.last_auto_attempt_pid = None;
                    st.auto_attached_key = None;
                }
                st.inject_delay_gate.cancel();
            }
            if !next.enabled {
                st.auto_attached_key = None;
                st.last_auto_attempt_pid = None;
            }
        }
        if !next.enabled {
            self.detach();
            self.session.lock().unwrap_or_else(|e| e.into_inner()).take();
        } else {
            if let Some(host) = worker_update {
                self.send_worker_command(&HostCommand::UpdateSettings {
                    flush_delay_ms: host.flush_delay_ms,
                    codepage: host.codepage,
                    max_buffer_size: host.max_buffer_size,
                    max_cache_len: host.max_cache_len,
                });
            }
            if let Some(pid) = insert_pc_hooks_pid {
                self.send_worker_command(&HostCommand::InsertPcHooks { pid });
            }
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
                if st.saved_profile.use_custom_hook_settings {
                    let mut hs = st
                        .saved_profile
                        .host_settings
                        .unwrap_or_else(|| st.effective_host_settings());
                    hs.codepage = cp;
                    st.saved_profile.host_settings = Some(hs.normalized());
                    st.saved_profile.codepage = None;
                } else {
                    st.saved_profile.codepage = Some(cp);
                }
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
            let effective = st.effective_host_settings();
            let wu = if st.attached_pid.is_some() {
                Some(effective)
            } else {
                None
            };
            (save_args, wu, !has_game)
        };

        if let Some((k, exe, vndb, prof)) = save_profile_args {
            self.persist_active_profile(k, exe, vndb, prof);
        }
        if let Some(host) = worker_update {
            self.send_worker_command(&HostCommand::UpdateSettings {
                flush_delay_ms: host.flush_delay_ms,
                codepage: host.codepage,
                max_buffer_size: host.max_buffer_size,
                max_cache_len: host.max_cache_len,
            });
        }
        self.push_log("info", "rust", format!("Codepage changed to {cp}"));
        self.notify_state();
        (self.snapshot(), updated_global)
    }

    /// Update per-game custom HOOK host settings (all 7 LunaTranslator host settings) and/or
    /// per-game ordered text filter chain for the currently active/targeted game, or toggle
    /// per-game override on/off.
    pub fn update_game_hook_settings(
        &self,
        use_custom: bool,
        host_settings: Option<HookHostSettings>,
        text_filters: Option<Vec<TextFilterRule>>,
    ) -> Result<TextHookSnapshot, String> {
        self.apply_game_hook_settings(use_custom, host_settings, text_filters, false)
    }

    /// Clear per-game HOOK host setting and text filter overrides and revert to global defaults.
    pub fn reset_game_hook_settings(&self) -> Result<TextHookSnapshot, String> {
        self.apply_game_hook_settings(false, None, None, true)
    }

    fn apply_game_hook_settings(
        &self,
        use_custom: bool,
        host_settings: Option<HookHostSettings>,
        text_filters: Option<Vec<TextFilterRule>>,
        clear_saved: bool,
    ) -> Result<TextHookSnapshot, String> {
        let (save_args, worker_update, insert_pc_hooks_pid, prev_cp, next_cp) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.target_game_key.is_empty() {
                return Err("No active game selected for per-game HOOK settings.".to_string());
            }
            let prev_host = st.effective_host_settings();
            let prev_filters = st.effective_text_filters();
            if clear_saved {
                st.saved_profile.host_settings = None;
                st.saved_profile.text_filters = None;
                st.saved_profile.codepage = None;
            }
            st.saved_profile.use_custom_hook_settings = use_custom;
            if use_custom {
                let next_hs = host_settings
                    .unwrap_or_else(|| {
                        st.saved_profile
                            .host_settings
                            .unwrap_or(prev_host)
                    })
                    .normalized();
                st.saved_profile.host_settings = Some(next_hs);
                let next_tf = text_filters
                    .map(normalize_filter_chain)
                    .unwrap_or_else(|| {
                        st.saved_profile
                            .text_filters
                            .clone()
                            .unwrap_or_else(|| prev_filters.clone())
                    });
                st.saved_profile.text_filters = Some(next_tf);
                st.saved_profile.codepage = None;
            } else {
                // Turning off per-game override reverts immediately to global defaults.
                st.saved_profile.codepage = None;
            }
            let next_host = st.effective_host_settings();
            let next_filters = st.effective_text_filters();
            if next_host.codepage != prev_host.codepage {
                st.clear_thread_previews();
                if st.analytics.row.progress_mode_explicit == Some(false) {
                    st.analytics.row.progress_mode =
                        ProgressMode::default_for_codepage(next_host.codepage);
                }
            } else if next_filters != prev_filters {
                let cfg = st
                    .settings
                    .pipeline_config_with_effective(next_host, next_filters);
                let last = st.last_output_thread;
                let mut current = None;
                for (key, info) in &mut st.threads {
                    let text = clean_text_line(&info.raw_preview, &cfg);
                    info.last_text = truncate_tail_chars(&text, next_host.max_cache_len);
                    if last == Some(*key) {
                        current = Some(text);
                    }
                }
                if let Some(text) = current {
                    st.deduplicator.reformat_preview(text);
                }
            }
            if next_host.max_cache_len < prev_host.max_cache_len {
                st.retruncate_thread_previews(next_host.max_cache_len);
            }
            let host_params_changed = prev_host.flush_delay_ms != next_host.flush_delay_ms
                || prev_host.codepage != next_host.codepage
                || prev_host.max_buffer_size != next_host.max_buffer_size
                || prev_host.max_cache_len != next_host.max_cache_len;
            let wu = if st.attached_pid.is_some() && host_params_changed {
                Some(next_host)
            } else {
                None
            };
            let pc_pid = if !prev_host.win32_generic_hooks && next_host.win32_generic_hooks {
                st.attached_pid
            } else {
                None
            };
            (
                (
                    st.target_game_key.clone(),
                    st.target_exe_lower.clone(),
                    st.target_vndb_id.clone(),
                    st.saved_profile.clone(),
                ),
                wu,
                pc_pid,
                prev_host.codepage,
                next_host.codepage,
            )
        };

        self.persist_active_profile(save_args.0, save_args.1, save_args.2, save_args.3);
        if let Some(host) = worker_update {
            self.send_worker_command(&HostCommand::UpdateSettings {
                flush_delay_ms: host.flush_delay_ms,
                codepage: host.codepage,
                max_buffer_size: host.max_buffer_size,
                max_cache_len: host.max_cache_len,
            });
        }
        if let Some(pid) = insert_pc_hooks_pid {
            self.send_worker_command(&HostCommand::InsertPcHooks { pid });
        }
        if prev_cp != next_cp {
            self.push_log("info", "rust", format!("Codepage changed to {next_cp}"));
        }
        self.notify_state();
        Ok(self.snapshot())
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
        st.attached_pid.is_some() || st.attaching || st.installing || st.inject_delay_gate.pending_pid().is_some()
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
            if st.attached_pid.is_some() || st.attaching || st.inject_delay_gate.pending_pid().is_some() {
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
    pub fn uninstall_runtime(self: &Arc<Self>) -> Result<TextHookSnapshot, String> {
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.installing { return Err("hook".into()); }
            st.installing = true;
        }
        self.shutdown();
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
        let sender = self.worker.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref().map(|worker| worker.commands.clone());
        sender.is_some_and(|tx| enqueue_command(&tx, cmd))
    }

    fn stop_worker(&self) {
        let active = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut w) = active else {
            return;
        };
        w.stop_flag.store(true, Ordering::SeqCst);
        let _ = enqueue_command(&w.commands, &HostCommand::DetachAll);
        let _ = enqueue_command(&w.commands, &HostCommand::Shutdown);
        // EOF is also a shutdown request if the bounded command FIFO was full.
        drop(w.commands);

        let deadline = Instant::now() + Duration::from_millis(450);
        while Instant::now() < deadline {
            match w.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        if matches!(w.child.try_wait(), Ok(None)) {
            let _ = w.child.kill();
        }
        // The reader keeps draining through detach. Consume its tail before
        // resetting selection, the coalescer or the current history file.
        while let Ok(ev) = w.events.recv_timeout(Duration::from_millis(50)) {
            if !matches!(ev, HostEvent::ProcessDisconnected { .. }) {
                self.handle_worker_event(ev);
            }
        }
        self.finish_stream();
    }

    fn finish_stream(&self) {
        let pending = self.inner.lock().unwrap_or_else(|e| e.into_inner()).coalescer.flush_all();
        self.process_flushed_items(pending, |_| Ok(()));
        self.flush_analytics_now();
        self.streaming.store(false, Ordering::Release);
        crate::watchdog::attached(false);
        crate::watchdog::hook_stage("idle");
        self.publish_batch();
    }

    fn process_events(&self) -> bool {
        let mut events = Vec::new();
        let mut eof = false;
        {
            let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            let Some(w) = worker.as_ref() else { return false };
            for _ in 0..1024 {
                match w.events.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => { eof = true; break; }
                }
            }
        }
        if !events.is_empty() { crate::watchdog::hook_stage("events"); }
        // Finish the complete batch before clearing selection on disconnect.
        for event in events {
            if let HostEvent::ProcessDisconnected { pid } = event {
                if self.inner.lock().unwrap_or_else(|e| e.into_inner()).attached_pid == Some(pid) {
                    eof = true;
                    continue;
                }
            }
            self.handle_worker_event(event);
        }
        if eof { self.detach_in_session(); }
        !eof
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
        let svc = self.clone();
        self.session().ok_or("Text Hook is disabled")?.call(move |_| {
            {
                let mut st = svc.inner.lock().unwrap_or_else(|e| e.into_inner());
                if !st.settings.enabled { return Err("Text Hook is disabled".into()); }
                st.inject_delay_gate.cancel();
                st.last_auto_attempt_pid = Some(pid);
                st.auto_attached_key = Some(game_key.clone());
            }
            svc.attach_in_session(pid, game_key, game_title, exe_lower, vndb_id, game_profile, None)
        })
    }

    fn attach_in_session(
        self: &Arc<Self>,
        pid: u32,
        game_key: String,
        game_title: String,
        exe_lower: String,
        vndb_id: String,
        game_profile: Option<GameHookProfile>,
        delayed_start: Option<f64>,
    ) -> Result<TextHookSnapshot, String> {
        // Verify runtime installation before spawning anything.
        crate::watchdog::hook_stage("attach");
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
        let effective_host_for_game = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            profile.effective_host_settings(&st.settings)
        };
        let effective_cp_for_game = effective_host_for_game.codepage;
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

        let effective_host = {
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
            st.next_thread_handle = 1;
            st.threads.clear();
            st.thread_order.clear();
            st.selected_threads.clear();
            st.deselected_by_user.clear();
            st.coalescer.clear();
            st.deduplicator.reset();
            st.last_output_thread = None;
            st.burst_guard.reset();
            st.current_session_id = new_session_id();
            st.last_persisted = None;
            st.recent_tail = seed_tail;
            st.history_file_size_bytes = seed_file_size;
            st.analytics = loaded_analytics;
            st.last_reading_tick = None;
            st.last_db_flush = Instant::now();
            st.last_ui_analytics_emit = Instant::now();
            st.last_unselected_ui_emit = Instant::now();
            st.last_burst_logged_ms = 0;
            st.last_error.clear();
            st.error_code.clear();
            st.effective_host_settings()
        };

        self.push_log(
            "info",
            "rust",
            format!(
                "Attaching PID {pid} ({}, {}) — {} (codepage {}, {} saved H-code(s){})",
                arch.label(),
                arch.short_badge(),
                if log_title.is_empty() { &game_key } else { &log_title },
                effective_host.codepage,
                saved_codes_count,
                if effective_host.win32_generic_hooks { ", Win32 generic hooks ON" } else { "" }
            ),
        );

        // Spawn isolated child host worker (`hygger-presence.exe --texthook-host <hook_dir>`).
        let startup_error = |message: String| {
            self.detach_in_session();
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.error_code = "worker_start_failed".into();
            st.last_error = message.clone();
            drop(st);
            self.notify_state();
            message
        };
        let current_exe = std::env::current_exe()
            .map_err(|e| startup_error(format!("Failed resolving executable path: {e}")))?;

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
            .map_err(|e| startup_error(format!("Failed starting TextHook worker process: {e}")))?;
        let job = WinJobGuard::create_and_assign(&child);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| startup_error("Failed opening worker stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| startup_error("Failed opening worker stdout pipe".into()))?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let (commands, input) = mpsc::sync_channel(128);
        let (output, events) = mpsc::channel();
        let (clipboard, copies) = mpsc::sync_channel::<String>(1);
        {
            let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ActiveWorker {
                child,
                commands,
                clipboard,
                events,
                _job: job,
                stop_flag: Arc::clone(&stop_flag),
            });
        }

        self.streaming.store(true, Ordering::Release);
        let cancelled = stop_flag.clone();
        std::thread::Builder::new().name("hp-hook-clipboard".into())
            .spawn(move || {
                for text in copies {
                    if cancelled.load(Ordering::Acquire) { break; }
                    if let Err(err) = copy_text_to_clipboard(&text) {
                        debug_log(&format!("texthook clipboard: {err}"));
                    }
                }
            }).map_err(|e| startup_error(format!("Failed starting clipboard worker: {e}")))?;
        std::thread::Builder::new().name("hp-hook-writer".into())
            .spawn(move || write_commands(stdin, input))
            .map_err(|e| startup_error(format!("Failed starting TextHook writer: {e}")))?;
        std::thread::Builder::new().name("hp-hook-reader".into())
            .spawn(move || drain_events(BufReader::new(stdout), output))
            .map_err(|e| startup_error(format!("Failed starting TextHook reader: {e}")))?;

        let session = self.session().ok_or_else(|| startup_error("Text Hook is disabled".into()))?;
        let service = Arc::downgrade(self);
        std::thread::Builder::new().name("hp-hook-flush".into()).spawn(move || {
            let mut prev_down = false;
            let mut published = Instant::now();
            while !stop_flag.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(25));
                let Some(svc) = service.upgrade() else { break };
                let stopped = stop_flag.clone();
                let publish = published.elapsed() >= Duration::from_millis(100);
                if publish { published = Instant::now(); }
                prev_down = session.call(move |_| {
                    if stopped.load(Ordering::Acquire) || !svc.process_events() { return false; }
                    svc.flush_due_chunks(|text| svc.auto_copy(text));
                    svc.poll_pause_hotkey(&mut prev_down);
                    if publish { svc.publish_batch(); }
                    prev_down
                });
            }
        }).map_err(|e| startup_error(format!("Failed starting TextHook flush loop: {e}")))?;

        // Send Attach command to worker.
        debug_log(&format!(
            "texthook: attaching PID {pid} ({}) with {} saved H-codes",
            arch.label(),
            profile.custom_hook_codes.len()
        ));
        if let Some(start) = delayed_start {
            let allowed = {
                let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                st.settings.enabled && st.settings.auto_attach
            };
            if !allowed || !crate::winapi::pid_exists(pid)
                || crate::winapi::process_create_time(pid) != Some(start)
            {
                self.detach_in_session();
                return Err("Delayed attach cancelled: target changed".into());
            }
        }
        if !self.send_worker_command(&HostCommand::Attach {
            pid,
            arch,
            codepage: effective_host.codepage,
            flush_delay_ms: effective_host.flush_delay_ms,
            max_buffer_size: effective_host.max_buffer_size,
            max_cache_len: effective_host.max_cache_len,
            win32_generic_hooks: effective_host.win32_generic_hooks,
            custom_hook_codes: profile.custom_hook_codes,
        }) {
            return Err(startup_error("Text Hook worker closed before attach".into()));
        }

        self.notify_state();
        Ok(self.snapshot())
    }

    /// Cleanly detach from the current process and terminate the child host worker.
    pub fn detach(self: &Arc<Self>) {
        let session = self.session.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(session) = session {
            let svc = self.clone();
            session.call(move |_| svc.detach_in_session());
        } else {
            self.detach_in_session();
        }
    }

    fn detach_in_session(&self) {
        crate::watchdog::hook_stage("detach");
        let prev_pid = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.inject_delay_gate.cancel();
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
            st.next_thread_handle = 1;
            st.threads.clear();
            st.thread_order.clear();
            st.selected_threads.clear();
            st.deselected_by_user.clear();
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
    pub fn shutdown(self: &Arc<Self>) {
        self.enabled.store(false, Ordering::Release);
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).settings.enabled = false;
        self.detach();
        self.session.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn handle_worker_event(&self, ev: HostEvent) {
        match ev {
            HostEvent::Ready => {}
            HostEvent::ProcessConnected { pid } => {
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if st.attached_pid == Some(pid) {
                        st.connected = true;
                        crate::watchdog::attached(true);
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
                    self.detach_in_session();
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
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.register_thread(key, hook_name, hook_code);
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
                let pending = self.inner.lock().unwrap_or_else(|e| e.into_inner())
                    .coalescer.take_thread(&key);
                if let Some(chunk) = pending {
                    self.process_flushed_items(vec![(key, chunk)], |text| self.auto_copy(text));
                }
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.threads.remove(&key);
                    st.thread_order.retain(|k| k != &key);
                    if st.last_output_thread == Some(key) {
                        st.last_output_thread = None;
                    }
                    st.deselected_by_user.remove(&key);
                    if st.selected_threads.remove(&key) && st.selected_threads.is_empty() {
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
                let (force_flushed, registered_new) = {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let now_ms = st.now_ms();
                    let registered_new = st.register_thread(key, hook_name, hook_code);
                    let max_buffer_size = st.effective_host_settings().max_buffer_size;
                    let force_flushed = st
                        .coalescer
                        .push_chunk_with_limit(key, &text, now_ms, max_buffer_size);
                    (force_flushed, registered_new)
                };
                if let Some(raw_chunk) = force_flushed {
                    self.process_flushed_items(vec![(key, raw_chunk)], |text| self.auto_copy(text));
                } else if registered_new {
                    self.notify_state();
                }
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

    fn auto_copy(&self, text: &str) -> Result<(), String> {
        let sender = self.worker.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref().map(|w| w.clipboard.clone());
        if let Some(sender) = sender { let _ = sender.try_send(text.to_owned()); }
        Ok(())
    }

    fn flush_due_chunks(&self, copy: impl FnOnce(&str) -> Result<(), String>) {
        let due = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.coalescer.pending_count() > 0 {
                let now_ms = st.now_ms();
                let flush_delay_ms = st.effective_host_settings().flush_delay_ms;
                st.coalescer.collect_due(now_ms, flush_delay_ms)
            } else {
                Vec::new()
            }
        };
        self.process_flushed_items(due, copy);
    }

    fn process_flushed_items(
        &self,
        due: Vec<(ThreadKey, String)>,
        copy: impl FnOnce(&str) -> Result<(), String>,
    ) {
        let mut to_copy: Option<String> = None;
        let mut state_dirty = false;
        let mut pending_writes: Vec<(String, String, String, bool)> = Vec::new();
        let mut replays = Vec::new();
        let mut output_len_dropped = false;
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

            if !due.is_empty() {
                let now_ms = st.now_ms();
                let host = st.effective_host_settings();
                let filters = st.effective_text_filters();
                // Allow the supported explicit 9x/10x repeats through to cleanup.
                let repeat = filters.iter().filter(|r| r.enabled && matches!(r.kind,
                    filters::FilterKind::DedupCharRepeat | filters::FilterKind::DedupLineRepeat))
                    .map(|r| r.repeat_count as usize).max().unwrap_or(0);
                let pipe_cfg = st.settings.pipeline_config_with_effective(host, filters);
                let pre_cap = pre_cleanup_hard_cap(host.max_buffer_size, host.max_output_len)
                    .map(|cap| cap.max(host.max_output_len.saturating_mul(repeat)))
                    .unwrap_or(1_000_000);

                for (key, raw_chunk) in due {
                    if raw_chunk.chars().count() > pre_cap {
                        let tail = truncate_tail_chars(&raw_chunk, host.max_cache_len);
                        if let Some(info) = st.threads.get_mut(&key) {
                            info.last_text = tail.clone();
                            info.raw_preview = tail.into();
                            state_dirty = true;
                        }
                        if st.selected_threads.contains(&key) {
                            output_len_dropped = true;
                        }
                        continue;
                    }

                    let text = clean_text_line(&raw_chunk, &pipe_cfg);
                    if text.is_empty() {
                        continue;
                    }
                    let preview_text = truncate_tail_chars(&text, host.max_cache_len);
                    let preview_raw = truncate_tail_chars(&raw_chunk, host.max_cache_len);

                    if !st.selected_threads.contains(&key) {
                        if let Some(info) = st.threads.get_mut(&key) {
                            info.last_text = preview_text;
                            info.raw_preview = preview_raw.into();
                            info.line_count += 1;
                            if now_inst.saturating_duration_since(st.last_unselected_ui_emit)
                                >= UNSELECTED_THREAD_UI_THROTTLE
                            {
                                st.last_unselected_ui_emit = now_inst;
                                state_dirty = true;
                            }
                        }
                        continue;
                    }

                    // Drop sudden Skip/backlog dumps exceeding `max_output_len` AFTER cleanup/dedup.
                    if exceeds_max_output_len(&text, host.max_output_len) {
                        if let Some(info) = st.threads.get_mut(&key) {
                            info.last_text = preview_text;
                            info.raw_preview = preview_raw.into();
                            state_dirty = true;
                        }
                        output_len_dropped = true;
                        continue;
                    }

                    let replace = match st.deduplicator.classify(&text, &pipe_cfg) {
                        LineAction::Replay { matched, coverage_pct } => {
                            replays.push((key, matched, coverage_pct));
                            continue;
                        }
                        LineAction::Duplicate => continue,
                        LineAction::Replace => st.last_output_thread == Some(key),
                        LineAction::Append => false,
                    };
                    if !st.burst_guard.allow_write(now_ms) {
                        if now_ms.saturating_sub(st.last_burst_logged_ms) >= 3500 {
                            st.last_burst_logged_ms = now_ms;
                            burst_warn_to_log = Some(
                                "Burst guard triggered (>20 lines/sec): batching live previews.".to_string(),
                            );
                        }
                    }

                    st.deduplicator.remember(&text, replace);
                    st.last_output_thread = Some(key);
                    if let Some(info) = st.threads.get_mut(&key) {
                        info.last_text = preview_text;
                        info.raw_preview = preview_raw.into();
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
                            &st.recent_tail,
                            st.settings.auto_copy_lines,
                        ));
                    }
                    if !st.target_game_key.is_empty() {
                        if st.current_session_id.is_empty() {
                            st.current_session_id = new_session_id();
                        }
                        pending_writes.push((
                            st.target_game_key.clone(),
                            st.current_session_id.clone(),
                            text,
                            replace,
                        ));
                    }
                }
            }

            // Periodic batched SQLite dirty flush (strictly skipped when clean -> 0/sec idle DB ticks).
            if st.engine_reading && st.analytics.is_dirty()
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

        for (key, matched, coverage_pct) in replays {
            self.push_log("debug", "rust", format!(
                "Suppressed LOG replay on {}: {matched} distinct recent lines, {coverage_pct}% coverage",
                key.id_string()
            ));
        }
        if output_len_dropped {
            self.push_log(
                "debug",
                "rust",
                "Dropped oversized line exceeding max_output_len",
            );
        }
        if let (Some((row, hashes, removed)), Some(store)) = (db_flush_batch, self.stats_store()) {
            let _ = store.save_hook_game_changes(&row, &hashes, &removed);
        }

        // Tail-only history I/O outside the state lock (supports multiple threads flushing in one tick).
        if !pending_writes.is_empty() { crate::watchdog::hook_stage("history"); }
        for (game_key, session_id, text, replace) in pending_writes {
            let previous = if replace {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if st.target_game_key == game_key && st.current_session_id == session_id {
                    st.last_persisted.take()
                } else {
                    None
                }
            } else {
                None
            };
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
            crate::watchdog::hook_stage("clipboard");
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

    /// Toggle (or explicitly set) a live dialogue thread in the multi-select set
    /// and optionally persist the selected thread matchers for the active game.
    pub fn toggle_thread(
        &self,
        thread_id: &str,
        selected: Option<bool>,
        remember: bool,
    ) -> Result<TextHookSnapshot, String> {
        let (save_args, log_msg) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let found = st
                .threads
                .iter()
                .find(|(_, info)| info.id == thread_id)
                .map(|(k, info)| (*k, info.signature.clone()));
            let Some((key, sig)) = found else {
                return Err(format!("Thread {thread_id} not found"));
            };
            let is_selected = match selected {
                Some(v) => v,
                None => !st.selected_threads.contains(&key),
            };
            if is_selected {
                st.selected_threads.insert(key);
                st.deselected_by_user.remove(&key);
            } else {
                st.selected_threads.remove(&key);
                st.deselected_by_user.insert(key);
            }
            if st.selected_threads.len() <= 1 {
                st.deduplicator.reset_stream();
            }
            st.burst_guard.reset();
            st.analytics.reset_skip_detector();

            let save = if remember {
                st.sync_saved_threads_from_selection();
                Some((
                    st.target_game_key.clone(),
                    st.target_exe_lower.clone(),
                    st.target_vndb_id.clone(),
                    st.saved_profile.clone(),
                ))
            } else {
                None
            };
            let action = if is_selected { "Selected" } else { "Deselected" };
            (
                save,
                format!(
                    "{action} thread: {sig} ({} active)",
                    st.selected_threads.len()
                ),
            )
        };
        if let Some((k, exe, vndb, prof)) = save_args {
            self.persist_active_profile(k, exe, vndb, prof);
        }
        self.push_log("info", "rust", log_msg);
        self.notify_state();
        Ok(self.snapshot())
    }

    /// Select all live threads sharing `hook_code` (and optional `hook_name`) simultaneously,
    /// and when `remember` is true save a `match_any_ctx: true` rule so newly spawned contexts
    /// on the same hookcode are also captured automatically.
    pub fn select_all_with_hookcode(
        &self,
        hook_code: &str,
        hook_name: Option<&str>,
        remember: bool,
    ) -> Result<TextHookSnapshot, String> {
        let code = hook_code.trim();
        if code.is_empty() {
            return Err("Hook code cannot be empty".to_string());
        }
        let name_filter = hook_name.map(str::trim).unwrap_or("");
        let (save_args, matched_count) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut matched_keys = Vec::new();
            let mut resolved_name = name_filter.to_string();
            for &key in &st.thread_order {
                if let Some(info) = st.threads.get(&key) {
                    if info.hook_code.trim() == code
                        && (name_filter.is_empty()
                            || SavedThreadMatcher::hook_name_compatible(
                                name_filter,
                                &info.hook_name,
                            ))
                    {
                        if resolved_name.is_empty() {
                            resolved_name = info.hook_name.clone();
                        }
                        matched_keys.push(key);
                    }
                }
            }
            if matched_keys.is_empty() {
                return Err(format!("No live threads found for hookcode {code}"));
            }
            for key in &matched_keys {
                st.selected_threads.insert(*key);
                st.deselected_by_user.remove(key);
            }
            st.burst_guard.reset();
            st.analytics.reset_skip_detector();

            let save = if remember {
                st.saved_profile.add_selected_thread(SavedThreadMatcher {
                    hookname: resolved_name,
                    hookcode: code.to_string(),
                    ctx: 0,
                    ctx2: 0,
                    match_any_ctx: true,
                });
                st.sync_saved_threads_from_selection();
                Some((
                    st.target_game_key.clone(),
                    st.target_exe_lower.clone(),
                    st.target_vndb_id.clone(),
                    st.saved_profile.clone(),
                ))
            } else {
                None
            };
            (save, matched_keys.len())
        };
        if let Some((k, exe, vndb, prof)) = save_args {
            self.persist_active_profile(k, exe, vndb, prof);
        }
        self.push_log(
            "info",
            "rust",
            format!("Selected all {matched_count} thread(s) with hookcode {code}"),
        );
        self.notify_state();
        Ok(self.snapshot())
    }

    /// Backward-compatible wrapper: toggle a live dialogue thread and persist selection.
    pub fn select_thread(&self, thread_id: &str) -> Result<TextHookSnapshot, String> {
        self.toggle_thread(thread_id, None, true)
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

        if !self.send_worker_command(&HostCommand::InsertHookCode {
            pid,
            hook_code: trimmed.to_string(),
        }) {
            return Err("Hook worker is busy or disconnected. Try again.".into());
        }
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
    pub fn clear_history(self: &Arc<Self>, game_key: Option<&str>) -> Result<(), String> {
        let key = self.resolve_game_key(game_key);
        let svc = self.clone();
        let Some(session) = self.session() else { return self.clear_history_in_session(key) };
        session.call(move |_| svc.clear_history_in_session(key))
    }

    fn clear_history_in_session(&self, key: String) -> Result<(), String> {
        self.publish_batch();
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
    pub(crate) fn dispatch_engine(
        self: &Arc<Self>,
        snapshot: &crate::engine::EngineStateSnapshot,
        target: Option<(u32, String, String, String, String, GameHookProfile)>,
    ) {
        if !self.enabled() { return; }
        let effective_record = snapshot.record_time && !snapshot.time_suppressed_finished;
        let (status, record, idle, rollback) = (snapshot.status.clone(), effective_record,
            snapshot.idle_seconds, snapshot.idle_rollback_seconds);
        let svc = self.clone();
        let Some(session) = self.session() else { return };
        session.post(move |_| {
            if !svc.enabled() { return; }
            svc.on_engine_status_change(status.as_deref(), record, idle, rollback);
            match target {
                Some((pid, key, title, exe, id, profile)) =>
                    svc.game_change_in_session(Some((key, title, exe, id, profile)), Some(pid)),
                None => svc.game_change_in_session(None, None),
            }
        });
    }

    pub fn on_engine_game_change(
        self: &Arc<Self>,
        active_game: Option<(String, String, String, String, GameHookProfile)>,
        primary_pid: Option<u32>,
    ) {
        // Fast path: check settings without spawning or touching disk when disabled.
        if !self.enabled() { return; }
        let svc = self.clone();
        let Some(session) = self.session() else { return };
        session.call(move |_| svc.game_change_in_session(active_game, primary_pid));
    }

    fn game_change_in_session(
        self: &Arc<Self>,
        active_game: Option<(String, String, String, String, GameHookProfile)>,
        primary_pid: Option<u32>,
    ) {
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
                // Game exited: cancel any pending delayed injection and detach cleanly if attached.
                let had_pending = {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let pending = st.inject_delay_gate.pending_pid().is_some();
                    st.inject_delay_gate.cancel();
                    if current_attached.is_some() || last_auto_key.is_some() || pending {
                        st.auto_attached_key = None;
                        st.last_auto_attempt_pid = None;
                    }
                    pending
                };
                if current_attached.is_some() {
                    self.detach_in_session();
                } else if had_pending {
                    self.push_log("info", "rust", "Cancelled pending delayed injection (game exited)");
                    self.notify_state();
                }
            }
            (Some((game_key, title, exe_lower, vndb_id, profile)), Some(pid)) => {
                if !auto_attach || !is_ready {
                    return;
                }
                if current_attached == Some(pid) && last_auto_key.as_deref() == Some(&game_key) {
                    return;
                }
                if last_attempt_pid == Some(pid) && last_auto_key.as_deref() == Some(&game_key) {
                    return;
                }
                if current_attached.is_some() {
                    // An old worker disconnect must not cancel the next game's timer.
                    self.detach_in_session();
                }
                let started = crate::winapi::process_create_time(pid);
                let (generation, delay_ms) = {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.auto_attached_key = Some(game_key.clone());
                    st.last_auto_attempt_pid = Some(pid);
                    let delay = profile.effective_host_settings(&st.settings).inject_delay_ms;
                    let gen = st.inject_delay_gate.begin(pid, game_key.clone());
                    (gen, delay)
                };
                if delay_ms > 0 {
                    self.notify_state();
                }
                let svc = Arc::clone(self);
                let task = std::thread::Builder::new()
                    .name("hp-texthook-auto".to_string())
                    .spawn(move || {
                        if delay_ms > 0 {
                            svc.push_log(
                                "info",
                                "rust",
                                format!("Waiting {delay_ms} ms before auto-attaching PID {pid}..."),
                            );
                            let deadline = Instant::now() + Duration::from_millis(delay_ms);
                            while Instant::now() < deadline {
                                let remaining = deadline.saturating_duration_since(Instant::now());
                                std::thread::sleep(remaining.min(Duration::from_millis(50)));
                                let still_valid = {
                                    let st = svc.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    st.settings.enabled
                                        && st.settings.auto_attach
                                        && st.inject_delay_gate.is_valid(generation, pid, &game_key)
                                };
                                if !still_valid {
                                    svc.push_log(
                                        "info",
                                        "rust",
                                        format!("Cancelled delayed injection for PID {pid}"),
                                    );
                                    return;
                                }
                            }
                        }
                        let Some(session) = svc.session() else { return };
                        session.post(move |_| {
                            let proceed = {
                                let mut st = svc.inner.lock().unwrap_or_else(|e| e.into_inner());
                                st.settings.enabled
                                    && st.settings.auto_attach
                                    && st.inject_delay_gate.finish(generation, pid, &game_key)
                            };
                            if !proceed {
                                return;
                            }
                            if delay_ms > 0 && (started.is_none() || !crate::winapi::pid_exists(pid)
                                || crate::winapi::process_create_time(pid) != started)
                            {
                                svc.push_log("warn", "rust", "Cancelled delayed attach: target exited or changed");
                                svc.notify_state();
                                return;
                            }
                            let _ = svc.attach_in_session(
                                pid,
                                game_key,
                                title,
                                exe_lower,
                                vndb_id,
                                Some(profile),
                                if delay_ms > 0 { started } else { None },
                            );
                        });
                    });
                if let Err(err) = task {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.inject_delay_gate.cancel();
                    st.error_code = "worker_start_failed".into();
                    st.last_error = err.to_string();
                    drop(st);
                    self.notify_state();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgi_full_duplex_burst_drains_while_commands_and_status_race() {
        use std::sync::atomic::AtomicUsize;
        let (done, deadline) = mpsc::channel();
        std::thread::spawn(move || {
            let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
            let svc = TextHookService::with_dirs(dir.path().join("hook"), dir.path().into(),
                TextHookSettings { enabled: true, auto_copy: false, max_buffer_size: 64,
                    dedup_repeated_chars: false, ..Default::default() });
            let key = ThreadKey { pid: 1, addr: 1, ctx: 0, ctx2: 0 };
            {
                let mut st = svc.inner.lock().unwrap();
                st.attached_pid = Some(1);
                st.target_game_key = "burst".into();
                st.selected_threads.insert(key);
            }
            svc.streaming.store(true, Ordering::Release);
            let states = Arc::new(AtomicUsize::new(0));
            let history = Arc::new(AtomicUsize::new(0));
            let (n, h) = (states.clone(), history.clone());
            svc.set_callbacks(Arc::new(move |_| { n.fetch_add(1, Ordering::Relaxed); }),
                Arc::new(move |events| { h.fetch_add(events.len(), Ordering::Relaxed); }),
                Arc::new(|_| {}), Arc::new(|_, _, _, _| {}));
            let (input, writer) = std::io::pipe().unwrap();
            let (reader, mut output) = std::io::pipe().unwrap();
            let (tx, commands) = mpsc::sync_channel(128);
            let (events, rx) = mpsc::channel();
            let send = std::thread::spawn(move || write_commands(writer, commands));
            let read = std::thread::spawn(move || drain_events(BufReader::new(reader), events));
            // The child refuses to read stdin until it has filled stdout many
            // times over. Meanwhile the service deliberately consumes no events.
            let child = std::thread::spawn(move || {
                for i in 0..2048 {
                    let text: String = (0..64).map(|j| char::from_u32(0x4e00 + (i*71+j)%16000).unwrap()).collect();
                    let event = HostEvent::TextOutput { pid: 1, addr: if i%8 == 0 { 1 } else { 2 },
                        ctx: 0, ctx2: 0, hook_code: "BGI".into(), hook_name: "Ethornell".into(), text };
                    writeln!(output, "{}", serde_json::to_string(&event).unwrap()).unwrap();
                }
                drop(output);
                BufReader::new(input).lines().map(|line| {
                    serde_json::from_str::<HostCommand>(&line.unwrap()).unwrap()
                }).count()
            });
            let hook = svc.clone();
            let status = std::thread::spawn(move || {
                for i in 0..500 {
                    hook.on_engine_status_change(Some(["Reading", "Paused", "Idle"][i%3]), true, 60, 0.0);
                }
            });
            let cmd = HostCommand::InsertHookCode { pid: 1, hook_code: "x".repeat(8192) };
            let sent = (0..512).filter(|_| enqueue_command(&tx, &cmd)).count();
            assert!(sent >= 128);
            drop(tx);
            read.join().unwrap();
            send.join().unwrap();
            assert_eq!(child.join().unwrap(), sent);
            for ev in rx { svc.handle_worker_event(ev); }
            status.join().unwrap();
            assert_eq!(states.load(Ordering::Relaxed), 0);
            svc.finish_stream();
            assert_eq!(states.load(Ordering::Relaxed), 1);
            assert_eq!(history.load(Ordering::Relaxed), 256);
            let page = svc.history_page(Some("burst"), None, Some(500)).unwrap();
            assert_eq!(page.entries.len(), 256);
            for (i, row) in page.entries.iter().enumerate() {
                assert_eq!(row.text.chars().count(), 64);
                assert_eq!(row.text.chars().next().unwrap() as usize, 0x4e00 + i*8*71%16000);
            }
            done.send(()).unwrap();
        });
        deadline.recv_timeout(Duration::from_secs(12)).expect("pipe or service deadlock");
    }

    #[test]
    fn engine_and_hook_callbacks_can_cross_without_lock_inversion() {
        use crate::engine::{Engine, EngineService, default_engine_templates};
        use serde_json::json;
        let (done, deadline) = mpsc::channel();
        std::thread::spawn(move || {
            let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
            let hook = TextHookService::with_dirs(dir.path().join("hook"), dir.path().into(),
                TextHookSettings { enabled: true, auto_attach: false, ..Default::default() });
            let mut eng = Engine::new(String::new(), default_engine_templates(), json!({}), json!({}), None, None, true);
            eng.games = vec![json!({"title":"First","exe":"a.exe"}), json!({"title":"Second","exe":"b.exe"})];
            let service = EngineService::new(eng);
            let owner = service.engine.clone();
            let weak = Arc::downgrade(&hook);
            hook.set_callbacks(Arc::new(move |_| {
                // Model a reentrant state listener, including a round trip to Engine.
                let _ = weak.upgrade().unwrap().snapshot();
                owner.call(|eng| eng.config["observed"] = json!(true));
            }), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _, _| {}));
            let other = hook.clone();
            let writer = std::thread::spawn(move || {
                for _ in 0..300 {
                    other.toggle_copy_paused();
                    let _ = other.snapshot();
                }
            });
            for i in 0..300 {
                let snap = service.engine.call(move |eng| {
                    eng.status = Some(["Reading", "Paused", "Idle"][i%3].into());
                    eng.active_game_key = Some(crate::engine::game_key(&eng.games[i%2]));
                    eng.state_snapshot()
                });
                hook.dispatch_engine(&snap, Some((10+i as u32%2, format!("game{}", i%2),
                    String::new(), String::new(), String::new(), GameHookProfile::default())));
            }
            hook.session().unwrap().call(|_| ());
            writer.join().unwrap();
            assert!(service.engine.call(|eng| eng.config["observed"] == true));
            hook.shutdown();
            assert!(hook.session.lock().unwrap().is_none());
            assert!(hook.worker.lock().unwrap().is_none());
            done.send(()).unwrap();
        });
        deadline.recv_timeout(Duration::from_secs(8)).expect("engine/hook deadlock");
    }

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
            st.selected_threads.insert(key);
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
    fn willplus_narration_survives_ten_minutes_of_short_dialogue() {
        use filters::{default_text_filters, set_filter_enabled, FilterKind::*};
        let cases = [
            ("「うん、そうだね」", "こうして、俺たちの初めての天体観測会は、様々な波乱を乗り越えつつなんとか無事終わった。"),
            ("「ああ、全っ然平気」", "駆け寄ってきたひかりに、奥歯をガチガチ鳴らしながら、澄まして答える。"),
        ];
        // The report names five rules. Exercise them with and without control cleanup.
        for controls in [false, true] {
            let mut rules = default_text_filters();
            for kind in [DedupCharRepeat, DedupLineRepeat, DedupSentenceRepeat, FilterLineBreaks, RemoveSpaces] {
                set_filter_enabled(&mut rules, kind, true);
            }
            set_filter_enabled(&mut rules, FilterControlChars, controls);
            let settings = TextHookSettings {
                enabled: true, auto_copy: true, codepage: 932, flush_delay_ms: 300,
                max_buffer_size: 3000, max_cache_len: 1000, max_output_len: 300,
                inject_delay_ms: 0, win32_generic_hooks: true, text_filters: rules,
                ..Default::default()
            };
            for (_, line) in cases {
                assert_eq!(clean_text_line(line, &settings.pipeline_config()), line);
            }
            let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
            let svc = TextHookService::with_dirs(dir.path().join("hook"), dir.path().into(), settings);
            let key = ThreadKey { pid: 1, addr: 0x54e73, ctx: 0, ctx2: 0 };
            {
                let mut st = svc.inner.lock().unwrap();
                st.target_game_key = "willplus".into();
                st.selected_threads.insert(key);
            }
            let mut seconds = 0;
            let mut feed = |line: &str| {
                // Advance the service clock without sleeping or touching the OS clipboard.
                svc.inner.lock().unwrap().epoch = Instant::now() - Duration::from_secs(seconds);
                for (addr, name, code) in [
                    (key.addr, "EmbedWillplusW2", "EXHWXN0@54E73:AdvHD.exe"),
                    (2, "GetGlyphOutlineW", "HW@2"),
                ] {
                    svc.handle_worker_event(HostEvent::TextOutput {
                        pid: 1, addr, ctx: 0, ctx2: 0, hook_name: name.into(),
                        hook_code: code.into(), text: line.into(),
                    });
                }
                seconds += 5;
                svc.inner.lock().unwrap().epoch = Instant::now() - Duration::from_secs(seconds);
                let mut copy = None;
                svc.flush_due_chunks(|text| { copy = Some(text.to_owned()); Ok(()) });
                copy
            };
            for line in ["「っ……」", "「？」", "「さあね」", "「ひかり！」", "「俺？」", "「いや、別に」", "「大成功かな」"] {
                assert_eq!(feed(line).as_deref(), Some(line));
            }
            for subject in ["星", "月", "空", "雲", "山", "海", "光", "学校", "駅", "公園", "屋上", "教室"] {
                for end in ["が見える", "はどこ", "だよ", "だね", "かな", "が好き", "を見て", "は遠い", "だって", "なの"] {
                    let line = format!("「{subject}{end}」");
                    assert_eq!(feed(&line).as_deref(), Some(line.as_str()));
                }
            }
            let mut results = Vec::new();
            for (previous, line) in cases {
                assert_eq!(feed(previous).as_deref(), Some(previous));
                let before = svc.snapshot();
                let copied = feed(line);
                let snap = svc.snapshot();
                let preview = |addr| &snap.threads.iter().find(|t| t.addr == addr).unwrap().last_text;
                assert_eq!(preview(2), line);
                let page = svc.history_page(Some("willplus"), None, Some(2)).unwrap();
                let count = stats::count_jiten_chars(line);
                results.push((
                    preview(key.addr) == line,
                    page.entries.last().unwrap().text == line && page.entries[0].text == previous,
                    copied.as_deref() == Some(line),
                    snap.analytics.total_chars_read == before.analytics.total_chars_read + count,
                    snap.analytics.unique_chars_read == before.analytics.unique_chars_read + count,
                ));
            }
            assert_eq!(results, [(true, true, true, true, true); 2], "{:?}", svc.logs());
        }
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
            st.selected_threads.insert(key);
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
        let logs = svc.logs();
        assert_eq!(logs.len(), 2);
        assert!(logs.iter().all(|log| log.level == "debug"
            && log.message.contains(&key.id_string())
            && log.message.contains("2 distinct recent lines, 100% coverage")));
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

    #[test]
    fn multi_thread_same_hookcode_buffers_independently_without_interleaving() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                auto_copy: true,
                auto_copy_lines: 5,
                flush_delay_ms: 200,
                ..Default::default()
            },
        );
        let hc = "EDNHS8@1CC90:DC2TYC.exe";
        let hn = "Circus1_2";
        let t1 = ThreadKey { pid: 42, addr: 0x1CC90, ctx: 0x0045_1111, ctx2: 0x0001 };
        let t2 = ThreadKey { pid: 42, addr: 0x1CC90, ctx: 0x0045_2222, ctx2: 0x0002 };

        for key in [t1, t2] {
            svc.handle_worker_event(HostEvent::ThreadCreated {
                pid: key.pid,
                addr: key.addr,
                ctx: key.ctx,
                ctx2: key.ctx2,
                hook_code: hc.into(),
                hook_name: hn.into(),
            });
        }
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "dc2".into();
        }
        let snap = svc.select_all_with_hookcode(hc, Some(hn), true).unwrap();
        assert_eq!(snap.selected_thread_ids.len(), 2);
        assert_eq!(snap.selected_handles, vec![1, 2]);
        assert!(snap.threads.iter().all(|t| t.is_embed));
        assert!(snap.saved_selected_threads.iter().any(|m| m.match_any_ctx && m.hookcode == hc));

        // Interleaved incremental chunks from BOTH threads simultaneously!
        {
            let mut st = svc.inner.lock().unwrap();
            st.coalescer.push_chunk(t1, "「おはよう、", 100);
            st.coalescer.push_chunk(t2, "「うん、", 120);
            st.coalescer.push_chunk(t1, "義之くん！」", 140);
            st.coalescer.push_chunk(t2, "おはよう朝倉！」", 160);
            st.epoch = Instant::now() - Duration::from_secs(2);
        }
        let mut copied = Vec::new();
        svc.flush_due_chunks(|text| {
            copied.push(text.to_string());
            Ok(())
        });

        let history = svc.history_page(Some("dc2"), None, None).unwrap();
        let lines: Vec<&str> = history.entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(lines, vec!["「おはよう、義之くん！」", "「うん、おはよう朝倉！」"]);
        assert_eq!(
            copied.last().map(String::as_str),
            Some("「おはよう、義之くん！」\n「うん、おはよう朝倉！」")
        );

        // Consecutive duplicate across two different threads is suppressed cleanly after cleanup.
        {
            let mut st = svc.inner.lock().unwrap();
            st.coalescer.push_chunk(t1, "「うん、おはよう朝倉！」", 500);
            st.epoch = Instant::now() - Duration::from_secs(4);
        }
        svc.flush_due_chunks(|_| Ok(()));
        assert_eq!(svc.history_page(Some("dc2"), None, None).unwrap().entries.len(), 2);

        // Newly spawned 3rd context on the same hookcode is auto-selected via saved `match_any_ctx`.
        let t3 = ThreadKey { pid: 42, addr: 0x1CC90, ctx: 0x0045_3333, ctx2: 0x0003 };
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: t3.pid,
            addr: t3.addr,
            ctx: t3.ctx,
            ctx2: t3.ctx2,
            hook_code: hc.into(),
            hook_name: hn.into(),
        });
        assert_eq!(svc.snapshot().selected_thread_ids.len(), 3);
    }

    #[test]
    fn auto_select_new_matching_context_setting_and_aslr_matching() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                auto_select_matching_contexts: false,
                ..Default::default()
            },
        );
        let hc = "EDNHS8@1CC90:DC2TYC.exe";
        let hn = "Circus1_2";
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "dc2".into();
            st.saved_profile.selected_threads.push(SavedThreadMatcher {
                hookname: hn.into(),
                hookcode: hc.into(),
                ctx: 0x1111_00AB,
                ctx2: 0x2222_00CD,
                match_any_ctx: false,
            });
        }

        // ASLR-shifted upper bits with matching low 16 bits auto-selects even when setting is off.
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: 99,
            addr: 0x7FF0_1CC90,
            ctx: 0x9999_00AB,
            ctx2: 0x8888_00CD,
            hook_code: hc.into(),
            hook_name: hn.into(),
        });
        assert_eq!(svc.snapshot().selected_thread_ids.len(), 1);

        // Different low 16 bits does NOT auto-select while `auto_select_matching_contexts` is false.
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: 99,
            addr: 0x7FF0_1CC90,
            ctx: 0x9999_00FF,
            ctx2: 0x8888_00EE,
            hook_code: hc.into(),
            hook_name: hn.into(),
        });
        assert_eq!(svc.snapshot().selected_thread_ids.len(), 1);

        // Enabling `auto_select_matching_contexts` immediately captures existing & future contexts!
        let snap = svc.update_settings(TextHookSettings {
            auto_select_matching_contexts: true,
            ..svc.snapshot().settings
        });
        assert_eq!(snap.selected_thread_ids.len(), 2);

        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: 99,
            addr: 0x7FF0_1CC90,
            ctx: 0x9999_7777,
            ctx2: 0x0,
            hook_code: hc.into(),
            hook_name: hn.into(),
        });
        assert_eq!(svc.snapshot().selected_thread_ids.len(), 3);
    }

    #[test]
    fn max_buffer_size_force_flushes_and_max_cache_len_truncates_utf8_safely() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                flush_delay_ms: 10_000, // huge delay so ONLY max_buffer_size force-flush fires!
                max_buffer_size: 64,
                max_cache_len: 100,
                max_output_len: 0, // unlimited
                dedup_repeated_chars: false,
                ..Default::default()
            },
        );
        let key = ThreadKey { pid: 7, addr: 0x100, ctx: 1, ctx2: 0 };
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: key.pid,
            addr: key.addr,
            ctx: key.ctx,
            ctx2: key.ctx2,
            hook_code: "HSN@100".into(),
            hook_name: "Hook".into(),
        });
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "utf8_game".into();
            st.selected_threads.insert(key);
        }

        // Send 30-char multibyte Japanese chunks: 3rd chunk crosses 64 chars -> immediate force-flush!
        let cjk_chunk = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほ"; // 30 chars (90 bytes)
        for _ in 0..2 {
            svc.handle_worker_event(HostEvent::TextOutput {
                pid: key.pid,
                addr: key.addr,
                ctx: key.ctx,
                ctx2: key.ctx2,
                hook_code: "HSN@100".into(),
                hook_name: "Hook".into(),
                text: cjk_chunk.into(),
            });
        }
        assert_eq!(svc.history_page(Some("utf8_game"), None, None).unwrap().entries.len(), 0);

        // 3rd chunk (90 chars >= 64) force-flushes immediately despite 10_000ms debounce!
        svc.handle_worker_event(HostEvent::TextOutput {
            pid: key.pid,
            addr: key.addr,
            ctx: key.ctx,
            ctx2: key.ctx2,
            hook_code: "HSN@100".into(),
            hook_name: "Hook".into(),
            text: cjk_chunk.into(),
        });
        let hist = svc.history_page(Some("utf8_game"), None, None).unwrap();
        assert_eq!(hist.entries.len(), 1);
        assert_eq!(hist.entries[0].text.chars().count(), 90);

        // Now send a 150-char CJK+emoji string; preview must safely keep newest 100 chars.
        let long_cjk = format!("{}🌸終わり", "漢字テスト".repeat(29)); // 145 + 4 = 149 chars
        svc.handle_worker_event(HostEvent::TextOutput {
            pid: key.pid,
            addr: key.addr,
            ctx: key.ctx,
            ctx2: key.ctx2,
            hook_code: "HSN@100".into(),
            hook_name: "Hook".into(),
            text: long_cjk.clone(),
        });
        let snap = svc.snapshot();
        assert_eq!(snap.threads[0].last_text.chars().count(), 100);
        assert!(snap.threads[0].last_text.ends_with("🌸終わり"));
    }

    #[test]
    fn max_output_len_drops_skip_dumps_but_preserves_3x_deduped_line_and_supports_unlimited() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                flush_delay_ms: 0,
                max_buffer_size: 3000,
                max_output_len: 500,
                dedup_repeated_chars: true,
                ..Default::default()
            },
        );
        let key = ThreadKey { pid: 8, addr: 0x200, ctx: 2, ctx2: 0 };
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: key.pid,
            addr: key.addr,
            ctx: key.ctx,
            ctx2: key.ctx2,
            hook_code: "HSN@200".into(),
            hook_name: "Hook".into(),
        });
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "outlen_game".into();
            st.selected_threads.insert(key);
        }

        // 1. A 3x-duplicated ~400-char line (~1200 raw chars -> ~400 clean chars <= 500) MUST be preserved!
        let base_400: String = (0..25)
            .map(|i| format!("第{i:02}話の台詞を確認しています。"))
            .collect();
        assert!(base_400.chars().count() >= 350 && base_400.chars().count() <= 450);
        let tripled: String = base_400
            .chars()
            .flat_map(|c| std::iter::repeat_n(c, 3))
            .collect();
        assert!(tripled.chars().count() > 1000);
        svc.process_flushed_items(vec![(key, tripled)], |_| Ok(()));
        let hist = svc.history_page(Some("outlen_game"), None, None).unwrap();
        assert_eq!(hist.entries.len(), 1);
        assert_eq!(hist.entries[0].text, base_400);

        // 2. A genuine non-periodic 600+ char Skip/backlog dump (> 500 clean chars) MUST be dropped!
        let skip_dump: String = (0..45)
            .map(|i| format!("ログ行{i:02}：春風が吹き抜ける坂道。"))
            .collect();
        let dump_len = skip_dump.chars().count();
        assert!(dump_len > 600);
        svc.process_flushed_items(vec![(key, skip_dump.clone())], |_| Ok(()));
        assert_eq!(svc.history_page(Some("outlen_game"), None, None).unwrap().entries.len(), 1);

        // 3. Setting `max_output_len = 0` (unlimited) allows the 600+ char line through!
        let _ = svc.update_settings(TextHookSettings {
            max_output_len: 0,
            ..svc.snapshot().settings
        });
        svc.process_flushed_items(vec![(key, skip_dump.clone())], |_| Ok(()));
        let hist2 = svc.history_page(Some("outlen_game"), None, None).unwrap();
        assert_eq!(hist2.entries.len(), 2);
        assert_eq!(hist2.entries[1].text.chars().count(), dump_len);
    }

    #[test]
    fn inject_delay_gate_cancels_on_exit_pid_change_and_detach() {
        let mut gate = InjectDelayGate::new();
        let g1 = gate.begin(1001, "game_a".into());
        assert!(gate.is_valid(g1, 1001, "game_a"));
        assert_eq!(gate.pending_pid(), Some(1001));

        // PID change invalidates previous pending delay immediately.
        let g2 = gate.begin(1002, "game_a".into());
        assert!(!gate.is_valid(g1, 1001, "game_a"));
        assert!(!gate.finish(g1, 1001, "game_a"));
        assert!(gate.is_valid(g2, 1002, "game_a"));

        // Explicit cancel (game exit or manual detach) invalidates active delay.
        gate.cancel();
        assert!(!gate.is_valid(g2, 1002, "game_a"));
        assert!(!gate.finish(g2, 1002, "game_a"));
        assert_eq!(gate.pending_pid(), None);

        // Normal completion consumes the gate once.
        let g3 = gate.begin(2002, "game_b".into());
        assert!(gate.finish(g3, 2002, "game_b"));
        assert!(!gate.finish(g3, 2002, "game_b"));
    }

    #[test]
    fn delayed_attach_is_visible_and_detach_invalidates_the_pending_task() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(dir.path().into(), dir.path().into(),
            TextHookSettings { enabled: true, inject_delay_ms: 5000, ..Default::default() });
        svc.inner.lock().unwrap().install_status = RuntimeInstallStatus::Installed {
            version: "fixture".into(), installed_at: String::new(), hook_dir: String::new(),
        };
        // No runtime files or live target. Exercise the service, not just the gate.
        let game = ("a".into(), String::new(), String::new(), String::new(), GameHookProfile::default());
        svc.on_engine_game_change(Some(game.clone()), Some(1001));
        assert_eq!(svc.snapshot().state, "attaching");
        svc.on_engine_game_change(Some(game), Some(1002));
        assert_eq!(svc.inner.lock().unwrap().inject_delay_gate.pending_pid(), Some(1002));
        svc.detach();
        assert_eq!(svc.snapshot().state, "idle");
        assert_eq!(svc.inner.lock().unwrap().inject_delay_gate.pending_pid(), None);
        assert!(svc.worker.lock().unwrap().is_none());
    }

    #[test]
    fn shared_prefix_across_threads_and_final_pending_chunk_survive() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(dir.path().into(), dir.path().into(), Default::default());
        let a = ThreadKey { pid: 1, addr: 2, ctx: 3, ctx2: 0 };
        let b = ThreadKey { ctx: 4, ..a };
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "fixture".into();
            for key in [a, b] {
                st.register_thread(key, "hook".into(), "code".into());
                st.selected_threads.insert(key);
            }
            st.saved_profile.add_selected_thread(SavedThreadMatcher {
                hookname: "hook".into(), hookcode: "code".into(), ctx: 5, ctx2: 0, match_any_ctx: false,
            });
            st.sync_saved_threads_from_selection();
            assert!(st.saved_profile.matches_thread("hook", "code", 5, 0, false));
        }
        svc.process_flushed_items(vec![(a, "alpha".into()), (b, "alpha beta".into())], |_| Ok(()));
        svc.inner.lock().unwrap().coalescer.push_chunk(b, "alpha beta gamma", 0);
        svc.handle_worker_event(HostEvent::ThreadDestroyed { pid: 1, addr: 2, ctx: 4, ctx2: 0 });
        let page = svc.history_page(Some("fixture"), None, None).unwrap();
        assert_eq!(page.entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
            ["alpha", "alpha beta gamma"]);
    }

    #[test]
    fn per_game_host_settings_override_and_reset_to_global_defaults() {
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                codepage: 932,
                flush_delay_ms: 200,
                max_buffer_size: 3000,
                max_cache_len: 1000,
                max_output_len: 1000,
                inject_delay_ms: 0,
                win32_generic_hooks: false,
                ..Default::default()
            },
        );
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "dc2".into();
        }
        assert!(!svc.snapshot().use_custom_hook_settings);
        assert_eq!(svc.snapshot().effective_host_settings.codepage, 932);

        // Enable custom per-game settings with all 7 overrides.
        let custom = HookHostSettings {
            codepage: 936,
            flush_delay_ms: 350,
            max_buffer_size: 4096,
            max_cache_len: 2048,
            max_output_len: 800,
            inject_delay_ms: 1500,
            win32_generic_hooks: true,
        };
        let snap = svc.update_game_hook_settings(true, Some(custom), None).unwrap();
        assert!(snap.use_custom_hook_settings);
        assert_eq!(snap.effective_host_settings, custom);
        assert_eq!(snap.active_codepage, 936);
        // Global defaults remain untouched!
        assert_eq!(snap.settings.codepage, 932);
        assert!(!snap.settings.win32_generic_hooks);

        let off = svc.update_game_hook_settings(false, None, None).unwrap();
        assert_eq!(off.effective_host_settings, off.settings.host_settings());
        let restored = svc.update_game_hook_settings(true, None, None).unwrap();
        assert_eq!(restored.effective_host_settings, custom);

        // Reset to Global Defaults restores global values immediately.
        let reset = svc.reset_game_hook_settings().unwrap();
        assert!(!reset.use_custom_hook_settings);
        assert_eq!(reset.effective_host_settings, reset.settings.host_settings());
        assert_eq!(reset.active_codepage, 932);
    }

    #[test]
    fn ordered_filter_chain_drives_preview_history_clipboard_stats_and_per_game_override() {
        use crate::texthook::filters::{default_text_filters, set_filter_enabled, FilterKind};

        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let mut custom_filters = default_text_filters();
        set_filter_enabled(&mut custom_filters, FilterKind::DedupLineRepeat, true);
        set_filter_enabled(&mut custom_filters, FilterKind::StripRubyBraces, true);
        set_filter_enabled(&mut custom_filters, FilterKind::FilterNonShiftJis, true);

        let svc = TextHookService::with_dirs(
            dir.path().join("hook"),
            dir.path().to_owned(),
            TextHookSettings {
                enabled: true,
                auto_copy: true,
                max_output_len: 120,
                text_filters: custom_filters.clone(),
                ..Default::default()
            },
        );
        let key = ThreadKey { pid: 10, addr: 0x500, ctx: 1, ctx2: 0 };
        svc.handle_worker_event(HostEvent::ThreadCreated {
            pid: key.pid,
            addr: key.addr,
            ctx: key.ctx,
            ctx2: key.ctx2,
            hook_code: "HSN@500".into(),
            hook_name: "Hook".into(),
        });
        {
            let mut st = svc.inner.lock().unwrap();
            st.target_game_key = "step2_game".into();
            st.selected_threads.insert(key);
        }

        // 3x repeated ~60-char line (~180 raw > max_output_len 120) with ruby & non-SJIS noise:
        // Must collapse & clean FIRST (<= 120), then pass `max_output_len` and drive preview,
        // history, clipboard, and reading stats identically!
        let unit = "「{恵麻/えま}さんԟ、まだ{起き:おき}てる？今日は本当にありがとうね！」";
        let raw_3x = unit.repeat(3);
        let mut copied = Vec::new();
        svc.process_flushed_items(vec![(key, raw_3x)], |t| {
            copied.push(t.to_string());
            Ok(())
        });

        let expected = "「恵麻さん、まだ起きてる？今日は本当にありがとうね！」";
        let snap = svc.snapshot();
        assert_eq!(copied, vec![expected]);
        assert_eq!(snap.threads[0].last_text, expected);
        assert_eq!(snap.analytics.total_chars_read, stats::count_jiten_chars(expected));
        let hist = svc.history_page(Some("step2_game"), None, None).unwrap();
        assert_eq!(hist.entries.len(), 1);
        assert_eq!(hist.entries[0].text, expected);

        // Per-game custom filter chain override (turn OFF StripRubyBraces for this game only)
        let mut per_game_filters = custom_filters;
        set_filter_enabled(&mut per_game_filters, FilterKind::StripRubyBraces, false);
        let game_snap = svc
            .update_game_hook_settings(true, None, Some(per_game_filters))
            .unwrap();
        assert!(game_snap.use_custom_hook_settings);
        assert_eq!(
            game_snap.threads[0].last_text,
            "「{恵麻/えま}さん、まだ{起き:おき}てる？今日は本当にありがとうね！」"
        );
        // Resetting restores global StripRubyBraces immediately!
        let reset = svc.reset_game_hook_settings().unwrap();
        assert!(!reset.use_custom_hook_settings);
        assert_eq!(reset.threads[0].last_text, expected);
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
