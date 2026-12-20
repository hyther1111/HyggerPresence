//! Hygger Presence - Game process detector and focus resolver.
//!
//! 1:1 port of `hp2/detector.py` preserving the 5-tier PC matching priority
//! (100 > 90 > 70 > 60 > 10), path resolution cache, blocked emulator exe guard,
//! exclusive folder rule, and focus resolution (including ancestor PIDs & emulator pause).

use crate::core::{debug_log, IDLE_THRESHOLD, PROCESS_SNAPSHOT_MAX_AGE};
use crate::desktop::shortcut;
use crate::emulators::{
    emulator_key_from_exe, entry_emulator_key, inspect_eden_pid, inspect_ryujinx_pid,
    is_emulator_entry, is_known_emulator_exe, match_vita3k_game, normalize_ryujinx_title_id,
    normalize_vita3k_title_id, parse_vita3k_window_title, EmulatorMatchInfo,
};
use crate::winapi::{self, ProcEntry};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

// ====================== PATH HELPERS & RESOLVE CACHE ======================

struct ResolveEntry {
    value: PathBuf,
    is_real: bool,
    stamp: f64,
}

static RESOLVE_CACHE: LazyLock<Mutex<HashMap<String, ResolveEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Normalize a path string for Windows case-insensitive comparison.
pub fn norm_path_key(path: &Path) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    path.to_string_lossy()
        .replace('/', &sep.to_string())
        .replace('\\', &sep.to_string())
        .to_lowercase()
        .trim_end_matches(sep)
        .to_string()
}

pub fn paths_equal(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        norm_path_key(a) == norm_path_key(b)
    } else {
        a == b
    }
}

pub fn path_basename_lower(path_str: &str) -> String {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_lowercase()
}

pub fn resolve_cached(path_str: &str) -> Option<PathBuf> {
    let key = path_str.trim();
    if key.is_empty() {
        return None;
    }
    let now = winapi::monotonic_secs();
    {
        let cache = RESOLVE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(key) {
            if hit.is_real || (now - hit.stamp) < 30.0 {
                return Some(hit.value.clone());
            }
        }
    }

    let raw_path = PathBuf::from(key);
    let value = match fs::canonicalize(&raw_path) {
        Ok(canon) => strip_verbatim_prefix(&canon),
        Err(_) => raw_path,
    };
    let is_real = value.exists();

    let mut cache = RESOLVE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 4096 {
        cache.clear();
    }
    cache.insert(
        key.to_string(),
        ResolveEntry {
            value: value.clone(),
            is_real,
            stamp: now,
        },
    );
    Some(value)
}

pub fn clear_resolve_cache() {
    RESOLVE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

// ====================== SYSTEM ENVIRONMENT ABSTRACTION ======================

/// OS interaction boundary for `Detector` so unit tests can mock processes, windows,
/// emulators, folders, and foreground focus deterministically without touching the OS.
pub trait SystemEnv: Send + Sync {
    fn snapshot_processes(&self) -> Arc<Vec<ProcEntry>>;
    fn process_exe(&self, pid: u32) -> Option<PathBuf>;
    fn cached_proc_name(&self, pid: u32) -> String;
    fn get_foreground_pid(&self) -> Option<u32>;
    fn foreground_window_title(&self) -> String;
    fn visible_window_titles_for_pid(&self, pid: u32) -> Vec<String>;
    fn get_ancestor_pids(&self, pid: u32) -> Vec<u32>;
    fn folder_exe_names(&self, folder: &Path) -> Arc<HashSet<String>>;
    fn inspect_ryujinx(&self, pid: u32, exe_hint: &str) -> Option<EmulatorMatchInfo>;
    fn inspect_eden(&self, pid: u32, exe_hint: &str) -> Option<EmulatorMatchInfo>;
    fn effective_idle_seconds(&self) -> f64;
    fn pid_exists(&self, pid: u32) -> bool;
    fn resolve_path(&self, raw: &str) -> Option<PathBuf>;
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
}

/// Live Windows OS implementation backed by `crate::winapi` and `crate::emulators`.
#[derive(Debug, Default, Clone)]
pub struct LiveSystemEnv;

impl SystemEnv for LiveSystemEnv {
    fn snapshot_processes(&self) -> Arc<Vec<ProcEntry>> {
        winapi::snapshot_processes(PROCESS_SNAPSHOT_MAX_AGE)
    }

    fn process_exe(&self, pid: u32) -> Option<PathBuf> {
        let raw = winapi::process_exe(pid)?;
        let raw_s = raw.to_string_lossy();
        resolve_cached(&raw_s)
    }

    fn cached_proc_name(&self, pid: u32) -> String {
        winapi::cached_proc_name(pid)
    }

    fn get_foreground_pid(&self) -> Option<u32> {
        winapi::get_foreground_pid_default()
    }

    fn foreground_window_title(&self) -> String {
        match winapi::foreground_window() {
            Some(hwnd) => winapi::window_title(hwnd),
            None => String::new(),
        }
    }

    fn visible_window_titles_for_pid(&self, pid: u32) -> Vec<String> {
        winapi::visible_window_titles_for_pid(pid, 0.4)
    }

    fn get_ancestor_pids(&self, pid: u32) -> Vec<u32> {
        winapi::get_ancestor_pids(pid, 12)
    }

    fn folder_exe_names(&self, folder: &Path) -> Arc<HashSet<String>> {
        winapi::folder_exe_names_default(folder)
    }

    fn inspect_ryujinx(&self, pid: u32, exe_hint: &str) -> Option<EmulatorMatchInfo> {
        inspect_ryujinx_pid(pid, exe_hint, None)
    }

    fn inspect_eden(&self, pid: u32, exe_hint: &str) -> Option<EmulatorMatchInfo> {
        inspect_eden_pid(pid, exe_hint, None)
    }

    fn effective_idle_seconds(&self) -> f64 {
        winapi::effective_idle_seconds()
    }

    fn pid_exists(&self, pid: u32) -> bool {
        winapi::pid_exists(pid)
    }

    fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
        resolve_cached(raw)
    }
}

