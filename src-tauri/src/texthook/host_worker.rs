//! Isolated on-demand LunaHook child host worker (`--texthook-host <hook_dir>`).
//!
//! Runs in a lightweight child instance of `hygger-presence.exe` ONLY while
//! Text Hook is actively attached. Loads `%APPDATA%\HyggerPresence\hook\LunaHost64.dll`
//! dynamically via `LoadLibraryW`, routes 32-bit and 64-bit Visual Novel injection
//! through the official signed `LunaSubprocess32.exe` / `LunaSubprocess64.exe`,
//! and streams structured JSON-line events over `stdout` while reading JSON-line
//! commands from `stdin`.
//!
//! Benefits:
//! - Zero injector DLLs bundled inside `hygger-presence.exe`
//! - Zero runtime overhead when Text Hook is disabled (process does not exist)
//! - Complete crash isolation from Hygger Presence's playtime & Discord RPC engine
//! - Instant DLL unlock on detach/exit so runtime uninstall & re-download work without restart

use crate::texthook::config::{
    clamp_flush_delay_ms, normalize_codepage, HookHostSettings, ProcessArch,
    DEFAULT_MAX_BUFFER_SIZE, DEFAULT_MAX_CACHE_LEN,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Exact arguments passed to `LunaHost64.dll::Luna_Settings`:
/// (flushDelay, defaultCodepage, maxBufferSize, maxHistorySize, enablePCHooks).
/// Leave the automatic PC hooks off. We use the optional explicit insert export once connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LunaSettingsParams {
    pub text_thread_delay: i32,
    pub default_codepage: i32,
    pub max_buffer_size: i32,
    pub max_history_size: i32,
    pub filter_repetition: bool,
}

/// Build the deterministic `Luna_Settings` parameter tuple from full `HookHostSettings`.
/// Caps LunaHost's internal `textthreaddelay` at `min(flush_delay_ms, 20)` so our Rust
/// per-thread coalescer enforces the exact user-configured `flush_delay_ms` (`0..=10000`)
/// without double-buffering, while forwarding `codepage`, `max_buffer_size`, and `max_cache_len`.
pub fn build_luna_settings_params_from_host(host: HookHostSettings) -> LunaSettingsParams {
    let h = host.normalized();
    LunaSettingsParams {
        text_thread_delay: h.flush_delay_ms.min(20) as i32,
        default_codepage: h.codepage as i32,
        max_buffer_size: h.max_buffer_size as i32,
        max_history_size: h.max_cache_len as i32,
        filter_repetition: false,
    }
}

/// Convenience helper for building `Luna_Settings` parameters with default buffer/cache limits.
pub fn build_luna_settings_params(flush_delay_ms: u64, codepage: u32) -> LunaSettingsParams {
    build_luna_settings_params_from_host(HookHostSettings {
        codepage: normalize_codepage(codepage),
        flush_delay_ms: clamp_flush_delay_ms(flush_delay_ms),
        max_buffer_size: DEFAULT_MAX_BUFFER_SIZE,
        max_cache_len: DEFAULT_MAX_CACHE_LEN,
        ..HookHostSettings::default()
    })
}

fn default_cmd_max_buffer_size() -> usize {
    DEFAULT_MAX_BUFFER_SIZE
}

fn default_cmd_max_cache_len() -> usize {
    DEFAULT_MAX_CACHE_LEN
}

/// Commands sent from parent `TextHookService` -> child host worker over `stdin` (JSON lines).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HostCommand {
    Attach {
        pid: u32,
        arch: ProcessArch,
        codepage: u32,
        flush_delay_ms: u64,
        #[serde(default = "default_cmd_max_buffer_size")]
        max_buffer_size: usize,
        #[serde(default = "default_cmd_max_cache_len")]
        max_cache_len: usize,
        #[serde(default)]
        win32_generic_hooks: bool,
        custom_hook_codes: Vec<String>,
    },
    Detach {
        pid: u32,
    },
    DetachAll,
    InsertHookCode {
        pid: u32,
        hook_code: String,
    },
    InsertPcHooks {
        pid: u32,
    },
    UpdateSettings {
        flush_delay_ms: u64,
        codepage: u32,
        #[serde(default = "default_cmd_max_buffer_size")]
        max_buffer_size: usize,
        #[serde(default = "default_cmd_max_cache_len")]
        max_cache_len: usize,
    },
    Shutdown,
}

