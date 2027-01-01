//! System tray icon, dynamic update badge dot, custom themed frameless popup menu,
//! and window lifecycle.
//!
//! Replaces the plain native Win32 tray menu with a custom themed, fixed-width frameless
//! Tauri WebView2 popup window positioned cleanly above the Windows taskbar and clamped
//! inside the active monitor's work area.

use crate::core::{APP_DIR, BUNDLE_DIR};
use crate::winframe;
use crate::AppState;
use image::imageops::FilterType;
use serde::Serialize;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

pub const TRAY_ID: &str = "hygger-tray";
pub const TRAY_MENU_LABEL: &str = "tray_menu";

/// Fixed logical width of the tray popup window (`264px` menu card + `10px` transparent shadow gutter on each side).
pub const TRAY_MENU_WINDOW_W: f64 = 284.0;
pub const TRAY_MENU_DEFAULT_H: f64 = 236.0;

const EMBEDDED_ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");

#[derive(Debug, Clone, Default)]
struct TrayBadgeState {
    enabled: bool,
    tooltip: String,
    update_version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrayMenuLabels {
    pub menu_label: String,
    pub toggle: String,
    pub presence: String,
    pub record_time: String,
    pub update: String,
    pub quit: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrayMenuState {
    pub theme: String,
    pub m3e_seed: String,
    pub win_visible: bool,
    pub status_state: String,
    pub status_label: String,
    pub game_title: String,
    pub presence_on: bool,
    pub record_time_on: bool,
    pub pending_update: bool,
    pub open_seq: u64,
    pub labels: TrayMenuLabels,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TrayAppliedState {
    badge_shown: Option<bool>,
    tooltip: Option<String>,
}

/// Pure diff check so `TrayController::refresh` skips redundant Win32 `CreateIcon` /
/// `Shell_NotifyIconW` calls on the UI thread when icon & tooltip are unchanged.
pub(crate) fn tray_updates_needed(
    registered: bool,
    last_badge: Option<bool>,
    last_tooltip: Option<&str>,
    show_badge: bool,
    tooltip: &str,
) -> (bool, bool) {
    let need_icon = !registered || last_badge != Some(show_badge);
    let need_tip = !registered || last_tooltip != Some(tooltip);
    (need_icon, need_tip)
}

pub struct TrayController {
    tray: Mutex<Option<TrayIcon>>,
    registered: AtomicBool,
    badge: Mutex<TrayBadgeState>,
    applied: Mutex<TrayAppliedState>,
    open_seq: AtomicU64,
    last_anchor: Mutex<Option<(i32, i32)>>,
}

impl TrayController {
    pub fn new() -> Self {
        Self {
            tray: Mutex::new(None),
            registered: AtomicBool::new(false),
            badge: Mutex::new(TrayBadgeState::default()),
            applied: Mutex::new(TrayAppliedState::default()),
            open_seq: AtomicU64::new(0),
            last_anchor: Mutex::new(None),
        }
    }

    pub fn is_available(&self) -> bool {
        self.registered.load(Ordering::Acquire)
            && self
                .tray
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    pub fn set_badge(
        &self,
        app: &AppHandle,
        enabled: bool,
        tooltip: &str,
        update_version: Option<&str>,
    ) {
        {
            let mut b = self.badge.lock().unwrap_or_else(|e| e.into_inner());
            b.enabled = enabled;
            b.tooltip = tooltip.to_string();
            if let Some(v) = update_version {
                b.update_version = v.to_string();
            }
        }
        self.refresh(app);
    }

    pub fn menu_state(&self, app: &AppHandle) -> TrayMenuState {
        let state = app.state::<AppState>();
        let (theme, m3e_seed, presence_on, record_time_on, preview, error) =
            state.engine_service.engine.call(|eng| {
            let theme = eng
                .config
                .get("theme")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("dark")
                .to_string();
            let seed = eng
                .config
                .get("m3e_seed")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("#7c9cff")
                .to_string();
            (theme, seed, eng.presence_enabled, eng.record_time, eng.preview.clone(), !eng.last_error.is_empty())
        });
        let (status_state, status_label, game_title) = if let Some(ref preview) = preview {
                let st = preview.status.as_str();
                let st_tr = if st.is_empty() {
                    "\u{2014}".to_string()
                } else {
                    state.i18n.tr(st)
                };
                (st.to_string(), st_tr, preview.title.clone())
            } else if error {
                (
                    "Error".to_string(),
                    state.i18n.tr("Detection error"),
                    String::new(),
                )
            } else {
                (
                    "Waiting".to_string(),
                    state.i18n.tr("Waiting for a game\u{2026}"),
                    String::new(),
                )
            };

        let pending_update = state.pending_update.get().is_some();
        let win_visible = app
            .get_webview_window("main")
            .map(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
            .unwrap_or(false);

        let labels = TrayMenuLabels {
            menu_label: state.i18n.tr("Hygger Presence Tray Menu"),
            toggle: if win_visible {
                state.i18n.tr("Hide")
            } else {
                state.i18n.tr("Open")
            },
            presence: if presence_on {
                state.i18n.tr("Presence: ON")
            } else {
                state.i18n.tr("Presence: OFF")
            },
            record_time: if record_time_on {
                state.i18n.tr("Record Time: ON")
            } else {
                state.i18n.tr("Record Time: OFF")
            },
            update: state.i18n.tr("Restart to install the update"),
            quit: state.i18n.tr("Quit"),
        };

        TrayMenuState {
            theme,
            m3e_seed,
            win_visible,
            status_state,
            status_label,
            game_title,
            presence_on,
            record_time_on,
            pending_update,
            open_seq: self.open_seq.load(Ordering::Acquire),
            labels,
        }
    }

    pub fn refresh(&self, app: &AppHandle) {
        let tray_opt = self
            .tray
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(tray) = tray_opt else {
            return;
        };

        let state = app.state::<AppState>();
        let menu_state = self.menu_state(app);

        let badge = self
            .badge
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let show_badge = badge.enabled || menu_state.pending_update;

        // Live-sync the custom tray popup if it exists
        if let Some(menu_win) = app.get_webview_window(TRAY_MENU_LABEL) {
            if menu_win.is_visible().unwrap_or(false) {
                let _ = app.emit_to(TRAY_MENU_LABEL, "tray://state", &menu_state);
            }
        }

        // Build tooltip matching `hp2/ui.py:12655-12680` before deciding whether Win32
        // Shell_NotifyIconW updates are actually needed on the UI thread.
        let tip = if show_badge && !badge.tooltip.is_empty() {
            format!("Hygger Presence \u{2013} {}", badge.tooltip)
        } else {
            let mut lines = vec![
                "Hygger Presence".to_string(),
                menu_state.labels.presence.clone(),
            ];
            if menu_state.pending_update {
                if !badge.update_version.is_empty() {
                    lines.push(
                        state
                            .i18n
                            .tr("Update %s ready")
                            .replace("%s", &badge.update_version),
                    );
                } else {
                    lines.push(state.i18n.tr("An update is ready"));
                }
            }
            lines.join("\n")
        };

        let (need_icon, need_tip) = {
            let applied = self.applied.lock().unwrap_or_else(|e| e.into_inner());
            tray_updates_needed(
                self.registered.load(Ordering::Acquire),
                applied.badge_shown,
                applied.tooltip.as_deref(),
                show_badge,
                &tip,
            )
        };

        // Update icon (normal vs red-dot badged) only when changed or recovering registration
        if need_icon {
            let (rgba, w, h) = if show_badge {
                badged_app_icon_rgba()
            } else {
                base_app_icon_rgba()
            };
            match tray.set_icon(Some(Image::new_owned(rgba, w, h))) {
                Ok(()) => {
                    self.applied.lock().unwrap_or_else(|e| e.into_inner()).badge_shown =
                        Some(show_badge);
                    if !self.registered.swap(true, Ordering::AcqRel) {
                        crate::core::debug_log(
                            "Explorer accepted tray icon update (including overflow)",
                        );
                    }
                }
                Err(e) => {
                    self.registered.store(false, Ordering::Release);
                    *self.applied.lock().unwrap_or_else(|e| e.into_inner()) =
                        TrayAppliedState::default();
                    crate::core::debug_log(&format!("tray icon update failed: {e}"));
                }
            }
        }

        // Update tooltip only when changed (avoids redundant synchronous Shell_NotifyIconW calls)
        if need_tip {
            if tray.set_tooltip(Some(&tip)).is_ok() {
                self.applied.lock().unwrap_or_else(|e| e.into_inner()).tooltip = Some(tip);
            } else {
                self.applied.lock().unwrap_or_else(|e| e.into_inner()).tooltip = None;
            }
        }
    }
}

impl Default for TrayController {
    fn default() -> Self {
        Self::new()
    }
}

/// Read raw bytes of `icon.ico` from APP_DIR, BUNDLE_DIR, or the compiled-in fallback.
pub fn load_icon_ico_bytes() -> Vec<u8> {
    let mut candidates: Vec<PathBuf> = vec![
        APP_DIR.join("icon.ico"),
        BUNDLE_DIR.join("icon.ico"),
        BUNDLE_DIR.join("icons").join("icon.ico"),
    ];
    if let Some(parent) = APP_DIR.parent() {
        candidates.push(parent.join("icon.ico"));
    }
    for path in candidates {
        if path.exists() {
            if let Ok(bytes) = std::fs::read(&path) {
                if image::load_from_memory(&bytes).is_ok() {
                    crate::core::debug_log(&format!("tray icon source: {}", path.display()));
                    return bytes;
                }
            }
        }
    }
    crate::core::debug_log("tray icon source: embedded icons/icon.ico");
    EMBEDDED_ICON_ICO.to_vec()
}

/// Cached 32×32 RGBA pixels for the base app icon.
pub fn base_app_icon_rgba() -> (Vec<u8>, u32, u32) {
    static BASE: OnceLock<(Vec<u8>, u32, u32)> = OnceLock::new();
    BASE.get_or_init(|| decode_ico_rgba(32)).clone()
}

/// Cached 32×32 RGBA pixels for the badged app icon (update waiting red dot).
pub fn badged_app_icon_rgba() -> (Vec<u8>, u32, u32) {
    static BADGED: OnceLock<(Vec<u8>, u32, u32)> = OnceLock::new();
    BADGED
        .get_or_init(|| {
            let (base, w, h) = base_app_icon_rgba();
            let badged = draw_update_badge(&base, w, h);
            (badged, w, h)
        })
        .clone()
}

/// Decode `icon.ico` to `size × size` RGBA8 pixels.
pub fn decode_ico_rgba(size: u32) -> (Vec<u8>, u32, u32) {
    let bytes = load_icon_ico_bytes();
    if let Ok(img) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Ico)
        .or_else(|_| image::load_from_memory(&bytes))
    {
        let resized = img
            .resize_exact(size, size, FilterType::Lanczos3)
            .to_rgba8();
        return (resized.into_raw(), size, size);
    }
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for px in rgba.chunks_exact_mut(4) {
        px[0] = 0x5b;
        px[1] = 0x8d;
        px[2] = 0xef;
        px[3] = 0xff;
    }
    (rgba, size, size)
}

/// Paint the exact red badge dot with white ring in the bottom-right corner (`hp2/ui.py:12628-12647`).
/// Uses 4×4 supersampling for clean anti-aliasing.
pub fn draw_update_badge(base_rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = base_rgba.to_vec();
    let size = width.min(height) as f32;
    let dot = (size * 0.38).max(6.0);
    let margin = size * 0.04;
    let stroke = (size * 0.07).max(1.0);

    let cx = (width as f32) - margin - dot * 0.5;
    let cy = (height as f32) - margin - dot * 0.5;
    let r_outer = dot * 0.5 + stroke * 0.5;
    let r_inner = (dot * 0.5 - stroke * 0.5).max(1.0);

    let r_outer_sq = r_outer * r_outer;
    let r_inner_sq = r_inner * r_inner;

    for y in 0..height {
        for x in 0..width {
            let mut red_hits = 0u32;
            let mut white_hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) * 0.25;
                    let py = y as f32 + (sy as f32 + 0.5) * 0.25;
                    let dx = px - cx;
                    let dy = py - cy;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= r_inner_sq {
                        red_hits += 1;
                    } else if d2 <= r_outer_sq {
                        white_hits += 1;
                    }
                }
            }
            let total_hits = red_hits + white_hits;
            if total_hits == 0 {
                continue;
            }
            let cov = total_hits as f32 / 16.0;
            let red_w = red_hits as f32 / total_hits as f32;
            let white_w = white_hits as f32 / total_hits as f32;
            let sr = 229.0 * red_w + 255.0 * white_w;
            let sg = 72.0 * red_w + 255.0 * white_w;
            let sb = 77.0 * red_w + 255.0 * white_w;

            let idx = ((y * width + x) * 4) as usize;
            let da = out[idx + 3] as f32 / 255.0;
            let out_a = cov + da * (1.0 - cov);
            if out_a > 0.0001 {
                let dr = out[idx] as f32;
                let dg = out[idx + 1] as f32;
                let db = out[idx + 2] as f32;
                out[idx] = ((sr * cov + dr * da * (1.0 - cov)) / out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[idx + 1] = ((sg * cov + dg * da * (1.0 - cov)) / out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[idx + 2] = ((sb * cov + db * da * (1.0 - cov)) / out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

// ====================== CUSTOM FRAMELESS TRAY POPUP WINDOW ======================

#[cfg(windows)]
fn cursor_and_work_area(fallback: Option<(i32, i32)>) -> ((i32, i32), (i32, i32, i32, i32)) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut pt = POINT {
        x: fallback.map(|p| p.0).unwrap_or(0),
        y: fallback.map(|p| p.1).unwrap_or(0),
    };
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let r = mi.rcWork;
            return ((pt.x, pt.y), (r.left, r.top, r.right, r.bottom));
        }
    }
    ((pt.x, pt.y), (0, 0, 1920, 1040))
}

#[cfg(not(windows))]
fn cursor_and_work_area(fallback: Option<(i32, i32)>) -> ((i32, i32), (i32, i32, i32, i32)) {
    let pt = fallback.unwrap_or((1600, 960));
    (pt, (0, 0, 1920, 1040))
}

/// Clamp popup window top-left strictly inside monitor work area (above taskbar on Windows).
pub fn clamp_popup_position(
    cursor: (i32, i32),
    win_size: (i32, i32),
    work: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (cx, cy) = cursor;
    let (w, h) = win_size;
    let (wl, wt, wr, wb) = work;
    let pad = 6;

    // Anchor horizontally slightly left of cursor (or centered) and clamp inside work area
    let raw_x = cx - w / 2;
    let max_x = (wr - w - pad).max(wl + pad);
    let x = raw_x.clamp(wl + pad, max_x);

    // Prefer opening ABOVE the cursor (natural for bottom Windows taskbar); flip below if near top
    let above_y = cy - h - 4;
    let raw_y = if above_y >= wt + pad { above_y } else { cy + 6 };
    let max_y = (wb - h - pad).max(wt + pad);
    let y = raw_y.clamp(wt + pad, max_y);
    (x, y)
}

fn position_popup_window(win: &WebviewWindow, anchor: (i32, i32)) {
    let (_, work) = cursor_and_work_area(Some(anchor));
    let scale = win.scale_factor().unwrap_or(1.0);
    let (pw, ph) = win
        .outer_size()
        .map(|s| (s.width as i32, s.height as i32))
        .unwrap_or((
            (TRAY_MENU_WINDOW_W * scale).round() as i32,
            (TRAY_MENU_DEFAULT_H * scale).round() as i32,
        ));
    let (x, y) = clamp_popup_position(anchor, (pw, ph), work);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

fn ensure_tray_menu_window(app: &AppHandle) -> Option<WebviewWindow> {
    if let Some(existing) = app.get_webview_window(TRAY_MENU_LABEL) {
        return Some(existing);
    }

    let mut builder = WebviewWindowBuilder::new(
        app,
        TRAY_MENU_LABEL,
        WebviewUrl::App("index.html?tray_menu=1".into()),
    )
    .title("Hygger Presence Tray")
    .inner_size(TRAY_MENU_WINDOW_W, TRAY_MENU_DEFAULT_H)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .visible(false);

    if std::env::var("HYGGER_DATA_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        let wv_dir = crate::core::APP_DIR.join("webview");
        let _ = std::fs::create_dir_all(&wv_dir);
        builder = builder.data_directory(wv_dir);
    }

    match builder.build() {
        Ok(win) => {
            let win_clone = win.clone();
            win.on_window_event(move |ev| {
                if let WindowEvent::Focused(false) = ev {
                    let _ = win_clone.hide();
                }
            });
            Some(win)
        }
        Err(e) => {
            crate::core::debug_log(&format!("tray_menu window creation failed: {e}"));
            None
        }
    }
}

pub fn hide_tray_menu(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(TRAY_MENU_LABEL) {
        let _ = win.hide();
    }
}

pub fn resize_tray_menu(app: &AppHandle, logical_height: f64) {
    let clamped_h = logical_height.clamp(120.0, 420.0);
    if let Some(win) = app.get_webview_window(TRAY_MENU_LABEL) {
        let _ = win.set_size(LogicalSize::new(TRAY_MENU_WINDOW_W, clamped_h));
        let anchor = *app
            .state::<AppState>()
            .tray
            .last_anchor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(pt) = anchor {
            position_popup_window(&win, pt);
        }
    }
}

pub fn show_tray_menu(app: &AppHandle, click_pos: Option<(f64, f64)>) {
    let app_h = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (anchor, _) = cursor_and_work_area(click_pos.map(|(x, y)| (x.round() as i32, y.round() as i32)));

        let state = app_h.state::<AppState>();
        state.tray.open_seq.fetch_add(1, Ordering::AcqRel);
        *state
            .tray
            .last_anchor
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(anchor);

        let Some(win) = ensure_tray_menu_window(&app_h) else {
            return;
        };

        let payload = state.tray.menu_state(&app_h);
        let _ = app_h.emit_to(TRAY_MENU_LABEL, "tray://state", &payload);

        position_popup_window(&win, anchor);
        let _ = win.show();
        let _ = win.set_focus();
    });
}

/// Execute an action invoked from the custom themed tray popup menu.
pub fn execute_tray_action(app: &AppHandle, action: &str) {
    hide_tray_menu(app);
    match action {
        "toggle_window" => {
            let visible = app
                .get_webview_window("main")
                .map(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
                .unwrap_or(false);
            if visible {
                hide_main_window(app);
            } else {
                restore_main_window(app);
            }
        }
        "toggle_presence" => {
            let st = app.state::<AppState>();
            let snap = st.engine_service.engine.call(|eng| {
                let next = !eng.presence_enabled;
                eng.set_presence_enabled(next);
                eng.state_snapshot()
            });
            let _ = app.emit("engine://state", &snap);
            st.tray.refresh(app);
        }
        "toggle_record_time" => {
            let st = app.state::<AppState>();
            let (next, snap) = st.engine_service.engine.call(|eng| {
                let next = !eng.record_time;
                eng.set_record_time(next);
                if let Some(obj) = eng.config.as_object_mut() {
                    obj.insert("record_time".to_string(), json!(next));
                }
                let _ = crate::store::save_config(&eng.config);
                (next, eng.state_snapshot())
            });
            st.texthook.on_engine_status_change(
                snap.status.as_deref(),
                snap.record_time && !snap.time_suppressed_finished,
                snap.idle_seconds,
                snap.idle_rollback_seconds,
            );
            let _ = app.emit("engine://state", &snap);
            let _ = app.emit("config://record-time", json!({ "record_time": next }));
            st.tray.refresh(app);
        }
        "restart_update" => {
            let _ = app.emit("updater://restarting", json!({}));
            quit_application(app);
        }
        "quit" => {
            quit_application(app);
        }
        _ => {}
    }
}

/// Restore and focus the main window (matching `MainWindow._restore_window`).
pub fn restore_async(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || restore_main_window(&app));
}

pub fn refresh_async(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().tray.refresh(&app));
}

pub fn restore_main_window(app: &AppHandle) {
    hide_tray_menu(app);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        #[cfg(windows)]
        {
            let win = window.clone();
            let _ = window.run_on_main_thread(move || {
                if let Ok(hwnd) = win.hwnd() { winframe::apply_native_frame(hwnd.0 as isize); }
            });
        }
    }
    app.state::<AppState>().tray.refresh(app);
}

/// Hide the main window to the system tray.
pub fn hide_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if !app.state::<AppState>().tray.is_available() {
            let _ = window.minimize();
            crate::core::debug_log("Explorer unavailable, minimized to taskbar");
            return;
        }
        let result = window.hide();
        crate::core::debug_log(&format!(
            "close to tray: {result:?}, visible={:?}",
            window.is_visible()
        ));
    }
    app.state::<AppState>().tray.refresh(app);
}