// ====================== FOCUS RESULT ======================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusState {
    Focused,
    Paused,
    Unknown,
}

// ====================== DETECTOR ======================

type EmuLogSig = (String, String, i32, Vec<u32>);

pub struct Detector {
    pub env: Arc<dyn SystemEnv>,
    pub last_fg: Option<u32>,
    last_emu_log_sig: Option<EmuLogSig>,
    lib_names_sig: Vec<String>,
    lib_names_cache: HashSet<String>,
}

// Only shortcuts and scripts use this matcher. Never infer a match from a
// shared basename: wrappers frequently launch a different game process.
struct IndirectGame {
    exe: Option<String>,
    prefix: Option<String>,
    blocked: bool,
    aliases: HashSet<String>,
    link: bool,
}

impl IndirectGame {
    fn new(path: &Path, aliases: HashSet<String>) -> Self {
        let target = shortcut::resolve(path);
        let exe = target.exe.as_deref().map(norm_path_key);
        let prefix = target
            .folder
            .as_deref()
            .map(norm_path_key)
            .filter(|s| !s.is_empty())
            .map(|s| format!("{s}{}", std::path::MAIN_SEPARATOR));
        Self {
            blocked: exe.as_deref().is_some_and(is_known_emulator_exe),
            exe,
            prefix,
            aliases,
            link: shortcut::is_link(path),
        }
    }

    fn score(&self, name: &str, path: Option<&Path>) -> i32 {
        if self.blocked || is_known_emulator_exe(name) {
            return 0;
        }
        let alias = self.aliases.contains(name);
        if shortcut::is_helper(name) && !(self.link && alias) {
            return 0;
        }
        if let Some(path) = path.map(norm_path_key) {
            if self.exe.as_ref() == Some(&path) {
                return 100;
            }
            if !alias
                && name.ends_with(".exe")
                && self
                    .prefix
                    .as_ref()
                    .is_some_and(|base| path.starts_with(base))
            {
                return 60;
            }
        }
        if alias {
            70
        } else {
            0
        }
    }

    fn matches(
        &self,
        env: &dyn SystemEnv,
        procs: &[ProcEntry],
        paths: &mut HashMap<u32, Option<PathBuf>>,
    ) -> (i32, HashSet<u32>) {
        let mut best = 0;
        let mut pids = HashSet::new();
        if self.blocked {
            return (best, pids);
        }
        for entry in procs {
            let name = &entry.name_lower;
            if shortcut::is_helper(name) && !(self.link && self.aliases.contains(name)) {
                continue;
            }
            let path = paths
                .entry(entry.pid)
                .or_insert_with(|| env.process_exe(entry.pid));
            let score = self.score(name, path.as_deref());
            if score > 0 {
                best = best.max(score);
                pids.insert(entry.pid);
            }
        }
        (best, pids)
    }
}

impl Default for Detector {
    fn default() -> Self {
        Self::new(Arc::new(LiveSystemEnv))
    }
}

impl Detector {
    pub fn new(env: Arc<dyn SystemEnv>) -> Self {
        Self {
            env,
            last_fg: None,
            last_emu_log_sig: None,
            lib_names_sig: Vec::new(),
            lib_names_cache: HashSet::new(),
        }
    }

    pub fn resolved(&self, path_str: &str) -> Option<PathBuf> {
        self.env.resolve_path(path_str)
    }

    pub fn proc_exe(&self, pid: u32) -> Option<PathBuf> {
        self.env.process_exe(pid)
    }

    /// True when a plain (non-emulator) entry points at a known emulator `.exe`.
    pub fn is_blocked_emulator_exe(game: &Value) -> bool {
        if !game.is_object() || is_emulator_entry(game) {
            return false;
        }
        let exe = game.get("exe").and_then(Value::as_str).unwrap_or("");
        is_known_emulator_exe(exe)
    }

    fn game_exe(game: &Value) -> &str {
        game.get("exe")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
    }

