//! Text Hook global settings, per-game remembered thread/H-code persistence,
//! and Windows 32/64-bit target process detection & binary routing.

use crate::core::APP_DIR;
use crate::store::write_json_atomic;
use crate::texthook::pipeline::{
    PipelineConfig, DEFAULT_FLUSH_DELAY_MS, DEFAULT_MAX_HISTORY_LINES, MAX_FLUSH_DELAY_MS,
    MIN_FLUSH_DELAY_MS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const CODEPAGE_SHIFT_JIS: u32 = 932;
pub const CODEPAGE_GBK: u32 = 936;
pub const CODEPAGE_BIG5: u32 = 950;
pub const CODEPAGE_UTF8: u32 = 65001;
pub const DEFAULT_CODEPAGE: u32 = CODEPAGE_SHIFT_JIS;
pub const SUPPORTED_CODEPAGES: [u32; 4] = [
    CODEPAGE_SHIFT_JIS,
    CODEPAGE_GBK,
    CODEPAGE_BIG5,
    CODEPAGE_UTF8,
];

pub const DEFAULT_AUTO_COPY_LINES: usize = 1;
pub const ALLOWED_AUTO_COPY_LINES: [usize; 4] = [1, 3, 5, 10];
pub const DEFAULT_PAUSE_HOTKEY: &str = "Ctrl+Shift+P";

pub fn normalize_auto_copy_lines(n: usize) -> usize {
    if ALLOWED_AUTO_COPY_LINES.contains(&n) {
        n
    } else {
        DEFAULT_AUTO_COPY_LINES
    }
}

pub fn normalize_codepage(cp: u32) -> u32 {
    if cp == 0 {
        DEFAULT_CODEPAGE
    } else {
        cp
    }
}

/// User settings persisted under `config.json["texthook"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextHookSettings {
    pub enabled: bool,
    pub auto_attach: bool,
    pub auto_copy: bool,
    #[serde(default = "default_auto_copy_lines")]
    pub auto_copy_lines: usize,
    pub copy_paused: bool,
    pub pause_hotkey: String,
    pub flush_delay_ms: u64,
    pub dedup_repeated_chars: bool,
    #[serde(default)]
    pub merge_line_breaks: bool,
    #[serde(default)]
    pub remove_spaces: bool,
    pub drop_consecutive_duplicates: bool,
    pub codepage: u32,
    #[serde(default)]
    pub count_skipped_in_progress: bool,
}

fn default_auto_copy_lines() -> usize {
    DEFAULT_AUTO_COPY_LINES
}

impl Default for TextHookSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_attach: true,
            auto_copy: false,
            auto_copy_lines: DEFAULT_AUTO_COPY_LINES,
            copy_paused: false,
            pause_hotkey: DEFAULT_PAUSE_HOTKEY.to_string(),
            flush_delay_ms: DEFAULT_FLUSH_DELAY_MS,
            dedup_repeated_chars: true,
            merge_line_breaks: false,
            remove_spaces: false,
            drop_consecutive_duplicates: true,
            codepage: DEFAULT_CODEPAGE,
            count_skipped_in_progress: false,
        }
    }
}

