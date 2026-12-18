//! Hygger Presence - GitHub Releases update check, streaming download, and PowerShell self-updater.
//!
//! Hardened for HTTPS-only GitHub Release host allowlisting, native GitHub API SHA-256 digest
//! verification, server-side verified release/download state, and full Unicode / metacharacter-safe
//! Windows paths.

use crate::core::GITHUB_REPO;
use crate::texthook::installer::{sha256_file, Sha256};
use crate::vndb::USER_AGENT;
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_LENGTH, USER_AGENT as HDR_USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::Url;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

static NON_DIGIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\d]+").unwrap());

/// Primary standalone Windows executable release asset name.
pub const PRIMARY_EXE_ASSET: &str = "HyggerPresence.exe";
/// Legacy executable release asset name retained for fallback detection only.
pub const LEGACY_EXE_ASSET: &str = "hygger-presence.exe";
/// Fixed safe temporary filename written under `%TEMP%` (zero path separators).
pub const SAFE_UPDATE_TEMP_FILENAME: &str = "HyggerPresence-update.exe";
/// Static PowerShell updater filename written under `%TEMP%`.
pub const UPDATE_SCRIPT_FILENAME: &str = "hygger_update.ps1";
/// Maximum allowed standalone executable download size (256 MiB).
pub const MAX_UPDATE_EXE_BYTES: u64 = 256 * 1024 * 1024;

/// Strict HTTPS host allowlist for GitHub Releases API and release asset downloads/redirects.
pub const GITHUB_ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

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

/// Static PowerShell updater script. Never interpolates paths into script source;
/// receives all dynamic values strictly via UTF-16LE process environment variables.
const STATIC_UPDATE_PS1: &str = concat!(
    "$ErrorActionPreference = 'Stop'\r\n",
    "$newExe = $env:NEW_EXE\r\n",
    "$targetExe = $env:TARGET_EXE\r\n",
    "$targetDir = $env:TARGET_DIR\r\n",
    "$logPath = $env:UPDATE_LOG\r\n",
    "$parentPid = 0\r\n",
    "[void][int]::TryParse($env:PARENT_PID, [ref]$parentPid)\r\n",
    "\r\n",
    "if ($parentPid -gt 0) {\r\n",
    "    $waited = 0\r\n",
    "    while ($waited -lt 60) {\r\n",
    "        $proc = Get-Process -Id $parentPid -ErrorAction SilentlyContinue\r\n",
    "        if ($null -eq $proc) { break }\r\n",
    "        Start-Sleep -Milliseconds 500\r\n",
    "        $waited++\r\n",
    "    }\r\n",
    "}\r\n",
    "Start-Sleep -Milliseconds 1000\r\n",
    "\r\n",
    "$moved = $false\r\n",
    "$lastErr = ''\r\n",
    "for ($tries = 0; $tries -lt 20; $tries++) {\r\n",
    "    try {\r\n",
    "        Move-Item -LiteralPath $newExe -Destination $targetExe -Force -ErrorAction Stop\r\n",
    "        $moved = $true\r\n",
    "        break\r\n",
    "    } catch {\r\n",
    "        $lastErr = $_.Exception.Message\r\n",
    "        Start-Sleep -Milliseconds 1000\r\n",
    "    }\r\n",
    "}\r\n",
    "\r\n",
    "if (-not $moved) {\r\n",
    "    if ($logPath) {\r\n",
    "        try {\r\n",
    "            $stamp = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'\r\n",
    "            $lines = @(\r\n",
    "                \"Could not replace `\"$targetExe`\" (still in use?) $stamp\",\r\n",
    "                \"The new version is at `\"$newExe`\"\"\r\n",
    "            )\r\n",
    "            if ($lastErr) { $lines += \"Error: $lastErr\" }\r\n",
    "            Set-Content -LiteralPath $logPath -Value $lines -Encoding UTF8\r\n",
    "        } catch {}\r\n",
    "    }\r\n",
    "    try { Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue } catch {}\r\n",
    "    exit 1\r\n",
    "}\r\n",
    "\r\n",
    "try {\r\n",
    "    Start-Process -FilePath $targetExe -WorkingDirectory $targetDir\r\n",
    "} catch {\r\n",
    "    if ($logPath) {\r\n",
    "        try {\r\n",
    "            $stamp = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'\r\n",
    "            Set-Content -LiteralPath $logPath -Value @(\r\n",
    "                \"Replaced `\"$targetExe`\" but failed to relaunch $stamp\",\r\n",
    "                $_.Exception.Message\r\n",
    "            ) -Encoding UTF8\r\n",
    "        } catch {}\r\n",
    "    }\r\n",
    "}\r\n",
    "try { Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue } catch {}\r\n",
);

