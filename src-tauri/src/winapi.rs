//! Hygger Presence - Windows API layer (no UI, no app state).
//!
//! 1:1 port of `hp2/winapi.py` using the official `windows` crate, plus native Win32
//! replacements for `psutil.Process` (`exe`, `name`, `create_time`, `pid_exists`, `open_files`).

use crate::core::PROCESS_SNAPSHOT_MAX_AGE;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Instant, SystemTime};

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, BOOL, DUPLICATE_SAME_ACCESS, ERROR_ACCESS_DENIED,
    FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, STILL_ACTIVE, WAIT_OBJECT_0,
};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    GetFileType, GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, FILE_TYPE_DISK,
};
#[cfg(windows)]
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
#[cfg(windows)]
use windows::Win32::System::SystemInformation::GetTickCount;
#[cfg(windows)]
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess,
    QueryFullProcessImageNameW, SetEvent, WaitForMultipleObjects, INFINITE, PROCESS_DUP_HANDLE,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible,
};

// ====================== MONOTONIC CLOCK ======================

static MONO_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

pub fn monotonic_secs() -> f64 {
    MONO_EPOCH.elapsed().as_secs_f64()
}

// ====================== DATA TYPES ======================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name_lower: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub visible: bool,
}

// ====================== CACHES ======================

struct ProcCache {
    time: f64,
    has_data: bool,
    rows: Arc<Vec<ProcEntry>>,
    parents: HashMap<u32, u32>,
    names: HashMap<u32, String>,
}

impl ProcCache {
    fn new() -> Self {
        Self {
            time: 0.0,
            has_data: false,
            rows: Arc::new(Vec::new()),
            parents: HashMap::new(),
            names: HashMap::new(),
        }
    }
}

struct WindowCache {
    time: f64,
    has_data: bool,
    rows: Vec<WindowInfo>,
}

impl WindowCache {
    fn new() -> Self {
        Self {
            time: 0.0,
            has_data: false,
            rows: Vec::new(),
        }
    }
}

struct FolderExeEntry {
    mtime: SystemTime,
    stamp: f64,
    names: Arc<HashSet<String>>,
}

static PROC_CACHE: LazyLock<Mutex<ProcCache>> = LazyLock::new(|| Mutex::new(ProcCache::new()));
static WINDOW_CACHE: LazyLock<Mutex<WindowCache>> = LazyLock::new(|| Mutex::new(WindowCache::new()));
static OPEN_FILES_CACHE: LazyLock<Mutex<HashMap<u32, (f64, Vec<String>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static FOLDER_EXE_CACHE: LazyLock<Mutex<HashMap<String, FolderExeEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// ====================== FOREGROUND & WINDOWS ======================

#[cfg(windows)]
pub fn foreground_window() -> Option<isize> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd.0 as isize)
    }
}

#[cfg(not(windows))]
pub fn foreground_window() -> Option<isize> {
    None
}

