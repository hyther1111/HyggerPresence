//! Hygger Presence - screenshot capture, Magpie/Lossless Scaling detection, bar trimming,
//! fast PNG encoding, shutter sound, clipboard (CF_DIB + CF_HDROP), Explorer reveal,
//! disk thumbnail cache, and `notify` filesystem watcher.
//!
//! 1:1 port of `hp2/screenshot.py` plus gallery helpers from `hp2/ui.py`.

use crate::core::{debug_log, APP_DIR};
use chrono::{DateTime, Local};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{ColorType, ImageEncoder};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use regex::Regex;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ====================== CONSTANTS (VERBATIM FROM hp2/screenshot.py) ======================

pub const APP_FOLDER: &str = "HyggerPresence";
pub const FOLDER_FALLBACK: &str = "Unknown game";
pub const INVALID_CHARS: &str = "<>:\"/\\|?*";
pub const IMAGE_SUFFIXES: &[&str] = &[".png", ".jpg", ".jpeg"];
pub const UPSCALERS: &[&str] = &["magpie", "lossless scaling", "lsfg"];

pub const MAGPIE_CLASS: &str = "Window_Magpie_967EB565-6F73-4E94-AE53-00CC42592A22";
pub const MAGPIE_RENDERER_CLASS: &str = "Magpie_Renderer";

pub const SHUTTER_NAMES: &[&str] = &["screenshot.wav", "shutter.wav"];

static MULTI_SPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

// ====================== PURE TYPES & HELPERS ======================

/// Screen rectangle with Qt `QRect`-compatible `right()`/`bottom()`/`contains()`/`intersected()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ScreenRect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn left(&self) -> i32 {
        self.x
    }

    pub fn top(&self) -> i32 {
        self.y
    }

    /// Inclusive right edge matching Qt `QRect::right()`.
    pub fn right(&self) -> i32 {
        self.x + self.width - 1
    }

    /// Inclusive bottom edge matching Qt `QRect::bottom()`.
    pub fn bottom(&self) -> i32 {
        self.y + self.height - 1
    }

    pub fn center(&self) -> (i32, i32) {
        (
            self.x + (self.width - 1) / 2,
            self.y + (self.height - 1) / 2,
        )
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        self.width > 0
            && self.height > 0
            && px >= self.left()
            && px <= self.right()
            && py >= self.top()
            && py <= self.bottom()
    }

    pub fn intersected(&self, other: ScreenRect) -> ScreenRect {
        let l = self.x.max(other.x);
        let t = self.y.max(other.y);
        let r = (self.x + self.width).min(other.x + other.width);
        let b = (self.y + self.height).min(other.y + other.height);
        ScreenRect::new(l, t, (r - l).max(0), (b - t).max(0))
    }

    pub fn area(&self) -> i64 {
        (self.width.max(0) as i64) * (self.height.max(0) as i64)
    }
}

/// Raw top-down RGBA8 image buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RgbaFrame {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if rgba.len() != expected || width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            width,
            height,
            rgba,
        })
    }

    #[inline]
    pub fn pixel_rgb(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        (self.rgba[idx], self.rgba[idx + 1], self.rgba[idx + 2])
    }

    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || x + w > self.width || y + h > self.height {
            return None;
        }
        let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
        let row_bytes = (w as usize) * 4;
        let stride = (self.width as usize) * 4;
        for row in y..(y + h) {
            let start = (row as usize) * stride + (x as usize) * 4;
            out.extend_from_slice(&self.rgba[start..start + row_bytes]);
        }
        Some(Self {
            width: w,
            height: h,
            rgba: out,
        })
    }
}

/// Make a game title usable as a Windows folder name (`hp2/screenshot.py:30-36`).
pub fn sanitise(name: &str, fallback: &str) -> String {
    let mut text = name.trim().to_string();
    for ch in INVALID_CHARS.chars() {
        text = text.replace(ch, "_");
    }
    text = MULTI_SPACE_RE.replace_all(&text, " ").into_owned();
    let trimmed = text.trim_matches(|c| c == ' ' || c == '.');
    let clipped: String = trimmed.chars().take(80).collect();
    if clipped.is_empty() {
        fallback.to_string()
    } else {
        clipped
    }
}

pub fn describe_size(rect: ScreenRect) -> String {
    format!("{} x {}", rect.width.max(0), rect.height.max(0))
}

/// `Pictures\HyggerPresence`, created on demand.
pub fn default_base_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(pics) = win_pictures_dir() {
            return pics.join(APP_FOLDER);
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.is_empty() {
            let pics = PathBuf::from(&profile).join("Pictures");
            if pics.exists() {
                return pics.join(APP_FOLDER);
            }
            return PathBuf::from(profile).join(APP_FOLDER);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join("Pictures").join(APP_FOLDER);
        }
    }
    PathBuf::from(".").join(APP_FOLDER)
}

#[cfg(windows)]
fn win_pictures_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None).ok()?;
        let path_str = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        path_str.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

