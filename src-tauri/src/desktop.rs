//! Desktop OS helpers for Phase 5+ UI parity:
//! - Launching PC & emulator visual novels (normal, Locale Emulator, GalFC, custom command)
//! - Parsing Locale Emulator `LEConfig.xml` profiles
//! - Opening URLs, revealing `.exe` files in Explorer, opening `%APPDATA%\HyggerPresence`
//! - Native Windows COM `IFileOpenDialog` file / multi-file / folder pickers

#[path = "shortcut.rs"]
pub(crate) mod shortcut;

use crate::emulators::{entry_emulator_key, is_emulator_entry, normalize_vita3k_title_id};
use crate::screenshot;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeProfile {
    pub name: String,
    pub guid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFilterSpec {
    pub name: String,
    pub pattern: String,
}

/// Launch a visual novel directly or through a configured launcher (`le`, `galfc`, `custom`).
/// Exact 1:1 port of `hp2/ui.py:LibraryPage.start_game()` and `_start_with()`.
pub fn launch_game(game: &Value, launcher: Option<&Value>) -> Result<(), String> {
    let raw_exe = game
        .get("exe")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw_exe.is_empty() {
        return Err("NO_EXE".to_string());
    }
    let exe = PathBuf::from(raw_exe);
    if !exe.exists() {
        return Err(format!("Executable not found:\n{}", exe.display()));
    }
    if exe.is_dir() {
        return Err("DIR_ONLY".to_string());
    }
    let cwd = exe.parent().unwrap_or_else(|| Path::new("."));

    if let Some(l) = launcher {
        let kind = l.get("type").and_then(Value::as_str).unwrap_or("custom");
        match kind {
            "le" => {
                let le_path = l.get("le_path").and_then(Value::as_str).unwrap_or("").trim();
                if le_path.is_empty() || !Path::new(le_path).exists() {
                    return Err(format!("LEProc.exe not found:\n{le_path}"));
                }
                let guid = l.get("guid").and_then(Value::as_str).unwrap_or("");
                Command::new(le_path)
                    .arg("-runas")
                    .arg(guid)
                    .arg(&exe)
                    .current_dir(cwd)
                    .spawn()
                    .map_err(|e| format!("Failed:\n{e}"))?;
                return Ok(());
            }
            "galfc" => {
                let path = l
                    .get("galfc_path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if path.is_empty() || !Path::new(path).exists() {
                    return Err(format!("GalFC.exe not found:\n{path}"));
                }
                Command::new(path)
                    .arg(&exe)
                    .current_dir(cwd)
                    .spawn()
                    .map_err(|e| format!("Failed:\n{e}"))?;
                return Ok(());
            }
            _ => {
                let cmd_tpl = l.get("command").and_then(Value::as_str).unwrap_or("");
                let quoted_exe = format!("\"{}\"", exe.display());
                let command = cmd_tpl.replace("%1", &quoted_exe);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    Command::new("cmd")
                        .arg("/C")
                        .raw_arg(&command)
                        .current_dir(cwd)
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn()
                        .map_err(|e| format!("Failed:\n{e}"))?;
                }
                #[cfg(not(windows))]
                {
                    Command::new("sh")
                        .arg("-c")
                        .arg(&command)
                        .current_dir(cwd)
                        .spawn()
                        .map_err(|e| format!("Failed:\n{e}"))?;
                }
                return Ok(());
            }
        }
    }

    #[cfg(windows)]
    if shortcut::is_indirect(&exe) {
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        // Let Shell read the original link, including its arguments, flags and Start In.
        let file = to_wide(raw_exe);
        let dir = to_wide(&cwd.to_string_lossy());
        let start = if shortcut::is_link(&exe) { PCWSTR::null() } else { PCWSTR(dir.as_ptr()) };
        let result = unsafe {
            ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), start, SW_SHOWNORMAL)
        }.0 as isize;
        return if result > 32 { Ok(()) } else { Err(format!("ShellExecute failed ({result})")) };
    }

    // Normal launch (PC or emulator with auto-boot arguments)
    let mut cmd = Command::new(&exe);
    cmd.current_dir(cwd);
    if is_emulator_entry(game) {
        let emu = entry_emulator_key(game);
        if emu == "vita3k" {
            let tid_raw = game
                .get("emulator_title_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tid = normalize_vita3k_title_id(tid_raw);
            if !tid.is_empty() {
                cmd.args(["-r", &tid]);
            }
        } else if emu == "ryujinx" {
            let rom = game
                .get("emulator_rom_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !rom.is_empty() && Path::new(rom).exists() {
                cmd.arg(rom);
            }
        } else if emu == "eden" {
            let rom = game
                .get("emulator_rom_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !rom.is_empty() && Path::new(rom).exists() {
                let exe_name = exe
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if exe_name == "eden-cli.exe" {
                    cmd.arg(rom);
                } else {
                    cmd.args(["-g", rom]);
                }
            }
        }
    }
    cmd.spawn().map_err(|e| format!("Failed:\n{e}"))?;
    Ok(())
}

