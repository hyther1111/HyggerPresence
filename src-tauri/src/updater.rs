//! Hygger Presence - GitHub Releases update check, streaming download, and `.bat` self-updater.
//!
//! 1:1 port of `hp2/updater.py`.

use crate::core::GITHUB_REPO;
use crate::vndb::USER_AGENT;
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_LENGTH, USER_AGENT as HDR_USER_AGENT};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

static NON_DIGIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\d]+").unwrap());

const ENV_KEEP: &[&str] = &[
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "TEMP",
    "TMP",
    "PATH",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOMESHARE",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "PUBLIC",
    "ALLUSERSPROFILE",
    "SESSIONNAME",
];

// ====================== VERSION COMPARISON ======================

/// Split a version string (`"v2.4.5"`, `"2.4.4-rc1"`, etc.) into numeric components.
pub fn version_tuple(value: &str) -> Vec<u64> {
    let parts: Vec<u64> = NON_DIGIT_RE
        .split(value)
        .filter(|piece| !piece.is_empty() && piece.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|piece| piece.parse::<u64>().ok())
        .collect();
    if parts.is_empty() {
        vec![0]
    } else {
        parts
    }
}

/// True when `candidate` is strictly newer than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    version_tuple(candidate) > version_tuple(current)
}

// ====================== GITHUB RELEASES LOOKUP ======================

/// Query GitHub Releases latest endpoint for `hyther1111/HyggerPresence`.
pub fn latest_release(timeout_secs: u64) -> Result<Value, String> {
    let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let client = Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(&url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(HDR_USER_AGENT, USER_AGENT)
        .send()
        .map_err(|e| e.to_string())?;

    if resp.status().as_u16() == 404 {
        return Ok(json!({
            "status": "no-release",
            "url": format!("https://github.com/{GITHUB_REPO}/releases"),
        }));
    }
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let data = resp.json::<Value>().map_err(|e| e.to_string())?;
    let tag = data
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = tag.trim_start_matches(['v', 'V']);
    let html_url = data
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{GITHUB_REPO}/releases/latest"));
    let notes = data
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let assets = data
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    Ok(json!({
        "status": "ok",
        "version": version,
        "tag": tag,
        "url": html_url,
        "notes": notes,
        "assets": assets,
    }))
}

/// Select the best `.exe` release asset (preferring names containing `"hygger"`).
pub fn pick_exe(info: &Value) -> Option<Value> {
    let assets: Vec<&Value> = info
        .get("assets")
        .and_then(Value::as_array)?
        .iter()
        .filter(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase()
                .ends_with(".exe")
        })
        .collect();
    if let Some(preferred) = assets.iter().find(|a| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase()
            .contains("hygger")
    }) {
        return Some((*preferred).clone());
    }
    assets.first().map(|a| (*a).clone())
}

// ====================== DOWNLOAD & VERIFICATION ======================

/// Remove the NTFS mark-of-the-web (`:Zone.Identifier`) alternate data stream.
pub fn unblock(path: &Path) {
    let ads = format!("{}:Zone.Identifier", path.to_string_lossy());
    let _ = fs::remove_file(ads);
}

#[derive(Debug, Clone)]
pub struct DownloadStats {
    pub bytes_written: u64,
    pub content_length: u64,
}

/// Stream the release `.exe` to `target` in 64 KB chunks, invoking `progress(received, total)`.
pub fn download(
    asset: &Value,
    target: &Path,
    timeout_secs: u64,
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<DownloadStats, String> {
    let download_url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Release asset missing browser_download_url".to_string())?;

    let client = Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(|e| e.to_string())?;

    let mut resp = client
        .get(download_url)
        .header(HDR_USER_AGENT, USER_AGENT)
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;

    let content_length = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);

    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut handle = File::create(target).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 16];
    let mut received: u64 = 0;

    loop {
        let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        handle.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        received += n as u64;
        if let Some(cb) = progress {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cb(received, content_length);
            }));
        }
    }
    handle.flush().map_err(|e| e.to_string())?;
    drop(handle);

    unblock(target);
    let disk_size = fs::metadata(target).map_err(|e| e.to_string())?.len();
    Ok(DownloadStats {
        bytes_written: disk_size,
        content_length,
    })
}

pub fn can_self_update() -> bool {
    #[cfg(windows)]
    {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("exe")))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Validate a downloaded update executable: size >= 100 KB, matches expected / Content-Length,