/// Remove uniform black borders (pillarbox or letterbox) matching `hp2/screenshot.py:81-149`.
///
/// Returns `Some(cropped)` if at least one bar was removed, or `None` if unchanged.
pub fn trim_bars(frame: &RgbaFrame, threshold: u8, inset: usize) -> Option<RgbaFrame> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    if width < 48 || height < 48 {
        return None;
    }

    let is_dark = |x: usize, y: usize| -> bool {
        let (r, g, b) = frame.pixel_rgb(x as u32, y as u32);
        r <= threshold && g <= threshold && b <= threshold
    };

    let row_step = (height / 80).max(1);
    let col_step = (width / 80).max(1);
    let rows: Vec<usize> = (0..height).step_by(row_step).collect();
    let cols: Vec<usize> = (0..width).step_by(col_step).collect();
    let row_req = ((rows.len() as f64) * 0.95) as usize;
    let row_req = row_req.max(1);
    let col_req = ((cols.len() as f64) * 0.95) as usize;
    let col_req = col_req.max(1);

    let column_dark = |x: usize| -> bool {
        let hits = rows.iter().filter(|&&y| is_dark(x, y)).count();
        hits >= row_req
    };
    let row_dark = |y: usize| -> bool {
        let hits = cols.iter().filter(|&&x| is_dark(x, y)).count();
        hits >= col_req
    };

    let run = |start: isize, stop: isize, step: isize, dark: &dyn Fn(usize) -> bool| -> usize {
        let mut skipped = 0usize;
        let mut index = start;
        while index != stop {
            if dark(index as usize) {
                break;
            }
            skipped += 1;
            if skipped > inset {
                return 0;
            }
            index += step;
        }
        let mut length = 0usize;
        while index != stop && dark(index as usize) {
            length += 1;
            index += step;
        }
        length
    };

    let half_w = (width / 2) as isize;
    let half_h = (height / 2) as isize;
    let left = run(0, half_w, 1, &column_dark);
    let right = run((width - 1) as isize, half_w - 1, -1, &column_dark);
    let top = run(0, half_h, 1, &row_dark);
    let bottom = run((height - 1) as isize, half_h - 1, -1, &row_dark);

    if left + right + top + bottom == 0 {
        return None;
    }

    let rem_w = width.saturating_sub(left + right).max(8).min(width - left);
    let rem_h = height.saturating_sub(top + bottom).max(8).min(height - top);
    let cropped = frame.crop(left as u32, top as u32, rem_w as u32, rem_h as u32)?;
    debug_log(&format!(
        "trim {}x{} -> {}x{} (l={} r={} t={} b={})",
        width, height, cropped.width, cropped.height, left, right, top, bottom
    ));
    Some(cropped)
}

/// Fast PNG encoding (compression level 1 / `CompressionType::Fast`).
pub fn write_png_fast(frame: &RgbaFrame, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))
        .map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(&mut file);
    let encoder =
        PngEncoder::new_with_quality(&mut writer, CompressionType::Fast, PngFilterType::Sub);
    encoder
        .write_image(
            &frame.rgba,
            frame.width,
            frame.height,
            ColorType::Rgba8.into(),
        )
        .map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())?;
    drop(writer);
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

// ====================== SCREENSHOT STORE ======================

#[derive(Debug, Clone, Serialize)]
pub struct GameShotFolder {
    pub folder: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShotFileInfo {
    pub thumb: String,
    pub path: String,
    pub name: String,
    pub folder: String,
    pub mtime: f64,
    pub size: u64,
}

fn is_image_path(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .is_some_and(|ext| IMAGE_SUFFIXES.contains(&ext.as_str()))
}

#[derive(Debug, Clone)]
pub struct ScreenshotStore {
    pub base_dir: PathBuf,
}

impl ScreenshotStore {
    pub fn new(base_dir: Option<PathBuf>) -> Self {
        let mut dir = base_dir
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(default_base_dir);
        if dir != default_base_dir() {
            if fs::create_dir_all(&dir).is_err() {
                dir = default_base_dir();
            }
        }
        Self { base_dir: dir }
    }

    pub fn root(&self) -> &Path {
        &self.base_dir
    }

    /// Resolve the active screenshot root directory from `config`, creating a
    /// configured custom folder on demand (falling back to `default_base_dir()`
    /// only if creation fails). Keeps `ScreenshotStore` and `ScreenshotWatcher`
    /// 100% consistent.
    pub fn resolved_root_for_config(config: &serde_json::Value) -> PathBuf {
        Self::new(CaptureOptions::from_config(config).base_dir)
            .root()
            .to_path_buf()
    }

    pub fn folder_for(&self, title: &str) -> PathBuf {
        self.base_dir.join(sanitise(title, FOLDER_FALLBACK))
    }

    pub fn next_path(&self, title: &str, when: Option<DateTime<Local>>) -> Result<PathBuf, String> {
        let folder = self.folder_for(title);
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let dt = when.unwrap_or_else(Local::now);
        let stamp = dt.format("%Y-%m-%d-%H-%M-%S").to_string();
        let mut candidate = folder.join(format!("{stamp}.png"));
        let mut counter = 2u32;
        while candidate.exists() {
            candidate = folder.join(format!("{stamp}_{counter}.png"));
            counter += 1;
        }
        Ok(candidate)
    }