#[cfg(windows)]
pub fn window_title(hwnd: isize) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let handle = HWND(hwnd as *mut c_void);
    // GetWindowText on our own HWND synchronously sends WM_GETTEXT to
    // the UI thread. Read the system caption directly in that case.
    if get_window_pid(hwnd) == Some(std::process::id()) {
        let mut text = [0u16; 1024];
        let n = unsafe { windows::Win32::UI::WindowsAndMessaging::InternalGetWindowText(handle, &mut text) };
        return String::from_utf16_lossy(&text[..n.max(0) as usize]);
    }
    let len = unsafe { GetWindowTextLengthW(handle) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(handle, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

#[cfg(not(windows))]
pub fn window_title(_hwnd: isize) -> String {
    String::new()
}

#[cfg(windows)]
pub fn window_class(hwnd: isize) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let handle = HWND(hwnd as *mut c_void);
    let mut buf = [0u16; 256];
    let copied = unsafe { GetClassNameW(handle, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

#[cfg(not(windows))]
pub fn window_class(_hwnd: isize) -> String {
    String::new()
}

#[cfg(windows)]
unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let rows = &mut *(lparam.0 as *mut Vec<WindowInfo>);
    let raw_hwnd = hwnd.0 as isize;
    let title = window_title(raw_hwnd);
    if title.is_empty() {
        return BOOL(1);
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return BOOL(1);
    }
    let visible = IsWindowVisible(hwnd).as_bool();
    let class_name = window_class(raw_hwnd);
    rows.push(WindowInfo {
        hwnd: raw_hwnd,
        pid,
        title,
        class_name,
        visible,
    });
    BOOL(1)
}

/// Top-level titled windows, cached for `max_age` seconds (default `0.4`).
pub fn enum_windows(max_age: f64) -> Vec<WindowInfo> {
    let now = monotonic_secs();
    if max_age > 0.0 {
        let cache = WINDOW_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.has_data && (now - cache.time) < max_age {
            return cache.rows.clone();
        }
    }

    let mut rows: Vec<WindowInfo> = Vec::new();
    #[cfg(windows)]
    unsafe {
        let ptr = &mut rows as *mut Vec<WindowInfo> as isize;
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(ptr));
    }

    let mut cache = WINDOW_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.time = now;
    cache.has_data = true;
    cache.rows = rows.clone();
    rows
}

pub fn windows_for_pid(pid: u32, max_age: f64) -> Vec<WindowInfo> {
    if pid == 0 {
        return Vec::new();
    }
    enum_windows(max_age)
        .into_iter()
        .filter(|w| w.pid == pid)
        .collect()
}

pub fn visible_window_titles_for_pid(pid: u32, max_age: f64) -> Vec<String> {
    if pid == 0 {
        return Vec::new();
    }
    enum_windows(max_age)
        .into_iter()
        .filter(|w| w.pid == pid && w.visible)
        .map(|w| w.title)
        .collect()
}

/// PID owning the foreground window, retrying `retries` times with `delay_ms` between attempts.
/// Default in Python: `retries = 3`, `delay = 0.01` (10 ms).
#[cfg(windows)]
pub fn get_foreground_pid(retries: usize, delay_ms: u64) -> Option<u32> {
    let attempts = retries.max(1);
    for attempt in 0..attempts {
        let hwnd = unsafe { GetForegroundWindow() };
        if !hwnd.0.is_null() {
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid != 0 {
                return Some(pid);
            }
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    None
}

#[cfg(not(windows))]
pub fn get_foreground_pid(_retries: usize, _delay_ms: u64) -> Option<u32> {
    None
}

pub fn get_foreground_pid_default() -> Option<u32> {
    get_foreground_pid(3, 10)
}

#[cfg(windows)]
pub fn get_window_pid(hwnd: isize) -> Option<u32> {
    if hwnd == 0 {
        return None;
    }
    let handle = HWND(hwnd as *mut c_void);
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(handle, Some(&mut pid));
    }
    if pid != 0 {
        Some(pid)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn get_window_pid(_hwnd: isize) -> Option<u32> {
    None
}

// ====================== PROCESS SNAPSHOT & INSPECTION ======================

/// Single-pass `CreateToolhelp32Snapshot` process list, cached for `max_age` seconds.
pub fn snapshot_processes(max_age: f64) -> Arc<Vec<ProcEntry>> {
    let now = monotonic_secs();
    {
        let cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.has_data && !cache.rows.is_empty() && (now - cache.time) < max_age {
            return Arc::clone(&cache.rows);
        }
    }

    let mut rows: Vec<ProcEntry> = Vec::new();
    let mut parents: HashMap<u32, u32> = HashMap::new();
    let mut names: HashMap<u32, String> = HashMap::new();

    #[cfg(windows)]
    unsafe {
        let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) if !h.is_invalid() => h,
            _ => {
                let cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                return Arc::clone(&cache.rows);
            }
        };

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let pid = entry.th32ProcessID;
                if pid != 0 {
                    let ppid = entry.th32ParentProcessID;
                    let nul = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name_lower = String::from_utf16_lossy(&entry.szExeFile[..nul])
                        .to_lowercase();
                    parents.insert(pid, ppid);
                    names.insert(pid, name_lower.clone());
                    rows.push(ProcEntry {
                        pid,
                        ppid,
                        name_lower,
                    });
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }

    let mut cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !rows.is_empty() {
        let arc_rows = Arc::new(rows);
        cache.time = now;
        cache.has_data = true;
        cache.rows = Arc::clone(&arc_rows);
        cache.parents = parents;
        cache.names = names;
        arc_rows
    } else {
        Arc::clone(&cache.rows)
    }
}

pub fn snapshot_processes_default() -> Arc<Vec<ProcEntry>> {
    snapshot_processes(PROCESS_SNAPSHOT_MAX_AGE)
}

/// Force the next snapshot to re-enumerate if the current snapshot is at least `min_age` seconds old.
pub fn expire_process_snapshot(min_age: f64) {
    let mut cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.has_data && (monotonic_secs() - cache.time) >= min_age {
        cache.time = 0.0;
        cache.has_data = false;
    }
}

pub fn get_parent_map(max_age: f64) -> HashMap<u32, u32> {
    let _ = snapshot_processes(max_age);
    let cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.parents.clone()
}

pub fn cached_proc_name(pid: u32) -> String {
    let cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.names.get(&pid).cloned().unwrap_or_default()
}

/// `[parent, grandparent, ...]` of `pid` up to `max_depth` (default 12).
pub fn get_ancestor_pids(pid: u32, max_depth: usize) -> Vec<u32> {
    let _ = snapshot_processes(PROCESS_SNAPSHOT_MAX_AGE);
    let cache = PROC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    ancestor_pids_from_map(pid, &cache.parents, max_depth)
}

pub fn ancestor_pids_from_map(
    pid: u32,
    parents: &HashMap<u32, u32>,
    max_depth: usize,
) -> Vec<u32> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(pid);
    let mut cur = pid;
    for _ in 0..max_depth {
        let Some(&nxt) = parents.get(&cur) else {
            break;
        };
        if nxt == 0 || nxt == cur || !seen.insert(nxt) {
            break;
        }
        out.push(nxt);
        cur = nxt;
    }
    out
}

/// Full executable path for `pid` using `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` +
/// `QueryFullProcessImageNameW`. Returns `None` if exited or unreadable.
#[cfg(windows)]
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut size: u32 = 1024;
        let mut buf = vec![0u16; size as usize];
        let mut res = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        if res.is_err() && size as usize >= buf.len().saturating_sub(1) {
            size = 32768;
            buf.resize(size as usize, 0);
            res = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            );
        }
        let _ = CloseHandle(handle);
        res.ok()?;
        if size == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..size as usize]);
        Some(PathBuf::from(s))
    }
}

#[cfg(not(windows))]
pub fn process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

/// Lowercased process executable name for `pid`.
pub fn process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    if let Some(path) = process_exe(pid) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let low = name.to_lowercase();
            if !low.is_empty() {
                return Some(low);
            }
        }
    }
    let cached = cached_proc_name(pid);
    if !cached.is_empty() {
        Some(cached)
    } else {
        None
    }
}

