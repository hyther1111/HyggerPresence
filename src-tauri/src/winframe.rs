//! Native Windows frameless window chrome, Aero Snap, DWM shadow, and geometry persistence.
//!
//! 1:1 port of `hp2/winframe.py` and `hp2/ui.py` window geometry restore/save (`MainWindow.__init__`,
//! `save_window_state`, `apply_dark_title`).
//!
//! Uses Win32 `SetWindowSubclass` / `DefSubclassProc` with a dedicated subclass ID so it chains
//! cleanly with `single_instance.rs` and Tauri/tao's internal WndProc without clobbering either.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::WebviewWindow;
#[cfg(not(windows))]
use tauri::{LogicalPosition, LogicalSize, Position, Size};

/// Default starting logical window dimensions matching `hp2/ui.py:12074`.
pub const DEFAULT_WIN_WIDTH: f64 = 1120.0;
pub const DEFAULT_WIN_HEIGHT: f64 = 780.0;
/// Minimum logical window dimensions matching `hp2/ui.py:12090,12108`.
pub const MIN_WIN_WIDTH: f64 = 940.0;
pub const MIN_WIN_HEIGHT: f64 = 640.0;
/// Default classic title bar height (logical px); M3E uses 42.
pub const DEFAULT_TITLE_HEIGHT: i32 = 36;
/// Resize border hit width in logical px (`hp2/winframe.py:177`).
pub const RESIZE_BORDER_LOGICAL: f64 = 8.0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowGeometry {
    pub w: i32,
    pub h: i32,
    pub x: i32,
    pub y: i32,
    pub max: bool,
}

/// Native frame is on by default; `HYGGER_NO_SNAP=1` (or `true`/`yes`) disables native Aero Snap.
/// Exact port of `hp2/winframe.py:native_snap_enabled()`.
pub fn native_snap_enabled() -> bool {
    let val = std::env::var("HYGGER_NO_SNAP").unwrap_or_default();
    !matches!(val.as_str(), "1" | "true" | "yes")
}

/// Pure geometry validation helper matching `hp2/ui.py:12074-12104`.
/// Returns `(width, height, Option<(x, y)>, start_maximised)` in logical pixels.
pub fn compute_restored_geometry(
    saved: Option<&Value>,
    work_area: (i32, i32, i32, i32), // (left, top, width, height) in logical px
) -> (i32, i32, Option<(i32, i32)>, bool) {
    let (area_left, area_top, area_w, area_h) = work_area;
    let mut width = (DEFAULT_WIN_WIDTH as i32).min((area_w - 40).max(MIN_WIN_WIDTH as i32));
    let mut height = (DEFAULT_WIN_HEIGHT as i32).min((area_h - 40).max(MIN_WIN_HEIGHT as i32));
    let mut position: Option<(i32, i32)> = None;
    let mut start_maximised = false;

    if let Some(obj) = saved.and_then(Value::as_object) {
        let stored_w = obj.get("w").and_then(Value::as_i64).unwrap_or(0) as i32;
        let stored_h = obj.get("h").and_then(Value::as_i64).unwrap_or(0) as i32;
        if stored_w >= MIN_WIN_WIDTH as i32 && stored_h >= MIN_WIN_HEIGHT as i32 {
            width = stored_w.min(area_w.max(MIN_WIN_WIDTH as i32));
            height = stored_h.min(area_h.max(MIN_WIN_HEIGHT as i32));
        }
        if let (Some(x), Some(y)) = (
            obj.get("x").and_then(Value::as_i64).map(|v| v as i32),
            obj.get("y").and_then(Value::as_i64).map(|v| v as i32),
        ) {
            // Intersect saved rect with available work area; require >= 300x200 visible.
            let il = x.max(area_left);
            let it = y.max(area_top);
            let ir = x
                .saturating_add(width)
                .min(area_left.saturating_add(area_w));
            let ib = y
                .saturating_add(height)
                .min(area_top.saturating_add(area_h));
            if ir.saturating_sub(il) >= 300 && ib.saturating_sub(it) >= 200 {
                position = Some((x, y));
            }
        }
        start_maximised = obj.get("max").and_then(Value::as_bool).unwrap_or(false);
    }

    (width, height, position, start_maximised)
}