// ====================== VERSION COMPARISON ======================

/// Split a version string (`"v2.4.6"`, `"2.4.4-rc1"`, etc.) into numeric components.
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

// ====================== URL ALLOWLIST & DIGEST VERIFICATION ======================

/// Validate that `raw` is a strict HTTPS URL targeting an exact allowlisted GitHub Releases host
/// with no embedded credentials or non-default port.
pub fn validate_github_release_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err("Invalid GitHub release URL".to_string());
    }
    let url = Url::parse(trimmed).map_err(|e| format!("Invalid GitHub release URL: {e}"))?;
    if url.scheme() != "https" {
        return Err("GitHub release URL must use HTTPS".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("GitHub release URL must not include credentials".to_string());
    }
    if url.port().is_some() {
        return Err("GitHub release URL must use the default HTTPS port".to_string());
    }
    let Some(host) = url.host_str() else {
        return Err("GitHub release URL is missing a host".to_string());
    };
    let host_lower = host.to_ascii_lowercase();
    if !GITHUB_ALLOWED_HOSTS.contains(&host_lower.as_str()) {
        return Err(format!("Untrusted download host: {host_lower}"));
    }
    Ok(url)
}

/// Redirect policy enforcing the HTTPS GitHub Releases host allowlist on every redirect hop.
pub(crate) fn github_redirect_policy() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("Too many redirects");
        }
        if let Err(reason) = validate_github_release_url(attempt.url().as_str()) {
            return attempt.error(reason);
        }
        attempt.follow()
    })
}

/// Build an HTTPS-only blocking `reqwest::Client` that enforces the GitHub Releases redirect policy.
pub(crate) fn build_github_client(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .https_only(true)
        .redirect(github_redirect_policy())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(|e| e.to_string())
}

/// Parse a GitHub Release API asset `digest` string (`"sha256:<64 hex chars>"`).
pub fn parse_sha256_digest(raw: &str) -> Result<String, String> {
    let Some(hex) = raw.strip_prefix("sha256:") else {
        return Err("Unsupported or malformed asset digest format".to_string());
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Malformed SHA-256 asset digest length or characters".to_string());
    }
    Ok(hex.to_ascii_lowercase())
}

/// Parse an optional JSON `digest` field from a GitHub Release API asset.
/// Absent or `null` returns `Ok(None)`; any non-null malformed value fails closed with `Err`.
pub fn parse_optional_digest_value(digest_field: Option<&Value>) -> Result<Option<String>, String> {
    match digest_field {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => parse_sha256_digest(s).map(Some),
        Some(_) => Err("Malformed asset digest: expected string".to_string()),
    }
}