/// Process creation time as Unix timestamp in seconds (`f64`), matching `psutil.Process.create_time()`.
#[cfg(windows)]
pub fn process_create_time(pid: u32) -> Option<f64> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        let ticks = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
        // 100-ns intervals between 1601-01-01 and 1970-01-01
        const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
        if ticks < EPOCH_DIFF_100NS {
            return Some(0.0);
        }
        Some((ticks - EPOCH_DIFF_100NS) as f64 / 10_000_000.0)
    }
}

#[cfg(not(windows))]
pub fn process_create_time(_pid: u32) -> Option<f64> {
    None
}

/// True when `pid` is still running (including elevated processes that return `ERROR_ACCESS_DENIED`).
#[cfg(windows)]
pub fn pid_exists(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => {
                let mut code: u32 = 0;
                let ok = GetExitCodeProcess(handle, &mut code).is_ok();
                let _ = CloseHandle(handle);
                ok && code == STILL_ACTIVE.0 as u32
            }
            Err(_) => GetLastError() == ERROR_ACCESS_DENIED,
        }
    }
}

#[cfg(not(windows))]
pub fn pid_exists(_pid: u32) -> bool {
    false
}

// ====================== OPEN FILES (ONE-SHOT EMULATOR ROM CAPTURE) ======================

#[cfg(windows)]
mod open_files_win {
    use super::*;
    use std::os::windows::io::AsRawHandle;

    type NtStatus = i32;
    const STATUS_INFO_LENGTH_MISMATCH: NtStatus = 0xC0000004u32 as i32;
    const PROCESS_HANDLE_INFORMATION: u32 = 51;

    #[repr(C)]
    struct ProcessHandleTableEntryInfo {
        handle_value: *mut c_void,
        handle_count: usize,
        pointer_count: usize,
        granted_access: u32,
        object_type_index: u32,
        handle_attributes: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct ProcessHandleSnapshotInformation {
        number_of_handles: usize,
        reserved: usize,
    }

    type NtQueryInformationProcessFn = unsafe extern "system" fn(
        process_handle: HANDLE,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> NtStatus;

    static NT_QUERY_INFO_PROC: LazyLock<Option<NtQueryInformationProcessFn>> = LazyLock::new(|| {
        unsafe {
            let name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
            let module = LoadLibraryW(PCWSTR(name.as_ptr())).ok()?;
            let proc = GetProcAddress(module, windows::core::s!("NtQueryInformationProcess"))?;
            Some(std::mem::transmute::<_, NtQueryInformationProcessFn>(proc))
        }
    });

    fn query_process_handles(proc_handle: HANDLE) -> Option<Vec<(usize, u32, u32)>> {
        let query_fn = (*NT_QUERY_INFO_PROC)?;
        let mut buf_size: usize = 64 * 1024;
        let mut buf: Vec<u8> = vec![0u8; buf_size];
        for _ in 0..8 {
            let mut ret_len: u32 = 0;
            let status = unsafe {
                query_fn(
                    proc_handle,
                    PROCESS_HANDLE_INFORMATION,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut ret_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                buf_size = (ret_len as usize).max(buf_size * 2) + 8192;
                if buf_size > 64 * 1024 * 1024 {
                    return None;
                }
                buf.resize(buf_size, 0);
                continue;
            }
            if status < 0 {
                return None;
            }
            if buf.len() < std::mem::size_of::<ProcessHandleSnapshotInformation>() {
                return None;
            }
            let header = unsafe { &*(buf.as_ptr() as *const ProcessHandleSnapshotInformation) };
            let count = header.number_of_handles;
            let header_size = std::mem::size_of::<ProcessHandleSnapshotInformation>();
            let entry_size = std::mem::size_of::<ProcessHandleTableEntryInfo>();
            let max_count = (buf.len().saturating_sub(header_size)) / entry_size;
            let actual = count.min(max_count);
            let entries_ptr =
                unsafe { buf.as_ptr().add(header_size) as *const ProcessHandleTableEntryInfo };
            let mut out = Vec::with_capacity(actual);
            for i in 0..actual {
                let e = unsafe { &*entries_ptr.add(i) };
                out.push((e.handle_value as usize, e.object_type_index, e.granted_access));
            }
            return Some(out);
        }
        None
    }

    static FILE_OBJECT_TYPE_INDEX: LazyLock<Option<u32>> = LazyLock::new(|| {
        let exe = std::env::current_exe().ok()?;
        let file = std::fs::File::open(exe).ok()?;
        let raw = file.as_raw_handle() as usize;
        let current = unsafe { GetCurrentProcess() };
        let handles = query_process_handles(current)?;
        handles
            .into_iter()
            .find(|(hv, _, _)| *hv == raw)
            .map(|(_, ty, _)| ty)
    });

    fn normalize_final_path(raw: String) -> String {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw
        }
    }

    pub fn open_files_for_pid(pid: u32) -> Vec<String> {
        let Some(file_type_idx) = *FILE_OBJECT_TYPE_INDEX else {
            return Vec::new();
        };
        let self_pid = std::process::id();
        let (proc_handle, should_close) = if pid == self_pid {
            (unsafe { GetCurrentProcess() }, false)
        } else {
            match unsafe {
                OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_DUP_HANDLE, false, pid)
            } {
                Ok(h) => (h, true),
                Err(_) => return Vec::new(),
            }
        };

        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        let current_proc = unsafe { GetCurrentProcess() };

        if let Some(handles) = query_process_handles(proc_handle) {
            let mut buf = vec![0u16; 1024];
            for (hv, obj_type, access) in handles {
                if obj_type != file_type_idx {
                    continue;
                }
                // Pure SYNCHRONIZE handles are never readable files
                if access == 0x0010_0000 {
                    continue;
                }
                let src = HANDLE(hv as *mut c_void);
                let (check_handle, close_dup) = if pid == self_pid {
                    (src, false)
                } else {
                    let mut dup = INVALID_HANDLE_VALUE;
                    let ok = unsafe {
                        DuplicateHandle(
                            proc_handle,
                            src,
                            current_proc,
                            &mut dup,
                            0,
                            false,
                            DUPLICATE_SAME_ACCESS,
                        )
                        .is_ok()
                    };
                    if !ok || dup.is_invalid() {
                        continue;
                    }
                    (dup, true)
                };

                let file_type = unsafe { GetFileType(check_handle) };
                if file_type == FILE_TYPE_DISK {
                    let len = unsafe {
                        GetFinalPathNameByHandleW(check_handle, &mut buf, FILE_NAME_NORMALIZED)
                    };
                    if len > 0 && (len as usize) < buf.len() {
                        let raw = String::from_utf16_lossy(&buf[..len as usize]);
                        let norm = normalize_final_path(raw);
                        if !norm.is_empty() && seen.insert(norm.to_lowercase()) {
                            paths.push(norm);
                        }
                    } else if len as usize >= buf.len() && len < 32768 {
                        let mut big = vec![0u16; (len as usize) + 1];
                        let len2 = unsafe {
                            GetFinalPathNameByHandleW(check_handle, &mut big, FILE_NAME_NORMALIZED)
                        };
                        if len2 > 0 && (len2 as usize) < big.len() {
                            let raw = String::from_utf16_lossy(&big[..len2 as usize]);
                            let norm = normalize_final_path(raw);
                            if !norm.is_empty() && seen.insert(norm.to_lowercase()) {
                                paths.push(norm);
                            }
                        }
                    }
                }

                if close_dup {
                    unsafe {
                        let _ = CloseHandle(check_handle);
                    }
                }
            }
        }

        if should_close {
            unsafe {
                let _ = CloseHandle(proc_handle);
            }
        }
        paths
    }
}

/// Open disk file paths held by `pid`, briefly cached (`max_age = 0.5` s default).
pub fn process_open_files(pid: u32, max_age: f64) -> Vec<String> {
    if pid == 0 {
        return Vec::new();
    }
    let now = monotonic_secs();
    if max_age > 0.0 {
        let cache = OPEN_FILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((stamp, paths)) = cache.get(&pid) {
            if (now - *stamp) < max_age {
                return paths.clone();
            }
        }
    }

    #[cfg(windows)]
    let paths = open_files_win::open_files_for_pid(pid);
    #[cfg(not(windows))]
    let paths = Vec::new();

    let mut cache = OPEN_FILES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 64 {
        cache.clear();
    }
    cache.insert(pid, (now, paths.clone()));
    paths
}

// ====================== IDLE TIME & GAMEPAD ACTIVITY ======================

/// Seconds since last keyboard/mouse input using `GetLastInputInfo` + wrap-around safe `GetTickCount`.
#[cfg(windows)]
pub fn get_idle_seconds() -> f64 {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut lii).as_bool() };
    if !ok {
        return 0.0;
    }
    let tick = unsafe { GetTickCount() };
    tick.wrapping_sub(lii.dwTime) as f64 / 1000.0
}

