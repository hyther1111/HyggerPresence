//! On-demand official LunaHook runtime manager.
//!
//! Downloads official SignPath-signed `LunaTranslator_x64.zip` from
//! `HIllya51/LunaTranslator` GitHub Releases ONLY when the user explicitly
//! requests installation, extracts ONLY the 5 required LunaHook runtime binaries
//! into `%APPDATA%\HyggerPresence\hook\`, verifies PE magic & SHA-256 checksums,
//! and supports clean repair/re-download and uninstall.

use crate::core::{debug_log, APP_DIR, APP_VERSION};
use crate::store::write_json_atomic;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zip::ZipArchive;

pub const LUNA_RELEASE_REPO: &str = "HIllya51/LunaTranslator";
pub const LUNA_RELEASE_API_URL: &str =
    "https://api.github.com/repos/HIllya51/LunaTranslator/releases/latest";
pub const LUNA_PREFERRED_ASSET: &str = "LunaTranslator_x64.zip";
/// Maximum allowed LunaHook archive download size (128 MiB; current upstream x64 zip is ~64 MiB).
pub const MAX_LUNA_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum total uncompressed size extracted across the 5 allowlisted LunaHook binaries (128 MiB).
pub const MAX_LUNA_UNPACKED_BYTES: u64 = 128 * 1024 * 1024;

/// The exact 5 official LunaHook runtime binaries extracted on demand.
pub const REQUIRED_RUNTIME_FILES: &[&str] = &[
    "LunaHost64.dll",
    "LunaHook32.dll",
    "LunaHook64.dll",
    "LunaSubprocess32.exe",
    "LunaSubprocess64.exe",
];

pub const MANIFEST_FILENAME: &str = "manifest.json";

pub fn default_hook_dir() -> PathBuf {
    APP_DIR.join("hook")
}