/// Open an `http://` or `https://` URL in the user's default browser.
pub fn open_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("Only http/https URLs are supported.".to_string());
    }
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) > 32 {
            return Ok(());
        }
    }
    Command::new("explorer")
        .arg(trimmed)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFolderTarget {
    RevealFile(PathBuf),
    OpenDir(PathBuf),
}

/// Resolve how Explorer should be opened for a game path:
/// - Existing directory (`is_dir()`) -> open directly **inside** that directory
/// - Existing file (`is_file()`) -> reveal the file with `/select`
/// - Missing file whose parent directory exists -> open the parent directory
pub fn resolve_open_in_folder_target(raw_path: &str) -> Result<OpenFolderTarget, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("NO_EXE".to_string());
    }
    let target = PathBuf::from(trimmed);
    if target.is_dir() {
        return Ok(OpenFolderTarget::OpenDir(target));
    }
    if target.is_file() {
        return Ok(OpenFolderTarget::RevealFile(target));
    }
    if let Some(parent) = target.parent() {
        if parent.is_dir() {
            return Ok(OpenFolderTarget::OpenDir(parent.to_path_buf()));
        }
    }
    Err(format!("MISSING:{}", target.display()))
}

/// Resolve the initial directory for a native file/folder dialog from a configured path.
/// Directories open inside themselves; files open inside their parent directory.
pub fn resolve_dialog_initial_dir(initial_dir: Option<&str>) -> Option<PathBuf> {
    let dir = initial_dir?.trim();
    if dir.is_empty() {
        return None;
    }
    let path = Path::new(dir);
    if path.is_dir() {
        return Some(path.to_path_buf());
    }
    path.parent().filter(|p| p.is_dir()).map(Path::to_path_buf)
}

/// Reveal an executable in Explorer, open a directory directly when `raw_path` is a folder,
/// or open the parent directory if the file is gone.
/// Exact 1:1 port of `hp2/ui.py:LibraryPage.open_in_folder_of()` with clean `is_dir()` support.
pub fn open_in_folder(raw_path: &str) -> Result<(), String> {
    match resolve_open_in_folder_target(raw_path)? {
        OpenFolderTarget::OpenDir(dir) => {
            if screenshot::open_folder(&dir) {
                Ok(())
            } else {
                Err(format!("Could not open folder for {}", dir.display()))
            }
        }
        OpenFolderTarget::RevealFile(target) => {
            if screenshot::reveal_in_explorer(&target) {
                return Ok(());
            }
            if let Some(parent) = target.parent() {
                if screenshot::open_folder(parent) {
                    return Ok(());
                }
            }
            Err(format!("Could not open folder for {}", target.display()))
        }
    }
}

static RE_PROFILE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<Profile\b([^>]*)>").unwrap());
static RE_ATTR_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bName\s*=\s*"([^"]*)""#).unwrap());
static RE_ATTR_GUID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bGuid\s*=\s*"([^"]*)""#).unwrap());