/// Constant-time comparison of two ASCII hex digest strings (case-insensitive).
pub fn constant_time_eq_hex(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

/// Verify `actual_sha256_hex` against an optional GitHub Release API `digest` field.
/// Succeeds when `digest_field` is absent/null (no `SHA256SUMS.txt` required); fails closed
/// immediately on any malformed digest or SHA-256 mismatch.
pub fn verify_optional_digest(
    actual_sha256_hex: &str,
    digest_field: Option<&Value>,
) -> Result<(), String> {
    let Some(expected) = parse_optional_digest_value(digest_field)? else {
        return Ok(());
    };
    if !constant_time_eq_hex(actual_sha256_hex, &expected) {
        return Err("SHA-256 digest mismatch for downloaded release asset.".to_string());
    }
    Ok(())
}

// ====================== ASSET SELECTION & SERVER-SIDE STATE ======================

/// True if an `.exe` filename looks like a Windows installer/setup/uninstaller binary.
pub fn is_installer_exe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("setup")
        || lower.contains("installer")
        || lower.contains("uninstall")
        || lower.contains("nsis")
        || lower.contains("msi")
}

/// Validate a standalone release `.exe` asset filename, rejecting path traversal,
/// control characters, non-`.exe` extensions, and setup/installer executables.
pub fn validate_asset_name(name: &str) -> Result<&str, String> {
    if name.is_empty() || name.trim() != name {
        return Err("Invalid release asset name".to_string());
    }
    if name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains("..")
        || name.chars().any(|c| c.is_control())
    {
        return Err("Unsafe characters in release asset name".to_string());
    }
    if !name.to_ascii_lowercase().ends_with(".exe") {
        return Err("Release asset is not a .exe file".to_string());
    }
    if is_installer_exe_name(name) {
        return Err("Installer/setup executables are not eligible for in-place self-update".to_string());
    }
    Ok(name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedReleaseAsset {
    pub name: String,
    pub version: String,
    pub tag: String,
    pub download_url: String,
    pub size: Option<u64>,
    pub sha256_digest: Option<String>,
}

impl VerifiedReleaseAsset {
    /// Validate and construct a server-side verified release asset from GitHub API JSON.
    pub fn from_release(info: &Value, asset: &Value) -> Result<Self, String> {
        let name = asset
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "Release asset missing name".to_string())?;
        validate_asset_name(name)?;

        let raw_url = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .ok_or_else(|| "Release asset missing browser_download_url".to_string())?;
        let url = validate_github_release_url(raw_url)?;

        let size = asset.get("size").and_then(Value::as_u64);
        if size.is_some_and(|s| s > MAX_UPDATE_EXE_BYTES) {
            return Err("Release asset exceeds maximum allowed executable size".to_string());
        }

        let sha256_digest = parse_optional_digest_value(asset.get("digest"))?;

        let version = info
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let tag = info
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        Ok(Self {
            name: name.to_string(),
            version,
            tag,
            download_url: url.into(),
            size,
            sha256_digest,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDownload {
    pub path: PathBuf,
    pub sha256: String,
    pub version: String,
}

/// Fixed safe temp path under `%TEMP%` (`HyggerPresence-update.exe`, zero path separators).
pub fn safe_update_temp_path() -> PathBuf {
    std::env::temp_dir().join(SAFE_UPDATE_TEMP_FILENAME)
}

// ====================== GITHUB RELEASES LOOKUP ======================

/// Query GitHub Releases latest endpoint for `hyther1111/HyggerPresence`.
pub fn latest_release(timeout_secs: u64) -> Result<Value, String> {
    let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    validate_github_release_url(&url)?;
    let client = build_github_client(timeout_secs)?;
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
    validate_github_release_url(resp.url().as_str())?;
    let data = resp.json::<Value>().map_err(|e| e.to_string())?;
    let tag = data.get("tag_name").and_then(Value::as_str).unwrap_or("");
    let version = tag.trim_start_matches(['v', 'V']);
    let html_url = data
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|s| validate_github_release_url(s).is_ok())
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

/// Select the primary standalone `.exe` release asset, preferring `HyggerPresence.exe`,
/// rejecting setup/installer `.exe`s, unsafe filenames, and untrusted download URLs.
pub fn pick_exe(info: &Value) -> Option<Value> {
    let candidates: Vec<&Value> = info
        .get("assets")
        .and_then(Value::as_array)?
        .iter()
        .filter(|a| {
            let Some(name) = a.get("name").and_then(Value::as_str) else {
                return false;
            };
            if validate_asset_name(name).is_err() {
                return false;
            }
            let Some(url) = a.get("browser_download_url").and_then(Value::as_str) else {
                return false;
            };
            validate_github_release_url(url).is_ok()
        })
        .collect();

    if let Some(exact) = candidates.iter().find(|a| {
        a.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case(PRIMARY_EXE_ASSET))
    }) {
        return Some((*exact).clone());
    }
    if let Some(legacy) = candidates.iter().find(|a| {
        a.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case(LEGACY_EXE_ASSET))
    }) {
        return Some((*legacy).clone());
    }
    candidates
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.to_ascii_lowercase().contains("hygger"))
        })
        .map(|a| (*a).clone())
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
    pub sha256: String,
}