// ====================== PURE FIPS 180-4 SHA-256 ======================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
    0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
    0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
    0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
    0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
    0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        let mut offset = 0;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            offset += take;
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while offset + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[offset..offset + 64]);
            self.compress(&block);
            offset += 64;
        }
        if offset < data.len() {
            let rem = data.len() - offset;
            self.buf[..rem].copy_from_slice(&data[offset..]);
            self.buf_len = rem;
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let deltas = [a, b, c, d, e, f, g, h];
        for i in 0..8 {
            self.h[i] = self.h[i].wrapping_add(deltas[i]);
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = String::with_capacity(64);
        for word in &self.h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

pub fn sha256_file(path: &Path) -> Result<(u64, String), String> {
    let mut f = File::open(path).map_err(|e| format!("open {} failed: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read {} failed: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize_hex()))
}

// ====================== MANIFEST & STATUS TYPES ======================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFileEntry {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeManifest {
    pub source_repo: String,
    pub version: String,
    pub asset_name: String,
    pub installed_at: String,
    pub files: HashMap<String, ManifestFileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RuntimeInstallStatus {
    NotInstalled {
        hook_dir: String,
    },
    Installed {
        version: String,
        installed_at: String,
        hook_dir: String,
    },
    CorruptedOrBlocked {
        version: String,
        missing_files: Vec<String>,
        mismatched_files: Vec<String>,
        hook_dir: String,
    },
}

impl RuntimeInstallStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, RuntimeInstallStatus::Installed { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallProgress {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: u8,
    pub version: String,
    pub message: String,
}

/// Inspect `%APPDATA%\HyggerPresence\hook\` and verify presence + SHA-256 integrity
/// of all 5 required LunaHook binaries against `manifest.json`.
pub fn inspect_runtime_in(hook_dir: &Path) -> RuntimeInstallStatus {
    let dir_str = hook_dir.to_string_lossy().into_owned();
    let manifest_path = hook_dir.join(MANIFEST_FILENAME);

    let any_binary_present = REQUIRED_RUNTIME_FILES
        .iter()
        .any(|name| hook_dir.join(name).exists());

    if !manifest_path.exists() && !any_binary_present {
        return RuntimeInstallStatus::NotInstalled { hook_dir: dir_str };
    }

    let manifest: Option<RuntimeManifest> = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let version = manifest
        .as_ref()
        .map(|m| m.version.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let installed_at = manifest
        .as_ref()
        .map(|m| m.installed_at.clone())
        .unwrap_or_default();

    let mut missing = Vec::new();
    let mut mismatched = Vec::new();

    for &name in REQUIRED_RUNTIME_FILES {
        let file_path = hook_dir.join(name);
        if !file_path.exists() {
            missing.push(name.to_string());
            continue;
        }
        match sha256_file(&file_path) {
            Ok((size, hash)) => {
                if size < 64 {
                    mismatched.push(name.to_string());
                    continue;
                }
                if let Some(ref m) = manifest {
                    if let Some(expected) = m.files.get(name) {
                        if expected.size != size || expected.sha256 != hash {
                            mismatched.push(name.to_string());
                        }
                    } else {
                        mismatched.push(name.to_string());
                    }
                }
            }
            Err(_) => {
                // File exists on disk but cannot be opened (e.g. Windows Defender quarantine lock)
                mismatched.push(name.to_string());
            }
        }
    }

    if missing.is_empty() && mismatched.is_empty() && manifest.is_some() {
        RuntimeInstallStatus::Installed {
            version,
            installed_at,
            hook_dir: dir_str,
        }
    } else {
        RuntimeInstallStatus::CorruptedOrBlocked {
            version,
            missing_files: missing,
            mismatched_files: mismatched,
            hook_dir: dir_str,
        }
    }
}

/// Map a ZIP entry path (case-insensitive) to one of our 5 required target filenames.
pub fn match_required_zip_entry(entry_name: &str) -> Option<&'static str> {
    let norm = entry_name.replace('\\', "/").to_lowercase();
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    match base {
        "lunahost64.dll" => Some("LunaHost64.dll"),
        "lunahook32.dll" => Some("LunaHook32.dll"),
        "lunahook64.dll" => Some("LunaHook64.dll"),
        "lunasubprocess32.exe" => Some("LunaSubprocess32.exe"),
        "lunasubprocess64.exe" => Some("LunaSubprocess64.exe"),
        _ => None,
    }
}

/// Validate a LunaHook GitHub release asset's download URL, declared size, and optional
/// GitHub Release API `digest` field before downloading.
pub fn validate_lunahook_asset(
    download_url: &str,
    size: u64,
    digest: Option<&serde_json::Value>,
) -> Result<Option<String>, String> {
    crate::updater::validate_github_release_url(download_url)?;
    if size > MAX_LUNA_ARCHIVE_BYTES {
        return Err(format!(
            "LunaHook archive size ({size} bytes) exceeds maximum allowed limit ({MAX_LUNA_ARCHIVE_BYTES} bytes)."
        ));
    }
    crate::updater::parse_optional_digest_value(digest)
}

/// Verify a downloaded LunaHook ZIP archive against the download size cap and optional
/// GitHub Release API `digest` (`"sha256:..."`), failing closed on any mismatch or malformed digest.
pub fn verify_lunahook_archive_digest(
    zip_path: &Path,
    digest: Option<&serde_json::Value>,
) -> Result<String, String> {
    let (size, actual_hash) = sha256_file(zip_path)?;
    if size > MAX_LUNA_ARCHIVE_BYTES {
        return Err(format!(
            "LunaHook archive size ({size} bytes) exceeds maximum allowed limit ({MAX_LUNA_ARCHIVE_BYTES} bytes)."
        ));
    }
    crate::updater::verify_optional_digest(&actual_hash, digest)?;
    Ok(actual_hash)
}

/// Extract ONLY the 5 required LunaHook binaries from an official `LunaTranslator_x64.zip`
/// into `hook_dir` via an atomic staging folder, enforcing the uncompressed size cap,
/// verifying PE `MZ` header, and computing SHA-256.
pub fn extract_lunahook_from_zip(
    zip_path: &Path,
    hook_dir: &Path,
    version: &str,
    asset_name: &str,
    on_progress: &mut dyn FnMut(InstallProgress),
) -> Result<RuntimeManifest, String> {
    extract_lunahook_from_zip_with_limit(
        zip_path,
        hook_dir,
        version,
        asset_name,
        MAX_LUNA_UNPACKED_BYTES,
        on_progress,
    )
}

/// Same as `extract_lunahook_from_zip` with an explicit total uncompressed byte cap.
pub fn extract_lunahook_from_zip_with_limit(
    zip_path: &Path,
    hook_dir: &Path,
    version: &str,
    asset_name: &str,
    max_unpacked_bytes: u64,
    on_progress: &mut dyn FnMut(InstallProgress),
) -> Result<RuntimeManifest, String> {
    fs::create_dir_all(hook_dir)
        .map_err(|e| format!("failed to create hook directory {}: {e}", hook_dir.display()))?;

    let staging = hook_dir.join(".staging");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)
        .map_err(|e| format!("failed to create staging dir: {e}"))?;

    let file = File::open(zip_path)
        .map_err(|e| format!("failed to open archive {}: {e}", zip_path.display()))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("invalid LunaHook ZIP archive: {e}"))?;

    let mut extracted_files: HashMap<String, ManifestFileEntry> = HashMap::new();
    let total_required = REQUIRED_RUNTIME_FILES.len() as u64;
    let mut total_unpacked = 0u64;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed reading ZIP entry #{idx}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(target_name) = match_required_zip_entry(entry.name()) else {
            continue;
        };
        if extracted_files.contains_key(target_name) {
            continue;
        }
        if entry.is_symlink() {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("Refusing symlink entry for {target_name} in ZIP archive"));
        }
        if entry.size() > max_unpacked_bytes.saturating_sub(total_unpacked) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!(
                "LunaHook archive exceeds maximum uncompressed size limit ({max_unpacked_bytes} bytes)"
            ));
        }

        let staged_path = staging.join(target_name);
        let mut out = File::create(&staged_path)
            .map_err(|e| format!("failed creating staged file {target_name}: {e}"))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 65536];
        let mut size = 0u64;
        let mut magic = [0u8; 2];
        let mut magic_filled = 0usize;

        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("failed reading {target_name} from ZIP: {e}"))?;
            if n == 0 {
                break;
            }
            total_unpacked = total_unpacked.saturating_add(n as u64);
            if total_unpacked > max_unpacked_bytes {
                drop(out);
                let _ = fs::remove_dir_all(&staging);
                return Err(format!(
                    "LunaHook archive exceeds maximum uncompressed size limit ({max_unpacked_bytes} bytes)"
                ));
            }
            if magic_filled < 2 {
                let take = (2 - magic_filled).min(n);
                magic[magic_filled..magic_filled + take].copy_from_slice(&buf[..take]);
                magic_filled += take;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("failed writing {target_name}: {e}"))?;
            hasher.update(&buf[..n]);
            size += n as u64;
        }
        drop(out);

        if size < 64 || &magic != b"MZ" {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!(
                "Extracted {target_name} is not a valid Windows PE binary"
            ));
        }

        extracted_files.insert(
            target_name.to_string(),
            ManifestFileEntry {
                size,
                sha256: hasher.finalize_hex(),
            },
        );

        let done_count = extracted_files.len() as u64;
        let pct = (75 + (done_count * 20 / total_required)).min(95) as u8;
        on_progress(InstallProgress {
            stage: "extracting".to_string(),
            downloaded_bytes: done_count,
            total_bytes: total_required,
            percent: pct,
            version: version.to_string(),
            message: format!("Extracting {target_name}..."),
        });

        if extracted_files.len() == REQUIRED_RUNTIME_FILES.len() {
            break;
        }
    }

    let missing: Vec<&str> = REQUIRED_RUNTIME_FILES
        .iter()
        .copied()
        .filter(|name| !extracted_files.contains_key(*name))
        .collect();
    if !missing.is_empty() {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!(
            "Archive is missing required LunaHook binaries: {}",
            missing.join(", ")
        ));
    }

    on_progress(InstallProgress {
        stage: "verifying".to_string(),
        downloaded_bytes: total_required,
        total_bytes: total_required,
        percent: 97,
        version: version.to_string(),
        message: "Verifying integrity...".to_string(),
    });

    // Move staged files into final hook_dir cleanly.
    for &name in REQUIRED_RUNTIME_FILES {
        let src = staging.join(name);
        let dst = hook_dir.join(name);
        if dst.exists() {
            let _ = fs::remove_file(&dst);
        }
        fs::rename(&src, &dst)
            .or_else(|_| fs::copy(&src, &dst).map(|_| ()))
            .map_err(|e| {
                format!(
                    "Failed installing {name} (file may be locked or blocked by antivirus): {e}"
                )
            })?;
    }
    let _ = fs::remove_dir_all(&staging);

    let manifest = RuntimeManifest {
        source_repo: LUNA_RELEASE_REPO.to_string(),
        version: version.to_string(),
        asset_name: asset_name.to_string(),
        installed_at: Utc::now().to_rfc3339(),
        files: extracted_files,
    };
    let manifest_val = serde_json::to_value(&manifest).map_err(|e| e.to_string())?;
    write_json_atomic(&hook_dir.join(MANIFEST_FILENAME), &manifest_val)?;

    on_progress(InstallProgress {
        stage: "done".to_string(),
        downloaded_bytes: total_required,
        total_bytes: total_required,
        percent: 100,
        version: version.to_string(),
        message: format!("LunaHook {version} ready"),
    });

    Ok(manifest)
}