/// Events streamed from child host worker -> parent `TextHookService` over `stdout` (JSON lines).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostEvent {
    Ready,
    ProcessConnected {
        pid: u32,
    },
    ProcessDisconnected {
        pid: u32,
    },
    ThreadCreated {
        pid: u32,
        addr: u64,
        ctx: u64,
        ctx2: u64,
        hook_code: String,
        hook_name: String,
    },
    ThreadDestroyed {
        pid: u32,
        addr: u64,
        ctx: u64,
        ctx2: u64,
    },
    TextOutput {
        pid: u32,
        addr: u64,
        ctx: u64,
        ctx2: u64,
        hook_code: String,
        hook_name: String,
        text: String,
    },
    HostInfo {
        kind: i32,
        message: String,
    },
    HookInserted {
        pid: u32,
        addr: u64,
        hook_code: String,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Exact C ABI layout of `LunaHook/include/types.h::ThreadParam` on Windows x64.
/// `DWORD processId` (4 bytes) + 4 bytes padding + 3 * `uint64_t` = 32 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CThreadParam {
    pub process_id: u32,
    pub addr: u64,
    pub ctx: u64,
    pub ctx2: u64,
}

#[cfg(windows)]
mod win_host {
    use super::{
        build_luna_settings_params, build_luna_settings_params_from_host, CThreadParam,
        HostCommand, HostEvent,
    };
    use crate::texthook::config::{
        clamp_max_buffer_size, clamp_max_cache_len, route_binaries, HookHostSettings, ProcessArch,
        DEFAULT_CODEPAGE,
    };
    use std::collections::{HashMap, HashSet};
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::io::{self, BufRead, Write};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    type ProcessEventFn = extern "C" fn(u32);
    type ThreadEventMaybeEmbedFn = extern "C" fn(*const u16, *const c_char, CThreadParam, bool);
    type ThreadEventFn = extern "C" fn(*const u16, *const c_char, CThreadParam);
    type OutputCallbackFn = extern "C" fn(*const u16, *const c_char, CThreadParam, *const u16);
    type HostInfoHandlerFn = extern "C" fn(c_int, *const u16);
    type HookInsertHandlerFn = extern "C" fn(u32, u64, *const u16);
    type EmbedCallbackFn = extern "C" fn(*const u16, CThreadParam);
    type I18nQueryCallbackFn = extern "C" fn(*const u16) -> *mut c_void;
    type EmuGameInfoCallbackFn = extern "C" fn(*const u16, *const u16, *const u16);

    type LunaStartFn = unsafe extern "C" fn(
        ProcessEventFn,
        ProcessEventFn,
        ThreadEventMaybeEmbedFn,
        ThreadEventFn,
        OutputCallbackFn,
        HostInfoHandlerFn,
        HookInsertHandlerFn,
        EmbedCallbackFn,
        I18nQueryCallbackFn,
        EmuGameInfoCallbackFn,
    );
    type LunaConnectProcessFn = unsafe extern "C" fn(u32);
    type LunaCheckIfNeedInjectFn = unsafe extern "C" fn(u32) -> bool;
    type LunaDetachProcessFn = unsafe extern "C" fn(u32);
    type LunaInsertHookCodeFn = unsafe extern "C" fn(u32, *const u16);
    type LunaInsertPCHooksFn = unsafe extern "C" fn(u32, c_int);
    type LunaSettingsFn = unsafe extern "C" fn(c_int, c_int, c_int, c_int, bool);