    pub fn save(
        &self,
        frame: &RgbaFrame,
        title: &str,
        when: Option<DateTime<Local>>,
    ) -> Result<PathBuf, String> {
        let path = self.next_path(title, when)?;
        write_png_fast(frame, &path)?;
        Ok(path)
    }

    /// `[(folder name, count)]`, sorted alphabetically, only folders holding >= 1 image.
    pub fn games_with_shots(&self) -> Vec<GameShotFolder> {
        let mut result = Vec::new();
        if !self.base_dir.exists() {
            return result;
        }
        let Ok(entries) = fs::read_dir(&self.base_dir) else {
            return result;
        };
        let mut folders: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        folders.sort();
        for folder in folders {
            let Ok(items) = fs::read_dir(&folder) else {
                continue;
            };
            let count = items
                .flatten()
                .map(|e| e.path())
                .filter(|p| is_image_path(p))
                .count();
            if count > 0 {
                if let Some(name) = folder.file_name().and_then(|n| n.to_str()) {
                    result.push(GameShotFolder {
                        folder: name.to_string(),
                        count,
                    });
                }
            }
        }
        result
    }

    /// Newest first; an empty folder name means every game.
    pub fn shots_for(&self, folder: &str) -> Vec<PathBuf> {
        let mut images = Vec::new();
        if !self.base_dir.exists() {
            return images;
        }
        if !folder.is_empty() {
            let target = self.base_dir.join(folder);
            if let Ok(entries) = fs::read_dir(&target) {
                images.extend(entries.flatten().map(|e| e.path()).filter(|p| is_image_path(p)));
            }
        } else if let Ok(subs) = fs::read_dir(&self.base_dir) {
            for sub in subs.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                if let Ok(entries) = fs::read_dir(&sub) {
                    images.extend(
                        entries
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| is_image_path(p)),
                    );
                }
            }
        }
        images.sort_by(|a, b| {
            let ma = fs::metadata(a)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let mb = fs::metadata(b)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            mb.cmp(&ma)
        });
        images
    }

    pub fn shots_info_for(&self, folder: &str) -> Vec<ShotFileInfo> {
        self.shots_for(folder)
            .into_iter()
            .map(|p| {
                let meta = fs::metadata(&p).ok();
                let mtime = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let folder_name = p
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let ns = meta.as_ref().and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
                ShotFileInfo {
                    thumb: thumb_cache_key(&p, ns, size, 300, 170),
                    path: p.to_string_lossy().into_owned(),
                    name,
                    folder: folder_name,
                    mtime,
                    size,
                }
            })
            .collect()
    }

    pub fn delete(path: &Path) -> bool {
        fs::remove_file(path).is_ok()
    }
}

// ====================== WIN32 SCREEN CAPTURE ======================

#[cfg(windows)]
mod win_capture {
    use super::*;
    use crate::winapi;
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
        GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        CAPTUREBLT, DIB_RGB_COLORS, HDC, SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DrawIconEx, FindWindowExW, GetClassNameW, GetClientRect, GetCursorInfo, GetCursorPos,
        GetForegroundWindow, GetIconInfo, GetSystemMetrics, GetTopWindow, GetWindow,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetCursorPos, CURSORINFO,
        CURSOR_SHOWING, DI_NORMAL, GW_HWNDNEXT, GW_OWNER, ICONINFO, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn foreground_hwnd() -> isize {
        unsafe { GetForegroundWindow().0 as isize }
    }