/// Parse Locale Emulator profiles from `LEConfig.xml` content.
pub fn parse_le_profiles_xml(text: &str) -> Vec<LeProfile> {
    let mut out = Vec::new();
    for cap in RE_PROFILE_TAG.captures_iter(text) {
        let attrs = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let guid = RE_ATTR_GUID
            .captures(attrs)
            .and_then(|c| c.get(1))
            .map(|m| html_escape::decode_html_entities(m.as_str()).into_owned())
            .unwrap_or_default();
        if guid.is_empty() {
            continue;
        }
        let name = RE_ATTR_NAME
            .captures(attrs)
            .and_then(|c| c.get(1))
            .map(|m| html_escape::decode_html_entities(m.as_str()).into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unnamed".to_string());
        out.push(LeProfile { name, guid });
    }
    out
}

/// Read Locale Emulator profiles from `LEConfig.xml` sitting next to `LEProc.exe`.
/// Exact 1:1 port of `hp2/ui.py:LauncherDialog._profiles()` and `LeProfilesDialog._profiles()`.
pub fn read_le_profiles(le_path: &str) -> Vec<LeProfile> {
    let trimmed = le_path.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Some(parent) = Path::new(trimmed).parent() else {
        return Vec::new();
    };
    let cfg_path = parent.join("LEConfig.xml");
    let Ok(bytes) = fs::read(&cfg_path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    parse_le_profiles_xml(&text)
}

// ====================== NATIVE WINDOWS FILE / FOLDER PICKERS ======================

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn run_com_file_dialog(
    title: String,
    initial_dir: Option<String>,
    filters: Vec<FileFilterSpec>,
    pick_folders: bool,
    multi_select: bool,
    owner_hwnd: Option<isize>,
) -> Vec<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR,
        FOS_NODEREFERENCELINKS, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };

    // Run on a dedicated STA thread so COM apartment model never conflicts with Tokio/Tauri.
    std::thread::spawn(move || unsafe {
        let hr_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let should_uninit = hr_init.is_ok();

        let result = (|| -> windows::core::Result<Vec<String>> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;

            let mut opts = dialog.GetOptions()?;
            opts |= FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST;
            if pick_folders {
                opts |= FOS_PICKFOLDERS;
            } else {
                opts |= FOS_FILEMUSTEXIST;
                if filters.iter().any(|f| f.pattern.split(';').any(|p| p.eq_ignore_ascii_case("*.lnk"))) {
                    opts |= FOS_NODEREFERENCELINKS;
                }
            }
            if multi_select {
                opts |= FOS_ALLOWMULTISELECT;
            }
            dialog.SetOptions(opts)?;

            if !title.is_empty() {
                let w_title = to_wide(&title);
                let _ = dialog.SetTitle(PCWSTR(w_title.as_ptr()));
            }

            if let Some(f) = resolve_dialog_initial_dir(initial_dir.as_deref()) {
                let w_dir = to_wide(&f.to_string_lossy());
                if let Ok(item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w_dir.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&item);
                }
            }

            // Keep wide strings alive until after dialog.Show()
            let wide_filters: Vec<(Vec<u16>, Vec<u16>)> = if pick_folders {
                Vec::new()
            } else {
                filters
                    .iter()
                    .map(|f| (to_wide(&f.name), to_wide(&f.pattern)))
                    .collect()
            };
            if !wide_filters.is_empty() {
                let specs: Vec<COMDLG_FILTERSPEC> = wide_filters
                    .iter()
                    .map(|(n, p)| COMDLG_FILTERSPEC {
                        pszName: PCWSTR(n.as_ptr()),
                        pszSpec: PCWSTR(p.as_ptr()),
                    })
                    .collect();
                let _ = dialog.SetFileTypes(&specs);
            }

            let hwnd = owner_hwnd
                .filter(|&h| h != 0)
                .map(|h| HWND(h as *mut core::ffi::c_void))
                .unwrap_or(HWND(std::ptr::null_mut()));
            dialog.Show(hwnd)?;

            let mut paths = Vec::new();
            if multi_select {
                let items = dialog.GetResults()?;
                let count = items.GetCount()?;
                for idx in 0..count {
                    if let Ok(item) = items.GetItemAt(idx) {
                        if let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                            if let Ok(s) = pwstr.to_string() {
                                paths.push(s);
                            }
                            CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
                        }
                    }
                }
            } else {
                let item = dialog.GetResult()?;
                let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH)?;
                if let Ok(s) = pwstr.to_string() {
                    paths.push(s);
                }
                CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
            }
            Ok(paths)
        })();

        if should_uninit {
            CoUninitialize();
        }
        result.unwrap_or_default()
    })
    .join()
    .unwrap_or_default()
}