/// Stream the verified release `.exe` to `target` in 64 KB chunks over HTTPS-only GitHub hosts,
/// computing SHA-256 and invoking `progress(received, total)`.
pub fn download(
    download_url: &str,
    target: &Path,
    timeout_secs: u64,
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<DownloadStats, String> {
    let url = validate_github_release_url(download_url)?;
    let client = build_github_client(timeout_secs)?;

    let mut resp = client
        .get(url)
        .header(HDR_USER_AGENT, USER_AGENT)
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;

    validate_github_release_url(resp.url().as_str())?;

    let content_length = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if content_length > MAX_UPDATE_EXE_BYTES {
        return Err("Release download exceeds maximum allowed executable size.".to_string());
    }

    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut handle = File::create(target).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut received: u64 = 0;

    let stream_res: Result<(), String> = (|| {
        loop {
            let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            received = received.saturating_add(n as u64);
            if received > MAX_UPDATE_EXE_BYTES {
                return Err("Release download exceeds maximum allowed executable size.".to_string());
            }
            handle.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            hasher.update(&buf[..n]);
            if let Some(cb) = progress {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cb(received, content_length);
                }));
            }
        }
        handle.flush().map_err(|e| e.to_string())
    })();
    drop(handle);

    if let Err(err) = stream_res {
        let _ = fs::remove_file(target);
        return Err(err);
    }

    unblock(target);
    let disk_size = fs::metadata(target).map_err(|e| e.to_string())?.len();
    Ok(DownloadStats {
        bytes_written: disk_size,
        content_length,
        sha256: hasher.finalize_hex(),
    })
}

