//! Single-instance Win32 named mutex, broadcast wake message, and CLI flags.
//!
//! 1:1 port of `main.py:_claim_single_instance()`, `_wake_running_copy()`,
//! `--tray`/`--minimized` handling, and `hp2/winframe.py:show_window_message()` /
//! `notify_running_copy()`.

use std::sync::atomic::{AtomicU32, Ordering};

pub const SINGLE_INSTANCE_MUTEX: &str = "Local\\HyggerPresence_SingleInstance";
pub const SHOW_WINDOW_MESSAGE_NAME: &str = "HyggerPresence_ShowWindow";
pub const MAIN_WINDOW_TITLE: &str = "Hygger Presence";

/// Command-line launch flags (`--tray` / `--minimized`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchOptions {
    pub start_in_tray: bool,
}

impl LaunchOptions {
    pub fn from_env() -> Self {
        Self::from_args(std::env::args())
    }

    pub fn from_args<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let start_in_tray = args
            .into_iter()
            .any(|a| matches!(a.as_ref(), "--tray" | "--minimized"));
        Self { start_in_tray }
    }
}

/// Result of attempting to claim the single-instance mutex.
#[derive(Debug)]
pub enum SingleInstanceStatus {
    /// This process owns the mutex; keep the guard alive until process exit.
    Acquired(InstanceGuard),
    /// Another copy of Hygger Presence is already running (`ERROR_ALREADY_EXISTS`).
    AlreadyExists,
    /// Mutex creation failed unexpectedly (proceed without blocking launch, matching Python).
    Unavailable,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Mutex;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow, ShowWindow,
        HWND_BROADCAST, SW_RESTORE, WM_NCDESTROY,
    };

    /// Owned handle to the Win32 named mutex. Closed on drop.
    #[derive(Debug)]
    pub struct InstanceGuard {
        raw: isize,
    }

    // Win32 mutex handles are process-wide kernel objects safe to hold across threads.
    unsafe impl Send for InstanceGuard {}
    unsafe impl Sync for InstanceGuard {}

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if self.raw != 0 {
                unsafe {
                    let _ = CloseHandle(HANDLE(self.raw as *mut core::ffi::c_void));
                }
                self.raw = 0;
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn claim_named_mutex(name: &str) -> SingleInstanceStatus {
        let wide = to_wide_null(name);
        unsafe {
            match CreateMutexW(None, false, PCWSTR(wide.as_ptr())) {
                Ok(handle) => {
                    if handle.is_invalid() {
                        return SingleInstanceStatus::Unavailable;
                    }
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        return SingleInstanceStatus::AlreadyExists;
                    }
                    SingleInstanceStatus::Acquired(InstanceGuard {
                        raw: handle.0 as isize,
                    })
                }
                Err(_) => SingleInstanceStatus::Unavailable,
            }
        }
    }

    static SHOW_MESSAGE_ID: AtomicU32 = AtomicU32::new(0);

    pub fn show_window_message() -> u32 {
        let cached = SHOW_MESSAGE_ID.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        let wide = to_wide_null(SHOW_WINDOW_MESSAGE_NAME);
        let msg = unsafe { RegisterWindowMessageW(PCWSTR(wide.as_ptr())) };
        if msg != 0 {
            SHOW_MESSAGE_ID.store(msg, Ordering::Relaxed);
        }
        msg
    }

    /// Broadcast `HyggerPresence_ShowWindow` to all top-level windows (including hidden-to-tray).
    pub fn notify_running_copy() -> bool {
        let msg = show_window_message();
        if msg == 0 {
            return false;
        }
        unsafe { PostMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0)).is_ok() }
    }

    /// Ask the running copy to show its window, with `FindWindowW` + `SW_RESTORE` +
    /// `SetForegroundWindow` fallback. Exact 1:1 port of `main.py:_wake_running_copy()`.
    pub fn wake_running_copy() -> bool {
        if notify_running_copy() {
            return true;
        }
        let title_wide = to_wide_null(MAIN_WINDOW_TITLE);
        unsafe {
            if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title_wide.as_ptr())) {
                if !hwnd.0.is_null() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(hwnd);
                    return true;
                }
            }
        }
        false
    }

    // ---- Main-window subclass to receive the broadcast wake message ----
    // Uses Comctl32 SetWindowSubclass / DefSubclassProc with a dedicated subclass ID so
    // single_instance, winframe, and Tauri's internal WndProc chain cleanly without clobbering.

    const WAKE_SUBCLASS_ID: usize = 0x4850_1001;

    type WakeCallback = std::sync::Arc<dyn Fn() + Send + Sync + 'static>;

    struct SubclassState {
        hwnd: isize,
        wake_msg: u32,
        on_wake: WakeCallback,
    }

    static SUBCLASS_STATE: Mutex<Option<SubclassState>> = Mutex::new(None);

    unsafe extern "system" fn wake_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uid_subclass: usize,
        _ref_data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(wake_subclass_proc), uid_subclass);
            let mut guard = SUBCLASS_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_some_and(|st| st.hwnd == hwnd.0 as isize) {
                *guard = None;
            }
            drop(guard);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }

        let callback = {
            let guard = SUBCLASS_STATE.lock().unwrap_or_else(|e| e.into_inner());
            match *guard {
                Some(ref st)
                    if st.hwnd == hwnd.0 as isize && msg != 0 && msg == st.wake_msg =>
                {
                    Some(std::sync::Arc::clone(&st.on_wake))
                }
                _ => None,
            }
        };

        if let Some(cb) = callback {
            // Invoke callback outside lock to prevent deadlocks if callback interacts with HWND.
            cb();
            return LRESULT(0);
        }

        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    /// Subclass the main HWND via `SetWindowSubclass` so receiving `HyggerPresence_ShowWindow`
    /// restores the window without clobbering other subclasses (`winframe` or Tauri/tao).
    pub fn install_wake_listener<F>(hwnd_raw: isize, on_wake: F) -> bool
    where
        F: Fn() + Send + Sync + 'static,
    {
        if hwnd_raw == 0 {
            return false;
        }
        let wake_msg = show_window_message();
        if wake_msg == 0 {
            return false;
        }
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        {
            let mut guard = SUBCLASS_STATE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(SubclassState {
                hwnd: hwnd_raw,
                wake_msg,
                on_wake: std::sync::Arc::new(on_wake),
            });
        }
        let ok = unsafe {
            SetWindowSubclass(hwnd, Some(wake_subclass_proc), WAKE_SUBCLASS_ID, 0).as_bool()
        };
        if !ok {
            let mut guard = SUBCLASS_STATE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        ok
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    #[derive(Debug)]
    pub struct InstanceGuard;

    pub fn claim_named_mutex(_name: &str) -> SingleInstanceStatus {
        SingleInstanceStatus::Acquired(InstanceGuard)
    }

    pub fn show_window_message() -> u32 {
        0
    }

    pub fn notify_running_copy() -> bool {
        false
    }

    pub fn wake_running_copy() -> bool {
        false
    }

    pub fn install_wake_listener<F>(_hwnd_raw: isize, _on_wake: F) -> bool
    where
        F: Fn() + Send + Sync + 'static,
    {
        false
    }
}

pub use imp::{
    claim_named_mutex, install_wake_listener, notify_running_copy, show_window_message,
    wake_running_copy, InstanceGuard,
};

/// Claim the application single-instance mutex `Local\HyggerPresence_SingleInstance`.
pub fn claim_single_instance() -> SingleInstanceStatus {
    claim_named_mutex(SINGLE_INSTANCE_MUTEX)
}
