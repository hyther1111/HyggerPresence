//! Hygger Presence - screenshot hotkey parsing, description, and foreground-only polling.
//!
//! 1:1 port of `hp2/hotkey.py` plus the foreground-only `GetAsyncKeyState` polling loop
//! and `game_in_foreground()` check from `hp2/ui.py` (`ScreenshotMixin`).

use crate::core::debug_log;
use crate::engine::{game_str, Engine};
use crate::screenshot::{capture_and_deliver, CaptureOptions, CaptureOutcome};
use crate::winapi;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ====================== CONSTANTS (VERBATIM FROM hp2/hotkey.py) ======================

pub const WM_HOTKEY: u32 = 0x0312;
pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;
pub const MOD_WIN: u32 = 8;
pub const MOD_NOREPEAT: u32 = 0x4000;

pub const POLL_INTERVAL_MS: u64 = 40;
pub const CAPTURE_DEBOUNCE_SECS: f64 = 0.4;

// ====================== PARSE & DESCRIBE ======================

pub fn key_name(vk: u32) -> String {
    if (0x70..=0x7B).contains(&vk) {
        return format!("F{}", vk - 0x70 + 1);
    }
    if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) {
        return char::from_u32(vk).unwrap_or('?').to_string();
    }
    match vk {
        0x2C => "PrintScreen".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        other => format!("0x{other:02X}"),
    }
}

/// Format `(modifiers, vk)` as a human-readable spec (`Ctrl+Alt+F12`, `PrintScreen`, etc.).
pub fn describe(modifiers: u32, key: u32) -> String {
    let mut parts = Vec::new();
    if (modifiers & MOD_CONTROL) != 0 {
        parts.push("Ctrl".to_string());
    }
    if (modifiers & MOD_ALT) != 0 {
        parts.push("Alt".to_string());
    }
    if (modifiers & MOD_SHIFT) != 0 {
        parts.push("Shift".to_string());
    }
    if (modifiers & MOD_WIN) != 0 {
        parts.push("Win".to_string());
    }
    parts.push(key_name(key));
    parts.join("+")
}

/// Parse a hotkey string (e.g. `"Ctrl+Shift+F9"`, `"PrintScreen"`, `"F12"`) into `(modifiers, vk)`.
pub fn parse(spec: &str) -> Option<(u32, u32)> {
    let parts: Vec<String> = spec
        .split('+')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut mods: u32 = 0;
    let mut key: Option<String> = None;
    for part in parts {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "meta" => mods |= MOD_WIN,
            _ => key = Some(part),
        }
    }
    let key = key?;
    if let Some(rest) = key.strip_prefix('f') {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(num) = rest.parse::<u32>() {
                if (1..=12).contains(&num) {
                    return Some((mods, 0x70 + num - 1));
                }
            }
        }
    }
    if key.len() == 1 {
        let ch = key.chars().next()?;
        if ch.is_ascii_alphanumeric() {
            let code = ch.to_ascii_uppercase() as u32;
            if (0x30..=0x39).contains(&code) || (0x41..=0x5A).contains(&code) {
                return Some((mods, code));
            }
        }
    }
    let named = match key.as_str() {
        "printscreen" => Some(0x2C),
        "insert" => Some(0x2D),
        "delete" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        _ => None,
    };
    named.map(|vk| (mods, vk))
}

// ====================== FOREGROUND CHECK & ASYNC KEY STATE ======================

/// True when the currently tracked game (or one of its child processes whose ancestor PID
/// is tracked) owns the Windows foreground window (`hp2/ui.py:6771-6793`).
pub fn game_in_foreground(engine: &Engine) -> bool {
    let Some(pid) = winapi::get_foreground_pid(3, 10) else {
        return false;
    };
    let Some(active_idx) = engine.active_game_index() else {
        return false;
    };
    let tracked = engine.pids_for_game(active_idx);
    if tracked.is_empty() {
        return false;
    }
    if tracked.contains(&pid) {
        return true;
    }
    let ancestors = winapi::get_ancestor_pids(pid, 12);
    ancestors.into_iter().any(|anc| tracked.contains(&anc))
}