#[cfg(not(windows))]
pub fn get_idle_seconds() -> f64 {
    0.0
}

/// Quantize a HID analog axis / hat value into 16 coarse buckets (equivalent to the
/// legacy `4000 / 65535` deadzone) so untouched analog-stick jitter never resets idle.
pub fn quantize_hid_axis(value: u32, logical_min: i32, logical_max: i32) -> i64 {
    let min = logical_min as i64;
    let max = logical_max as i64;
    let span = max.saturating_sub(min);
    if span <= 15 {
        return value as i64;
    }
    let step = (span / 16).max(1);
    let rel = (value as i64).saturating_sub(min).clamp(0, span);
    rel / step
}

#[cfg(windows)]
mod gamepad_win {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::OnceLock;
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages, HidP_GetValueCaps, HidP_Input,
        HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
        HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_DEVNOTIFY,
        RIDEV_INPUTSINK, RIDI_DEVICEINFO, RIDI_PREPARSEDDATA, RID_DEVICE_INFO, RID_INPUT,
        RIM_TYPEHID,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
        GIDC_ARRIVAL, GIDC_REMOVAL, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT,
        WM_INPUT_DEVICE_CHANGE, WNDCLASSW,
    };

    const XINPUT_STICK_DEADZONE: i32 = 3000;
    const XINPUT_TRIGGER_DEADZONE: u8 = 30;
    const HID_PAGE_GENERIC_DESKTOP: u16 = 0x01;
    const HID_USAGE_JOYSTICK: u16 = 0x04;
    const HID_USAGE_GAMEPAD: u16 = 0x05;
    const HID_PAGE_BUTTON: u16 = 0x09;

    #[repr(C)]
    #[derive(Default, Copy, Clone)]
    struct XInputGamepad {
        w_buttons: u16,
        b_left_trigger: u8,
        b_right_trigger: u8,
        s_thumb_lx: i16,
        s_thumb_ly: i16,
        s_thumb_rx: i16,
        s_thumb_ry: i16,
    }

    #[repr(C)]
    #[derive(Default, Copy, Clone)]
    struct XInputState {
        dw_packet_number: u32,
        gamepad: XInputGamepad,
    }

    type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

    static XINPUT_FN: LazyLock<Option<XInputGetStateFn>> = LazyLock::new(|| {
        for dll in ["xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"] {
            let wide: Vec<u16> = format!("{dll}\0").encode_utf16().collect();
            if let Ok(module) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                if let Some(proc) =
                    unsafe { GetProcAddress(module, windows::core::s!("XInputGetState")) }
                {
                    return Some(unsafe { std::mem::transmute::<_, XInputGetStateFn>(proc) });
                }
            }
        }
        None
    });

    // ---- Modern Raw Input HID gamepad monitor (replaces legacy winmm!joyGetPosEx) ----
    // Never loads legacy `DINPUT.DLL` (which suffers from heap over-read/corruption in
    // Windows' DINPUT.DLL+0xFB52 during joyGetPosEx enumeration).

    static RAW_HID_STARTED: OnceLock<()> = OnceLock::new();
    static RAW_HID_CONNECTED: AtomicUsize = AtomicUsize::new(0);
    /// Monotonic milliseconds (+1 so 0 means "no activity yet").
    static RAW_HID_LAST_ACTIVITY_MS: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, Copy)]
    struct AxisSpec {
        usage: u16,
        logical_min: i32,
        logical_max: i32,
    }

    struct HidDeviceState {
        preparsed: Vec<u8>,
        axes: Vec<AxisSpec>,
        prev_axes: Vec<i64>,
        has_prev: bool,
    }

    struct RawHidThreadState {
        connected_handles: HashSet<isize>,
        devices: HashMap<isize, HidDeviceState>,
    }

    thread_local! {
        static RAW_STATE: std::cell::RefCell<RawHidThreadState> = std::cell::RefCell::new(RawHidThreadState {
            connected_handles: HashSet::new(),
            devices: HashMap::new(),
        });
    }

    fn is_hid_controller(hdev: HANDLE) -> bool {
        let mut info = RID_DEVICE_INFO {
            cbSize: std::mem::size_of::<RID_DEVICE_INFO>() as u32,
            ..Default::default()
        };
        let mut sz = std::mem::size_of::<RID_DEVICE_INFO>() as u32;
        let res = unsafe {
            GetRawInputDeviceInfoW(
                hdev,
                RIDI_DEVICEINFO,
                Some(&mut info as *mut RID_DEVICE_INFO as *mut c_void),
                &mut sz,
            )
        };
        if res == u32::MAX || info.dwType != RIM_TYPEHID {
            return false;
        }
        let hid = unsafe { info.Anonymous.hid };
        hid.usUsagePage == HID_PAGE_GENERIC_DESKTOP
            && (hid.usUsage == HID_USAGE_JOYSTICK || hid.usUsage == HID_USAGE_GAMEPAD)
    }

    fn load_hid_device_state(hdev: HANDLE) -> Option<HidDeviceState> {
        let mut sz: u32 = 0;
        let r0 = unsafe { GetRawInputDeviceInfoW(hdev, RIDI_PREPARSEDDATA, None, &mut sz) };
        if r0 == u32::MAX || sz == 0 || sz > 65_536 {
            return None;
        }
        let mut preparsed = vec![0u8; sz as usize];
        let r1 = unsafe {
            GetRawInputDeviceInfoW(
                hdev,
                RIDI_PREPARSEDDATA,
                Some(preparsed.as_mut_ptr() as *mut c_void),
                &mut sz,
            )
        };
        if r1 == u32::MAX {
            return None;
        }
        let pp = PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize);
        let mut caps = HIDP_CAPS::default();
        if unsafe { HidP_GetCaps(pp, &mut caps) } != HIDP_STATUS_SUCCESS {
            return None;
        }
        let mut axes = Vec::new();
        let cap_count = (caps.NumberInputValueCaps as usize).min(64);
        if cap_count > 0 {
            let mut vcaps = vec![HIDP_VALUE_CAPS::default(); cap_count];
            let mut len = cap_count as u16;
            if unsafe { HidP_GetValueCaps(HidP_Input, vcaps.as_mut_ptr(), &mut len, pp) }
                == HIDP_STATUS_SUCCESS
            {
                for cap in &vcaps[..(len as usize).min(vcaps.len())] {
                    if cap.UsagePage != HID_PAGE_GENERIC_DESKTOP {
                        continue;
                    }
                    if cap.IsRange.as_bool() {
                        let umin = unsafe { cap.Anonymous.Range.UsageMin };
                        let umax = unsafe { cap.Anonymous.Range.UsageMax };
                        for usage in umin..=umax {
                            if (0x30..=0x39).contains(&usage) && axes.len() < 16 {
                                axes.push(AxisSpec {
                                    usage,
                                    logical_min: cap.LogicalMin,
                                    logical_max: cap.LogicalMax,
                                });
                            }
                        }
                    } else {
                        let usage = unsafe { cap.Anonymous.NotRange.Usage };
                        if (0x30..=0x39).contains(&usage) && axes.len() < 16 {
                            axes.push(AxisSpec {
                                usage,
                                logical_min: cap.LogicalMin,
                                logical_max: cap.LogicalMax,
                            });
                        }
                    }
                }
            }
        }
        let prev_axes = vec![0i64; axes.len()];
        Some(HidDeviceState {
            preparsed,
            axes,
            prev_axes,
            has_prev: false,
        })
    }

    fn seed_connected_hid_devices() {
        let mut count: u32 = 0;
        let item_size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        if unsafe { GetRawInputDeviceList(None, &mut count, item_size) } == u32::MAX || count == 0 {
            return;
        }
        let capped = (count as usize).min(256);
        let mut list = vec![RAWINPUTDEVICELIST::default(); capped];
        let mut actual = capped as u32;
        let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut actual, item_size) };
        if got == u32::MAX {
            return;
        }
        RAW_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            for dev in &list[..(got as usize).min(list.len())] {
                if dev.dwType == RIM_TYPEHID && is_hid_controller(dev.hDevice) {
                    st.connected_handles.insert(dev.hDevice.0 as isize);
                }
            }
            RAW_HID_CONNECTED.store(st.connected_handles.len(), Ordering::Release);
        });
    }

    #[repr(align(8))]
    struct AlignedRawBuf([u8; 4096]);

    fn handle_raw_input(lparam: LPARAM) {
        let hraw = HRAWINPUT(lparam.0 as *mut c_void);
        let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        let mut cb_size: u32 = 0;
        let r0 = unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut cb_size, header_size) };
        if r0 == u32::MAX || cb_size < header_size || cb_size as usize > 4096 {
            return;
        }
        let mut buf = AlignedRawBuf([0u8; 4096]);
        let got = unsafe {
            GetRawInputData(
                hraw,
                RID_INPUT,
                Some(buf.0.as_mut_ptr() as *mut c_void),
                &mut cb_size,
                header_size,
            )
        };
        if got == u32::MAX || (got as usize) < std::mem::size_of::<RAWINPUTHEADER>() {
            return;
        }
        let raw = unsafe { &*(buf.0.as_ptr() as *const RAWINPUT) };
        if raw.header.dwType != RIM_TYPEHID.0 {
            return;
        }
        let hdev = raw.header.hDevice;
        let hdev_key = hdev.0 as isize;
        let (size_hid, count) = unsafe { (raw.data.hid.dwSizeHid as usize, raw.data.hid.dwCount as usize) };
        if size_hid == 0 || size_hid > 256 || count == 0 || count > 32 {
            return;
        }
        let data_offset = std::mem::size_of::<RAWINPUTHEADER>() + 8; // dwSizeHid (4) + dwCount (4)
        let Some(total_bytes) = size_hid.checked_mul(count) else {
            return;
        };
        if data_offset.saturating_add(total_bytes) > got as usize {
            return;
        }

        let mut active = false;
        RAW_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.connected_handles.insert(hdev_key) {
                RAW_HID_CONNECTED.store(st.connected_handles.len(), Ordering::Release);
            }
            if !st.devices.contains_key(&hdev_key) {
                if let Some(loaded) = load_hid_device_state(hdev) {
                    st.devices.insert(hdev_key, loaded);
                } else {
                    return;
                }
            }
            let Some(dev) = st.devices.get_mut(&hdev_key) else {
                return;
            };
            let pp = PHIDP_PREPARSED_DATA(dev.preparsed.as_ptr() as isize);
            let mut report_buf = [0u8; 256];
            let mut usages = [0u16; 32];
            for idx in 0..count {
                let start = data_offset + idx * size_hid;
                report_buf[..size_hid].copy_from_slice(&buf.0[start..start + size_hid]);
                let report_slice = &mut report_buf[..size_hid];

                // 1) Any pressed button counts as activity immediately.
                let mut ulen = usages.len() as u32;
                let status = unsafe {
                    HidP_GetUsages(
                        HidP_Input,
                        HID_PAGE_BUTTON,
                        0,
                        usages.as_mut_ptr(),
                        &mut ulen,
                        pp,
                        report_slice,
                    )
                };
                if status == HIDP_STATUS_SUCCESS && ulen > 0 {
                    active = true;
                }

                // 2) Standard joystick/gamepad axes quantized with coarse deadzone.
                let mut changed = false;
                for (ai, spec) in dev.axes.iter().enumerate() {
                    let mut val: u32 = 0;
                    let st_val = unsafe {
                        HidP_GetUsageValue(
                            HidP_Input,
                            HID_PAGE_GENERIC_DESKTOP,
                            0,
                            spec.usage,
                            &mut val,
                            pp,
                            report_slice,
                        )
                    };
                    if st_val == HIDP_STATUS_SUCCESS {
                        let bucket = quantize_hid_axis(val, spec.logical_min, spec.logical_max);
                        if dev.has_prev && dev.prev_axes[ai] != bucket {
                            changed = true;
                        }
                        dev.prev_axes[ai] = bucket;
                    }
                }
                if !dev.axes.is_empty() {
                    if dev.has_prev && changed {
                        active = true;
                    }
                    dev.has_prev = true;
                }
            }
        });

        if active {
            let ms = (monotonic_secs() * 1000.0).max(0.0) as u64;
            RAW_HID_LAST_ACTIVITY_MS.store(ms.saturating_add(1), Ordering::Release);
        }
    }

    unsafe extern "system" fn raw_hid_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_INPUT => {
                handle_raw_input(lparam);
                LRESULT(0)
            }
            WM_INPUT_DEVICE_CHANGE => {
                let hdev = HANDLE(lparam.0 as *mut c_void);
                let key = lparam.0;
                RAW_STATE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if wparam.0 as u32 == GIDC_ARRIVAL {
                        if is_hid_controller(hdev) {
                            st.connected_handles.insert(key);
                        }
                    } else if wparam.0 as u32 == GIDC_REMOVAL {
                        st.connected_handles.remove(&key);
                        st.devices.remove(&key);
                    }
                    RAW_HID_CONNECTED.store(st.connected_handles.len(), Ordering::Release);
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn ensure_raw_hid_started() {
        RAW_HID_STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("hp-raw-gamepad".to_string())
                .spawn(|| unsafe {
                    let hinstance = GetModuleHandleW(None).unwrap_or_default();
                    let class_name: Vec<u16> = "HyggerRawGamepadWnd\0".encode_utf16().collect();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(raw_hid_wnd_proc),
                        hInstance: hinstance.into(),
                        lpszClassName: PCWSTR(class_name.as_ptr()),
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&wc);
                    let Ok(hwnd) = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        PCWSTR::null(),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        None,
                        hinstance,
                        None,
                    ) else {
                        return;
                    };
                    let devices = [
                        RAWINPUTDEVICE {
                            usUsagePage: HID_PAGE_GENERIC_DESKTOP,
                            usUsage: HID_USAGE_JOYSTICK,
                            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                            hwndTarget: hwnd,
                        },
                        RAWINPUTDEVICE {
                            usUsagePage: HID_PAGE_GENERIC_DESKTOP,
                            usUsage: HID_USAGE_GAMEPAD,
                            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                            hwndTarget: hwnd,
                        },
                    ];
                    if RegisterRawInputDevices(
                        &devices,
                        std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                    )
                    .is_err()
                    {
                        return;
                    }
                    seed_connected_hid_devices();
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, hwnd, 0, 0).as_bool() {
                        DispatchMessageW(&msg);
                    }
                });
        });
    }

    #[derive(Clone)]
    struct GamepadTracker {
        xinput_packets: HashMap<u32, u32>,
        xinput_last_activity: Option<f64>,
    }

    static TRACKER: LazyLock<Mutex<GamepadTracker>> = LazyLock::new(|| {
        Mutex::new(GamepadTracker {
            xinput_packets: HashMap::new(),
            xinput_last_activity: None,
        })
    });

    fn gamepad_is_active(gp: &XInputGamepad) -> bool {
        if gp.w_buttons != 0 {
            return true;
        }
        if gp.b_left_trigger > XINPUT_TRIGGER_DEADZONE
            || gp.b_right_trigger > XINPUT_TRIGGER_DEADZONE
        {
            return true;
        }
        (gp.s_thumb_lx as i32).abs() > XINPUT_STICK_DEADZONE
            || (gp.s_thumb_ly as i32).abs() > XINPUT_STICK_DEADZONE
            || (gp.s_thumb_rx as i32).abs() > XINPUT_STICK_DEADZONE
            || (gp.s_thumb_ry as i32).abs() > XINPUT_STICK_DEADZONE
    }

    pub fn gamepad_idle_seconds() -> Option<f64> {
        ensure_raw_hid_started();

        // Driver calls and lazy DLL loading can stall independently of the caller.
        let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let now = monotonic_secs();
        let mut connected = false;
        let mut active_now = false;

        if let Some(xinput_fn) = *XINPUT_FN {
            let mut state = XInputState::default();
            for slot in 0..4u32 {
                let res = unsafe { xinput_fn(slot, &mut state) };
                if res != 0 {
                    tracker.xinput_packets.remove(&slot);
                    continue;
                }
                connected = true;
                let pkt = state.dw_packet_number;
                let prev = tracker.xinput_packets.insert(slot, pkt);
                if gamepad_is_active(&state.gamepad) || prev.is_some_and(|p| p != pkt) {
                    active_now = true;
                }
            }
        }

        if active_now {
            tracker.xinput_last_activity = Some(now);
        }
        let xinput_last = {
            let mut current = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
            tracker.xinput_last_activity =
                match (current.xinput_last_activity, tracker.xinput_last_activity) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            *current = tracker;
            current.xinput_last_activity
        };

        let raw_connected = RAW_HID_CONNECTED.load(Ordering::Acquire) > 0;
        let raw_last = match RAW_HID_LAST_ACTIVITY_MS.load(Ordering::Acquire) {
            0 => None,
            v => Some((v - 1) as f64 / 1000.0),
        };

        if !connected && !raw_connected {
            return None;
        }
        let last_activity = match (xinput_last, raw_last) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        Some(last_activity.map_or(3600.0, |last| (now - last).max(0.0)))
    }
}