pub fn can_self_update() -> bool {
    #[cfg(windows)]
    {
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("exe"))
            })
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
    if size > MAX_UPDATE_EXE_BYTES {
        return Err("The downloaded file exceeds the maximum allowed size.".to_string());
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

/// Verify an already-downloaded file still exists on disk, is a valid PE executable,
/// and matches its recorded SHA-256 checksum.
pub fn verify_downloaded_file_integrity(dl: &VerifiedDownload) -> Result<(), String> {
    if !dl.path.is_file() {
        return Err("Verified update file is no longer present.".to_string());
    }
    validate_downloaded_exe(&dl.path, None, 0)?;
    let (_, actual_hash) = sha256_file(&dl.path)?;
    if !constant_time_eq_hex(&actual_hash, &dl.sha256) {
        return Err("Verified update file checksum changed on disk.".to_string());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadUpdateResult {
    pub ok: bool,
    pub message: String,
    pub path: Option<String>,
}

/// Download a server-side verified release `.exe` to the fixed safe temp path under `%TEMP%`,
/// verify PE header + size + optional GitHub API `digest`, and return the verified download state.
pub fn download_verified_update(
    release: &VerifiedReleaseAsset,
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<VerifiedDownload, String> {
    if !can_self_update() {
        return Err("This build runs from source, so it cannot replace itself.".to_string());
    }
    validate_asset_name(&release.name)?;
    validate_github_release_url(&release.download_url)?;

    let new_exe = safe_update_temp_path();
    let stats = download(&release.download_url, &new_exe, 120, progress)
        .map_err(|err| format!("Download failed: {err}"))?;

    if let Err(msg) = validate_downloaded_exe(&new_exe, release.size, stats.content_length) {
        let _ = fs::remove_file(&new_exe);
        return Err(msg);
    }

    if let Some(ref expected_hex) = release.sha256_digest {
        if !constant_time_eq_hex(&stats.sha256, expected_hex) {
            let _ = fs::remove_file(&new_exe);
            return Err(
                "Downloaded HyggerPresence.exe failed SHA-256 verification against GitHub release digest."
                    .to_string(),
            );
        }
    }

    let (_, disk_hash) = sha256_file(&new_exe).map_err(|e| {
        let _ = fs::remove_file(&new_exe);
        e
    })?;
    if !constant_time_eq_hex(&disk_hash, &stats.sha256) {
        let _ = fs::remove_file(&new_exe);
        return Err("Downloaded executable changed unexpectedly on disk.".to_string());
    }

    Ok(VerifiedDownload {
        path: new_exe,
        sha256: disk_hash,
        version: release.version.clone(),
    })
}

// ====================== POWERSHELL SWAP SCRIPT & INSTALL ON EXIT ======================

/// Reject empty paths and control characters (`\r`, `\n`, `\0`, etc.) defensively,
/// while preserving full Unicode (CJK) and Windows metacharacters (`&`, `%`, `^`, `!`, spaces).
pub fn validate_updater_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("Updater path cannot be empty".to_string());
    }
    let lossy = path.to_string_lossy();
    if lossy.chars().any(|c| matches!(c, '\0' | '\r' | '\n') || c.is_control()) {
        return Err("Updater path contains forbidden control characters".to_string());
    }
    Ok(())
}

/// Static PowerShell updater script source (never contains interpolated file paths).
pub fn updater_script_source() -> &'static str {
    STATIC_UPDATE_PS1
}

/// UTF-8 with BOM bytes for the static PowerShell updater script.
pub fn updater_script_bytes() -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + STATIC_UPDATE_PS1.len());
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    out.extend_from_slice(STATIC_UPDATE_PS1.as_bytes());
    out
}

/// Resolve the Windows PowerShell executable path safely via `%SystemRoot%`.
pub fn powershell_exe_path() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) {
        let candidate = PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("powershell.exe")
}

/// Minimal clean Windows environment allowlist.
pub fn clean_env() -> HashMap<String, String> {
    std::env::vars()
        .filter(|(k, _)| {
            let up = k.to_ascii_uppercase();
            ENV_KEEP.contains(&up.as_str())
        })
        .collect()
}

/// Construct the hardened PowerShell updater `Command`.
/// All dynamic paths (`NEW_EXE`, `TARGET_EXE`, `TARGET_DIR`, `UPDATE_LOG`) and `PARENT_PID`
/// are passed strictly via process environment variables — never interpolated into shell syntax.
pub fn build_update_command(
    script_path: &Path,
    new_exe: &Path,
    target: &Path,
    pid: u32,
) -> Result<Command, String> {
    validate_updater_path(script_path)?;
    validate_updater_path(new_exe)?;
    validate_updater_path(target)?;

    let target_dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    validate_updater_path(target_dir)?;

    let log_path = std::env::temp_dir().join("hygger_update_error.txt");
    validate_updater_path(&log_path)?;

    let mut cmd = Command::new(powershell_exe_path());
    cmd.args([
        OsStr::new("-NoProfile"),
        OsStr::new("-NonInteractive"),
        OsStr::new("-WindowStyle"),
        OsStr::new("Hidden"),
        OsStr::new("-ExecutionPolicy"),
        OsStr::new("Bypass"),
        OsStr::new("-File"),
        script_path.as_os_str(),
    ])
    .env_clear()
    .envs(clean_env())
    .env("NEW_EXE", new_exe.as_os_str())
    .env("TARGET_EXE", target.as_os_str())
    .env("TARGET_DIR", target_dir.as_os_str())
    .env("PARENT_PID", pid.to_string())
    .env("UPDATE_LOG", log_path.as_os_str());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    Ok(cmd)
}