    pub fn client_rect(hwnd: isize) -> Option<ScreenRect> {
        if hwnd == 0 {
            return None;
        }
        let h = HWND(hwnd as *mut c_void);
        let mut rect = RECT::default();
        let mut origin = POINT { x: 0, y: 0 };
        unsafe {
            if GetClientRect(h, &mut rect).is_err() {
                return None;
            }
            if !ClientToScreen(h, &mut origin).as_bool() {
                return None;
            }
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(ScreenRect::new(origin.x, origin.y, width, height))
    }

    pub fn foreground_client_rect() -> Option<ScreenRect> {
        client_rect(foreground_hwnd())
    }

    fn class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        if len == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len])
    }

    fn is_shown(hwnd: HWND) -> bool {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return false;
            }
            let mut cloaked: i32 = 0;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut i32 as *mut c_void,
                std::mem::size_of::<i32>() as u32,
            );
            cloaked == 0
        }
    }

    pub fn upscaled_rect(game_hwnd: isize, game_rect: ScreenRect) -> Option<ScreenRect> {
        let centre = game_rect.center();
        let game_h = HWND(game_hwnd as *mut c_void);
        let magpie_renderer_w = to_wide(MAGPIE_RENDERER_CLASS);
        let mut hwnd = unsafe { GetTopWindow(HWND(std::ptr::null_mut())).ok()? };
        for _ in 0..1000 {
            if hwnd.0.is_null() || hwnd == game_h {
                break;
            }
            if is_shown(hwnd) {
                if class_name(hwnd) == MAGPIE_CLASS {
                    let owner = unsafe { GetWindow(hwnd, GW_OWNER).unwrap_or_default() };
                    if owner == game_h {
                        let renderer = unsafe {
                            FindWindowExW(
                                hwnd,
                                HWND(std::ptr::null_mut()),
                                PCWSTR(magpie_renderer_w.as_ptr()),
                                PCWSTR::null(),
                            )
                            .unwrap_or_default()
                        };
                        if !renderer.0.is_null() && is_shown(renderer) {
                            return client_rect(renderer.0 as isize);
                        }
                        return client_rect(hwnd.0 as isize);
                    }
                } else if let Some(rect) = client_rect(hwnd.0 as isize) {
                    if rect.contains(centre.0, centre.1) && rect.area() > game_rect.area() {
                        let mut pid: u32 = 0;
                        unsafe {
                            GetWindowThreadProcessId(hwnd, Some(&mut pid));
                        }
                        let name = winapi::process_name(pid)
                            .unwrap_or_default()
                            .to_lowercase()
                            .replace(' ', "");
                        if UPSCALERS
                            .iter()
                            .any(|tool| name.contains(&tool.replace(' ', "")))
                        {
                            return Some(rect);
                        }
                    }
                }
            }
            hwnd = match unsafe { GetWindow(hwnd, GW_HWNDNEXT) } {
                Ok(next) => next,
                Err(_) => break,
            };
        }
        None
    }

    fn draw_os_cursor(memory_dc: HDC, rect: ScreenRect) {
        unsafe {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_err() {
                return;
            }
            if (ci.flags.0 & CURSOR_SHOWING.0) == 0 || ci.hCursor.0.is_null() {
                return;
            }
            let cx = ci.ptScreenPos.x;
            let cy = ci.ptScreenPos.y;
            if !rect.contains(cx, cy) {
                return;
            }
            let mut ii = ICONINFO::default();
            let mut hot_x = 0i32;
            let mut hot_y = 0i32;
            if GetIconInfo(ci.hCursor, &mut ii).is_ok() {
                hot_x = ii.xHotspot as i32;
                hot_y = ii.yHotspot as i32;
                if !ii.hbmMask.0.is_null() {
                    let _ = DeleteObject(ii.hbmMask);
                }
                if !ii.hbmColor.0.is_null() {
                    let _ = DeleteObject(ii.hbmColor);
                }
            }
            let _ = DrawIconEx(
                memory_dc,
                cx - hot_x - rect.x,
                cy - hot_y - rect.y,
                ci.hCursor,
                0,
                0,
                0,
                None,
                DI_NORMAL,
            );
        }
    }

    pub fn grab_rect(rect: ScreenRect, draw_cursor: bool) -> Option<RgbaFrame> {
        unsafe {
            let desktop = ScreenRect::new(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            let rect = rect.intersected(desktop);
            if rect.width < 4 || rect.height < 4 {
                return None;
            }
            let width = rect.width as u32;
            let height = rect.height as u32;

            let screen_dc = GetDC(HWND(std::ptr::null_mut()));
            if screen_dc.0.is_null() {
                return None;
            }
            let memory_dc = CreateCompatibleDC(screen_dc);
            if memory_dc.0.is_null() {
                ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
                return None;
            }
            let bitmap = CreateCompatibleBitmap(screen_dc, rect.width, rect.height);
            if bitmap.0.is_null() {
                let _ = DeleteDC(memory_dc);
                ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
                return None;
            }
            let previous = SelectObject(memory_dc, bitmap);
            if previous.0.is_null() {
                let _ = DeleteObject(bitmap);
                let _ = DeleteDC(memory_dc);
                ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
                return None;
            }

            let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
            let ok = (|| -> bool {
                let copied = BitBlt(
                    memory_dc,
                    0,
                    0,
                    rect.width,
                    rect.height,
                    screen_dc,
                    rect.x,
                    rect.y,
                    SRCCOPY | CAPTUREBLT,
                ).is_ok();
                if copied && draw_cursor {
                    draw_os_cursor(memory_dc, rect);
                }
                // GetDIBits requires the source bitmap to be deselected.
                SelectObject(memory_dc, previous);
                if !copied {
                    return false;
                }
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: rect.width,
                        biHeight: -rect.height, // top-down BI_RGB
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let scanlines = GetDIBits(
                    memory_dc,
                    bitmap,
                    0,
                    height,
                    Some(bgra.as_mut_ptr() as *mut c_void),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                scanlines == rect.height
            })();

            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(memory_dc);
            ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

            if !ok {
                return None;
            }

            // Convert BGRA (RGB32) -> RGBA8 with opaque alpha
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
            RgbaFrame::new(width, height, bgra)
        }
    }

    pub fn park_cursor_outside(rect: ScreenRect) -> Option<(i32, i32)> {
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return None;
            }
            let old_x = pt.x;
            let old_y = pt.y;
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            let v_right = vx + vw - 1;
            let v_bottom = vy + vh - 1;

            let (park_x, park_y) = if rect.right() + 2 <= v_right {
                (rect.right() + 2, old_y.clamp(vy, v_bottom))
            } else if rect.left() - 2 >= vx {
                (rect.left() - 2, old_y.clamp(vy, v_bottom))
            } else if rect.bottom() + 2 <= v_bottom {
                (old_x.clamp(vx, v_right), rect.bottom() + 2)
            } else if rect.top() - 2 >= vy {
                (old_x.clamp(vx, v_right), rect.top() - 2)
            } else {
                (v_right, v_bottom)
            };

            if !rect.contains(old_x, old_y) && !(park_x == old_x && park_y == old_y) {
                return None;
            }
            let _ = SetCursorPos(park_x, park_y);
            Some((old_x, old_y))
        }
    }

    pub fn restore_cursor(pos: (i32, i32)) {
        unsafe {
            let _ = SetCursorPos(pos.0, pos.1);
        }
    }
}