    struct LunaHostApi {
        _module: HMODULE,
        start: LunaStartFn,
        connect_process: LunaConnectProcessFn,
        check_if_need_inject: LunaCheckIfNeedInjectFn,
        detach_process: LunaDetachProcessFn,
        insert_hook_code: LunaInsertHookCodeFn,
        insert_pc_hooks: Option<LunaInsertPCHooksFn>,
        settings: LunaSettingsFn,
    }

    // Native callbacks never write a pipe or wait for the command loop.
    static OUTPUT: std::sync::OnceLock<std::sync::mpsc::Sender<Vec<u8>>> = std::sync::OnceLock::new();
    static PENDING_HOOK_CODES: LazyLock<Mutex<HashMap<u32, Vec<String>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static PENDING_WIN32_HOOKS: LazyLock<Mutex<HashSet<u32>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));
    static CONNECTED_PIDS: LazyLock<Mutex<HashSet<u32>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));
    static INSERT_HOOK_FN: LazyLock<Mutex<Option<usize>>> = LazyLock::new(|| Mutex::new(None));
    static INSERT_PC_HOOKS_FN: LazyLock<Mutex<Option<usize>>> = LazyLock::new(|| Mutex::new(None));

    fn invoke_insert_pc_hooks(pid: u32) {
        let fn_addr = *INSERT_PC_HOOKS_FN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(addr) = fn_addr {
            let insert_pc: LunaInsertPCHooksFn = unsafe { std::mem::transmute(addr) };
            // Verified ABI in LunaHost64.dll & LunaTranslator:
            // `Luna_InsertPCHooks(DWORD processId, int which)` with `0` (GDI/D3DX) and `1` (String).
            unsafe {
                insert_pc(pid, 0);
                insert_pc(pid, 1);
            }
            emit_event(&HostEvent::HostInfo {
                kind: 2,
                message: format!("Inserted Win32 generic hooks (Luna_InsertPCHooks 0, 1) for PID {pid}"),
            });
        } else {
            emit_event(&HostEvent::HostInfo {
                kind: 0,
                message: format!(
                    "Warning: LunaHost64.dll does not export Luna_InsertPCHooks; skipping Win32 generic hooks for PID {pid}."
                ),
            });
        }
    }

    fn emit_event(ev: &HostEvent) {
        if let (Some(tx), Ok(mut line)) = (OUTPUT.get(), serde_json::to_vec(ev)) {
            line.push(b'\n');
            let _ = tx.send(line);
        }
    }

    fn start_output(shutdown: std::sync::mpsc::Sender<HostCommand>) -> bool {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        if OUTPUT.set(tx).is_err() { return false; }
        std::thread::Builder::new().name("hp-host-stdout".into()).spawn(move || {
            let mut out = io::stdout();
            for line in rx {
                // Wake the detach path even if only stdout was closed.
                if out.write_all(&line).and_then(|_| out.flush()).is_err() {
                    let _ = shutdown.send(HostCommand::Shutdown);
                    break;
                }
            }
        }).is_ok()
    }

    unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while len < 65536 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        String::from_utf16_lossy(slice)
    }

    unsafe fn cstr_ptr_to_string(ptr: *const c_char) -> String {
        if ptr.is_null() {
            return String::new();
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    extern "C" fn cb_connect(pid: u32) {
        {
            CONNECTED_PIDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(pid);
        }
        emit_event(&HostEvent::ProcessConnected { pid });
        // Apply any remembered custom H-codes for this game once connected.
        let codes = {
            PENDING_HOOK_CODES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&pid)
                .unwrap_or_default()
        };
        if !codes.is_empty() {
            let fn_addr = *INSERT_HOOK_FN.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(addr) = fn_addr {
                let insert_fn: LunaInsertHookCodeFn = unsafe { std::mem::transmute(addr) };
                for code in codes {
                    let wide = to_wide_null(&code);
                    unsafe { insert_fn(pid, wide.as_ptr()) };
                }
            }
        }
        // Apply Win32 generic hooks (GDI / D3DX / String) when enabled for this game.
        let want_win32 = PENDING_WIN32_HOOKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pid);
        if want_win32 {
            invoke_insert_pc_hooks(pid);
        }
    }

    extern "C" fn cb_disconnect(pid: u32) {
        CONNECTED_PIDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pid);
        PENDING_HOOK_CODES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pid);
        PENDING_WIN32_HOOKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pid);
        emit_event(&HostEvent::ProcessDisconnected { pid });
    }

    extern "C" fn cb_thread_create(
        hook_code: *const u16,
        hook_name: *const c_char,
        tp: CThreadParam,
        _is_embedable: bool,
    ) {
        let hc = unsafe { wide_ptr_to_string(hook_code) };
        let hn = unsafe { cstr_ptr_to_string(hook_name) };
        emit_event(&HostEvent::ThreadCreated {
            pid: tp.process_id,
            addr: tp.addr,
            ctx: tp.ctx,
            ctx2: tp.ctx2,
            hook_code: hc,
            hook_name: hn,
        });
    }

    extern "C" fn cb_thread_destroy(
        _hook_code: *const u16,
        _hook_name: *const c_char,
        tp: CThreadParam,
    ) {
        emit_event(&HostEvent::ThreadDestroyed {
            pid: tp.process_id,
            addr: tp.addr,
            ctx: tp.ctx,
            ctx2: tp.ctx2,
        });
    }

    extern "C" fn cb_text_output(
        hook_code: *const u16,
        hook_name: *const c_char,
        tp: CThreadParam,
        text: *const u16,
    ) {
        let hc = unsafe { wide_ptr_to_string(hook_code) };
        let hn = unsafe { cstr_ptr_to_string(hook_name) };
        let out = unsafe { wide_ptr_to_string(text) };
        if out.is_empty() {
            return;
        }
        emit_event(&HostEvent::TextOutput {
            pid: tp.process_id,
            addr: tp.addr,
            ctx: tp.ctx,
            ctx2: tp.ctx2,
            hook_code: hc,
            hook_name: hn,
            text: out,
        });
    }

    extern "C" fn cb_host_info(kind: c_int, log: *const u16) {
        let msg = unsafe { wide_ptr_to_string(log) };
        if !msg.is_empty() {
            emit_event(&HostEvent::HostInfo { kind, message: msg });
        }
    }

    extern "C" fn cb_hook_insert(pid: u32, addr: u64, hook_code: *const u16) {
        let hc = unsafe { wide_ptr_to_string(hook_code) };
        emit_event(&HostEvent::HookInserted {
            pid,
            addr,
            hook_code: hc,
        });
    }

    extern "C" fn cb_embed(_text: *const u16, _tp: CThreadParam) {}

    extern "C" fn cb_i18n_query(_query: *const u16) -> *mut c_void {
        // Returning null tells LunaHost to use its built-in default string.
        std::ptr::null_mut()
    }

    extern "C" fn cb_emu_game_info(
        _id: *const u16,
        _title: *const u16,
        _version: *const u16,
    ) {
    }

    unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Result<T, String> {
        let ptr = GetProcAddress(module, PCSTR(name.as_ptr())).ok_or_else(|| {
            let s = String::from_utf8_lossy(&name[..name.len().saturating_sub(1)]);
            format!("LunaHost64.dll missing export {s}")
        })?;
        Ok(std::mem::transmute_copy(&ptr))
    }

    unsafe fn load_opt_sym<T>(module: HMODULE, name: &'static [u8]) -> Option<T> {
        let ptr = GetProcAddress(module, PCSTR(name.as_ptr()))?;
        Some(std::mem::transmute_copy(&ptr))
    }

    #[cfg(test)]
    #[test]
    fn missing_runtime_exports_and_bounded_callback_strings() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        assert!(matches!(load_luna_host(&dir.path().join("missing.dll")),
            Err((code, _)) if code == "antivirus_blocked"));
        unsafe {
            // The test executable lacks both exports. Never call an unknown DLL.
            let module = GetModuleHandleW(PCWSTR::null()).unwrap();
            assert!(load_opt_sym::<LunaInsertPCHooksFn>(module, b"Luna_InsertPCHooks\0").is_none());
            assert!(load_sym::<LunaSettingsFn>(module, b"Luna_Settings\0").is_err());
            assert!(wide_ptr_to_string(std::ptr::null()).is_empty());
            assert!(cstr_ptr_to_string(std::ptr::null()).is_empty());
            assert_eq!(wide_ptr_to_string([0xd800, 0].as_ptr()), "\u{fffd}");
            assert_eq!(cstr_ptr_to_string([0xffu8, 0].as_ptr().cast()), "\u{fffd}");
            let full = vec![b'a' as u16; 65536];
            assert_eq!(wide_ptr_to_string(full.as_ptr()).len(), full.len());
        }
    }

    fn load_luna_host(dll_path: &Path) -> Result<LunaHostApi, (String, String)> {
        if !dll_path.exists() {
            return Err((
                "antivirus_blocked".to_string(),
                format!(
                    "LunaHost64.dll is missing at {} (it may have been quarantined by antivirus).",
                    dll_path.display()
                ),
            ));
        }
        let wide = to_wide_null(&dll_path.to_string_lossy());
        let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.map_err(|e| {
            let code = e.code().0 as u32 & 0xFFFF;
            let err_code = if matches!(code, 225 | 226 | 5 | 126) {
                "antivirus_blocked"
            } else {
                "dll_load_failed"
            };
            (
                err_code.to_string(),
                format!(
                    "Failed to load LunaHost64.dll ({e}). Windows Defender or antivirus may have blocked it."
                ),
            )
        })?;

        let api = unsafe {
            LunaHostApi {
                _module: module,
                start: load_sym(module, b"Luna_Start\0")
                    .map_err(|m| ("dll_abi_mismatch".to_string(), m))?,
                connect_process: load_sym(module, b"Luna_ConnectProcess\0")
                    .map_err(|m| ("dll_abi_mismatch".to_string(), m))?,
                check_if_need_inject: load_sym(module, b"Luna_CheckIfNeedInject\0")
                    .map_err(|m| ("dll_abi_mismatch".to_string(), m))?,
                detach_process: load_sym(module, b"Luna_DetachProcess\0")
                    .map_err(|m| ("dll_abi_mismatch".to_string(), m))?,
                insert_hook_code: load_sym(module, b"Luna_InsertHookCode\0")
                    .map_err(|m| ("dll_abi_mismatch".to_string(), m))?,
                insert_pc_hooks: load_opt_sym(module, b"Luna_InsertPCHooks\0"),
                settings: load_sym(module, b"Luna_Settings\0")
                    .map_err(|m| ("dll_abi_mismatch".to_string(), m))?,
            }
        };
        Ok(api)
    }

    /// Run `LunaSubprocess32.exe` or `LunaSubprocess64.exe` with `dllinject <pid> <hook_dll>`
    /// and wait with a strict timeout so no orphan injector process can ever linger.
    fn run_injector_helper(
        injector_exe: &Path,
        hook_dll: &Path,
        pid: u32,
        arch: ProcessArch,
    ) -> Result<(), (String, String)> {
        if !injector_exe.exists() || !hook_dll.exists() {
            return Err((
                "antivirus_blocked".to_string(),
                format!(
                    "Missing {} hook runtime file ({} / {}). Antivirus may have quarantined it.",
                    arch.label(),
                    injector_exe.file_name().unwrap_or_default().to_string_lossy(),
                    hook_dll.file_name().unwrap_or_default().to_string_lossy()
                ),
            ));
        }

        let mut child = Command::new(injector_exe)
            .arg("dllinject")
            .arg(pid.to_string())
            .arg(hook_dll.as_os_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| {
                (
                    "antivirus_blocked".to_string(),
                    format!(
                        "Failed to start {} injector helper ({e}). Antivirus may have blocked it.",
                        arch.label()
                    ),
                )
            })?;

        let deadline = Instant::now() + Duration::from_secs(12);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err((
                            "inject_timeout".to_string(),
                            format!(
                                "Timed out waiting for {} DLL injection into PID {pid}.",
                                arch.label()
                            ),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err((
                        "inject_failed".to_string(),
                        format!("Injector helper wait error: {e}"),
                    ));
                }
            }
        };

        // Note: `LunaSubprocess/dllinject.cpp` returns 1 on success and 0 when OpenProcess/VirtualAllocEx fails.
        match status.code() {
            Some(1) => Ok(()),
            Some(0) => Err((
                "access_denied".to_string(),
                format!(
                    "Could not inject into PID {pid} ({}). If the game runs as Administrator, run Hygger Presence as Administrator or check antivirus exclusions.",
                    arch.label()
                ),
            )),
            other => Err((
                "inject_failed".to_string(),
                format!(
                    "{} injector exited unexpectedly (code {:?}). Antivirus may have blocked {}.",
                    arch.label(),
                    other,
                    hook_dll.file_name().unwrap_or_default().to_string_lossy()
                ),
            )),
        }
    }

    pub fn run(hook_dir: &Path) -> i32 {
        let (input, commands) = std::sync::mpsc::channel();
        if !start_output(input.clone()) { return 1; }
        let host_dll: PathBuf = hook_dir.join("LunaHost64.dll");
        let api = match load_luna_host(&host_dll) {
            Ok(a) => a,
            Err((code, message)) => {
                // No callbacks have been registered on this early error path.
                let event = HostEvent::Error { code, message };
                if let Ok(line) = serde_json::to_string(&event) {
                    let _ = writeln!(io::stdout(), "{line}");
                }
                return 1;
            }
        };
        emit_event(&HostEvent::HostInfo {
            kind: 2,
            message: format!("Loaded LunaHost64.dll from {}", hook_dir.display()),
        });

        *INSERT_HOOK_FN.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(api.insert_hook_code as usize);
        *INSERT_PC_HOOKS_FN.lock().unwrap_or_else(|e| e.into_inner()) =
            api.insert_pc_hooks.map(|f| f as usize);

        unsafe {
            (api.start)(
                cb_connect,
                cb_disconnect,
                cb_thread_create,
                cb_thread_destroy,
                cb_text_output,
                cb_host_info,
                cb_hook_insert,
                cb_embed,
                cb_i18n_query,
                cb_emu_game_info,
            );
            // Use a fast internal LunaHost flush (40ms) so our Rust per-thread coalescer
            // has deterministic control over the user-configured debounce delay (default 200ms).
            let init_params = build_luna_settings_params(40, DEFAULT_CODEPAGE);
            (api.settings)(
                init_params.text_thread_delay as c_int,
                init_params.default_codepage as c_int,
                init_params.max_buffer_size as c_int,
                init_params.max_history_size as c_int,
                init_params.filter_repetition,
            );
        }

        emit_event(&HostEvent::Ready);

        if std::thread::Builder::new().name("hp-host-stdin".into()).spawn(move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                if let Ok(cmd) = serde_json::from_str::<HostCommand>(line.trim()) {
                    if input.send(cmd).is_err() { return; }
                }
            }
            let _ = input.send(HostCommand::Shutdown);
        }).is_err() { return 1; }

        for cmd in commands {
            match cmd {
                HostCommand::Attach {
                    pid,
                    arch,
                    codepage,
                    flush_delay_ms,
                    max_buffer_size,
                    max_cache_len,
                    win32_generic_hooks,
                    custom_hook_codes,
                } => {
                    let params = build_luna_settings_params_from_host(HookHostSettings {
                        codepage,
                        flush_delay_ms,
                        max_buffer_size: clamp_max_buffer_size(max_buffer_size),
                        max_cache_len: clamp_max_cache_len(max_cache_len),
                        win32_generic_hooks,
                        ..HookHostSettings::default()
                    });
                    unsafe {
                        (api.settings)(
                            params.text_thread_delay as c_int,
                            params.default_codepage as c_int,
                            params.max_buffer_size as c_int,
                            params.max_history_size as c_int,
                            params.filter_repetition,
                        );
                    }
                    if !custom_hook_codes.is_empty() {
                        PENDING_HOOK_CODES
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(pid, custom_hook_codes);
                    }
                    if win32_generic_hooks {
                        PENDING_WIN32_HOOKS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(pid);
                    }
                    unsafe {
                        (api.connect_process)(pid);
                    }
                    let needs_inject = unsafe { (api.check_if_need_inject)(pid) };
                    if needs_inject {
                        let route = route_binaries(arch, hook_dir);
                        emit_event(&HostEvent::HostInfo {
                            kind: 2,
                            message: format!(
                                "Injecting {} ({}) into PID {pid} via {}",
                                route.hook_dll.file_name().unwrap_or_default().to_string_lossy(),
                                arch.label(),
                                route.injector_exe.file_name().unwrap_or_default().to_string_lossy()
                            ),
                        });
                        if let Err((code, message)) =
                            run_injector_helper(&route.injector_exe, &route.hook_dll, pid, arch)
                        {
                            emit_event(&HostEvent::Error { code, message });
                        }
                    } else {
                        emit_event(&HostEvent::HostInfo {
                            kind: 2,
                            message: format!("PID {pid} already hooked; reconnecting pipe."),
                        });
                    }
                }
                HostCommand::Detach { pid } => {
                    unsafe {
                        (api.detach_process)(pid);
                    }
                }
                HostCommand::DetachAll => {
                    let pids: Vec<u32> = CONNECTED_PIDS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .copied()
                        .collect();
                    for pid in pids {
                        unsafe {
                            (api.detach_process)(pid);
                        }
                    }
                }
                HostCommand::InsertHookCode { pid, hook_code } => {
                    let wide = to_wide_null(&hook_code);
                    unsafe {
                        (api.insert_hook_code)(pid, wide.as_ptr());
                    }
                }
                HostCommand::InsertPcHooks { pid } => {
                    let connected = CONNECTED_PIDS.lock().unwrap_or_else(|e| e.into_inner()).contains(&pid);
                    if connected {
                        invoke_insert_pc_hooks(pid);
                    } else {
                        // Publish the request before cb_connect can drain the pending set.
                        PENDING_WIN32_HOOKS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(pid);
                    }
                }
                HostCommand::UpdateSettings {
                    flush_delay_ms,
                    codepage,
                    max_buffer_size,
                    max_cache_len,
                } => {
                    let params = build_luna_settings_params_from_host(HookHostSettings {
                        codepage,
                        flush_delay_ms,
                        max_buffer_size: clamp_max_buffer_size(max_buffer_size),
                        max_cache_len: clamp_max_cache_len(max_cache_len),
                        ..HookHostSettings::default()
                    });
                    unsafe {
                        (api.settings)(
                            params.text_thread_delay as c_int,
                            params.default_codepage as c_int,
                            params.max_buffer_size as c_int,
                            params.max_history_size as c_int,
                            params.filter_repetition,
                        );
                    }
                }
                HostCommand::Shutdown => {
                    break;
                }
            }
        }

        // Clean detach of every connected PID before exit.
        let pids: Vec<u32> = CONNECTED_PIDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        for pid in &pids {
            unsafe {
                (api.detach_process)(*pid);
            }
        }
        if !pids.is_empty() {
            std::thread::sleep(Duration::from_millis(120));
        }
        0
    }
}

/// Entrypoint invoked by `main.rs` when launched with `--texthook-host <hook_dir>`.
pub fn run_host_worker(hook_dir: &Path) -> i32 {
    #[cfg(windows)]
    {
        win_host::run(hook_dir)
    }
    #[cfg(not(windows))]
    {
        let _ = (hook_dir, route_binaries(ProcessArch::X64, hook_dir));
        0
    }
}