#[cfg(not(windows))]
fn run_com_file_dialog(
    _title: String,
    _initial_dir: Option<String>,
    _filters: Vec<FileFilterSpec>,
    _pick_folders: bool,
    _multi_select: bool,
    _owner_hwnd: Option<isize>,
) -> Vec<String> {
    Vec::new()
}

pub fn pick_file(
    title: String,
    initial_dir: Option<String>,
    filters: Vec<FileFilterSpec>,
    owner_hwnd: Option<isize>,
) -> Option<String> {
    run_com_file_dialog(title, initial_dir, filters, false, false, owner_hwnd)
        .into_iter()
        .next()
}

pub fn pick_files(
    title: String,
    initial_dir: Option<String>,
    filters: Vec<FileFilterSpec>,
    owner_hwnd: Option<isize>,
) -> Vec<String> {
    run_com_file_dialog(title, initial_dir, filters, false, true, owner_hwnd)
}

pub fn pick_folder(
    title: String,
    initial_dir: Option<String>,
    owner_hwnd: Option<isize>,
) -> Option<String> {
    run_com_file_dialog(title, initial_dir, Vec::new(), true, false, owner_hwnd)
        .into_iter()
        .next()
}

#[cfg(windows)]
pub fn list_installed_fonts() -> Vec<String> {
    use std::collections::BTreeMap;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Graphics::Gdi::{
        EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
    };

    unsafe extern "system" fn collect(
        font: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        data: LPARAM,
    ) -> i32 {
        // GDI calls us synchronously with the map passed below and a borrowed LOGFONTW.
        let names = &mut *(data.0 as *mut BTreeMap<String, String>);
        let face = &(*font).lfFaceName;
        let end = face.iter().position(|&c| c == 0).unwrap_or(face.len());
        if let Ok(family) = String::from_utf16(&face[..end]) {
            let name = family.trim();
            if !name.is_empty() && !name.starts_with('@') {
                names.entry(name.to_lowercase()).or_insert_with(|| name.to_owned());
            }
        }
        1
    }

    let mut names = BTreeMap::<String, String>::new();
    let filter = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    unsafe {
        let screen = HWND::default();
        let dc = GetDC(screen);
        if !dc.is_invalid() {
            let data = LPARAM(&mut names as *mut _ as isize);
            EnumFontFamiliesExW(dc, &filter, Some(collect), data, 0);
            ReleaseDC(screen, dc);
        }
    }
    names.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn installed_fonts_are_sorted_unique_horizontal_families() {
        let fonts = list_installed_fonts();
        assert!(!fonts.is_empty());
        assert!(fonts.iter().all(|f| !f.trim().is_empty() && !f.starts_with('@')));
        assert!(fonts.windows(2).all(|pair| pair[0].to_lowercase() < pair[1].to_lowercase()));
    }

    #[test]
    fn test_read_le_profiles_parses_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<LEConfig>
  <Profiles>
    <Profile Name="Run in Japanese" Guid="11111111-2222-3333-4444-555555555555" MainMenu="true" />
    <Profile Name="Run in Japanese &amp; Admin" Guid="aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" />
  </Profiles>
</LEConfig>"#;

        let profiles = parse_le_profiles_xml(xml);
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].name, "Run in Japanese");
        assert_eq!(profiles[0].guid, "11111111-2222-3333-4444-555555555555");
        assert_eq!(profiles[1].name, "Run in Japanese & Admin");
    }

    #[test]
    fn test_folder_only_open_in_folder_initial_dir_and_launch_safety() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&base).unwrap();
        let tmp = tempfile::tempdir_in(base).unwrap();
        let game_dir = tmp.path().join("MyVN");
        fs::create_dir(&game_dir).unwrap();
        let exe_file = game_dir.join("game.exe");
        fs::write(&exe_file, b"MZ").unwrap();

        // 1. Existing directory -> OpenDir(game_dir), NOT parent!
        assert_eq!(
            resolve_open_in_folder_target(&game_dir.to_string_lossy()).unwrap(),
            OpenFolderTarget::OpenDir(game_dir.clone())
        );

        // 2. Existing file -> RevealFile(exe_file)
        assert_eq!(
            resolve_open_in_folder_target(&exe_file.to_string_lossy()).unwrap(),
            OpenFolderTarget::RevealFile(exe_file.clone())
        );

        // 3. Missing file inside existing directory -> falls back to OpenDir(game_dir)
        let missing_exe = game_dir.join("removed.exe");
        assert_eq!(
            resolve_open_in_folder_target(&missing_exe.to_string_lossy()).unwrap(),
            OpenFolderTarget::OpenDir(game_dir.clone())
        );

        // 4. Dialog initial_dir for directory -> directory itself; for file -> parent directory
        assert_eq!(
            resolve_dialog_initial_dir(Some(&game_dir.to_string_lossy())),
            Some(game_dir.clone())
        );
        assert_eq!(
            resolve_dialog_initial_dir(Some(&exe_file.to_string_lossy())),
            Some(game_dir.clone())
        );

        // 5. launch_game on a directory returns clean DIR_ONLY signal instead of spawning Explorer/error
        let folder_game = serde_json::json!({ "exe": game_dir.to_string_lossy() });
        assert_eq!(launch_game(&folder_game, None).unwrap_err(), "DIR_ONLY");
    }
}