pub fn foreground_hwnd() -> isize {
    #[cfg(windows)]
    {
        win_capture::foreground_hwnd()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub fn foreground_client_rect() -> Option<ScreenRect> {
    #[cfg(windows)]
    {
        win_capture::foreground_client_rect()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn upscaled_rect(game_hwnd: isize, game_rect: ScreenRect) -> Option<ScreenRect> {
    #[cfg(windows)]
    {
        win_capture::upscaled_rect(game_hwnd, game_rect)
    }
    #[cfg(not(windows))]
    {
        let _ = (game_hwnd, game_rect);
        None
    }
}

struct CursorRestoreGuard(Option<(i32, i32)>);

impl Drop for CursorRestoreGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(pos) = self.0.take() {
            win_capture::restore_cursor(pos);
        }
    }
}

/// Capture what the player sees of the foreground game (title bar excluded),
/// automatically targeting Magpie / Lossless Scaling upscaled windows when active.
pub fn capture_window(hide_cursor: bool) -> Option<RgbaFrame> {
    #[cfg(windows)]
    {
        let hwnd = win_capture::foreground_hwnd();
        let rect = win_capture::foreground_client_rect()?;
        if hwnd == 0 {
            return None;
        }
        let upscaled = win_capture::upscaled_rect(hwnd, rect);
        let is_upscaled = upscaled.is_some();
        let target = upscaled.unwrap_or(rect);

        let saved_cursor = if hide_cursor {
            let pos = win_capture::park_cursor_outside(target);
            if pos.is_some() {
                std::thread::sleep(Duration::from_millis(35));
            }
            pos
        } else {
            None
        };
        let _restore_guard = CursorRestoreGuard(saved_cursor);

        debug_log(&format!(
            "capture rect {},{} {}x{} ({})",
            target.x,
            target.y,
            target.width,
            target.height,
            if is_upscaled { "upscaled" } else { "game window" }
        ));

        win_capture::grab_rect(target, !hide_cursor && !is_upscaled)
    }
    #[cfg(not(windows))]
    {
        let _ = hide_cursor;
        None
    }
}

// ====================== SHUTTER SOUND ======================

/// Locate a shutter sound file: explicit custom path -> `APP_DIR/screenshot.wav` or `shutter.wav`.
pub fn sound_file(chosen: &str) -> Option<PathBuf> {
    let trimmed = chosen.trim();
    if !trimmed.is_empty() {
        let candidate = PathBuf::from(trimmed);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    for &name in SHUTTER_NAMES {
        let candidate = APP_DIR.join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(windows)]
fn play_media_mci(path: &Path) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Media::Multimedia::mciSendStringW;
    let send = |cmd: &str| -> u32 {
        let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { mciSendStringW(PCWSTR(wide.as_ptr()), None, None) }
    };
    let alias = "hp_sound";
    let _ = send(&format!("close {alias}"));
    let path_str = path.to_string_lossy();
    if send(&format!("open \"{path_str}\" type mpegvideo alias {alias}")) != 0
        && send(&format!("open \"{path_str}\" alias {alias}")) != 0
    {
        return false;
    }
    send(&format!("play {alias} from 0")) == 0
}

/// Play the shutter sound immediately, cutting off any previous playback.
pub fn beep(sound_path: &str) -> bool {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Media::Audio::{
            PlaySoundW, SND_ALIAS, SND_ASYNC, SND_FILENAME, SND_NODEFAULT,
        };
        use windows::Win32::System::Diagnostics::Debug::MessageBeep;
        use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

        let custom = sound_file(sound_path);
        if let Some(ref path) = custom {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_lowercase()))
                .unwrap_or_default();
            if !ext.is_empty() && ext != ".wav" && play_media_mci(path) {
                return true;
            }
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if unsafe {
                PlaySoundW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    SND_FILENAME | SND_ASYNC | SND_NODEFAULT,
                )
                .as_bool()
            } {
                return true;
            }
        }
        let sys_alias: Vec<u16> = "SystemAsterisk"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if unsafe {
            PlaySoundW(
                PCWSTR(sys_alias.as_ptr()),
                None,
                SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
            )
            .as_bool()
        } {
            return true;
        }
        unsafe { MessageBeep(MB_ICONASTERISK).is_ok() }
    }
    #[cfg(not(windows))]
    {
        let _ = sound_path;
        false
    }
}