/// and starts with the Windows PE `MZ` magic bytes.
pub fn validate_downloaded_exe(
    path: &Path,
    expected_size: Option<u64>,
    content_length: u64,
) -> Result<(), String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("Could not read the download: {e}"))?
        .len();
    if size < 100_000 {
        return Err(format!("The download looks incomplete ({size} bytes)."));
    }
    if content_length > 0 && size != content_length {
        return Err(format!(
            "The download looks incomplete ({size} of {content_length} bytes). Try again."
        ));
    }
    if let Some(exp) = expected_size {
        if exp > 0 && size != exp {
            return Err(format!(
                "The download looks incomplete ({size} of {exp} bytes). Try again."
            ));
        }
    }
    let mut head = [0u8; 2];
    let mut file = File::open(path).map_err(|e| format!("Could not read the download: {e}"))?;
    file.read_exact(&mut head)
        .map_err(|e| format!("Could not read the download: {e}"))?;
    if &head != b"MZ" {
        return Err("The downloaded file is not a Windows executable.".to_string());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadUpdateResult {
    pub ok: bool,
    pub message: String,
    pub path: Option<String>,
}

/// Download the release `.exe` to `%TEMP%` and verify size + `Content-Length` + `MZ` header.
pub fn download_update(
    asset: &Value,
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> DownloadUpdateResult {
    if !can_self_update() {
        return DownloadUpdateResult {
            ok: false,
            message: "This build runs from source, so it cannot replace itself.".to_string(),
            path: None,
        };
    }
    let raw_name = asset
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("new");
    let new_exe = std::env::temp_dir().join(format!("HyggerPresence-{raw_name}.exe"));

    let stats = match download(asset, &new_exe, 120, progress) {
        Ok(s) => s,
        Err(err) => {
            return DownloadUpdateResult {
                ok: false,
                message: format!("Download failed: {err}"),
                path: None,
            };
        }
    };

    let expected = asset.get("size").and_then(Value::as_u64);
    if let Err(msg) = validate_downloaded_exe(&new_exe, expected, stats.content_length) {
        return DownloadUpdateResult {
            ok: false,
            message: msg,
            path: None,
        };
    }

    DownloadUpdateResult {
        ok: true,
        message: String::new(),
        path: Some(new_exe.to_string_lossy().into_owned()),
    }
}

// ====================== BATCH SWAP SCRIPT & INSTALL ON EXIT ======================

/// Generate the exact `.bat` updater script (`hp2/updater.py:98-154`).
pub fn update_script_with_pid(new_exe: &Path, target: &Path, pid: u32) -> String {
    let log = std::env::temp_dir().join("hygger_update_error.txt");
    let dir = target
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());

    let template = concat!(
        "@echo off\r\n",
        "setlocal\r\n",
        "set \"_MEIPASS2=\"\r\n",
        "set \"_MEIPASS=\"\r\n",
        "set \"_PYI_ARCHIVE_FILE=\"\r\n",
        "set \"_PYI_PARENT_PROCESS_LEVEL=\"\r\n",
        "set \"_PYI_SPLASH_IPC=\"\r\n",
        "set \"PYTHONHOME=\"\r\n",
        "set \"PYTHONPATH=\"\r\n",
        "set \"PYTHONSTARTUP=\"\r\n",
        "set \"TCL_LIBRARY=\"\r\n",
        "set \"TK_LIBRARY=\"\r\n",
        "set /a tries=0\r\n",
        ":wait\r\n",
        "tasklist /FI \"PID eq @PID@\" 2>NUL | find \" @PID@ \" >NUL\r\n",
        "if not errorlevel 1 (\r\n",
        "  ping -n 2 127.0.0.1 >NUL\r\n",
        "  goto wait\r\n",
        ")\r\n",
        "ping -n 3 127.0.0.1 >NUL\r\n",
        ":move\r\n",
        "move /Y \"@NEW@\" \"@TARGET@\" >NUL 2>&1\r\n",
        "if not errorlevel 1 goto started\r\n",
        "set /a tries+=1\r\n",
        "if %tries% geq 20 goto failed\r\n",
        "ping -n 2 127.0.0.1 >NUL\r\n",
        "goto move\r\n",
        ":failed\r\n",
        "echo Could not replace \"@TARGET@\" (still in use?) %date% %time% > \"@LOG@\"\r\n",
        "echo The new version is at \"@NEW@\" >> \"@LOG@\"\r\n",
        "del \"%~f0\"\r\n",
        "exit /b 1\r\n",
        ":started\r\n",
        "cd /d \"@DIR@\"\r\n",
        "start \"\" /D \"@DIR@\" \"@TARGET@\"\r\n",
        "del \"%~f0\"\r\n",
    );

    template
        .replace("@PID@", &pid.to_string())
        .replace("@NEW@", &new_exe.to_string_lossy())
        .replace("@TARGET@", &target.to_string_lossy())
        .replace("@DIR@", &dir)
        .replace("@LOG@", &log.to_string_lossy())
}

pub fn update_script(new_exe: &Path, target: &Path) -> String {
    update_script_with_pid(new_exe, target, std::process::id())
}

/// Minimal clean Windows environment allowlist (`hp2/updater.py:162-178`).
pub fn clean_env() -> HashMap<String, String> {
    std::env::vars()
        .filter(|(k, _)| {
            let up = k.to_ascii_uppercase();
            ENV_KEEP.contains(&up.as_str())
        })
        .collect()
}

/// Spawn the `.bat` updater that waits for this process PID to exit, swaps the exe,
/// relaunches it, and deletes itself.
pub fn install_on_exit(new_exe: &Path, target: Option<&Path>) -> bool {
    if !can_self_update() || !new_exe.exists() {
        return false;
    }
    let resolved_target = match target {
        Some(t) => t.to_path_buf(),
        None => match std::env::current_exe() {
            Ok(exe) => exe,
            Err(_) => return false,
        },
    };
    let script_path = std::env::temp_dir().join("hygger_update.bat");
    let script_body = update_script(new_exe, &resolved_target);
    let ascii_bytes: Vec<u8> = script_body
        .bytes()
        .filter(|&b| b.is_ascii())
        .collect();
    if fs::write(&script_path, ascii_bytes).is_err() {
        return false;
    }

    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/c", &script_path.to_string_lossy()])
        .env_clear()
        .envs(clean_env());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().is_ok()
}

/// Shared holder for a downloaded update scheduled to install on app exit ("Later").
pub struct PendingUpdateStore {
    path: Mutex<Option<PathBuf>>,
}

impl Default for PendingUpdateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingUpdateStore {
    pub fn new() -> Self {
        Self {
            path: Mutex::new(None),
        }
    }

    pub fn set(&self, path: Option<PathBuf>) {
        *self.path.lock().unwrap_or_else(|e| e.into_inner()) = path;
    }

    pub fn get(&self) -> Option<PathBuf> {
        self.path.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn take(&self) -> Option<PathBuf> {
        self.path.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}