#[cfg(test)]
mod gamepad_tests {
    use super::quantize_hid_axis;

    #[test]
    fn hid_axis_quantize_ignores_micro_jitter_and_detects_deflection() {
        // 16-bit stick [0..65535]: center ~32768 with +/-200 jitter stays in same bucket
        let c0 = quantize_hid_axis(32768, 0, 65535);
        let c1 = quantize_hid_axis(32900, 0, 65535);
        assert_eq!(c0, c1);
        // Real stick tilt changes bucket
        let tilted = quantize_hid_axis(55000, 0, 65535);
        assert_ne!(c0, tilted);
        // Small discrete hat switch [0..7] keeps exact values
        assert_eq!(quantize_hid_axis(3, 0, 7), 3);
        assert_ne!(quantize_hid_axis(3, 0, 7), quantize_hid_axis(4, 0, 7));
    }

    #[cfg(windows)]
    #[test]
    fn effective_idle_never_loads_legacy_dinput_dll() {
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        let _ = super::effective_idle_seconds();
        let dinput: Vec<u16> = "DINPUT.DLL\0".encode_utf16().collect();
        let loaded = unsafe { GetModuleHandleW(PCWSTR(dinput.as_ptr())) }.is_ok();
        assert!(
            !loaded,
            "gamepad_idle_seconds must never load legacy DINPUT.DLL (winmm!joyGetPosEx)"
        );
    }
}