/// Pure hit-test helper matching `hp2/winframe.py:247-290` (testable without an HWND).
#[allow(clippy::too_many_arguments)]
pub fn classify_nchittest(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    ratio: f64,
    maximised: bool,
    title_height: i32,
    border: f64,
    skip_rects: &[LogicalRect],
) -> i32 {
    const HTCLIENT: i32 = 1;
    const HTCAPTION: i32 = 2;
    const HTLEFT: i32 = 10;
    const HTRIGHT: i32 = 11;
    const HTTOP: i32 = 12;
    const HTTOPLEFT: i32 = 13;
    const HTTOPRIGHT: i32 = 14;
    const HTBOTTOM: i32 = 15;
    const HTBOTTOMLEFT: i32 = 16;
    const HTBOTTOMRIGHT: i32 = 17;

    let ratio = if ratio <= 0.1 { 1.0 } else { ratio };
    let edge = ((border * ratio).round() as i32).max(6);
    let top_edge = ((5.0 * ratio).round() as i32).max(5);
    let corner = ((14.0 * ratio).round() as i32).max(edge);

    if !maximised {
        if y < corner && x < corner {
            return HTTOPLEFT;
        }
        if y < corner && x > width - corner {
            return HTTOPRIGHT;
        }
        if y > height - corner && x < corner {
            return HTBOTTOMLEFT;
        }
        if y > height - corner && x > width - corner {
            return HTBOTTOMRIGHT;
        }
        if y < top_edge {
            return HTTOP;
        }
        if y > height - edge {
            return HTBOTTOM;
        }
        if x < edge {
            return HTLEFT;
        }
        if x > width - edge {
            return HTRIGHT;
        }
    }

    let title = ((title_height as f64) * ratio).round() as i32;
    if y >= 0 && y <= title {
        for item in skip_rects {
            // 2px logical padding matching `hp2/ui.py:12456`
            let bx = ((item.x - 2.0) * ratio).round() as i32;
            let by = ((item.y - 2.0) * ratio).round() as i32;
            let bw = ((item.w + 4.0) * ratio).round() as i32;
            let bh = ((item.h + 4.0) * ratio).round() as i32;
            if x >= bx && x <= bx + bw && y >= by && y <= by + bh {
                return HTCLIENT;
            }
        }
        return HTCAPTION;
    }

    HTCLIENT
}

/// Physical screen coordinates, including any invisible frame. Keep the original
/// pixels alongside the logical fields to avoid rounding at fractional DPI.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct OuterRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dpi: u32,
}

impl OuterRect {
    fn logical(self, v: i32) -> i32 {
        (v as f64 * 96.0 / self.dpi as f64).round() as i32
    }

    fn px(self, v: i32) -> i32 {
        (v as f64 * self.dpi as f64 / 96.0).round() as i32
    }

    fn config(self, max: bool) -> Value {
        json!({
            "x": self.logical(self.x), "y": self.logical(self.y),
            "w": self.logical(self.w), "h": self.logical(self.h),
            "max": max, "outer_px": self
        })
    }

    fn from_monitor(mon: &tauri::Monitor) -> Self {
        let wa = mon.work_area();
        Self {
            x: wa.position.x,
            y: wa.position.y,
            w: wa.size.width as i32,
            h: wa.size.height as i32,
            dpi: (mon.scale_factor() * 96.0).round() as u32,
        }
    }
}

fn restored_outer(saved: Option<&Value>, primary: OuterRect, monitors: &[OuterRect]) -> OuterRect {
    let exact = saved
        .and_then(|v| v.get("outer_px"))
        .and_then(|v| serde_json::from_value::<OuterRect>(v.clone()).ok())
        .filter(|r| r.dpi > 0 && r.w > 0 && r.h > 0);
    let candidate = |area: OuterRect| {
        let logical = (
            area.logical(area.x),
            area.logical(area.y),
            area.logical(area.w),
            area.logical(area.h),
        );
        let (w, h, pos, _) = compute_restored_geometry(saved, logical);
        let (mut w, mut h) = (area.px(w), area.px(h));
        if let Some(r) = exact.filter(|r| r.dpi == area.dpi) {
            (w, h) = (r.w, r.h);
        }
        w = w.min(area.w).max(area.px(MIN_WIN_WIDTH as i32));
        h = h.min(area.h).max(area.px(MIN_WIN_HEIGHT as i32));
        let mut rect = OuterRect {
            x: area.x + (area.w - w).max(0) / 2,
            y: area.y + (area.h - h).max(0) / 2,
            w,
            h,
            dpi: area.dpi,
        };
        // Old configs have logical positions relative to the original monitor's DPI.
        let position = exact
            .map(|r| (r.x, r.y))
            .or_else(|| pos.map(|(x, y)| (area.px(x), area.px(y))));
        if let Some((x, y)) = position {
            let visible_w = x
                .saturating_add(w)
                .min(area.x + area.w)
                .saturating_sub(x.max(area.x));
            let visible_h = y
                .saturating_add(h)
                .min(area.y + area.h)
                .saturating_sub(y.max(area.y));
            if visible_w >= area.px(300) && visible_h >= area.px(200) {
                rect.x = x;
                rect.y = y;
                return (i64::from(visible_w) * i64::from(visible_h), rect);
            }
        }
        (0, rect)
    };
    monitors
        .iter()
        .copied()
        .map(candidate)
        .filter(|(visible, _)| *visible > 0)
        .max_by_key(|(visible, _)| *visible)
        .unwrap_or_else(|| candidate(primary))
        .1
}