// ====================== CLIPBOARD (CF_DIB + CF_HDROP) ======================

#[cfg(windows)]
static CLIPBOARD_OWNER: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

#[cfg(windows)]
pub fn set_clipboard_owner(hwnd: isize) {
    let _ = CLIPBOARD_OWNER.set(hwnd);
}

#[cfg(windows)]
mod win_clipboard {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
    use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
    use windows::Win32::UI::Shell::DROPFILES;

    unsafe fn set_global_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err("GlobalLock failed".to_string());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(hmem);
        if SetClipboardData(format, HANDLE(hmem.0)).is_err() {
            let _ = GlobalFree(hmem);
            return Err(format!("SetClipboardData({format}) failed"));
        }
        Ok(())
    }

    fn build_dib_bytes(frame: &RgbaFrame) -> Vec<u8> {
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_bytes = (frame.width as usize) * (frame.height as usize) * 4;
        let header = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: frame.width as i32,
            biHeight: frame.height as i32, // bottom-up DIB for broadest app compatibility
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: pixel_bytes as u32,
            ..Default::default()
        };
        let mut out = Vec::with_capacity(header_size + pixel_bytes);
        let hdr_slice = unsafe {
            std::slice::from_raw_parts(&header as *const BITMAPINFOHEADER as *const u8, header_size)
        };
        out.extend_from_slice(hdr_slice);

        let row_len = (frame.width as usize) * 4;
        for y in (0..frame.height as usize).rev() {
            let row = &frame.rgba[y * row_len..(y + 1) * row_len];
            for px in row.chunks_exact(4) {
                // BGRA
                out.push(px[2]);
                out.push(px[1]);
                out.push(px[0]);
                out.push(px[3]);
            }
        }
        out
    }

    #[test]
    fn clipboard_dib_is_bottom_up_bgra() {
        let frame = RgbaFrame::new(1, 2, vec![1, 2, 3, 255, 10, 20, 30, 255]).unwrap();
        let dib = build_dib_bytes(&frame);
        assert_eq!(&dib[4..12], &[1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(&dib[40..], &[30, 20, 10, 255, 3, 2, 1, 255]);
    }

    fn build_hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
        let df = DROPFILES {
            pFiles: std::mem::size_of::<DROPFILES>() as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: false.into(),
            fWide: true.into(),
        };
        let mut wide_chars: Vec<u16> = Vec::new();
        for p in paths {
            wide_chars.extend(p.to_string_lossy().encode_utf16());
            wide_chars.push(0);
        }
        wide_chars.push(0); // double-null terminator

        let df_size = std::mem::size_of::<DROPFILES>();
        let mut out = Vec::with_capacity(df_size + wide_chars.len() * 2);
        let df_slice =
            unsafe { std::slice::from_raw_parts(&df as *const DROPFILES as *const u8, df_size) };
        out.extend_from_slice(df_slice);
        for u in wide_chars {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    fn open_clipboard_retry() -> Result<(), String> {
        for _ in 0..8 {
            if unsafe { OpenClipboard(HWND(CLIPBOARD_OWNER.get().copied().unwrap_or_default() as *mut c_void)).is_ok() } {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("OpenClipboard failed".to_string())
    }

    pub fn copy_rgba(frame: &RgbaFrame) -> Result<(), String> {
        let dib = build_dib_bytes(frame);
        open_clipboard_retry()?;
        let res = unsafe {
            let r = EmptyClipboard()
                .map_err(|e| e.to_string())
                .and_then(|()| set_global_bytes(CF_DIB.0 as u32, &dib));
            let _ = CloseClipboard();
            r
        };
        res
    }

    pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
        let existing: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
        if existing.is_empty() {
            return Err("No existing files to copy".to_string());
        }
        let hdrop = build_hdrop_bytes(&existing);
        let single_dib = if existing.len() == 1 {
            image::open(&existing[0]).ok().and_then(|img| {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                RgbaFrame::new(w, h, rgba.into_raw()).map(|f| build_dib_bytes(&f))
            })
        } else {
            None
        };

        open_clipboard_retry()?;
        let res = unsafe {
            let r = EmptyClipboard()
                .map_err(|e| e.to_string())
                .and_then(|()| set_global_bytes(CF_HDROP.0 as u32, &hdrop));
            if r.is_ok() {
                if let Some(ref dib) = single_dib {
                    // Also provide bitmap data for single-file copy (matching hp2/ui.py:6414-6417)
                    let _ = set_global_bytes(CF_DIB.0 as u32, dib);
                }
            }
            let _ = CloseClipboard();
            r
        };
        res
    }
}

pub fn copy_rgba_to_clipboard(frame: &RgbaFrame) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_clipboard::copy_rgba(frame)
    }
    #[cfg(not(windows))]
    {
        let _ = frame;
        Err("Clipboard copy only supported on Windows".to_string())
    }
}

/// Copy one or more image files to clipboard (`CF_HDROP`, plus `CF_DIB` when a single image is selected).
pub fn copy_files_to_clipboard(paths: &[PathBuf]) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_clipboard::copy_files(paths)
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        Err("Clipboard copy only supported on Windows".to_string())
    }
}