#[cfg(windows)]
pub fn save_export(owner: Option<isize>, name: String, ext: &str, bytes: &[u8]) -> Result<Option<String>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, ERROR_CANCELLED};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, CoCreateInstance,
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FileSaveDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM,
        FOS_OVERWRITEPROMPT, SIGDN_FILESYSPATH, Common::COMDLG_FILTERSPEC, SHCreateItemFromParsingName, IShellItem};
    let ext = ext.to_owned();
    let picked = std::thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| -> windows::core::Result<String> {
            let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            dlg.SetOptions(dlg.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
            let filter = to_wide(&format!("*.{ext}"));
            let label = to_wide(&ext.to_uppercase());
            dlg.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(label.as_ptr()), pszSpec: PCWSTR(filter.as_ptr()) }])?;
            dlg.SetDefaultExtension(PCWSTR(to_wide(&ext).as_ptr()))?;
            dlg.SetFileName(PCWSTR(to_wide(&name).as_ptr()))?;
            let folder = to_wide(&crate::core::APP_DIR.to_string_lossy());
            if let Ok(item) = SHCreateItemFromParsingName::<_,_,IShellItem>(PCWSTR(folder.as_ptr()), None) {
                let _ = dlg.SetFolder(&item);
            }
            dlg.Show(HWND(owner.unwrap_or_default() as *mut _))?;
            let path = dlg.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let value = path.to_string();
            CoTaskMemFree(Some(path.0.cast()));
            Ok(value?)
        })();
        CoUninitialize();
        result
    }).join().map_err(|_| "Save dialog failed".to_string())?;
    match picked {
        Ok(path) => {
            crate::store::replace_bytes(std::path::Path::new(&path), bytes).map_err(|e| e.to_string())?;
            Ok(Some(path))
        }
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