/// Seed before maximizing so maximized and tray exits never save workspace coordinates.
pub struct WindowStateTracker {
    last_normal: Mutex<Option<OuterRect>>,
    saved_once: AtomicBool,
}

impl WindowStateTracker {
    pub fn new() -> Self {
        Self {
            last_normal: Mutex::new(None),
            saved_once: AtomicBool::new(false),
        }
    }

    pub fn update_from_window(&self, window: &WebviewWindow) {
        #[cfg(windows)]
        let Some(rect) = window
            .hwnd()
            .ok()
            .and_then(|hwnd| imp::normal_rect(hwnd.0 as isize))
        else {
            return;
        };
        #[cfg(not(windows))]
        let rect = {
            if window.is_minimized().unwrap_or(false) || window.is_maximized().unwrap_or(false) {
                return;
            }
            let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
                return;
            };
            OuterRect {
                x: pos.x,
                y: pos.y,
                w: size.width as i32,
                h: size.height as i32,
                dpi: (window.scale_factor().unwrap_or(1.0) * 96.0).round() as u32,
            }
        };
        if rect.w >= rect.px(MIN_WIN_WIDTH as i32) && rect.h >= rect.px(MIN_WIN_HEIGHT as i32) {
            *self.last_normal.lock().unwrap_or_else(|e| e.into_inner()) = Some(rect);
        }
    }

    pub fn save_once_to_config(&self, window: &WebviewWindow) {
        if self.saved_once.swap(true, Ordering::SeqCst) {
            return;
        }
        self.update_from_window(window);
        let normal = *self.last_normal.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rect) = normal {
            let val = rect.config(window.is_maximized().unwrap_or(false));
            match crate::store::update_config_section("window", &val) {
                Ok(()) => return,
                Err(err) => crate::core::debug_log(&format!("window state not saved: {err}")),
            }
        }
        self.saved_once.store(false, Ordering::SeqCst);
    }
}