// ====================== EXPLORER REVEAL / OPEN ======================

#[cfg(windows)]
fn raise_explorer(title_part: String) {
    use crate::winapi;
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    if title_part.is_empty() {
        return;
    }
    let needle = title_part.to_lowercase();
    let _ = std::thread::Builder::new()
        .name("hp-raise-explorer".to_string())
        .spawn(move || {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                struct SearchCtx {
                    needle: String,
                    found: Option<HWND>,
                }
                let mut ctx = SearchCtx {
                    needle: needle.clone(),
                    found: None,
                };
                unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
                    let ctx = &mut *(lparam.0 as *mut SearchCtx);
                    let len = GetWindowTextLengthW(hwnd);
                    if len <= 0 {
                        return BOOL(1);
                    }
                    let mut pid: u32 = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    let pname = winapi::process_name(pid)
                        .unwrap_or_default()
                        .to_lowercase();
                    if !pname.starts_with("explorer") {
                        return BOOL(1);
                    }
                    let mut buf = vec![0u16; (len as usize) + 1];
                    let got = GetWindowTextW(hwnd, &mut buf) as usize;
                    let title = String::from_utf16_lossy(&buf[..got]).to_lowercase();
                    if title.contains(&ctx.needle) {
                        ctx.found = Some(hwnd);
                        return BOOL(0);
                    }
                    BOOL(1)
                }
                unsafe {
                    let _ = EnumWindows(
                        Some(enum_proc),
                        LPARAM(&mut ctx as *mut SearchCtx as isize),
                    );
                }
                if let Some(hwnd) = ctx.found {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    return;
                }
            }
        });
}

/// Show a file selected in Explorer, raised to the foreground.
pub fn reveal_in_explorer(path: &Path) -> bool {
    let ok = std::process::Command::new("explorer")
        .arg("/select,")
        .arg(path)
        .spawn()
        .is_ok();
    #[cfg(windows)]
    if ok {
        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        raise_explorer(parent_name);
    }
    ok
}

/// Open a folder in Explorer, raised to the foreground.
pub fn open_folder(path: &Path) -> bool {
    let _ = fs::create_dir_all(path);
    let ok = std::process::Command::new("explorer")
        .arg(path)
        .spawn()
        .is_ok();
    #[cfg(windows)]
    if ok {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        raise_explorer(name);
    }
    ok
}

/// Open a screenshot image with the OS default image viewer.
pub fn open_shot(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if std::process::Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .is_ok()
        {
            return true;
        }
    }
    std::process::Command::new("explorer")
        .arg(path)
        .spawn()
        .is_ok()
}

// ====================== DISK THUMBNAIL CACHE ======================

/// `%LOCALAPPDATA%\HyggerPresence\thumbs` (matching `hp2/ui.py:6126-6128`).
pub fn thumb_cache_dir() -> PathBuf {
    let root = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("APPDATA").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("USERPROFILE").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("HOME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| ".".to_string());
    PathBuf::from(root).join(APP_FOLDER).join("thumbs")
}

/// Compute exact cache key `md5("{path}|{mtime_ns}|{size}|{width}x{height}")` (`hp2/ui.py:6137`).
pub fn thumb_cache_key(path: &Path, mtime_ns: u128, size: u64, width: u32, height: u32) -> String {
    let raw = format!(
        "{}|{}|{}|{}x{}",
        path.to_string_lossy(),
        mtime_ns,
        size,
        width,
        height
    );
    format!("{:x}", md5::compute(raw.as_bytes()))
}

pub fn cached_thumb_in(
    cache_dir: &Path,
    path: &Path,
    width: u32,
    height: u32,
) -> Result<PathBuf, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = thumb_cache_key(path, mtime_ns, meta.len(), width, height);
    let cache_path = cache_dir.join(format!("{key}.png"));
    if cache_path.exists() {
        return Ok(cache_path);
    }
    let img = image::open(path).map_err(|e| e.to_string())?;
    let scaled = img.resize(width.max(1), height.max(1), FilterType::Triangle);
    let rgba = scaled.to_rgba8();
    let (sw, sh) = rgba.dimensions();
    let frame = RgbaFrame::new(sw, sh, rgba.into_raw())
        .ok_or_else(|| "Failed to create thumbnail frame".to_string())?;
    write_png_fast(&frame, &cache_path)?;
    Ok(cache_path)
}

pub fn cached_thumb(path: &Path, width: u32, height: u32) -> Result<PathBuf, String> {
    cached_thumb_in(&thumb_cache_dir(), path, width, height)
}

// ====================== FILESYSTEM WATCHER (`notify`) ======================

/// Watches the screenshot root and up to 40 game subfolders for live gallery updates
/// (matching `hp2/ui.py:6179-6199`).
pub struct ScreenshotWatcher {
    watcher: Mutex<Option<RecommendedWatcher>>,
    watched: Mutex<HashSet<PathBuf>>,
    root: Mutex<PathBuf>,
}