#[cfg(windows)]
fn is_vk_down(vk: u32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn is_vk_down(_vk: u32) -> bool {
    false
}

fn is_combo_pressed(modifiers: u32, key: u32) -> bool {
    if !is_vk_down(key) {
        return false;
    }
    if (modifiers & MOD_CONTROL) != 0 && !is_vk_down(0x11) {
        return false;
    }
    if (modifiers & MOD_ALT) != 0 && !is_vk_down(0x12) {
        return false;
    }
    if (modifiers & MOD_SHIFT) != 0 && !is_vk_down(0x10) {
        return false;
    }
    if (modifiers & MOD_WIN) != 0 && !(is_vk_down(0x5B) || is_vk_down(0x5C)) {
        return false;
    }
    true
}

// ====================== HOTKEY SERVICE ======================

struct PollConfig {
    combo: Option<(u32, u32)>,
    game_running: bool,
}

/// Foreground-only screenshot hotkey poller.
///
/// Active ONLY while a tracked game is running and a hotkey is configured (40ms poll,
/// 0.4s capture debounce, verifies `game_in_foreground()` before capturing) so bare keys
/// are never swallowed system-wide (`hp2/ui.py:6933-6988`).
pub struct HotkeyService {
    engine: Arc<Mutex<Engine>>,
    state: Arc<(Mutex<PollConfig>, Condvar)>,
    stop: Arc<AtomicBool>,
    last_capture: Arc<Mutex<Option<Instant>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl HotkeyService {
    pub fn new(engine: Arc<Mutex<Engine>>) -> Arc<Self> {
        let initial_combo = {
            let eng = engine.lock().unwrap_or_else(|e| e.into_inner());
            eng.config
                .get("screenshot")
                .and_then(|s| s.get("hotkey"))
                .and_then(|h| h.as_str())
                .and_then(parse)
        };
        Arc::new(Self {
            engine,
            state: Arc::new((
                Mutex::new(PollConfig {
                    combo: initial_combo,
                    game_running: false,
                }),
                Condvar::new(),
            )),
            stop: Arc::new(AtomicBool::new(false)),
            last_capture: Arc::new(Mutex::new(None)),
            thread: Mutex::new(None),
        })
    }

    /// Update configured hotkey spec (e.g. from Settings) and wake the poll loop.
    pub fn set_hotkey_spec(&self, spec: &str) {
        let parsed = parse(spec);
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.combo = parsed;
        cvar.notify_one();
    }

    /// Notify whether a tracked game is currently running.
    pub fn set_game_running(&self, running: bool) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.game_running != running {
            st.game_running = running;
            cvar.notify_one();
        }
    }

    /// Trigger a foreground game screenshot (enforcing 0.4s debounce + `game_in_foreground()`).
    pub fn trigger_capture<F>(&self, on_saved: F) -> bool
    where
        F: FnOnce(Result<CaptureOutcome, String>) + Send + 'static,
    {
        {
            let mut last = self.last_capture.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if let Some(prev) = *last {
                let elapsed = now.duration_since(prev).as_secs_f64();
                if elapsed < CAPTURE_DEBOUNCE_SECS {
                    debug_log(&format!(
                        "capture ignored: {elapsed:.2}s after the previous one"
                    ));
                    return false;
                }
            }
            *last = Some(now);
        }

        let (in_fg, title, opts) = {
            let eng = self.engine.lock().unwrap_or_else(|e| e.into_inner());
            let fg = game_in_foreground(&eng);
            let title = eng
                .active_game()
                .map(|g| {
                    let orig = game_str(g, "original").trim();
                    if !orig.is_empty() {
                        orig.to_string()
                    } else {
                        game_str(g, "title").trim().to_string()
                    }
                })
                .unwrap_or_default();
            let opts = CaptureOptions::from_config(&eng.config);
            (fg, title, opts)
        };

        if !in_fg {
            return false;
        }
        capture_and_deliver(title, opts, on_saved)
    }

    /// Start the background hotkey polling thread.
    pub fn start<F>(self: &Arc<Self>, on_captured: F)
    where
        F: Fn(Result<CaptureOutcome, String>) + Send + Sync + 'static,
    {
        self.stop.store(false, Ordering::SeqCst);
        let svc = Arc::clone(self);
        let stop = Arc::clone(&self.stop);
        let on_captured = Arc::new(on_captured);

        if let Ok(handle) = std::thread::Builder::new()
            .name("hp-hotkey-poll".to_string())
            .spawn(move || {
                let mut was_pressed = false;
                while !stop.load(Ordering::SeqCst) {
                    let active_combo = {
                        let (lock, cvar) = &*svc.state;
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while !stop.load(Ordering::SeqCst)
                            && (!st.game_running || st.combo.is_none())
                        {
                            was_pressed = false;
                            st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        st.combo
                    };

                    if let Some((mods, vk)) = active_combo {
                        let pressed = is_combo_pressed(mods, vk);
                        if pressed && !was_pressed {
                            let cb = Arc::clone(&on_captured);
                            let _ = svc.trigger_capture(move |res| cb(res));
                        }
                        was_pressed = pressed;
                    } else {
                        was_pressed = false;
                    }

                    std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                }
            })
        {
            *self.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }
    }

    pub fn stop(&self) {
        {
            // Serialize with the predicate check so shutdown cannot miss a wake.
            let (lock, cvar) = &*self.state;
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            self.stop.store(true, Ordering::SeqCst);
            cvar.notify_all();
        }
        if let Some(handle) = self
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}