impl Default for WindowStateTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Restore saved logical window geometry (`w`, `h`, `x`, `y`, `max`) onto `window`.
/// Returns `true` if the window should be maximized when shown.
pub fn restore_window_geometry(
    window: &WebviewWindow,
    config: &Value,
    tracker: &WindowStateTracker,
) -> bool {
    let saved = config.get("window");
    let start_max = saved
        .and_then(|v| v.get("max"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let primary = window
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| window.current_monitor().ok().flatten());
    let Some(primary) = primary else {
        tracker.update_from_window(window);
        return start_max;
    };
    let monitors: Vec<_> = window
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(OuterRect::from_monitor)
        .collect();
    let rect = restored_outer(saved, OuterRect::from_monitor(&primary), &monitors);
    // The builder sets the logical minimum. tao's set_min_size also resizes the client.
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        if let Err(err) = imp::place_outer(hwnd.0 as isize, rect) {
            crate::core::debug_log(&format!("window restore failed: {err}"));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window.set_size(Size::Logical(LogicalSize::new(
            rect.logical(rect.w) as f64,
            rect.logical(rect.h) as f64,
        )));
        let _ = window.set_position(Position::Logical(LogicalPosition::new(
            rect.logical(rect.x) as f64,
            rect.logical(rect.y) as f64,
        )));
    }
    tracker.update_from_window(window);
    start_max
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE,
    };
    use windows::Win32::UI::Controls::MARGINS;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, IsIconic, IsZoomed, SetWindowLongPtrW,
        SetWindowPos, GWL_STYLE, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_NCCALCSIZE,
        WM_NCDESTROY, WM_NCHITTEST, WS_CAPTION, WS_CLIPCHILDREN, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
        WS_SYSMENU, WS_THICKFRAME,
    };

    const WINFRAME_SUBCLASS_ID: usize = 0x4850_1002;

    struct FrameState {
        hwnd: isize,
        title_height: i32,
        skip_rects: Vec<LogicalRect>,
    }

    static FRAME_STATE: Mutex<Option<FrameState>> = Mutex::new(None);

    fn window_dpi(hwnd: HWND) -> u32 {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 {
            96
        } else {
            dpi
        }
    }

    fn frame_padding_px(hwnd: HWND) -> i32 {
        let dpi = window_dpi(hwnd);
        let pad = unsafe {
            GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        };
        if pad > 0 {
            pad
        } else {
            unsafe { GetSystemMetrics(SM_CXSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER) }
        }
    }

    pub(super) fn normal_rect(raw: isize) -> Option<OuterRect> {
        let hwnd = HWND(raw as *mut c_void);
        let mut r = RECT::default();
        unsafe {
            if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                return None;
            }
            GetWindowRect(hwnd, &mut r).ok()?;
        }
        Some(OuterRect {
            x: r.left,
            y: r.top,
            w: r.right - r.left,
            h: r.bottom - r.top,
            dpi: window_dpi(hwnd),
        })
    }

    pub(super) fn place_outer(raw: isize, r: OuterRect) -> windows::core::Result<()> {
        let hwnd = HWND(raw as *mut c_void);
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        unsafe {
            // Moving across DPIs can trigger a synchronous WM_DPICHANGED resize by tao.
            if window_dpi(hwnd) != r.dpi {
                SetWindowPos(hwnd, HWND::default(), r.x, r.y, r.w, r.h, flags)?;
            }
            SetWindowPos(hwnd, HWND::default(), r.x, r.y, r.w, r.h, flags)
        }
    }

    unsafe extern "system" fn winframe_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uid_subclass: usize,
        _ref_data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(winframe_subclass_proc), uid_subclass);
            let mut guard = FRAME_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_some_and(|st| st.hwnd == hwnd.0 as isize) {
                *guard = None;
            }
            drop(guard);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }

        if msg == WM_NCCALCSIZE {
            // A maximised window is sized including the invisible frame; inset by frame padding so
            // the top of the title bar does not end up above the screen (`hp2/winframe.py:201-220`).
            if wparam.0 != 0 && lparam.0 != 0 && IsZoomed(hwnd).as_bool() {
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                let pad = frame_padding_px(hwnd);
                params.rgrc[0].left += pad;
                params.rgrc[0].right -= pad;
                params.rgrc[0].top += pad;
                params.rgrc[0].bottom -= pad;
            }
            return LRESULT(0);
        }

        if msg == WM_NCHITTEST {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let ratio = (window_dpi(hwnd) as f64) / 96.0;
                let x_screen = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y_screen = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let x = x_screen - rect.left;
                let y = y_screen - rect.top;
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                let maximised = IsZoomed(hwnd).as_bool();

                let guard = FRAME_STATE.lock().unwrap_or_else(|e| e.into_inner());
                let (title_h, skip_rects) = match guard.as_ref() {
                    Some(st) if st.hwnd == hwnd.0 as isize => {
                        (st.title_height + 2, st.skip_rects.as_slice())
                    }
                    _ => (DEFAULT_TITLE_HEIGHT + 2, &[][..]),
                };

                let hit = classify_nchittest(
                    x,
                    y,
                    width,
                    height,
                    ratio,
                    maximised,
                    title_h,
                    RESIZE_BORDER_LOGICAL,
                    skip_rects,
                );
                return LRESULT(hit as isize);
            }
        }

        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    /// Apply `WS_THICKFRAME | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_CLIPCHILDREN`
    /// and DWM drop shadow (`DwmExtendFrameIntoClientArea`) matching `hp2/winframe.py:apply_native_frame()`.
    pub fn apply_native_frame(hwnd_raw: isize) -> bool {
        if !native_snap_enabled() || hwnd_raw == 0 {
            return false;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        unsafe {
            let mut style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let flags = (WS_THICKFRAME.0
                | WS_CAPTION.0
                | WS_SYSMENU.0
                | WS_MINIMIZEBOX.0
                | WS_MAXIMIZEBOX.0
                | WS_CLIPCHILDREN.0) as isize;
            style |= flags;
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);

            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );

            // Preserve native DWM drop shadow around the frameless window.
            let margins = MARGINS {
                cxLeftWidth: 1,
                cxRightWidth: 1,
                cyTopHeight: 1,
                cyBottomHeight: 1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
        true
    }

    /// Install the `winframe` subclass on `hwnd` via `SetWindowSubclass` so `WM_NCCALCSIZE` and
    /// `WM_NCHITTEST` chain safely with `single_instance` and Tauri's WndProc.
    pub fn install_winframe(hwnd_raw: isize, title_height: i32) -> bool {
        if !native_snap_enabled() || hwnd_raw == 0 {
            return false;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        {
            let mut guard = FRAME_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let prev_skips = guard
                .as_ref()
                .map(|s| s.skip_rects.clone())
                .unwrap_or_default();
            *guard = Some(FrameState {
                hwnd: hwnd_raw,
                title_height: title_height.max(24),
                skip_rects: prev_skips,
            });
        }
        let ok = unsafe {
            SetWindowSubclass(hwnd, Some(winframe_subclass_proc), WINFRAME_SUBCLASS_ID, 0).as_bool()
        };
        if !ok {
            return false;
        }
        apply_native_frame(hwnd_raw)
    }

    pub fn set_title_height(height_logical: i32) {
        let mut guard = FRAME_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut st) = *guard {
            st.title_height = height_logical.max(24);
        }
    }

    pub fn set_skip_rects(rects: Vec<LogicalRect>) {
        let mut guard = FRAME_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut st) = *guard {
            st.skip_rects = rects;
        }
    }

    /// Ask DWM for dark/light titlebar & border accents (matches `hp2/ui.py:apply_dark_title`).
    pub fn apply_dark_title(hwnd_raw: isize, dark: bool) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let value = BOOL::from(dark);
        unsafe {
            for attr in [20i32, 19i32] {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(attr),
                    &value as *const BOOL as *const c_void,
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn apply_native_frame(_hwnd_raw: isize) -> bool {
        false
    }

    pub fn install_winframe(_hwnd_raw: isize, _title_height: i32) -> bool {
        false
    }

    pub fn set_title_height(_height_logical: i32) {}

    pub fn set_skip_rects(_rects: Vec<LogicalRect>) {}

    pub fn apply_dark_title(_hwnd_raw: isize, _dark: bool) {}
}

pub use imp::{
    apply_dark_title, apply_native_frame, install_winframe, set_skip_rects, set_title_height,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_restart_roundtrip_on_mixed_dpi_monitors() {
        let primary = OuterRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
            dpi: 96,
        };
        let secondary = OuterRect {
            x: -2560,
            y: 48,
            w: 2560,
            h: 1392,
            dpi: 144,
        };
        let initial = OuterRect {
            x: -2221,
            y: 83,
            w: 1640,
            h: 1131,
            dpi: 144,
        };
        let mut rect = initial;
        for i in 0..20 {
            let saved = rect.config(i % 2 == 0);
            rect = restored_outer(Some(&saved), primary, &[primary, secondary]);
            assert_eq!(rect, initial);
        }
        let legacy = json!({"x": -1480, "y": 60, "w": 1100, "h": 760});
        assert_eq!(
            restored_outer(Some(&legacy), primary, &[primary, secondary]),
            OuterRect {
                x: -2220,
                y: 90,
                w: 1650,
                h: 1140,
                dpi: 144
            }
        );
        let saved = initial.config(true);
        let fallback = restored_outer(Some(&saved), primary, &[primary]);
        assert!(fallback.x >= 0 && fallback.y >= 0);
        assert_eq!((fallback.w, fallback.h), (1093, 754));
    }

    #[cfg(windows)]
    #[test]
    fn native_frame_restarts_have_zero_outer_pixel_drift() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
        };
        let mut saved = None;
        let mut initial = None;
        for _ in 0..6 {
            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("Geometry test"),
                    WS_OVERLAPPEDWINDOW,
                    21,
                    37,
                    1000,
                    700,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let raw = hwnd.0 as isize;
            install_winframe(raw, DEFAULT_TITLE_HEIGHT);
            let dpi = imp::normal_rect(raw).unwrap().dpi;
            let area = OuterRect {
                x: 0,
                y: 0,
                w: 5120,
                h: 3200,
                dpi,
            };
            let first = *initial.get_or_insert(OuterRect {
                x: 71,
                y: 89,
                w: 1640.max(area.px(940)),
                h: 1131.max(area.px(640)),
                dpi,
            });
            let target = if saved.is_none() {
                first
            } else {
                restored_outer(saved.as_ref(), area, &[area])
            };
            imp::place_outer(raw, target).unwrap();
            let actual = imp::normal_rect(raw).unwrap();
            unsafe { DestroyWindow(hwnd).unwrap() };
            assert_eq!(actual, first);
            saved = Some(actual.config(false));
        }
    }
}