#[derive(Debug, Clone, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    #[serde(default)]
    digest: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    assets: Vec<GhAsset>,
}

fn build_luna_client(timeout_secs: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(crate::updater::github_redirect_policy())
        .user_agent(format!("HyggerPresence/{APP_VERSION}"))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(|e| format!("HTTP client init failed: {e}"))
}

fn latest_runtime(client: &reqwest::blocking::Client) -> Result<(String, GhAsset), String> {
    crate::updater::validate_github_release_url(LUNA_RELEASE_API_URL)?;
    let resp = client
        .get(LUNA_RELEASE_API_URL)
        .timeout(Duration::from_secs(12))
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|e| format!("Failed contacting GitHub Releases: {e}"))?
        .error_for_status()
        .map_err(|e| format!("GitHub Releases API error: {e}"))?;
    crate::updater::validate_github_release_url(resp.url().as_str())?;
    let release: GhRelease = resp
        .json()
        .map_err(|e| format!("Invalid GitHub release JSON: {e}"))?;

    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(LUNA_PREFERRED_ASSET))
        .or_else(|| {
            release.assets.iter().find(|a| {
                let lower = a.name.to_lowercase();
                lower.starts_with("lunatranslator_x64") && lower.ends_with(".zip")
            })
        })
        .ok_or_else(|| {
            format!(
                "Could not find {LUNA_PREFERRED_ASSET} in release {}",
                release.tag_name
            )
        })?;
    validate_lunahook_asset(&asset.browser_download_url, asset.size, asset.digest.as_ref())?;
    Ok((release.tag_name, asset.clone()))
}