/// Perform a clean full quit: persist window geometry, flush engine & state,
/// destroy tray popup if created, and exit.
pub fn quit_application(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.quitting.swap(true, Ordering::AcqRel) { return; }
    if let Some(menu_win) = app.get_webview_window(TRAY_MENU_LABEL) {
        let _ = menu_win.destroy();
    }
    state.bulk_ratings_cancel.store(true, Ordering::SeqCst);
    state.user_list_cancel.store(true, Ordering::SeqCst);
    if let Some(window) = app.get_webview_window("main") {
        state.window_tracker.save_once_to_config(&window);
    }
    crate::watchdog::stop();
    state.hotkey_service.stop();
    state.engine_service.stop();
    state.texthook.shutdown();
    state.stats.close();
    let watcher = state.shot_watcher.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(watcher);
    state.exit_ready.store(true, Ordering::Release);
    app.exit(0);
}

/// Initialize the system tray icon and custom popup click handlers.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let (rgba, w, h) = base_app_icon_rgba();
    let icon = Image::new_owned(rgba, w, h);

    register_icon(app, icon)?;
    let handle = app.clone();
    std::thread::spawn(move || {
        for delay in [1, 3, 8] {
            std::thread::sleep(std::time::Duration::from_secs(delay));
            let state = handle.state::<AppState>();
            let tray = state
                .tray
                .tray
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some(tray) = tray else { return };
            if let Ok(Some(rect)) = tray.rect() {
                crate::core::debug_log(&format!("Explorer tray icon registered: {rect:?}"));
                return;
            }
            if state.tray.is_available() {
                return;
            }
            crate::core::debug_log("Explorer rejected the tray icon, retrying registration");
            let app = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                let (rgba, w, h) = base_app_icon_rgba();
                app.remove_tray_by_id(TRAY_ID);
                if let Err(e) = register_icon(&app, Image::new_owned(rgba, w, h)) {
                    crate::core::debug_log(&format!("tray retry failed: {e}"));
                restore_async(&app);
                }
            });
        }
    });
    Ok(())
}