impl ScreenshotWatcher {
    pub fn start<F>(root: PathBuf, on_change: F) -> Arc<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let on_change = Arc::new(on_change);
        let cb = Arc::clone(&on_change);
        let watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if res.is_ok() {
                cb();
            }
        })
        .ok();

        let inst = Arc::new(Self {
            watcher: Mutex::new(watcher),
            watched: Mutex::new(HashSet::new()),
            root: Mutex::new(root),
        });
        inst.sync_paths();
        inst
    }

    /// Retarget the watcher to `new_root`, unwatching any stale directories and
    /// watching `new_root` + up to 40 subfolders without holding locks across I/O.
    /// Returns `true` when the root path actually changed.
    pub fn set_root(&self, new_root: PathBuf) -> bool {
        let changed = {
            let mut r = self.root.lock().unwrap_or_else(|e| e.into_inner());
            if *r == new_root {
                false
            } else {
                *r = new_root;
                true
            }
        };
        self.sync_paths();
        changed
    }

    pub fn watched_paths(&self) -> HashSet<PathBuf> {
        self.watched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn sync_paths(&self) {
        let root = self.root.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut wanted = HashSet::new();
        if root.exists() {
            wanted.insert(root.clone());
            if let Ok(entries) = fs::read_dir(&root) {
                let mut subs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                subs.sort();
                for sub in subs.into_iter().take(40) {
                    wanted.insert(sub);
                }
            }
        }

        let mut w_guard = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut watcher) = *w_guard else {
            return;
        };
        let mut cur = self.watched.lock().unwrap_or_else(|e| e.into_inner());
        let to_remove: Vec<PathBuf> = cur.difference(&wanted).cloned().collect();
        for p in to_remove {
            let _ = watcher.unwatch(&p);
            cur.remove(&p);
        }
        let to_add: Vec<PathBuf> = wanted.difference(&cur).cloned().collect();
        for p in to_add {
            if watcher.watch(&p, RecursiveMode::NonRecursive).is_ok() {
                cur.insert(p);
            }
        }
    }
}

// ====================== CAPTURE ORCHESTRATION ======================

#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub base_dir: Option<PathBuf>,
    pub trim_bars: bool,
    pub copy_clipboard: bool,
    pub hide_cursor: bool,
    pub sound: String,
}

impl CaptureOptions {
    pub fn from_config(config: &serde_json::Value) -> Self {
        let opts = config.get("screenshot").and_then(serde_json::Value::as_object);
        let path = opts
            .and_then(|o| o.get("path"))
            .and_then(serde_json::Value::as_str)
            .map(crate::store::normalize_screenshot_path)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let sound = opts
            .and_then(|o| o.get("sound"))
            .and_then(serde_json::Value::as_str)
            .map(crate::store::normalize_screenshot_path)
            .unwrap_or_default();
        Self {
            base_dir: path,
            trim_bars: opts
                .and_then(|o| o.get("trim_bars"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true),
            copy_clipboard: opts
                .and_then(|o| o.get("copy_clipboard"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            hide_cursor: opts
                .and_then(|o| o.get("hide_cursor"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            sound,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureOutcome {
    pub path: String,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

/// Perform foreground window capture immediately, trim bars, play shutter sound,
/// and encode/save PNG (+ optional clipboard copy) on a background thread.
pub fn capture_and_deliver<F>(title: String, opts: CaptureOptions, on_saved: F) -> bool
where
    F: FnOnce(Result<CaptureOutcome, String>) + Send + 'static,
{
    let started = std::time::Instant::now();
    let Some(mut frame) = capture_window(opts.hide_cursor) else {
        return false;
    };
    debug_log(&format!(
        "capture {}x{} in {:.0} ms",
        frame.width,
        frame.height,
        started.elapsed().as_secs_f64() * 1000.0
    ));
    let folder_title = if title.trim().is_empty() {
        FOLDER_FALLBACK.to_string()
    } else {
        title.trim().to_string()
    };
    debug_log(&format!(
        "capture {}x{} -> folder {:?}",
        frame.width, frame.height, folder_title
    ));
    if opts.trim_bars {
        if let Some(trimmed) = trim_bars(&frame, 12, 4) {
            frame = trimmed;
        }
    }
    beep(&opts.sound);

    let store = ScreenshotStore::new(opts.base_dir);
    let copy_after = opts.copy_clipboard;
    let _ = std::thread::Builder::new()
        .name("hp-shot-save".to_string())
        .spawn(move || {
            let res = store.save(&frame, &folder_title, None).map(|path| {
                if copy_after {
                    let _ = copy_rgba_to_clipboard(&frame);
                }
                CaptureOutcome {
                    path: path.to_string_lossy().into_owned(),
                    title: folder_title,
                    width: frame.width,
                    height: frame.height,
                }
            });
            if let Err(ref err) = res {
                debug_log(&format!("capture not saved: {err}"));
            }
            on_saved(res);
        });
    true
}