/// Spawn the static UTF-8 BOM PowerShell updater that waits for this process PID to exit,
/// replaces the currently running executable in place (even if named `hygger-presence.exe`
/// or located under CJK / metacharacter folders), relaunches it, and removes itself.
pub fn install_on_exit(new_exe: &Path, target: Option<&Path>) -> bool {
    if !can_self_update() || !new_exe.is_file() {
        return false;
    }
    let resolved_target = match target {
        Some(t) => t.to_path_buf(),
        None => match std::env::current_exe() {
            Ok(exe) => exe,
            Err(_) => return false,
        },
    };
    let script_path = std::env::temp_dir().join(UPDATE_SCRIPT_FILENAME);
    if fs::write(&script_path, updater_script_bytes()).is_err() {
        return false;
    }
    let Ok(mut cmd) = build_update_command(&script_path, new_exe, &resolved_target, std::process::id()) else {
        let _ = fs::remove_file(&script_path);
        return false;
    };
    cmd.spawn().is_ok()
}

// ====================== SERVER-SIDE PENDING UPDATE STORE ======================

/// Shared server-side holder for verified release metadata and verified downloaded/scheduled updates.
pub struct PendingUpdateStore {
    verified_release: Mutex<Option<VerifiedReleaseAsset>>,
    downloaded: Mutex<Option<VerifiedDownload>>,
    scheduled: Mutex<Option<VerifiedDownload>>,
}

impl Default for PendingUpdateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingUpdateStore {
    pub fn new() -> Self {
        Self {
            verified_release: Mutex::new(None),
            downloaded: Mutex::new(None),
            scheduled: Mutex::new(None),
        }
    }

    pub fn set_verified_release(&self, release: Option<VerifiedReleaseAsset>) {
        *self
            .verified_release
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = release;
    }

    pub fn get_verified_release(&self) -> Option<VerifiedReleaseAsset> {
        self.verified_release
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn record_verified_download(&self, dl: VerifiedDownload, schedule: bool) {
        *self.downloaded.lock().unwrap_or_else(|e| e.into_inner()) = Some(dl.clone());
        if schedule {
            *self.scheduled.lock().unwrap_or_else(|e| e.into_inner()) = Some(dl);
        }
    }

    /// Schedule installation strictly for the server-side verified downloaded executable,
    /// re-confirming that it still exists on disk and matches its recorded SHA-256.
    pub fn schedule_verified_download(&self) -> Result<VerifiedDownload, String> {
        let candidate = self
            .downloaded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| {
                self.scheduled
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            })
            .ok_or_else(|| "No verified update download is available to install.".to_string())?;

        if let Err(err) = verify_downloaded_file_integrity(&candidate) {
            *self.scheduled.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(err);
        }

        *self.scheduled.lock().unwrap_or_else(|e| e.into_inner()) = Some(candidate.clone());
        Ok(candidate)
    }

    pub fn has_scheduled(&self) -> bool {
        self.scheduled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn get(&self) -> Option<PathBuf> {
        self.scheduled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|d| d.path.clone())
    }

    /// Consume the scheduled update on app exit ONLY if the file still exists and still matches
    /// its recorded SHA-256 checksum.
    pub fn take_verified_for_install(&self) -> Option<VerifiedDownload> {
        let dl = self
            .scheduled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()?;
        verify_downloaded_file_integrity(&dl).ok()?;
        Some(dl)
    }
}