fn register_icon(app: &AppHandle, icon: Image<'static>) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("Hygger Presence")
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                restore_async(tray.app_handle());
            }
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Up,
                position,
                ..
            } => {
                show_tray_menu(tray.app_handle(), Some((position.x, position.y)));
            }
            _ => {}
        })
        .build(app)?;

    tray.set_visible(true)?;
    state.tray.registered.store(true, Ordering::Release);
    *state.tray.applied.lock().unwrap_or_else(|e| e.into_inner()) = TrayAppliedState {
        badge_shown: Some(false),
        tooltip: None,
    };
    let old = state.tray.tray.lock().unwrap_or_else(|e| e.into_inner()).replace(tray);
    drop(old);
    refresh_async(app);
    Ok(())
}

#[cfg(test)]
mod tray_diff_tests {
    use super::tray_updates_needed;

    #[test]
    fn skips_redundant_win32_tray_updates_when_unchanged() {
        assert_eq!(
            tray_updates_needed(true, Some(false), Some("Hygger Presence\nPresence: ON"), false, "Hygger Presence\nPresence: ON"),
            (false, false)
        );
        // Badge flip triggers icon update only
        assert_eq!(
            tray_updates_needed(true, Some(false), Some("tip"), true, "tip"),
            (true, false)
        );
        // Tooltip change triggers tooltip update only
        assert_eq!(
            tray_updates_needed(true, Some(false), Some("Presence: ON"), false, "Presence: OFF"),
            (false, true)
        );
        // Unregistered tray forces both updates for recovery
        assert_eq!(
            tray_updates_needed(false, Some(false), Some("tip"), false, "tip"),
            (true, true)
        );
    }
}