pub(crate) fn latest_version() -> Result<String, String> {
    let client = build_luna_client(15)?;
    latest_runtime(&client).map(|(version, _)| version)
}

/// Download the latest official `LunaTranslator_x64.zip` from GitHub Releases and
/// install the 5 LunaHook runtime binaries into `hook_dir`.
pub fn download_and_install_runtime(
    hook_dir: &Path,
    expected: Option<&str>,
    mut on_progress: impl FnMut(InstallProgress),
) -> Result<RuntimeManifest, String> {
    fs::create_dir_all(hook_dir)
        .map_err(|e| format!("failed creating {}: {e}", hook_dir.display()))?;

    on_progress(InstallProgress {
        stage: "fetching_release".to_string(),
        downloaded_bytes: 0,
        total_bytes: 0,
        percent: 2,
        version: String::new(),
        message: "Checking latest official LunaHook release...".to_string(),
    });

    let client = build_luna_client(300)?;

    let (version, asset) = latest_runtime(&client)?;
    let allowed = || expected.is_none_or(|tag| {
        matches!(inspect_runtime_in(hook_dir), RuntimeInstallStatus::Installed { version: current, .. }
            if crate::update_policy::still_allowed("lunahook", tag, &version, &current))
    });
    if !allowed() { return Err("Release changed".into()); }
    validate_lunahook_asset(&asset.browser_download_url, asset.size, asset.digest.as_ref())?;
    let asset_name = asset.name.clone();
    let expected_size = asset.size;
    debug_log(&format!(
        "texthook: downloading {asset_name} ({version}, {expected_size} bytes)"
    ));

    let tmp_zip = hook_dir.join(".lunahook-download.zip.part");
    let _ = fs::remove_file(&tmp_zip);

    let mut resp = client
        .get(&asset.browser_download_url)
        .send()
        .map_err(|e| format!("Download failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Download HTTP error: {e}"))?;
    crate::updater::validate_github_release_url(resp.url().as_str())?;

    if resp
        .content_length()
        .is_some_and(|len| len > MAX_LUNA_ARCHIVE_BYTES)
    {
        return Err(format!(
            "LunaHook archive exceeds maximum allowed download size ({MAX_LUNA_ARCHIVE_BYTES} bytes)."
        ));
    }

    let total_bytes = resp.content_length().unwrap_or(expected_size);
    let mut out = File::create(&tmp_zip)
        .map_err(|e| format!("Failed creating temporary archive: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut downloaded = 0u64;
    let mut last_pct = 0u8;

    let stream_res: Result<(), String> = (|| {
        loop {
            let n = resp
                .read(&mut buf)
                .map_err(|e| format!("Download interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            downloaded = downloaded.saturating_add(n as u64);
            if downloaded > MAX_LUNA_ARCHIVE_BYTES {
                return Err(format!(
                    "LunaHook archive exceeds maximum allowed download size ({MAX_LUNA_ARCHIVE_BYTES} bytes)."
                ));
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("Failed writing archive: {e}"))?;
            hasher.update(&buf[..n]);
            let pct = if total_bytes > 0 {
                (5 + ((downloaded * 70) / total_bytes).min(70)) as u8
            } else {
                35
            };
            if pct != last_pct {
                last_pct = pct;
                on_progress(InstallProgress {
                    stage: "downloading".to_string(),
                    downloaded_bytes: downloaded,
                    total_bytes,
                    percent: pct,
                    version: version.clone(),
                    message: format!(
                        "Downloading LunaHook {version} ({:.1} / {:.1} MB)...",
                        downloaded as f64 / (1024.0 * 1024.0),
                        (total_bytes.max(1) as f64) / (1024.0 * 1024.0)
                    ),
                });
            }
        }
        out.flush()
            .map_err(|e| format!("Failed flushing archive: {e}"))
    })();
    drop(out);

    if let Err(err) = stream_res {
        let _ = fs::remove_file(&tmp_zip);
        return Err(err);
    }

    let actual_sha256 = hasher.finalize_hex();
    if let Err(err) = crate::updater::verify_optional_digest(&actual_sha256, asset.digest.as_ref()) {
        let _ = fs::remove_file(&tmp_zip);
        return Err(err);
    }

    if !allowed() {
        let _ = fs::remove_file(&tmp_zip);
        return Err("Release changed".into());
    }
    let res = extract_lunahook_from_zip(
        &tmp_zip,
        hook_dir,
        &version,
        &asset_name,
        &mut on_progress,
    );
    let _ = fs::remove_file(&tmp_zip);
    res
}

/// Cleanly remove all installed LunaHook binaries and manifest from `hook_dir`.
pub fn uninstall_runtime_in(hook_dir: &Path) -> Result<(), String> {
    if !hook_dir.exists() {
        return Ok(());
    }
    for &name in REQUIRED_RUNTIME_FILES {
        let p = hook_dir.join(name);
        if p.exists() {
            fs::remove_file(&p)
                .map_err(|e| format!("Failed removing {name}: {e}"))?;
        }
    }
    for extra in [
        MANIFEST_FILENAME,
        "manifest.json.bak",
        ".lunahook-download.zip.part",
    ] {
        let p = hook_dir.join(extra);
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }
    let staging = hook_dir.join(".staging");
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    // Remove directory if empty.
    let _ = fs::remove_dir(hook_dir);
    Ok(())
}