impl TextHookSettings {
    pub fn from_config(config: &Value) -> Self {
        let mut out = Self::default();
        let Some(obj) = config.get("texthook").and_then(Value::as_object) else {
            return out;
        };
        if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
            out.enabled = v;
        }
        if let Some(v) = obj.get("auto_attach").and_then(Value::as_bool) {
            out.auto_attach = v;
        }
        if let Some(v) = obj.get("auto_copy").and_then(Value::as_bool) {
            out.auto_copy = v;
        }
        if let Some(v) = obj.get("auto_copy_lines").and_then(Value::as_u64) {
            out.auto_copy_lines = normalize_auto_copy_lines(v as usize);
        }
        if let Some(v) = obj.get("copy_paused").and_then(Value::as_bool) {
            out.copy_paused = v;
        }
        if let Some(v) = obj.get("pause_hotkey").and_then(Value::as_str) {
            out.pause_hotkey = v.trim().to_string();
        }
        if let Some(v) = obj.get("flush_delay_ms").and_then(Value::as_u64) {
            out.flush_delay_ms = v.clamp(MIN_FLUSH_DELAY_MS, MAX_FLUSH_DELAY_MS);
        }
        if let Some(v) = obj.get("dedup_repeated_chars").and_then(Value::as_bool) {
            out.dedup_repeated_chars = v;
        }
        out.merge_line_breaks = obj.get("merge_line_breaks").and_then(Value::as_bool).unwrap_or(false);
        out.remove_spaces = obj.get("remove_spaces").and_then(Value::as_bool).unwrap_or(false);
        if let Some(v) = obj.get("drop_consecutive_duplicates").and_then(Value::as_bool) {
            out.drop_consecutive_duplicates = v;
        }
        if let Some(v) = obj.get("codepage").and_then(Value::as_u64) {
            out.codepage = normalize_codepage(v as u32);
        }
        if let Some(v) = obj.get("count_skipped_in_progress").and_then(Value::as_bool) {
            out.count_skipped_in_progress = v;
        }
        out
    }

    pub fn to_value(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "auto_attach": self.auto_attach,
            "auto_copy": self.auto_copy,
            "auto_copy_lines": normalize_auto_copy_lines(self.auto_copy_lines),
            "copy_paused": self.copy_paused,
            "pause_hotkey": self.pause_hotkey,
            "flush_delay_ms": self.flush_delay_ms.clamp(MIN_FLUSH_DELAY_MS, MAX_FLUSH_DELAY_MS),
            "dedup_repeated_chars": self.dedup_repeated_chars,
            "merge_line_breaks": self.merge_line_breaks,
            "remove_spaces": self.remove_spaces,
            "drop_consecutive_duplicates": self.drop_consecutive_duplicates,
            "codepage": normalize_codepage(self.codepage),
            "count_skipped_in_progress": self.count_skipped_in_progress,
        })
    }

    pub fn pipeline_config(&self) -> PipelineConfig {
        PipelineConfig {
            flush_delay_ms: self.flush_delay_ms.clamp(MIN_FLUSH_DELAY_MS, MAX_FLUSH_DELAY_MS),
            dedup_repeated_chars: self.dedup_repeated_chars,
            merge_line_breaks: self.merge_line_breaks,
            remove_spaces: self.remove_spaces,
            drop_consecutive_duplicates: self.drop_consecutive_duplicates,
            strip_control_chars: true,
            max_history_lines: DEFAULT_MAX_HISTORY_LINES,
        }
    }
}

// ====================== PER-GAME HOOK PROFILES ======================

/// Per-game remembered text-hook configuration stored directly inside `games.json`
/// under `game["texthook"]` (and optionally mirrored in `texthook_profiles.json` for
/// standalone persistence / fallback).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameHookProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_thread_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_hook_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codepage: Option<u32>,
}

impl GameHookProfile {
    pub fn from_game_value(game: &Value) -> Self {
        game.get("texthook")
            .and_then(|v| serde_json::from_value::<GameHookProfile>(v.clone()).ok())
            .unwrap_or_default()
    }

    pub fn apply_to_game_value(&self, game: &mut Value) {
        if let Some(obj) = game.as_object_mut() {
            if self.is_empty() {
                obj.remove("texthook");
            } else if let Ok(v) = serde_json::to_value(self) {
                obj.insert("texthook".to_string(), v);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.selected_thread_sig
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
            && self.custom_hook_codes.is_empty()
            && self.codepage.is_none()
    }

    pub fn add_hook_code(&mut self, code: &str) -> bool {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.custom_hook_codes.iter().any(|c| c == trimmed) {
            return false;
        }
        self.custom_hook_codes.push(trimmed.to_string());
        true
    }

    pub fn remove_hook_code(&mut self, code: &str) -> bool {
        let trimmed = code.trim();
        let before = self.custom_hook_codes.len();
        self.custom_hook_codes.retain(|c| c != trimmed);
        self.custom_hook_codes.len() != before
    }
}

/// Standalone profile file helper (`%APPDATA%\HyggerPresence\texthook_profiles.json`)
/// for games/PIDs keyed by normalized identity string.
pub fn profiles_file() -> PathBuf {
    APP_DIR.join("texthook_profiles.json")
}

pub fn load_profiles_from(path: &Path) -> HashMap<String, GameHookProfile> {
    if !path.exists() {
        return HashMap::new();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed).unwrap_or_default()
}

pub fn save_profiles_to(
    path: &Path,
    profiles: &HashMap<String, GameHookProfile>,
) -> Result<(), String> {
    let val = serde_json::to_value(profiles).map_err(|e| e.to_string())?;
    write_json_atomic(path, &val)
}

/// Update or insert a game's `texthook` profile in a `games` slice matching `game_id_key`
/// (`vndb_id` or `exe` lowercase). Returns `true` if a game entry was updated.
pub fn upsert_game_profile_in_list(
    games: &mut [Value],
    exe_lower: &str,
    vndb_id: &str,
    profile: &GameHookProfile,
) -> bool {
    for g in games.iter_mut() {
        let g_exe = g
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let g_vndb = g.get("vndb_id").and_then(Value::as_str).unwrap_or("");
        let matched = (!exe_lower.is_empty() && g_exe == exe_lower)
            || (!vndb_id.is_empty() && g_vndb == vndb_id);
        if matched {
            profile.apply_to_game_value(g);
            return true;
        }
    }
    false
}

// ====================== 32-BIT / 64-BIT PROCESS DETECTION & ROUTING ======================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessArch {
    X86,
    X64,
}

impl ProcessArch {
    pub fn label(self) -> &'static str {
        match self {
            ProcessArch::X86 => "32-bit",
            ProcessArch::X64 => "64-bit",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            ProcessArch::X86 => "x86",
            ProcessArch::X64 => "x64",
        }
    }
}