    fn game_extra_names(game: &Value) -> HashSet<String> {
        let mut out = HashSet::new();
        if let Some(arr) = game.get("process_names").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let cleaned = s.trim().to_lowercase();
                    if !cleaned.is_empty() {
                        out.insert(cleaned);
                    }
                }
            }
        }
        out
    }

    pub fn emulator_score_for_pid(
        &self,
        game: &Value,
        pid: u32,
        mut titles_cache: Option<&mut HashMap<u32, Vec<String>>>,
        mut emu_info_cache: Option<&mut HashMap<u32, Option<EmulatorMatchInfo>>>,
    ) -> (i32, Option<EmulatorMatchInfo>) {
        let emu = entry_emulator_key(game);
        if emu == "vita3k" {
            let titles: Vec<String> = if let Some(ref mut tc) = titles_cache {
                tc.entry(pid)
                    .or_insert_with(|| self.env.visible_window_titles_for_pid(pid))
                    .clone()
            } else {
                self.env.visible_window_titles_for_pid(pid)
            };
            return match_vita3k_game(game, &titles);
        }
        if emu == "ryujinx" {
            let info = if let Some(ref mut ec) = emu_info_cache {
                ec.entry(pid)
                    .or_insert_with(|| self.env.inspect_ryujinx(pid, Self::game_exe(game)))
                    .clone()
            } else {
                self.env.inspect_ryujinx(pid, Self::game_exe(game))
            };
            let wanted_id = normalize_ryujinx_title_id(
                game.get("emulator_title_id")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            if let Some(i) = info {
                if !wanted_id.is_empty() && i.title_id == wanted_id {
                    return (100, Some(i));
                }
            }
            return (0, None);
        }
        if emu == "eden" {
            let info = if let Some(ref mut ec) = emu_info_cache {
                ec.entry(pid)
                    .or_insert_with(|| self.env.inspect_eden(pid, Self::game_exe(game)))
                    .clone()
            } else {
                self.env.inspect_eden(pid, Self::game_exe(game))
            };
            let wanted_id = normalize_ryujinx_title_id(
                game.get("emulator_title_id")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            if let Some(i) = info {
                if !wanted_id.is_empty() && i.title_id == wanted_id {
                    return (100, Some(i));
                }
            }
            return (0, None);
        }
        (0, None)
    }

    fn log_emulator_match(
        &mut self,
        game: &Value,
        score: i32,
        pids: &HashSet<u32>,
        parsed: Option<&EmulatorMatchInfo>,
    ) {
        let tid = parsed
            .map(|p| p.title_id.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                game.get("emulator_title_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            });
        let mut sorted_pids: Vec<u32> = pids.iter().copied().collect();
        sorted_pids.sort_unstable();
        let sig = (
            game.get("vndb_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tid.clone(),
            score,
            sorted_pids.clone(),
        );
        if self.last_emu_log_sig.as_ref() == Some(&sig) {
            return;
        }
        self.last_emu_log_sig = Some(sig);
        let title = game
            .get("original")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| game.get("title").and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        let emu = entry_emulator_key(game);
        debug_log(&format!(
            "emulator match [{emu}]: {title} title_id={tid} score={score} pids={sorted_pids:?}"
        ));
    }

    /// Resolve a running emulator pid to the index of the matching emulator library entry.
    pub fn emulator_game_for_pid(
        &self,
        games: &[Value],
        pid: u32,
        pname: Option<&str>,
    ) -> Option<usize> {
        if pid == 0 {
            return None;
        }
        let mut low_name = pname.unwrap_or("").trim().to_lowercase();
        if low_name.is_empty() {
            low_name = if let Some(pexe) = self.proc_exe(pid) {
                pexe.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_lowercase())
                    .unwrap_or_default()
            } else {
                self.env.cached_proc_name(pid)
            };
        }
        let emu = emulator_key_from_exe(&low_name);
        if emu.is_empty() {
            return None;
        }
        let mut titles_cache: HashMap<u32, Vec<String>> = HashMap::new();
        let mut emu_info_cache: HashMap<u32, Option<EmulatorMatchInfo>> = HashMap::new();
        let mut best: Option<usize> = None;
        let mut best_score = 0;
        for (idx, g) in games.iter().enumerate() {
            if !is_emulator_entry(g) || entry_emulator_key(g) != emu {
                continue;
            }
            let (score, _) = self.emulator_score_for_pid(
                g,
                pid,
                Some(&mut titles_cache),
                Some(&mut emu_info_cache),
            );
            if score > best_score {
                best = Some(idx);
                best_score = score;
            }
        }
        if best_score > 0 {
            best
        } else {
            None
        }
    }

    /// True when a game's configured `exe` path points to an existing directory
    /// (a folder-only backlog/shelf entry without an executable selected yet).
    pub fn is_folder_only_entry(&self, game: &Value) -> bool {
        let raw = Self::game_exe(game);
        if raw.is_empty() {
            return false;
        }
        if let Some(resolved) = self.resolved(raw) {
            if self.env.is_dir(&resolved) {
                return true;
            }
        }
        self.env.is_dir(Path::new(raw))
    }

    pub fn game_folder(&self, game: &Value) -> Option<PathBuf> {
        let path = self.resolved(Self::game_exe(game))?;
        if self.env.is_dir(&path) {
            return Some(path);
        }
        if shortcut::is_indirect(&path) {
            return shortcut::resolve(&path).folder;
        }
        path.parent().map(Path::to_path_buf)
    }

    /// True when no *other* library entry lives under `folder`.
    pub fn folder_exclusive(&self, games: &[Value], game_idx: usize, folder: &Path) -> bool {
        let sep = std::path::MAIN_SEPARATOR;
        let base = norm_path_key(folder);
        if base.is_empty() {
            return false;
        }
        let prefix = format!("{base}{sep}");
        for (idx, other) in games.iter().enumerate() {
            if idx == game_idx {
                continue;
            }
            if let Some(other_path) = self.resolved(Self::game_exe(other)) {
                let other_norm = norm_path_key(&other_path);
                if other_norm.starts_with(&prefix) {
                    return false;
                }
            }
        }
        true
    }

    pub fn exe_in_game_folder(&self, games: &[Value], game_idx: usize, pexe: &Path) -> bool {
        let Some(game) = games.get(game_idx) else {
            return false;
        };
        if self.is_folder_only_entry(game) {
            return false;
        }
        let path = Path::new(Self::game_exe(game));
        if shortcut::is_indirect(path) {
            let name = path_basename_lower(&pexe.to_string_lossy());
            return IndirectGame::new(path, HashSet::new()).score(&name, Some(pexe)) > 0;
        }
        let Some(folder) = self.game_folder(game) else {
            return false;
        };
        if !winapi::is_under(pexe, &folder, 2) {
            return false;
        }
        self.folder_exclusive(games, game_idx, &folder)
    }

    pub fn allow_name_match(games: &[Value], target_name: &str) -> bool {
        if target_name.is_empty() {
            return false;
        }
        let same = games
            .iter()
            .filter(|g| path_basename_lower(Self::game_exe(g)) == target_name)
            .count();
        same <= 1
    }

    /// Match running processes to one library entry (`hp2/detector.py:get_game_pids`).
    pub fn get_game_pids(&self, games: &[Value], game_idx: usize) -> HashSet<u32> {
        let Some(game) = games.get(game_idx) else {
            return HashSet::new();
        };
        if Self::is_blocked_emulator_exe(game) {
            return HashSet::new();
        }
        let procs = self.env.snapshot_processes();

        if is_emulator_entry(game) {
            let emu = entry_emulator_key(game);
            let raw_exe = Self::game_exe(game);
            let target_name = path_basename_lower(raw_exe);
            let mut pids = HashSet::new();
            let mut titles_cache = HashMap::new();
            let mut emu_info_cache = HashMap::new();
            for entry in procs.iter() {
                if entry.name_lower.is_empty() {
                    continue;
                }
                if !target_name.is_empty() {
                    if entry.name_lower != target_name
                        && emulator_key_from_exe(&entry.name_lower) != emu
                    {
                        continue;
                    }
                } else if emulator_key_from_exe(&entry.name_lower) != emu {
                    continue;
                }
                let (score, _) = self.emulator_score_for_pid(
                    game,
                    entry.pid,
                    Some(&mut titles_cache),
                    Some(&mut emu_info_cache),
                );
                if score > 0 {
                    pids.insert(entry.pid);
                }
            }
            return pids;
        }

        let raw_exe = Self::game_exe(game);
        let extra_names = Self::game_extra_names(game);
        let folder_only = self.is_folder_only_entry(game);
        if folder_only {
            if extra_names.is_empty() {
                return HashSet::new();
            }
            let mut pids = HashSet::new();
            for entry in procs.iter() {
                if !entry.name_lower.is_empty() && extra_names.contains(&entry.name_lower) {
                    pids.insert(entry.pid);
                }
            }
            return pids;
        }
        if raw_exe.is_empty() && extra_names.is_empty() {
            return HashSet::new();
        }
        if shortcut::is_indirect(Path::new(raw_exe)) {
            return IndirectGame::new(Path::new(raw_exe), extra_names)
                .matches(self.env.as_ref(), &procs, &mut HashMap::new()).1;
        }
        let target_path = self.resolved(raw_exe);
        let target_name = path_basename_lower(raw_exe);
        let target_parent = target_path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf));
        let allow_name = Self::allow_name_match(games, &target_name);
        let folder = self.game_folder(game);
        let folder_ok = folder
            .as_ref()
            .is_some_and(|f| self.folder_exclusive(games, game_idx, f));
        let hint: Arc<HashSet<String>> = if folder_ok {
            folder
                .as_ref()
                .map(|f| self.env.folder_exe_names(f))
                .unwrap_or_else(|| Arc::new(HashSet::new()))
        } else {
            Arc::new(HashSet::new())
        };

        let mut pids = HashSet::new();
        for entry in procs.iter() {
            let pname = &entry.name_lower;
            if pname.is_empty() {
                continue;
            }
            if extra_names.contains(pname) {
                pids.insert(entry.pid);
                continue;
            }
            if target_name.is_empty() || *pname != target_name {
                if folder_ok && hint.contains(pname) {
                    if let Some(pexe) = self.proc_exe(entry.pid) {
                        if self.exe_in_game_folder(games, game_idx, &pexe) {
                            pids.insert(entry.pid);
                        }
                    }
                }
                continue;
            }
            let pexe = self.proc_exe(entry.pid);
            if let (Some(ref p), Some(ref tp)) = (&pexe, &target_path) {
                if paths_equal(p, tp) {
                    pids.insert(entry.pid);
                    continue;
                }
            }
            if let (Some(ref p), Some(ref tpar)) = (&pexe, &target_parent) {
                if p.parent().is_some_and(|pp| paths_equal(pp, tpar)) {
                    pids.insert(entry.pid);
                    continue;
                }
            }
            if hint.contains(pname) {
                if let Some(ref p) = pexe {
                    if self.exe_in_game_folder(games, game_idx, p) {
                        pids.insert(entry.pid);
                        continue;
                    }
                }
            }
            if allow_name {
                pids.insert(entry.pid);
            }
        }
        pids
    }

    pub fn is_game_running(&self, games: &[Value], game_idx: usize) -> bool {
        !self.get_game_pids(games, game_idx).is_empty()
    }

    /// One process snapshot -> best matching library game index + its PIDs.
    ///
    /// Exact 5-tier score:
    /// - Resolved full path: 100
    /// - Same parent + name: 90
    /// - `process_names`: 70
    /// - Exclusive game folder other `.exe`: 60
    /// - Unique bare filename: 10
    /// Emulator entries match strictly by per-game Title ID (score 100, zero bare-exe fallback).
    pub fn find_active_game(&mut self, games: &[Value]) -> Option<(usize, HashSet<u32>)> {
        let procs = self.env.snapshot_processes();
        let mut by_name: HashMap<&str, Vec<u32>> = HashMap::new();
        let mut name_of: HashMap<u32, &str> = HashMap::new();
        let mut name_counts: HashMap<String, usize> = HashMap::new();

        for entry in procs.iter() {
            if !entry.name_lower.is_empty() {
                by_name
                    .entry(&entry.name_lower)
                    .or_default()
                    .push(entry.pid);
                name_of.insert(entry.pid, &entry.name_lower);
            }
        }
        for g in games {
            if self.is_folder_only_entry(g) {
                continue;
            }
            let n = path_basename_lower(Self::game_exe(g));
            if !n.is_empty() {
                *name_counts.entry(n).or_insert(0) += 1;
            }
        }

        let mut exe_of: HashMap<u32, Option<PathBuf>> = HashMap::new();
        let mut best: Option<usize> = None;
        let mut best_score: i32 = -1;
        let mut best_pids: HashSet<u32> = HashSet::new();

        // 1. Emulator entries (strict per-game matching, zero bare-exe fallback)
        let mut emu_titles_cache: HashMap<u32, Vec<String>> = HashMap::new();
        let mut emu_info_cache: HashMap<u32, Option<EmulatorMatchInfo>> = HashMap::new();
        for (idx, g) in games.iter().enumerate() {
            if !is_emulator_entry(g) {
                continue;
            }
            let emu = entry_emulator_key(g);
            if emu.is_empty() {
                continue;
            }
            let raw_exe = Self::game_exe(g);
            let target_name = path_basename_lower(raw_exe);
            let mut candidate_pids: HashSet<u32> = HashSet::new();
            if !target_name.is_empty() {
                if let Some(list) = by_name.get(target_name.as_str()) {
                    candidate_pids.extend(list.iter().copied());
                }
            }
            for (pname, plist) in &by_name {
                if emulator_key_from_exe(pname) == emu {
                    candidate_pids.extend(plist.iter().copied());
                }
            }
            if candidate_pids.is_empty() {
                continue;
            }
            let mut score = 0;
            let mut pids = HashSet::new();
            let mut matched_parsed: Option<EmulatorMatchInfo> = None;
            for pid in candidate_pids {
                let (sc, parsed) = self.emulator_score_for_pid(
                    g,
                    pid,
                    Some(&mut emu_titles_cache),
                    Some(&mut emu_info_cache),
                );
                if sc > 0 {
                    pids.insert(pid);
                    if sc > score {
                        score = sc;
                        matched_parsed = parsed;
                    }
                }
            }
            if score > best_score && !pids.is_empty() {
                best = Some(idx);
                best_score = score;
                self.log_emulator_match(g, score, &pids, matched_parsed.as_ref());
                best_pids = pids;
            }
        }

        // 2. Plain PC entries (tiers 100, 90, 70, 10)
        for (idx, g) in games.iter().enumerate() {
            if is_emulator_entry(g) || Self::is_blocked_emulator_exe(g) {
                continue;
            }
            let raw_exe = Self::game_exe(g);
            let extra_names = Self::game_extra_names(g);
            let folder_only = self.is_folder_only_entry(g);
            if folder_only && extra_names.is_empty() {
                continue;
            }
            if raw_exe.is_empty() && extra_names.is_empty() {
                continue;
            }
            if !folder_only && shortcut::is_indirect(Path::new(raw_exe)) {
                let (score, pids) = IndirectGame::new(Path::new(raw_exe), extra_names)
                    .matches(self.env.as_ref(), &procs, &mut exe_of);
                if score > best_score && !pids.is_empty() {
                    best = Some(idx);
                    best_score = score;
                    best_pids = pids;
                }
                continue;
            }
            let target_name = if folder_only {
                String::new()
            } else {
                path_basename_lower(raw_exe)
            };
            let same_name = name_counts.get(&target_name).copied().unwrap_or(0);

            let mut candidate_pids: HashSet<u32> = HashSet::new();
            if !target_name.is_empty() {
                if let Some(list) = by_name.get(target_name.as_str()) {
                    candidate_pids.extend(list.iter().copied());
                }
            }
            for extra in &extra_names {
                if let Some(list) = by_name.get(extra.as_str()) {
                    candidate_pids.extend(list.iter().copied());
                }
            }

            if candidate_pids.is_empty() {
                continue;
            }
            let target_path = if folder_only {
                None
            } else {
                self.resolved(raw_exe)
            };
            let target_parent = target_path.as_deref().and_then(Path::parent);
            let mut score = 0;
            let mut pids = HashSet::new();
            for pid in candidate_pids {
                let pname = name_of.get(&pid).copied().unwrap_or("");
                let pexe = exe_of
                    .entry(pid)
                    .or_insert_with(|| self.env.process_exe(pid))
                    .clone();
                let mut hit = false;
                if let (Some(ref tp), Some(ref pe)) = (&target_path, &pexe) {
                    if paths_equal(pe, tp) {
                        score = score.max(100);
                        hit = true;
                    }
                }
                if !hit {
                    if let (Some(_tp), Some(ref pe), Some(ref tpar)) =
                        (&target_path, &pexe, &target_parent)
                    {
                        if !target_name.is_empty()
                            && pname == target_name
                            && pe.parent().is_some_and(|pp| paths_equal(pp, tpar))
                        {
                            score = score.max(90);
                            hit = true;
                        }
                    }
                }
                if !hit && extra_names.contains(pname) {
                    score = score.max(70);
                    hit = true;
                }
                if !hit && !target_name.is_empty() && pname == target_name && same_name <= 1 {
                    score = score.max(10);
                    hit = true;
                }
                if hit {
                    pids.insert(pid);
                }
            }
            if score > best_score {
                best = Some(idx);
                best_score = score;
                best_pids = pids;
            }
        }

        // 3. Exclusive game folder other executables (tier 60)
        if best_score < 60 {
            // Resolve and normalize each library path once for the whole fallback scan.
            let paths: Vec<_> = games.iter().map(|g| self.resolved(Self::game_exe(g))).collect();
            let normalized: Vec<_> = paths.iter().map(|p| p.as_deref().map(norm_path_key)).collect();
            let mut folder_entries: Vec<(usize, PathBuf, Arc<HashSet<String>>)> = Vec::new();
            let mut hint_union: HashSet<String> = HashSet::new();
            for (idx, g) in games.iter().enumerate() {
                if is_emulator_entry(g) || Self::is_blocked_emulator_exe(g) {
                    continue;
                }
                let Some(path) = paths[idx].as_deref() else {
                    continue;
                };
                if self.env.is_dir(path) || shortcut::is_indirect(path) {
                    continue;
                }
                let Some(folder) = path.parent() else {
                    continue;
                };
                let base = norm_path_key(folder);
                let prefix = format!("{base}{}", std::path::MAIN_SEPARATOR);
                if base.is_empty() || normalized.iter().enumerate().any(|(other, path)| {
                    other != idx && path.as_ref().is_some_and(|p| p.starts_with(&prefix))
                }) {
                    continue;
                }
                let names = self.env.folder_exe_names(folder);
                if names.is_empty() {
                    continue;
                }
                hint_union.extend(names.iter().cloned());
                folder_entries.push((idx, folder.to_path_buf(), names));
            }
            if !folder_entries.is_empty() {
                let mut folder_pids: HashMap<usize, HashSet<u32>> = HashMap::new();
                for entry in procs.iter() {
                    if !hint_union.contains(&entry.name_lower) {
                        continue;
                    }
                    let pexe = exe_of
                        .entry(entry.pid)
                        .or_insert_with(|| self.env.process_exe(entry.pid))
                        .clone();
                    let Some(ref pe) = pexe else {
                        continue;
                    };
                    for (idx, folder, names) in &folder_entries {
                        if names.contains(&entry.name_lower) && winapi::is_under(pe, folder, 2) {
                            folder_pids.entry(*idx).or_default().insert(entry.pid);
                        }
                    }
                }
                // Deterministic order by game index
                let mut keys: Vec<usize> = folder_pids.keys().copied().collect();
                keys.sort_unstable();
                for idx in keys {
                    if let Some(hits) = folder_pids.remove(&idx) {
                        if !hits.is_empty() && 60 > best_score {
                            best = Some(idx);
                            best_score = 60;
                            best_pids = hits;
                        }
                    }
                }
            }
        }

        if best_score > 0 {
            best.map(|idx| (idx, best_pids))
        } else {
            None
        }
    }

    /// Every exe name the library can match (including folder executables), cached until library changes.
    pub fn library_names(&mut self, games: &[Value]) -> &HashSet<String> {
        let sig: Vec<String> = games
            .iter()
            .map(|g| {
                let raw = Self::game_exe(g);
                let path = Path::new(raw);
                if shortcut::is_indirect(path) {
                    // A link may be retargeted without editing its library entry.
                    let modified = shortcut::is_link(path)
                        .then(|| fs::metadata(path).and_then(|m| m.modified()).ok());
                    format!("{raw}|{modified:?}|{:?}", g.get("process_names"))
                } else {
                    raw.to_string()
                }
            })
            .collect();
        if self.lib_names_sig == sig && !self.lib_names_cache.is_empty() {
            return &self.lib_names_cache;
        }
        let mut names = HashSet::new();
        for g in games {
            if self.is_folder_only_entry(g) {
                for extra in Self::game_extra_names(g) {
                    names.insert(extra);
                }
                continue;
            }
            let path = Path::new(Self::game_exe(g));
            if shortcut::is_indirect(path) {
                let target = shortcut::resolve(path);
                if let Some(exe) = target.exe {
                    names.insert(path_basename_lower(&exe.to_string_lossy()));
                }
                if let Some(dir) = target.folder {
                    names.extend(self.env.folder_exe_names(&dir).iter()
                        .filter(|name| !shortcut::is_helper(name)).cloned());
                }
                names.extend(Self::game_extra_names(g).into_iter()
                    .filter(|name| shortcut::is_link(path) || !shortcut::is_helper(name)));
                continue;
            }
            let n = path_basename_lower(Self::game_exe(g));
            if !n.is_empty() {
                names.insert(n);
            }
            for extra in Self::game_extra_names(g) {
                names.insert(extra);
            }
            if let Some(folder) = self.game_folder(g) {
                names.extend(self.env.folder_exe_names(&folder).iter().cloned());
            }
        }
        self.lib_names_sig = sig;
        self.lib_names_cache = names;
        &self.lib_names_cache
    }

    /// True when one `pid` looks like `games[game_idx]` (`hp2/detector.py:_pid_matches_game`).
    pub fn pid_matches_game(&self, games: &[Value], pid: u32, game_idx: usize) -> bool {
        let Some(game) = games.get(game_idx) else {
            return false;
        };
        let pexe = self.proc_exe(pid);
        let pname = if let Some(ref pe) = pexe {
            pe.file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default()
        } else {
            self.env.cached_proc_name(pid)
        };
        if pexe.is_none() && pname.is_empty() {
            return false;
        }
        if Self::is_blocked_emulator_exe(game) {
            return false;
        }
        if is_emulator_entry(game) {
            let emu = entry_emulator_key(game);
            if pname.is_empty() || emulator_key_from_exe(&pname) != emu {
                return false;
            }
            let (score, _) = self.emulator_score_for_pid(game, pid, None, None);
            return score > 0;
        }

        let raw_exe = Self::game_exe(game);
        let extra_names = Self::game_extra_names(game);
        if self.is_folder_only_entry(game) {
            return !pname.is_empty() && extra_names.contains(&pname);
        }
        if shortcut::is_indirect(Path::new(raw_exe)) {
            return IndirectGame::new(Path::new(raw_exe), extra_names).score(&pname, pexe.as_deref()) > 0;
        }
        let target_path = self.resolved(raw_exe);
        let target_name = path_basename_lower(raw_exe);

        if let (Some(ref tp), Some(ref pe)) = (&target_path, &pexe) {
            if paths_equal(pe, tp) {
                return true;
            }
        }
        if let (Some(ref tp), Some(ref pe)) = (&target_path, &pexe) {
            let pe_name = pe
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            if !target_name.is_empty()
                && pe_name == target_name
                && tp.parent().is_some()
                && pe.parent().is_some()
                && paths_equal(pe.parent().unwrap(), tp.parent().unwrap())
            {
                return true;
            }
        }
        if !pname.is_empty() && extra_names.contains(&pname) {
            return true;
        }
        if let Some(ref pe) = pexe {
            if self.exe_in_game_folder(games, game_idx, pe) {
                return true;
            }
        }
        if !pname.is_empty()
            && !target_name.is_empty()
            && pname == target_name
            && Self::allow_name_match(games, &target_name)
        {
            return true;
        }
        false
    }

    /// Does the foreground window belong to `games[game_idx]`?
    /// Exact 1:1 port of `hp2/detector.py:resolve_focus`.
    pub fn resolve_focus(
        &mut self,
        games: &[Value],
        game_idx: usize,
        pids: &HashSet<u32>,
    ) -> (FocusState, String) {
        let Some(game) = games.get(game_idx) else {
            return (FocusState::Paused, "invalid-game".to_string());
        };
        let fg = self.env.get_foreground_pid();
        self.last_fg = fg;
        let Some(fg_pid) = fg else {
            return (FocusState::Unknown, "no-foreground-window".to_string());
        };
        if pids.contains(&fg_pid) {
            if is_emulator_entry(game) {
                let emu = entry_emulator_key(game);
                if emu == "vita3k" {
                    let fg_title = self.env.foreground_window_title();
                    let parsed = parse_vita3k_window_title(&fg_title);
                    let wanted_id = normalize_vita3k_title_id(
                        game.get("emulator_title_id")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    );
                    let valid = parsed.as_ref().is_some_and(|p| {
                        wanted_id.is_empty() || p.title_id == wanted_id
                    });
                    if !valid {
                        return (
                            FocusState::Paused,
                            "vita3k-non-game-window-focused".to_string(),
                        );
                    }
                } else if emu == "ryujinx" || emu == "eden" {
                    let (_, parsed) = self.emulator_score_for_pid(game, fg_pid, None, None);
                    if parsed.as_ref().is_some_and(|p| p.paused) {
                        return (FocusState::Paused, format!("{emu}-emulation-paused"));
                    }
                }
            }
            return (FocusState::Focused, "foreground-is-matched-pid".to_string());
        }

        // Foreground window is a child of a matched launcher/wrapper (Locale Emulator, GalFC, etc.)
        for ancestor in self.env.get_ancestor_pids(fg_pid) {
            if pids.contains(&ancestor) {
                return (
                    FocusState::Focused,
                    format!("foreground-child-of-{ancestor}"),
                );
            }
        }

        // Fallback: check if the foreground PID itself looks like the game
        if self.pid_matches_game(games, fg_pid, game_idx) {
            return (
                FocusState::Focused,
                "foreground-looks-like-game".to_string(),
            );
        }

        (FocusState::Paused, format!("foreground-pid={fg_pid}"))
    }

    pub fn get_status(
        &mut self,
        games: &[Value],
        game_idx: usize,
        pids: Option<&HashSet<u32>>,
        idle_threshold: Option<f64>,
    ) -> &'static str {
        let owned;
        let pid_set = match pids {
            Some(p) => p,
            None => {
                owned = self.get_game_pids(games, game_idx);
                &owned
            }
        };
        if pid_set.is_empty() {
            return "Idle";
        }
        let (focus, _why) = self.resolve_focus(games, game_idx, pid_set);
        if focus == FocusState::Paused {
            return "Paused";
        }
        let limit = idle_threshold.unwrap_or(IDLE_THRESHOLD as f64);
        if self.env.effective_idle_seconds() >= limit {
            return "Idle";
        }
        "Reading"
    }
}
#[cfg(all(test, windows))]
mod indirect_tests {
    use super::*;
    use serde_json::json;