/// Seconds since last XInput or DirectInput/HID controller activity, or `None` if none connected.
pub fn gamepad_idle_seconds() -> Option<f64> {
    #[cfg(windows)]
    {
        gamepad_win::gamepad_idle_seconds()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Minimum of keyboard/mouse idle and gamepad idle.
pub fn effective_idle_seconds() -> f64 {
    let kb = get_idle_seconds();
    match gamepad_idle_seconds() {
        None => kb,
        Some(pad) => kb.min(pad),
    }
}

// ====================== FOLDER HELPERS ======================

/// True when `path` is inside `folder` (0 = same folder, 1 = `bin\`, ... up to `max_depth`).
pub fn is_under(path: &Path, folder: &Path, max_depth: usize) -> bool {
    let p_str = path.to_string_lossy();
    let f_str = folder.to_string_lossy();
    if p_str.is_empty() || f_str.is_empty() {
        return false;
    }
    let sep = std::path::MAIN_SEPARATOR;
    let norm = |s: &str| {
        s.replace('/', &sep.to_string())
            .replace('\\', &sep.to_string())
            .to_lowercase()
            .trim_end_matches(sep)
            .to_string()
    };
    let p = norm(&p_str);
    let f = norm(&f_str);
    if f.is_empty() {
        return false;
    }
    let prefix = format!("{f}{sep}");
    let Some(rest) = p.strip_prefix(&prefix) else {
        return false;
    };
    rest.matches(sep).count() <= max_depth
}

/// Lowercased names of `.exe` files inside `folder` (up to `max_depth = 2`, `limit = 400`),
/// cached per folder and invalidated by folder mtime or `max_age` (default `600.0` s).
pub fn folder_exe_names(
    folder: &Path,
    max_depth: usize,
    limit: usize,
    max_age: f64,
) -> Arc<HashSet<String>> {
    let key = folder.to_string_lossy().to_lowercase();
    if key.is_empty() {
        return Arc::new(HashSet::new());
    }
    let now = monotonic_secs();
    let Ok(mtime) = std::fs::metadata(folder).and_then(|m| m.modified()) else {
        return Arc::new(HashSet::new());
    };

    {
        let cache = FOLDER_EXE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&key) {
            if hit.mtime == mtime && (now - hit.stamp) < max_age {
                return Arc::clone(&hit.names);
            }
        }
    }

    let mut names = HashSet::new();
    fn scan(dir: &Path, depth: usize, max_depth: usize, limit: usize, names: &mut HashSet<String>) {
        if depth > max_depth || names.len() >= limit {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if names.len() >= limit {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.ends_with(".exe") {
                    names.insert(name);
                }
            } else if ft.is_dir() && depth < max_depth {
                scan(&entry.path(), depth + 1, max_depth, limit, names);
            }
        }
    }

    scan(folder, 0, max_depth, limit, &mut names);
    let arc_names = Arc::new(names);
    let mut cache = FOLDER_EXE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(
        key,
        FolderExeEntry {
            mtime,
            stamp: now,
            names: Arc::clone(&arc_names),
        },
    );
    arc_names
}

pub fn folder_exe_names_default(folder: &Path) -> Arc<HashSet<String>> {
    folder_exe_names(folder, 2, 400, 600.0)
}

// ====================== PROCESS EXIT WAITER ======================

struct WaiterState {
    cancelled: bool,
    closed: bool,
    cancel_event_raw: isize,
}

/// Handle to a background `WaitForMultipleObjects` process-exit watcher.
/// Calling `cancel()` wakes the waiter thread immediately and closes all Win32 handles cleanly.
#[derive(Clone)]
pub struct ProcessExitWaiter {
    state: Arc<Mutex<WaiterState>>,
}

impl ProcessExitWaiter {
    pub fn cancel(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.cancelled = true;
        #[cfg(windows)]
        if !st.closed && st.cancel_event_raw != 0 {
            let ev = HANDLE(st.cancel_event_raw as *mut c_void);
            unsafe {
                let _ = SetEvent(ev);
            }
        }
    }
}

/// Invoke `callback()` the moment `pid` exits using `OpenProcess(SYNCHRONIZE)` +
/// `WaitForMultipleObjects` with a cancellable Win32 event handle (zero thread/handle leaks).
#[cfg(windows)]
pub fn wait_for_process_exit<F>(
    pid: u32,
    callback: F,
    timeout_ms: Option<u32>,
) -> Option<ProcessExitWaiter>
where
    F: FnOnce() + Send + 'static,
{
    if pid == 0 {
        return None;
    }
    let proc_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok()?;
    let cancel_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(ev) => ev,
        Err(_) => {
            unsafe {
                let _ = CloseHandle(proc_handle);
            }
            return None;
        }
    };

    let proc_raw = proc_handle.0 as isize;
    let event_raw = cancel_event.0 as isize;
    let ms = timeout_ms.unwrap_or(INFINITE);

    let state = Arc::new(Mutex::new(WaiterState {
        cancelled: false,
        closed: false,
        cancel_event_raw: event_raw,
    }));
    let state_clone = Arc::clone(&state);

    let spawned = std::thread::Builder::new()
        .name("proc-exit-wait".to_string())
        .spawn(move || {
            let handles = [
                HANDLE(proc_raw as *mut c_void),
                HANDLE(event_raw as *mut c_void),
            ];
            let wait_res = unsafe { WaitForMultipleObjects(&handles, false, ms) };

            let cancelled = {
                let mut st = state_clone.lock().unwrap_or_else(|e| e.into_inner());
                st.closed = true;
                st.cancel_event_raw = 0;
                st.cancelled
            };
            unsafe {
                let _ = CloseHandle(handles[0]);
                let _ = CloseHandle(handles[1]);
            }

            if !cancelled && wait_res == WAIT_OBJECT_0 {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
            }
        });

    if spawned.is_err() {
        unsafe {
            let _ = CloseHandle(proc_handle);
            let _ = CloseHandle(cancel_event);
        }
        return None;
    }

    Some(ProcessExitWaiter { state })
}

#[cfg(not(windows))]
pub fn wait_for_process_exit<F>(
    _pid: u32,
    _callback: F,
    _timeout_ms: Option<u32>,
) -> Option<ProcessExitWaiter>
where
    F: FnOnce() + Send + 'static,
{
    None
}