/// Exact resolved binary paths for attaching to a 32-bit or 64-bit target process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionRoute {
    pub arch: ProcessArch,
    pub host_dll: PathBuf,
    pub injector_exe: PathBuf,
    pub hook_dll: PathBuf,
}

/// Route a target process architecture to the matching official LunaHook binaries
/// installed under `hook_dir` (`%APPDATA%\HyggerPresence\hook\`).
pub fn route_binaries(arch: ProcessArch, hook_dir: &Path) -> InjectionRoute {
    let host_dll = hook_dir.join("LunaHost64.dll");
    match arch {
        ProcessArch::X86 => InjectionRoute {
            arch,
            host_dll,
            injector_exe: hook_dir.join("LunaSubprocess32.exe"),
            hook_dll: hook_dir.join("LunaHook32.dll"),
        },
        ProcessArch::X64 => InjectionRoute {
            arch,
            host_dll,
            injector_exe: hook_dir.join("LunaSubprocess64.exe"),
            hook_dll: hook_dir.join("LunaHook64.dll"),
        },
    }
}

/// Interpret the output of Windows `IsWow64Process2(handle, &process_machine, &native_machine)`.
/// `IMAGE_FILE_MACHINE_UNKNOWN` (0) means the target is NOT running under WOW64, so it uses
/// `native_machine` (AMD64 / ARM64 -> 64-bit; I386 -> 32-bit).
pub fn classify_wow64_machines(process_machine: u16, native_machine: u16) -> ProcessArch {
    const IMAGE_FILE_MACHINE_UNKNOWN: u16 = 0x0000;
    const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
    const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
    const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;

    if process_machine == IMAGE_FILE_MACHINE_I386 {
        return ProcessArch::X86;
    }
    if process_machine == IMAGE_FILE_MACHINE_UNKNOWN {
        return match native_machine {
            IMAGE_FILE_MACHINE_AMD64 | IMAGE_FILE_MACHINE_ARM64 => ProcessArch::X64,
            _ => ProcessArch::X86,
        };
    }
    // Any other non-zero WOW64 machine (e.g., ARM32 on ARM64) is 32-bit.
    ProcessArch::X86
}

/// Detect whether target process `pid` is 32-bit (`X86`) or 64-bit (`X64`) using
/// `IsWow64Process2` (Win10+) with graceful fallback to `IsWow64Process`.
#[cfg(windows)]
pub fn detect_process_arch(pid: u32) -> Result<ProcessArch, String> {
    use windows::core::PCSTR;
    use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::Win32::System::Threading::{
        IsWow64Process, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return Err("Invalid PID 0".to_string());
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|e| format!("OpenProcess({pid}) failed: {e}"))?;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = HandleGuard(handle);

    // Prefer IsWow64Process2 (available on Windows 10 1511+ / Windows 11).
    type IsWow64Process2Fn =
        unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> BOOL;
    unsafe {
        if let Ok(k32) = GetModuleHandleA(PCSTR(b"kernel32.dll\0".as_ptr())) {
            if let Some(proc_addr) = GetProcAddress(k32, PCSTR(b"IsWow64Process2\0".as_ptr())) {
                let func: IsWow64Process2Fn = std::mem::transmute(proc_addr);
                let mut process_machine: u16 = 0;
                let mut native_machine: u16 = 0;
                if func(handle, &mut process_machine, &mut native_machine).as_bool() {
                    return Ok(classify_wow64_machines(process_machine, native_machine));
                }
            }
        }
    }

    // Fallback to classic IsWow64Process (on 64-bit Windows, WOW64 == 32-bit).
    let mut is_wow64 = BOOL(0);
    unsafe { IsWow64Process(handle, &mut is_wow64) }
        .map_err(|e| format!("IsWow64Process({pid}) failed: {e}"))?;

    if is_wow64.as_bool() {
        Ok(ProcessArch::X86)
    } else if cfg!(target_pointer_width = "64") {
        Ok(ProcessArch::X64)
    } else {
        Ok(ProcessArch::X86)
    }
}

#[cfg(not(windows))]
pub fn detect_process_arch(_pid: u32) -> Result<ProcessArch, String> {
    Ok(ProcessArch::X64)
}