    struct Processes(Mutex<Vec<PathBuf>>);
    impl SystemEnv for Processes {
        fn snapshot_processes(&self) -> Arc<Vec<ProcEntry>> {
            Arc::new(
                self.0
                    .lock()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(i, p)| ProcEntry {
                        pid: i as u32 + 1,
                        ppid: 0,
                        name_lower: path_basename_lower(&p.to_string_lossy()),
                    })
                    .collect(),
            )
        }
        fn process_exe(&self, pid: u32) -> Option<PathBuf> {
            self.0.lock().unwrap().get(pid as usize - 1).cloned()
        }
        fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
            Some(raw.into())
        }
        fn cached_proc_name(&self, _: u32) -> String {
            String::new()
        }
        fn get_foreground_pid(&self) -> Option<u32> {
            Some(1)
        }
        fn foreground_window_title(&self) -> String {
            String::new()
        }
        fn visible_window_titles_for_pid(&self, _: u32) -> Vec<String> {
            vec![]
        }
        fn get_ancestor_pids(&self, _: u32) -> Vec<u32> {
            vec![]
        }
        fn folder_exe_names(&self, _: &Path) -> Arc<HashSet<String>> {
            Arc::default()
        }
        fn inspect_ryujinx(&self, _: u32, _: &str) -> Option<EmulatorMatchInfo> {
            None
        }
        fn inspect_eden(&self, _: u32, _: &str) -> Option<EmulatorMatchInfo> {
            None
        }
        fn effective_idle_seconds(&self) -> f64 {
            0.0
        }
        fn pid_exists(&self, pid: u32) -> bool {
            self.process_exe(pid).is_some()
        }
    }

    #[test]
    fn outside_wrapper_link_game_handoff() {
        let (tmp, link, exe, wrapper) = shortcut::fixture();
        let games = [json!({"exe":link})];
        let dir = exe.parent().unwrap();
        let env = Arc::new(Processes(Mutex::new(vec![
            exe.clone(),
            wrapper,
            tmp.path().join("game.exe"),
        ])));
        let mut detector = Detector::new(env.clone());
        assert_eq!(detector.game_folder(&games[0]).as_deref(), Some(dir));
        assert_eq!(
            detector.find_active_game(&games),
            Some((0, HashSet::from([1])))
        );
        assert!(!detector.pid_matches_game(&games, 2, 0));
        *env.0.lock().unwrap() = vec![dir.join("AlphaROMdiE.exe"), dir.join("bin/game2.exe")];
        assert_eq!(
            detector.find_active_game(&games),
            Some((0, HashSet::from([2])))
        );
        assert_eq!(detector.get_game_pids(&games, 0), HashSet::from([2]));
        assert!(detector.pid_matches_game(&games, 2, 0));
        assert!(!detector.pid_matches_game(&games, 1, 0));
        let alias = [json!({"exe":link, "process_names":["AlphaROMdiE.exe"]})];
        assert!(detector.pid_matches_game(&alias, 1, 0));
    }

    #[test]
    fn batch_ignores_shell_and_helpers() {
        let dir = Path::new(r"C:\Fixture\VN");
        let games = [json!({"exe":dir.join("play.BAT"),"process_names":["cmd.exe"]})];
        let env = Arc::new(Processes(Mutex::new(
            [
                "game.exe",
                "cmd.exe",
                "conhost.exe",
                "pwsh.exe",
                "crashpad_handler.exe",
                "LEProc.exe",
            ]
            .iter()
            .map(|s| dir.join(s))
            .collect(),
        )));
        let mut detector = Detector::new(env.clone());
        assert_eq!(
            detector.find_active_game(&games),
            Some((0, HashSet::from([1])))
        );
        assert_eq!(detector.get_game_pids(&games, 0), HashSet::from([1]));
        env.0.lock().unwrap().remove(0);
        assert_eq!(detector.find_active_game(&games), None);
        assert!(!detector.is_game_running(&games, 0));
    }
}
