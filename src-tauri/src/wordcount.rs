//! On-demand vn-wordcount runtime. Never use the install directory or a game
//! directory as a fallback, even if the normal Hygger data path is overridden.
use crate::detector::{norm_path_key, paths_equal, strip_verbatim_prefix};
use crate::texthook::config::{CODEPAGE_BIG5, CODEPAGE_GBK, CODEPAGE_SHIFT_JIS};
use crate::texthook::installer::sha256_hex;
use crate::{select_primary_game_pid, store, updater, winapi, AppState};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};

const MANIFEST_URL: &str =
    "https://github.com/hyther1111/vn-wordcount/releases/latest/download/manifest.json";
const BUNDLE_URL: &str =
    "https://github.com/hyther1111/vn-wordcount/releases/latest/download/vn-wordcount-win64.zip";
const BUNDLE: &str = "vn-wordcount-win64.zip";
const HOST_SCHEMA: u32 = 1;
const EXE: &str = "vn-wordcount.exe";
const FILES: [&str; 3] = [
    EXE,
    "probes/krkr_vfs_probe_x86.dll",
    "probes/krkr_vfs_probe_x64.dll",
];
const OPTIONAL_DATA_FILES: [&str; 1] = ["known_wordcounts.json"];
const MAX_BUNDLE: u64 = 64 * 1024 * 1024;
const MAX_UNPACKED: u64 = 128 * 1024 * 1024;

fn root() -> Result<PathBuf, String> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("APPDATA is unavailable")?;
    let app = base.join(crate::core::DATA_DIR_NAME);
    check_path(&app)?;
    let dir = app.join("wordcount");
    check_path(&dir)?;
    Ok(dir)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// Reject redirects, including Windows junctions, before writing below a directory.
fn check_path(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(err(e)),
    };
    #[cfg(windows)]
    let redirected = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    };
    #[cfg(not(windows))]
    let redirected = meta.is_symlink();
    if redirected {
        return Err(format!("Unsafe wordcount path: {}", path.display()));
    }
    Ok(())
}

// Each blocking worker owns its file handle through child exit or publication.
// Separate opens also serialize multiple Hygger instances on Windows.
fn runtime_lock(dir: &Path) -> Result<File, String> {
    check_path(dir)?;
    fs::create_dir_all(dir)
        .map_err(|e| format!("Creating runtime directory {}: {e}", dir.display()))?;
    let path = dir.join(".runtime.lock");
    check_path(&path)?;
    // Opening an existing lock does not require write access to the installation.
    let lock = match File::open(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path),
        result => result,
    }
    .map_err(|e| format!("Opening {}: {e}", path.display()))?;
    lock.lock()
        .map_err(|e| format!("Locking {}: {e}", path.display()))?;
    Ok(lock)
}

// Compatibility and integrity fields are required. Unknown manifest keys are
// accepted and the original manifest is retained verbatim for future hosts.
#[derive(Deserialize)]
struct Manifest {
    version: String,
    min_host_schema: u32,
    asset_name: String,
    sha256: String,
    #[serde(default)]
    supported_engines_count: u32,
}

impl Manifest {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let m: Self = serde_json::from_slice(bytes).map_err(err)?;
        if m.version.trim().is_empty()
            || m.asset_name != BUNDLE
            || m.sha256.len() != 64
            || !m
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("Invalid vn-wordcount manifest".into());
        }
        Ok(m)
    }

    fn compatible(&self) -> bool {
        self.min_host_schema <= HOST_SCHEMA
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Info {
    tool_version: String,
    supported_engines_count: u32,
}

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
#[serde(default)]
pub(crate) struct Scan {
    schema_version: u32,
    tool_version: String,
    engine_id: String,
    #[serde(alias = "engine_name")]
    engine: String,
    #[serde(alias = "detected_language")]
    language: String,
    status: String,
    #[serde(default)]
    source: String,
    has_runtime_cn_patch: bool,
    #[serde(alias = "total_chars_no_punct")]
    chars_no_punct: u64,
    #[serde(alias = "total_chars_all", alias = "total_chars")]
    chars_all: Option<u64>,
    jp_chars_all: Option<u64>,
    cn_chars_all: Option<u64>,
    #[serde(alias = "unique_chars_no_punct")]
    unique_chars: u64,
    jp_chars_no_punct: u64,
    cn_chars_no_punct: u64,
    unique_jp_chars_no_punct: u64,
    unique_cn_chars_no_punct: u64,
    #[serde(skip_deserializing)]
    language_counts: Vec<LanguageCount>,
    notes: Vec<String>,
    elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
struct LanguageCount {
    code: String,
    chars_no_punct: u64,
    unique_chars: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed_cph: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed_with_punct_cph: Option<u64>,
}

fn language_code(label: &str) -> Option<&'static str> {
    let name = label.to_ascii_lowercase().replace(['-', '_', ' '], "");
    Some(match name.as_str() {
        "jp" | "ja" | "jajp" | "japanese" | "日本語" => "jp",
        "cn" | "zh" | "chinese" | "中文" => "cn",
        "zhcn" | "zhhans" | "schinese" | "chs" | "simplifiedchinese" | "简体中文" | "簡體中文" => {
            "zh_cn"
        }
        "zhtw" | "zhhant" | "tchinese" | "cht" | "traditionalchinese" | "繁體中文" | "繁体中文" => {
            "zh_tw"
        }
        "en" | "enus" | "engb" | "english" => "en",
        _ => return None,
    })
}

fn chinese(code: &str) -> bool {
    matches!(code, "cn" | "zh_cn" | "zh_tw")
}

fn add_count(counts: &mut Vec<LanguageCount>, code: &str, total: u64, unique: u64) {
    if total > 0 && !counts.iter().any(|c| c.code == code) {
        counts.push(LanguageCount {
            code: code.into(),
            chars_no_punct: total,
            unique_chars: unique,
            speed_cph: None,
            speed_with_punct_cph: None,
        });
    }
}

fn select_count<'a>(
    counts: &'a [LanguageCount],
    preference: Option<&str>,
    cp: u32,
) -> Option<&'a LanguageCount> {
    let find = |code: &str| counts.iter().find(|c| c.code == code);
    preference
        .and_then(find)
        .or_else(|| match cp {
            CODEPAGE_GBK => find("zh_cn").or_else(|| find("cn")),
            CODEPAGE_BIG5 => find("zh_tw").or_else(|| find("cn")),
            CODEPAGE_SHIFT_JIS => find("jp"),
            _ => None,
        })
        .or_else(|| find("jp"))
        .or_else(|| counts.iter().max_by_key(|c| c.chars_no_punct))
}

impl Scan {
    // Rebuild on both CLI and cache reads, including schema-1 caches written before
    // language_counts existed. The CN schema bucket represents just one variant.
    fn with_languages(mut self) -> Self {
        static NOTE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"(?i)^\s*(?:ren['’]?py\s+)?(.+?)(?:\s+\(primary\))?\s*[:=]\s*",
                r"([0-9][0-9,]*)\s*(?:chars?|characters?)?(?:,\s*([0-9][0-9,]*)\s+unique)?",
            ))
            .unwrap()
        });
        let mut counts = Vec::new();
        let detected = language_code(&self.language);
        for note in &self.notes {
            for line in note.split(['\n', ';']) {
                let Some(m) = NOTE.captures(line) else {
                    continue;
                };
                let number = |i| {
                    m.get(i)
                        .and_then(|n| n.as_str().replace(',', "").parse::<u64>().ok())
                        .unwrap_or(0)
                };
                let total = number(2);
                let label = m[1].trim();
                let code = language_code(label).or_else(|| {
                    if !label.eq_ignore_ascii_case("base") {
                        return None;
                    }
                    if total == self.jp_chars_no_punct {
                        Some("jp")
                    } else if total == self.cn_chars_no_punct {
                        Some("cn")
                    } else {
                        detected
                    }
                });
                if let Some(code) = code {
                    add_count(&mut counts, code, total, number(3));
                }
            }
        }
        add_count(
            &mut counts,
            "jp",
            self.jp_chars_no_punct,
            self.unique_jp_chars_no_punct,
        );
        if !counts.iter().any(|c| chinese(&c.code)) {
            add_count(
                &mut counts,
                detected.filter(|s| chinese(s)).unwrap_or("cn"),
                self.cn_chars_no_punct,
                self.unique_cn_chars_no_punct,
            );
        }
        if let Some(code) = detected {
            if !chinese(code) || !counts.iter().any(|c| chinese(&c.code)) {
                add_count(&mut counts, code, self.chars_no_punct, self.unique_chars);
            }
        }
        if counts.len() == 1
            && counts[0].chars_no_punct == self.chars_no_punct
            && counts[0].unique_chars == 0
        {
            counts[0].unique_chars = self.unique_chars;
        }
        if counts.is_empty() {
            add_count(
                &mut counts,
                "unknown",
                self.chars_no_punct,
                self.unique_chars,
            );
        }
        counts.sort_by_key(|c| match c.code.as_str() {
            "jp" => 0,
            "zh_cn" => 1,
            "zh_tw" => 2,
            "cn" => 3,
            _ => 4,
        });
        self.language_counts = counts;
        self
    }

    // Whole-script estimate only. Do not pair a translated script with
    // punctuation counts belonging to a different language.
    fn set_script_rates(&mut self, seconds: f64) {
        use crate::texthook::stats::compute_reading_speed_cph;
        let single = self.language_counts.len() == 1;
        let primary = language_code(&self.language);
        for count in &mut self.language_counts {
            let n = count.chars_no_punct;
            let all = match count.code.as_str() {
                "jp" if n == self.jp_chars_no_punct => self.jp_chars_all,
                code if chinese(code) && n == self.cn_chars_no_punct => self.cn_chars_all,
                _ => None,
            }.or_else(|| {
                (n == self.chars_no_punct && (single || primary == Some(count.code.as_str())))
                    .then_some(self.chars_all).flatten()
            });
            count.speed_cph = compute_reading_speed_cph(n, seconds);
            count.speed_with_punct_cph = all.filter(|&a| a >= n && count.speed_cph.is_some())
                .and_then(|a| compute_reading_speed_cph(a, seconds));
        }
    }

    fn needs_vfs(&self) -> bool {
        self.status == "EncryptedUnsupported"
            && [&self.engine_id, &self.engine].iter().any(|s| {
                let name = s.to_ascii_lowercase();
                name.contains("kirikiri") || name == "krkr"
            })
    }
}

#[derive(Serialize, Debug)]
pub(crate) struct Status {
    installed: bool,
    version: Option<String>,
    supported_engines_count: u32,
    exe_path: PathBuf,
}

fn is_binary(path: &Path) -> bool {
    let mut magic = [0; 2];
    check_path(path).is_ok()
        && File::open(path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
        && magic == *b"MZ"
}

fn status(dir: &Path) -> Status {
    let local = fs::read(dir.join("manifest.json"))
        .ok()
        .and_then(|data| Manifest::parse(&data).ok())
        .filter(|m| {
            m.compatible()
                && check_path(&dir.join("probes")).is_ok()
                && FILES.iter().all(|name| is_binary(&dir.join(name)))
        });
    Status {
        installed: local.is_some(),
        supported_engines_count: local.as_ref().map_or(0, |m| m.supported_engines_count),
        version: local.map(|m| m.version),
        exe_path: dir.join(EXE),
    }
}

#[derive(Serialize, Debug)]
pub(crate) struct Update {
    has_update: bool,
    local_version: Option<String>,
    remote_version: String,
    remote_engines_count: u32,
    compatible: bool,
}

fn compare(local: Status, remote: Manifest) -> Update {
    let compatible = remote.compatible();
    Update {
        has_update: compatible
            && local
                .version
                .as_ref()
                .is_none_or(|v| updater::is_newer(&remote.version, v)),
        local_version: local.version,
        remote_version: remote.version,
        remote_engines_count: remote.supported_engines_count,
        compatible,
    }
}

fn client() -> Result<Client, String> {
    Client::builder()
        .https_only(true)
        .user_agent("HyggerPresence")
        .build()
        .map_err(err)
}

fn fetch(client: &Client, url: &str, seconds: u64, max: u64) -> Result<Vec<u8>, String> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(seconds))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| err(e.without_url()))?;
    let mut data = Vec::new();
    response.take(max + 1).read_to_end(&mut data).map_err(err)?;
    if data.len() as u64 > max {
        return Err("vn-wordcount download too large".into());
    }
    Ok(data)
}

fn remote(client: &Client) -> Result<(Manifest, Vec<u8>), String> {
    let bytes = fetch(client, MANIFEST_URL, 10, 1024 * 1024)?;
    Ok((Manifest::parse(&bytes)?, bytes))
}

fn extract(bytes: &[u8], stage: &Path) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(err)?;
    fs::create_dir(stage.join("probes")).map_err(err)?;
    let mut remaining = MAX_UNPACKED;
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(err)?;
        if file.is_dir() && file.name() == "probes/" {
            continue;
        }
        // Only fixed host paths may become destinations. No path normalization,
        // drive names, links, alternate streams, duplicate files, or traversal.
        let is_binary_entry = FILES.iter().any(|&n| file.name_raw() == n.as_bytes());
        let name = if is_binary_entry {
            FILES
                .iter()
                .find(|&&n| file.name_raw() == n.as_bytes())
                .copied()
        } else {
            OPTIONAL_DATA_FILES
                .iter()
                .find(|&&n| file.name_raw() == n.as_bytes())
                .copied()
        }
        .ok_or("Unexpected path in vn-wordcount archive")?;
        if !file.is_file() || file.is_symlink() || file.size() > remaining {
            return Err("Invalid vn-wordcount archive entry".into());
        }
        let path = stage.join(name);
        let mut output = File::create_new(&path).map_err(err)?;
        let size = file.size();
        let written = std::io::copy(&mut file.take(remaining + 1), &mut output).map_err(err)?;
        if written != size {
            return Err(format!("Invalid archive entry size: {name}"));
        }
        if is_binary_entry {
            if !is_binary(&path) {
                return Err(format!("Invalid binary: {name}"));
            }
        } else {
            let data = fs::read(&path).map_err(err)?;
            serde_json::from_slice::<serde_json::Value>(&data)
                .map_err(|_| format!("Invalid JSON data file: {name}"))?;
        }
        remaining -= written;
    }
    if !FILES.iter().all(|name| stage.join(name).is_file()) {
        return Err("Incomplete vn-wordcount archive".into());
    }
    Ok(())
}

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(dir.join(EXE));
    cmd.current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run_json<T: serde::de::DeserializeOwned>(cmd: &mut Command) -> Result<T, String> {
    let out = cmd.arg("--json").output().map_err(err)?;
    if !out.status.success() {
        return Err(format!(
            "vn-wordcount {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("Invalid vn-wordcount JSON: {e}"))
}

// Publish the manifest last. Keep the previous files on the same volume so a
// locked DLL or a failed rename can be rolled back without another download.
fn publish(dir: &Path, stage: &Path) -> Result<(), String> {
    check_path(&dir.join("probes"))?;
    fs::create_dir_all(dir.join("probes")).map_err(err)?;
    let backup = tempfile::Builder::new()
        .prefix("_previous-")
        .tempdir_in(dir)
        .map_err(err)?;
    fs::create_dir(backup.path().join("probes")).map_err(err)?;
    let mut moved = Vec::new();
    let mut installed = Vec::new();
    let result = (|| -> std::io::Result<()> {
        // Invalidate the old manifest first, so a process interrupted halfway
        // through replacement cannot leave a mixed build marked as installed.
        for name in ["manifest.json"]
            .into_iter()
            .chain(FILES)
            .chain(OPTIONAL_DATA_FILES)
        {
            let dest = dir.join(name);
            if dest.try_exists()? {
                if !dest.is_file() {
                    return Err(std::io::Error::other("Expected a runtime file"));
                }
                fs::rename(&dest, backup.path().join(name))?;
                moved.push(name);
            }
        }
        for name in FILES {
            fs::rename(stage.join(name), dir.join(name))?;
            installed.push(name);
        }
        for name in OPTIONAL_DATA_FILES {
            let staged = stage.join(name);
            if staged.try_exists()? {
                fs::rename(staged, dir.join(name))?;
                installed.push(name);
            }
        }
        fs::rename(stage.join("manifest.json"), dir.join("manifest.json"))?;
        installed.push("manifest.json");
        Ok(())
    })();
    if let Err(e) = result {
        for name in installed {
            let _ = fs::remove_file(dir.join(name));
        }
        let mut failed = false;
        for name in moved.into_iter().rev() {
            failed |= fs::rename(backup.path().join(name), dir.join(name)).is_err();
        }
        if failed {
            return Err(format!(
                "{e}. Restore previous files from {}",
                backup.keep().display()
            ));
        }
        return Err(err(e));
    }
    Ok(())
}

pub(crate) fn scanning() -> bool {
    !IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

pub(crate) fn auto_install(expected: &str) -> Result<(), String> {
    install(&root()?, Some(expected)).map(|_| ())
}

fn install(dir: &Path, expected: Option<&str>) -> Result<Status, String> {
    let client = client()?;
    let (manifest, raw) = remote(&client)?;
    if !manifest.compatible() {
        return Err("Update Hygger Presence to use this release".into());
    }
    if expected.is_some_and(|v| v != manifest.version) {
        return Err("Release changed".into());
    }
    let bundle = fetch(&client, BUNDLE_URL, 120, MAX_BUNDLE)?;
    install_bundle(dir, &manifest, &raw, &bundle, expected)
}

fn install_bundle(
    dir: &Path,
    manifest: &Manifest,
    raw: &[u8],
    bundle: &[u8],
    expected: Option<&str>,
) -> Result<Status, String> {
    check_path(dir)?;
    let staging = dir.join("_staging");
    check_path(&staging)?;
    fs::create_dir_all(&staging).map_err(|e| format!("Creating {}: {e}", staging.display()))?;
    let result = (|| {
        let temp = tempfile::tempdir_in(&staging).map_err(err)?;
        let stage = temp.path();
        fs::write(stage.join(BUNDLE), bundle).map_err(err)?;
        if sha256_hex(bundle) != manifest.sha256 {
            return Err("vn-wordcount SHA-256 mismatch".into());
        }
        if scanning() {
            return Err("scan".into());
        }
        let _lock = runtime_lock(dir)?;
        if status(dir)
            .version
            .is_some_and(|v| updater::is_newer(&v, &manifest.version))
        {
            return Err("A newer vn-wordcount version is already installed".into());
        }
        extract(bundle, stage)?;
        let info: Info = run_json(cli(stage).arg("info"))?;
        if info.tool_version != manifest.version
            || info.supported_engines_count != manifest.supported_engines_count
        {
            return Err("vn-wordcount info does not match the release manifest".into());
        }
        fs::write(stage.join("manifest.json"), raw).map_err(err)?;
        if let Some(tag) = expected {
            let current = status(dir).version.unwrap_or_default();
            if !crate::update_policy::still_allowed("wordcount", tag, &manifest.version, &current) {
                return Err("Release changed".into());
            }
        }
        if scanning() {
            return Err("scan".into());
        }
        publish(dir, stage)?;
        Ok(status(dir))
    })();
    // Only remove our own temp tree. Another download may still be staging.
    let _ = fs::remove_dir(staging);
    result
}

fn cache_path(dir: &Path, game: &Path) -> Result<PathBuf, String> {
    let cache = dir.join("cache");
    check_path(&cache)?;
    let key = sha256_hex(norm_path_key(game).as_bytes());
    Ok(cache.join(format!("{key}.json")))
}

// A read-only profile should still be able to use an installed engine and
// launch a live follow-up scan. Keep only failed cache writes in memory.
static SESSION_CACHE: LazyLock<Mutex<HashMap<PathBuf, Scan>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached(dir: &Path, game: &Path) -> Option<Scan> {
    let path = cache_path(dir, game).ok()?;
    if let Some(scan) = SESSION_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&path)
    {
        return Some(scan.clone());
    }
    serde_json::from_slice::<Scan>(&fs::read(path).ok()?)
        .ok()
        .map(Scan::with_languages)
}

fn game_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("Game directory not found".into());
    }
    fs::canonicalize(path)
        .map(|p| strip_verbatim_prefix(&p))
        .map_err(err)
}

/// Resolve the game directory from a game's configured `path` (which may be either
/// an executable file or a game directory for folder-only shelf entries).
pub(crate) fn resolve_game_dir_from_path(raw: &Path) -> Result<PathBuf, String> {
    if raw.is_dir() {
        return game_path(raw);
    }
    if crate::desktop::shortcut::is_link(raw) {
        let folder = crate::desktop::shortcut::resolve(raw).folder.ok_or("Game directory not found")?;
        return game_path(&folder);
    }
    let parent = raw.parent().ok_or("Missing game directory")?;
    game_path(parent)
}

fn matches_game(pid: u32, game: &Path) -> bool {
    winapi::process_exe(pid)
        .and_then(|exe| game_path(exe.parent()?).ok())
        .is_some_and(|dir| paths_equal(&dir, game))
}

// The runtime file lock serializes CLI access across processes. Track pending work
// by directory as well, so repeated launch notifications never queue a second job,
// even if the first CLI invocation fails before writing a result.
static IN_FLIGHT: LazyLock<Mutex<HashMap<PathBuf, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct ScanGuard(PathBuf);

impl ScanGuard {
    fn enter(dir: &Path, game: &Path, automatic: bool) -> Result<Option<Self>, String> {
        let key = cache_path(dir, game)?;
        let mut tasks = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if automatic && tasks.contains_key(&key) {
            return Ok(None);
        }
        *tasks.entry(key.clone()).or_default() += 1;
        Ok(Some(Self(key)))
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        let mut tasks = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = tasks.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                tasks.remove(&self.0);
            }
        }
    }
}

fn normalize_vndb_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: u64 = digits.parse().ok()?;
    (parsed > 0).then(|| format!("v{parsed}"))
}

fn build_scan_args(game: &Path, pid: Option<u32>, vndb_id: Option<&str>) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::with_capacity(6);
    if let Some(pid) = pid {
        args.push("vfs-scan".into());
        args.push(game.as_os_str().to_owned());
        args.push("--pid".into());
        args.push(pid.to_string().into());
    } else {
        args.push("scan".into());
        args.push(game.as_os_str().to_owned());
    }
    if let Some(id) = vndb_id.and_then(normalize_vndb_id) {
        args.push("--vndb-id".into());
        args.push(id.into());
    }
    args
}

fn scan(dir: &Path, game: &Path, pid: Option<u32>, vndb_id: Option<&str>) -> Result<Scan, String> {
    let game = game_path(game)?;
    let _guard = ScanGuard::enter(dir, &game, false)?;
    let _lock = runtime_lock(dir)?;
    if !status(dir).installed {
        return Err("Install VN Wordcount Engine first".into());
    }
    let result = scan_locked(dir, &game, pid, vndb_id)?;
    cache_result(dir, &game, &result)?;
    Ok(result)
}

fn scan_locked(
    dir: &Path,
    game: &Path,
    pid: Option<u32>,
    vndb_id: Option<&str>,
) -> Result<Scan, String> {
    if let Some(pid) = pid {
        // Recheck after waiting for the lock. Never pass a recycled unrelated
        // PID or a non-Kirikiri target to the live probe.
        if !cached(dir, game).is_some_and(|s| s.needs_vfs()) || !matches_game(pid, game) {
            return Err("The encrypted Kirikiri game is not running".into());
        }
    }
    let normalized_id = vndb_id.and_then(normalize_vndb_id);
    let mut cmd = cli(dir);
    cmd.args(build_scan_args(game, pid, normalized_id.as_deref()));
    let parsed = match run_json::<Scan>(&mut cmd) {
        Ok(scan) => scan,
        Err(e) if normalized_id.is_some() && e.contains("--vndb-id") => {
            // Gracefully fall back for older vn-wordcount (<0.1.6) binaries that do not accept `--vndb-id`.
            let mut retry = cli(dir);
            retry.args(build_scan_args(game, pid, None));
            run_json::<Scan>(&mut retry)?
        }
        Err(e) => return Err(e),
    };
    let result = parsed.with_languages();
    if result.status.is_empty() {
        return Err("Missing vn-wordcount scan status".into());
    }
    Ok(result)
}

fn cache_result(dir: &Path, game: &Path, result: &Scan) -> Result<(), String> {
    // Store aggregate data only. The CLI's dialogue samples are deliberately omitted.
    let path = cache_path(dir, game)?;
    let saved = store::write_json_atomic(&path, &serde_json::to_value(result).map_err(err)?);
    let mut fallback = SESSION_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if saved.is_err() {
        fallback.insert(path, result.clone());
    } else {
        fallback.remove(&path);
    }
    Ok(())
}

pub(crate) fn pc_exe(game: &serde_json::Value) -> Option<&str> {
    let exe = crate::engine::game_str(game, "exe").trim();
    (!exe.is_empty()
        && !crate::emulators::is_emulator_entry(game)
        && !crate::emulators::is_known_emulator_exe(exe))
    .then_some(exe)
}

// The engine callback runs after tick releases its lock. Only enqueue work on
// transitions, never on clock/status updates or idle ticks.
#[derive(Default)]
pub(crate) struct LaunchObserver(Mutex<String>);

impl LaunchObserver {
    pub(crate) fn observe(&self, app: &AppHandle, game: Option<&serde_json::Value>) {
        let exe = game
            .map(|g| crate::engine::game_str(g, "exe"))
            .unwrap_or("");
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_str() == exe {
            return;
        }
        exe.clone_into(&mut last);
        drop(last);
        let Some(game) = game else { return };
        let game = game.clone();
        let app = app.clone();
        let vndb_id = {
            let raw = crate::engine::game_str(&game, "vndb_id");
            normalize_vndb_id(raw)
        };
        tauri::async_runtime::spawn_blocking(move || {
            let result = root().and_then(|dir| {
                auto_scan(&dir, &game, |dir, path| {
                    scan_locked(dir, path, None, vndb_id.as_deref())
                })
            });
            match result {
                Ok(true) => {
                    let _ = app.emit("wordcount://updated", ());
                }
                Err(e) => crate::core::debug_log(&format!("Automatic word count: {e}")),
                _ => {}
            }
        });
    }
}

fn auto_scan(
    dir: &Path,
    game: &serde_json::Value,
    run: impl FnOnce(&Path, &Path) -> Result<Scan, String>,
) -> Result<bool, String> {
    let Some(exe) = pc_exe(game).map(Path::new) else {
        return Ok(false);
    };
    if !dir.join("manifest.json").is_file()
        || !exe.is_absolute()
        || norm_path_key(exe).starts_with(r"\\")
        || !exe.is_file()
    {
        return Ok(false);
    }
    let path = resolve_game_dir_from_path(exe)?;
    if path.parent().is_none()
        || path.to_string_lossy().starts_with(r"\\")
        || cached(dir, &path).is_some()
    {
        return Ok(false);
    }
    let Some(_guard) = ScanGuard::enter(dir, &path, true)? else {
        return Ok(false);
    };
    // The lock spans the second check, CLI and cache publication, including
    // concurrent manual scans and other processes. Any cached status is final.
    let _lock = runtime_lock(dir)?;
    if cached(dir, &path).is_some() || !status(dir).installed {
        return Ok(false);
    }
    let result = run(dir, &path)?;
    cache_result(dir, &path, &result)?;
    Ok(true)
}

fn preference_path(dir: &Path, exe: &Path) -> Result<PathBuf, String> {
    let folder = dir.join("preferences");
    check_path(&folder)?;
    let path = folder.join(format!(
        "{}.json",
        sha256_hex(norm_path_key(exe).as_bytes())
    ));
    check_path(&path)?;
    Ok(path)
}

fn preference(dir: &Path, exe: &Path) -> Option<String> {
    let data = fs::read(preference_path(dir, exe).ok()?).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&data).ok()?;
    Some(json.get("wordcount_lang")?.as_str()?.to_owned())
}

fn save_preference(dir: &Path, exe: &Path, code: Option<&str>) -> Result<(), String> {
    let path = preference_path(dir, exe)?;
    if let Some(code) = code {
        if language_code(code) != Some(code) {
            return Err("Unknown".into());
        }
        store::write_json_atomic(&path, &serde_json::json!({ "wordcount_lang": code }))
    } else {
        match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err(e)),
            _ => Ok(()),
        }
    }
}

#[tauri::command]
pub(crate) async fn wordcount_set_language(
    app: AppHandle,
    exe: String,
    code: Option<String>,
) -> Result<(), String> {
    worker(move |dir| save_preference(dir, Path::new(&exe), code.as_deref())).await?;
    let _ = app.emit("wordcount://updated", ());
    Ok(())
}

pub(crate) struct ReadingSource {
    counts: Vec<LanguageCount>,
    preference: Option<String>,
}

pub(crate) struct LocalTarget<'a> {
    pub code: &'a str,
    pub chars: u64,
    pub estimate: bool,
}

impl ReadingSource {
    fn from_scan(scan: Scan, preference: Option<String>) -> Option<Self> {
        (scan.status == "Supported" && !scan.language_counts.is_empty()).then_some(Self {
            counts: scan.language_counts,
            preference,
        })
    }

    pub(crate) fn load(exe: &str) -> Option<Self> {
        let dir = root().ok()?;
        let exe = Path::new(exe);
        let path = resolve_game_dir_from_path(exe).ok()?;
        let scan = cached(&dir, &path)?;
        if !status(&dir).installed {
            return None;
        }
        Self::from_scan(scan, preference(&dir, exe))
    }

    pub(crate) fn target(&self, cp: u32) -> Option<LocalTarget<'_>> {
        let pref = self.preference.as_deref();
        let count = select_count(&self.counts, pref, cp)?;
        let reading_cn = pref.is_some_and(chinese)
            || (pref != Some("jp") && matches!(cp, CODEPAGE_GBK | CODEPAGE_BIG5));
        let estimate =
            count.code == "jp" && reading_cn && !self.counts.iter().any(|c| chinese(&c.code));
        let code = if estimate {
            pref.filter(|s| chinese(s))
                .unwrap_or(if cp == CODEPAGE_BIG5 {
                    "zh_tw"
                } else {
                    "zh_cn"
                })
        } else {
            &count.code
        };
        Some(LocalTarget {
            code,
            chars: count.chars_no_punct,
            estimate,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct GameContext {
    wordcount_lang: Option<String>,
    auto_language: Option<String>,
    game_dir: PathBuf,
    result: Option<Scan>,
    needs_vfs: bool,
    pid: Option<u32>,
}

async fn worker<T: Send + 'static>(
    f: impl FnOnce(&Path) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || f(&root()?))
        .await
        .map_err(err)?
}

pub(crate) fn installed_version() -> Result<Option<String>, String> {
    Ok(local_status(&root()?)?.version)
}

pub(crate) fn latest_version() -> Result<String, String> {
    let (manifest, _) = remote(&client()?)?;
    if !manifest.compatible() {
        return Err("Update Hygger Presence to use this release".into());
    }
    Ok(manifest.version)
}

fn local_status(dir: &Path) -> Result<Status, String> {
    // Scans prevent publication. Avoid waiting behind a long-running game scan.
    let _lock = if dir.exists() && !scanning() {
        Some(runtime_lock(dir)?)
    } else {
        None
    };
    Ok(status(dir))
}

#[tauri::command]
pub(crate) async fn wordcount_get_status() -> Result<Status, String> {
    worker(local_status).await
}

#[tauri::command]
pub(crate) async fn wordcount_check_update() -> Result<Update, String> {
    worker(|dir| {
        let (manifest, _) = remote(&client()?)?;
        Ok(compare(local_status(dir)?, manifest))
    })
    .await
}

#[tauri::command]
pub(crate) async fn wordcount_install_or_update(app: AppHandle) -> Result<Status, String> {
    let installed = worker(|dir| {
        if scanning() {
            return Err("scan".into());
        }
        install(dir, None)
    }).await?;
    let _ = app.emit("wordcount://updated", ());
    Ok(installed)
}

#[tauri::command]
pub(crate) async fn wordcount_game_context(
    exe: String,
    state: State<'_, AppState>,
) -> Result<GameContext, String> {
    let service = state.engine_service.clone();
    worker(move |dir| {
        let game_dir = resolve_game_dir_from_path(Path::new(&exe))?;
        let mut result = cached(dir, &game_dir);
        let needs_vfs = result.as_ref().is_some_and(Scan::needs_vfs);
        let pid = if needs_vfs {
            let mut pids = service
                .engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pids_for_exe(&exe);
            pids.retain(|&pid| matches_game(pid, &game_dir));
            select_primary_game_pid(&pids)
        } else {
            None
        };
        let (cp, seconds) = {
            let eng = service.engine.lock().unwrap_or_else(|e| e.into_inner());
            let game = eng.games
                .iter()
                .find(|g| {
                    paths_equal(
                        Path::new(crate::engine::game_str(g, "exe")),
                        Path::new(&exe),
                    )
                });
            let cp = game.and_then(|g| g.pointer("/texthook/codepage"))
                .or_else(|| eng.config.pointer("/texthook/codepage"))
                .and_then(|v| v.as_u64())
                .unwrap_or(CODEPAGE_SHIFT_JIS as u64) as u32;
            let seconds = game.and_then(|g| g.get("total_seconds")).and_then(|v| v.as_f64()).unwrap_or_default();
            (cp, seconds)
        };
        if let Some(scan) = &mut result {
            scan.set_script_rates(seconds);
        }
        let auto_language = result
            .as_ref()
            .and_then(|s| select_count(&s.language_counts, None, cp))
            .map(|c| c.code.clone());
        Ok(GameContext {
            wordcount_lang: preference(dir, Path::new(&exe)),
            auto_language,
            game_dir,
            result,
            needs_vfs,
            pid,
        })
    })
    .await
}

fn lookup_game_vndb_id(state: &State<'_, AppState>, game_dir: &str) -> Option<String> {
    let target = game_path(Path::new(game_dir)).ok()?;
    let eng = state
        .engine_service
        .engine
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    eng.games.iter().find_map(|g| {
        let exe = pc_exe(g)?;
        let dir = resolve_game_dir_from_path(Path::new(exe)).ok()?;
        if paths_equal(&dir, &target) {
            normalize_vndb_id(crate::engine::game_str(g, "vndb_id"))
        } else {
            None
        }
    })
}

#[tauri::command]
pub(crate) async fn wordcount_scan_game(
    app: AppHandle,
    game_dir: String,
    vndb_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Scan, String> {
    let resolved_id = vndb_id
        .as_deref()
        .and_then(normalize_vndb_id)
        .or_else(|| lookup_game_vndb_id(&state, &game_dir));
    let result =
        worker(move |dir| scan(dir, Path::new(&game_dir), None, resolved_id.as_deref())).await?;
    let _ = app.emit("wordcount://updated", ());
    Ok(result)
}

#[tauri::command]
pub(crate) async fn wordcount_vfs_scan_game(
    app: AppHandle,
    game_dir: String,
    pid: u32,
    vndb_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Scan, String> {
    let resolved_id = vndb_id
        .as_deref()
        .and_then(normalize_vndb_id)
        .or_else(|| lookup_game_vndb_id(&state, &game_dir));
    let result =
        worker(move |dir| scan(dir, Path::new(&game_dir), Some(pid), resolved_id.as_deref()))
            .await?;
    let _ = app.emit("wordcount://updated", ());
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn fixture() -> tempfile::TempDir {
        tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap()
    }

    fn manifest() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "version":"0.1.0", "schema_version":2, "min_host_schema":1,
            "asset_name":BUNDLE, "sha256":"a".repeat(64),
            "supported_engines_count":26, "future":true
        }))
        .unwrap()
    }

    #[test]
    fn release_json_and_forward_compatible_aliases() {
        let scan: Scan = serde_json::from_value(json!({
            "schema_version":1, "tool_version":"0.1.0", "engine_id":"krkr",
            "engine_name":"Kirikiri / KAG", "detected_language":"Japanese",
            "status":"EncryptedUnsupported", "has_runtime_cn_patch":true,
            "total_chars_no_punct":123, "unique_chars_no_punct":40,
            "jp_chars_no_punct":123, "cn_chars_no_punct":0, "elapsed_ms":2,
            "notes":["sample"], "samples":["not cached"], "future":42
        }))
        .unwrap();
        assert!(scan.needs_vfs() && scan.has_runtime_cn_patch);
        assert_eq!((scan.chars_no_punct, scan.unique_chars), (123, 40));
        assert_eq!(scan.language, "Japanese");
        assert!(serde_json::to_value(&scan)
            .unwrap()
            .get("samples")
            .is_none());
        let short: Scan = serde_json::from_str(r#"{"engine":"Other","status":"EncryptedUnsupported","language":"CN","chars_no_punct":42,"unique_chars":2}"#).unwrap();
        assert!(!short.needs_vfs());
        assert_eq!((short.chars_no_punct, short.unique_chars), (42, 2));
        assert!(short.notes.is_empty());
    }

    fn parsed(json: serde_json::Value) -> Scan {
        serde_json::from_value::<Scan>(json)
            .unwrap()
            .with_languages()
    }

    #[test]
    fn paired_and_legacy_scan_rates() {
        for all in [None, Some(2400)] {
            let mut data = json!({"chars_no_punct":2000});
            if let Some(n) = all { data["chars_all"] = json!(n); }
            let mut scan = parsed(data);
            scan.set_script_rates(1800.0);
            assert_eq!(scan.language_counts[0].speed_cph, Some(4000));
            assert_eq!(scan.language_counts[0].speed_with_punct_cph, all.map(|n| n*2));
            scan.set_script_rates(0.0);
            assert_eq!(scan.language_counts[0].speed_cph, None);
        }
    }

    fn multilingual() -> Scan {
        parsed(json!({
            "status":"Supported", "detected_language":"Mixed", "engine_name":"Ren'Py",
            "total_chars_no_punct":527467, "jp_chars_no_punct":527467, "cn_chars_no_punct":223456,
            "notes":[
                "Ren'Py base (primary): 527467 chars, 501230 unique, 12000 lines",
                "Ren'Py english: 888888 chars, 701234 unique, 12000 lines",
                "Ren'Py zh_cn: 223456 chars, 201234 unique, 11500 lines",
                "Ren'Py zh_tw: 222,222 chars, 199,999 unique, 11600 lines",
                "unrelated: 1000"
            ]
        }))
    }

    #[test]
    fn renpy_variants_and_codepage_preference_round_trip() {
        let scan = multilingual();
        let data = serde_json::to_value(&scan).unwrap();
        assert_eq!(data["language_counts"].as_array().unwrap().len(), 4);
        assert_eq!(parsed(data).language_counts, scan.language_counts);
        let counts = &scan.language_counts;
        for (cp, code, total, unique) in [
            (932, "jp", 527467, 501230),
            (936, "zh_cn", 223456, 201234),
            (950, "zh_tw", 222222, 199999),
            (65001, "jp", 527467, 501230),
        ] {
            let c = select_count(counts, None, cp).unwrap();
            assert_eq!(
                (c.code.as_str(), c.chars_no_punct, c.unique_chars),
                (code, total, unique)
            );
        }
        assert_eq!(
            select_count(counts, Some("en"), 936)
                .unwrap()
                .chars_no_punct,
            888888
        );
        assert_eq!(select_count(&counts[1..], None, 65001).unwrap().code, "en");
    }

    #[test]
    fn schema_buckets_detected_english_and_long_labels() {
        let scan = parsed(
            json!({"jp_chars_no_punct":400,"unique_jp_chars_no_punct":300,
            "cn_chars_no_punct":230,"unique_cn_chars_no_punct":185}),
        );
        let cn = select_count(&scan.language_counts, None, 950).unwrap();
        assert_eq!(
            (cn.code.as_str(), cn.chars_no_punct, cn.unique_chars),
            ("cn", 230, 185)
        );
        let en = parsed(json!({"detected_language":"English","total_chars_no_punct":1234}));
        assert_eq!(en.language_counts[0].code, "en");
        let notes = parsed(
            json!({"notes":["Japanese: 123; Simplified Chinese: 99; Traditional Chinese: 98; English: 201"]}),
        );
        assert_eq!(
            notes
                .language_counts
                .iter()
                .map(|c| c.code.as_str())
                .collect::<Vec<_>>(),
            ["jp", "zh_cn", "zh_tw", "en"]
        );
    }

    #[test]
    fn language_preferences_are_per_executable_and_auto_removes_the_file() {
        let tmp = fixture();
        let dir = tmp.path();
        let exe = dir.join("a.exe");
        save_preference(dir, &exe, Some("zh_tw")).unwrap();
        assert_eq!(
            preference(dir, &dir.join("A.exe")).as_deref(),
            Some("zh_tw")
        );
        assert!(preference(dir, &dir.join("b.exe")).is_none());
        save_preference(dir, &exe, None).unwrap();
        assert!(!preference_path(dir, &exe).unwrap().exists());
    }

    #[test]
    fn promotes_auto_chinese_only_and_preserves_explicit_modes() {
        use crate::texthook::stats::{ProgressMode::*, ReadingAnalyticsTracker};
        let mut tracker = ReadingAnalyticsTracker::empty(936);
        tracker.row.unique_chars_read = 1000;
        tracker.row.jiten_chars = 500000;
        tracker.row.custom_target_chars = 800000;
        tracker.row.progress_mode_explicit = None;
        tracker.row.resolve_legacy_mode(936);
        let source = ReadingSource::from_scan(multilingual(), None);
        let no_scan = tracker.snapshot_for(0, Some(936), None);
        assert_eq!(no_scan.progress_mode, ChineseCharsOnly);
        assert_eq!(no_scan.progress_percent, None);
        let promoted = tracker.snapshot_for(0, Some(936), source.as_ref());
        assert_eq!(promoted.progress_mode, LocalScan);
        assert_eq!(promoted.target_chars, Some(223456));
        assert!(!promoted.is_estimated && !promoted.progress_mode_explicit && !tracker.is_dirty());
        assert_eq!(
            tracker
                .snapshot_for(0, Some(950), source.as_ref())
                .target_chars,
            Some(222222)
        );
        let en = ReadingSource::from_scan(multilingual(), Some("en".into()));
        assert_eq!(
            tracker.snapshot_for(0, Some(936), en.as_ref()).target_chars,
            Some(888888)
        );
        for (mode, target) in [
            (JapaneseJiten, Some(500000)),
            (ChineseCharsOnly, None),
            (ChineseEstimated, Some(250000)),
            (CustomTarget, Some(800000)),
        ] {
            tracker.row.progress_mode = mode;
            tracker.row.progress_mode_explicit = Some(true);
            let explicit = tracker.snapshot_for(0, Some(936), source.as_ref());
            assert_eq!(
                (explicit.progress_mode, explicit.target_chars),
                (mode, target)
            );
        }
        for invalid in [
            json!({"status":"Supported","total_chars_no_punct":0}),
            json!({"status":"EncryptedUnsupported","jp_chars_no_punct":100}),
            json!({"status":"Unknown"}),
        ] {
            assert!(ReadingSource::from_scan(parsed(invalid), None).is_none());
        }
    }

    #[test]
    fn jp_baseline_estimation_only_for_chinese_readers_without_native_count() {
        use crate::texthook::stats::ReadingAnalyticsTracker;
        let mut tracker = ReadingAnalyticsTracker::empty(950);
        tracker.row.unique_chars_read = 5000;
        let mut scan = parsed(
            json!({"status":"Supported","jp_chars_no_punct":100000,"has_runtime_cn_patch":true}),
        );
        let source = ReadingSource::from_scan(scan.clone(), None);
        let progress = tracker.snapshot_for(0, Some(950), source.as_ref());
        assert_eq!(
            (progress.target_chars, progress.progress_percent),
            (Some(50000), Some(10.0))
        );
        assert!(progress.is_estimated);
        assert_eq!(progress.progress_language, "zh_tw");
        tracker.row.cn_ratio = 0.6;
        assert_eq!(
            tracker
                .snapshot_for(0, Some(936), source.as_ref())
                .target_chars,
            Some(60000)
        );
        let jp = tracker.snapshot_for(0, Some(932), source.as_ref());
        assert!(!jp.is_estimated);
        assert_eq!(jp.target_chars, Some(100000));
        scan.has_runtime_cn_patch = false;
        let cn = ReadingSource::from_scan(scan, Some("zh_cn".into()));
        assert!(
            tracker
                .snapshot_for(0, Some(65001), cn.as_ref())
                .is_estimated
        );
    }

    fn fake_install(dir: &Path) {
        fs::create_dir(dir.join("probes")).unwrap();
        fs::write(dir.join("manifest.json"), manifest()).unwrap();
        for name in FILES {
            fs::write(dir.join(name), b"MZstub").unwrap();
        }
    }

    #[test]
    fn auto_scan_requires_installed_runtime_and_pc_path() {
        let tmp = fixture();
        let dir = tmp.path();
        let exe = dir.join("game.exe");
        fs::write(&exe, b"stub").unwrap();
        let skip = |g| assert!(!auto_scan(dir, &g, |_, _| panic!("unexpected scan")).unwrap());
        skip(json!({"exe":exe}));
        fake_install(dir);
        skip(json!({"exe":exe,"emulator":"ryujinx"}));
        skip(json!({"exe":exe,"emulator_title_id":"1234"}));
        let _manual = ScanGuard::enter(dir, &game_path(dir).unwrap(), false).unwrap();
        skip(json!({"exe":exe}));
        skip(json!({"exe":dir.join("missing.exe")}));
        skip(json!({}));
    }

    #[test]
    fn concurrent_first_launch_is_once_including_unsupported_results() {
        for status in ["Supported", "EncryptedUnsupported", "Unknown"] {
            let tmp = fixture();
            let dir = tmp.path();
            fake_install(dir);
            let game = dir.join("game");
            fs::create_dir(&game).unwrap();
            let exe = game.join("game.exe");
            fs::write(&exe, b"unchanged").unwrap();
            let entry = json!({"exe":exe});
            let gate = std::sync::Barrier::new(4);
            std::thread::scope(|s| {
                let jobs: Vec<_> = (0..4)
                    .map(|_| {
                        s.spawn(|| {
                            gate.wait();
                            auto_scan(dir, &entry, |_, _| {
                                Ok(parsed(json!({"status":status,"jp_chars_no_punct":50})))
                            })
                            .unwrap()
                        })
                    })
                    .collect();
                assert_eq!(
                    jobs.into_iter()
                        .map(|j| j.join().unwrap())
                        .filter(|&v| v)
                        .count(),
                    1
                );
            });
            assert!(!auto_scan(dir, &entry, |_, _| panic!("cached result")).unwrap());
            let path = game_path(&game).unwrap();
            assert_eq!(cached(dir, &path).unwrap().status, status);
            assert!(cache_path(dir, &path).unwrap().is_file());
            assert_eq!(fs::read_dir(&game).unwrap().count(), 1);
            assert_eq!(fs::read(exe).unwrap(), b"unchanged");
        }
    }

    #[test]
    fn compatibility_versions_and_partial_install() {
        let tmp = fixture();
        let dir = tmp.path();
        let mut m = Manifest::parse(&manifest()).unwrap();
        m.min_host_schema = 2;
        let incompatible = compare(status(dir), m);
        assert!(!incompatible.compatible && !incompatible.has_update);
        fs::write(dir.join("manifest.json"), manifest()).unwrap();
        fs::create_dir(dir.join("probes")).unwrap();
        for file in FILES {
            assert!(!status(dir).installed);
            fs::write(dir.join(file), b"MZstub").unwrap();
        }
        assert!(status(dir).installed);
        assert!(!compare(status(dir), Manifest::parse(&manifest()).unwrap()).has_update);
        let mut newer = Manifest::parse(&manifest()).unwrap();
        newer.version = "0.10.0".into();
        assert!(compare(status(dir), newer).has_update);
    }

    #[test]
    fn bad_digest_cleans_staging_and_preserves_exe() {
        let tmp = fixture();
        let dir = tmp.path();
        let upper = String::from_utf8(manifest())
            .unwrap()
            .replace(&"a".repeat(64), &"A".repeat(64));
        assert!(Manifest::parse(upper.as_bytes()).is_err());
        fs::write(dir.join(EXE), b"previous").unwrap();
        let error = install_bundle(
            dir,
            &Manifest::parse(&manifest()).unwrap(),
            &manifest(),
            b"wrong",
            None,
        )
        .unwrap_err();
        assert!(error.contains("SHA-256"));
        assert!(!dir.join("_staging").exists());
        assert_eq!(fs::read(dir.join(EXE)).unwrap(), b"previous");
    }

    #[test]
    fn disk_cache_is_per_directory_and_keeps_no_dialogue() {
        let tmp = fixture();
        let dir = tmp.path();
        let game = dir.join("game");
        let result: Scan = serde_json::from_value(json!({
            "total_chars_no_punct":12, "engine_name":"Kirikiri / KAG",
            "status":"Supported", "samples":["dialogue"]
        }))
        .unwrap();
        cache_result(dir, &game, &result).unwrap();
        let data = fs::read_to_string(cache_path(dir, &game).unwrap()).unwrap();
        assert!(!data.contains("dialogue"));
        assert_eq!(cached(dir, &game).unwrap().chars_no_punct, 12);
        assert!(cached(dir, &dir.join("other")).is_none());
        assert!(!game.exists());
    }

    #[test]
    fn complete_archive_installs_and_updates() {
        let tmp = fixture();
        let dir = tmp.path();
        for marker in [b"MZone", b"MZtwo"] {
            let stage = tempfile::tempdir_in(dir).unwrap();
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for name in FILES {
                zip.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(marker).unwrap();
            }
            extract(&zip.finish().unwrap().into_inner(), stage.path()).unwrap();
            fs::write(stage.path().join("manifest.json"), manifest()).unwrap();
            publish(dir, stage.path()).unwrap();
            assert!(status(dir).installed);
            for name in FILES {
                assert_eq!(fs::read(dir.join(name)).unwrap(), marker);
            }
        }
    }

    #[test]
    fn archive_rejects_traversal_and_missing_probes() {
        for name in [
            "../outside",
            "probes/../../outside",
            r"C:\outside",
            r"..\outside",
            EXE,
        ] {
            let tmp = fixture();
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"MZstub").unwrap();
            let data = zip.finish().unwrap().into_inner();
            assert!(extract(&data, tmp.path()).is_err());
        }
    }

    #[test]
    fn publication_failure_restores_previous_files() {
        let tmp = fixture();
        let dir = tmp.path();
        let stage = dir.join("new");
        fs::create_dir_all(stage.join("probes")).unwrap();
        fs::create_dir(dir.join("probes")).unwrap();
        for file in FILES {
            fs::write(dir.join(file), b"old").unwrap();
            fs::write(stage.join(file), b"new").unwrap();
        }
        fs::write(dir.join("manifest.json"), b"old").unwrap();
        // Deliberately omit the staged manifest to fail the last rename.
        assert!(publish(dir, &stage).is_err());
        for file in FILES.into_iter().chain(["manifest.json"]) {
            assert_eq!(fs::read(dir.join(file)).unwrap(), b"old");
        }
    }

    #[test]
    fn vndb_id_args_and_known_db_multilang_round_trip() {
        assert_eq!(normalize_vndb_id("v16044").as_deref(), Some("v16044"));
        assert_eq!(normalize_vndb_id("V59728").as_deref(), Some("v59728"));
        assert_eq!(normalize_vndb_id(" 29066 ").as_deref(), Some("v29066"));
        assert_eq!(normalize_vndb_id("v0"), None);
        assert_eq!(normalize_vndb_id("abc"), None);

        let game = Path::new("C:\\Games\\TestVN");
        let scan_args: Vec<String> = build_scan_args(game, None, Some("59728"))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            scan_args,
            vec!["scan", "C:\\Games\\TestVN", "--vndb-id", "v59728"]
        );

        let vfs_args: Vec<String> = build_scan_args(game, Some(1234), Some("V36687"))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            vfs_args,
            vec![
                "vfs-scan",
                "C:\\Games\\TestVN",
                "--pid",
                "1234",
                "--vndb-id",
                "v36687"
            ]
        );

        let no_id_args: Vec<String> = build_scan_args(game, None, Some("invalid"))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(no_id_args, vec!["scan", "C:\\Games\\TestVN"]);

        // Parse known_db multi-language response (e.g. v59728) and verify cache persistence + switching
        let scan = parsed(json!({
            "schema_version": 1,
            "tool_version": "0.1.6",
            "engine_id": "unity",
            "engine_name": "Unity",
            "status": "Supported",
            "source": "known_db",
            "detected_language": "Mixed",
            "total_chars_no_punct": 419809,
            "unique_chars_no_punct": 368245,
            "jp_chars_no_punct": 419809,
            "cn_chars_no_punct": 325672,
            "unique_jp_chars_no_punct": 368245,
            "unique_cn_chars_no_punct": 285169,
            "notes": [
                "Reference count from known_wordcounts.json (v59728): local scan returned EncryptedUnsupported",
                "ja (primary): 419809 chars, 368245 unique, 19779 lines",
                "zh-Hans: 325672 chars, 285169 unique, 20024 lines",
                "zh-Hant: 325677 chars, 285174 unique, 20032 lines",
                "en: 913287 chars, 797921 unique, 19177 lines"
            ]
        }));
        assert_eq!(scan.source, "known_db");
        assert_eq!(
            scan.language_counts
                .iter()
                .map(|c| (c.code.as_str(), c.chars_no_punct))
                .collect::<Vec<_>>(),
            vec![
                ("jp", 419809),
                ("zh_cn", 325672),
                ("zh_tw", 325677),
                ("en", 913287),
            ]
        );
        let tmp = fixture();
        let dir = tmp.path();
        let gdir = dir.join("known_game");
        cache_result(dir, &gdir, &scan).unwrap();
        let reloaded = cached(dir, &gdir).unwrap();
        assert_eq!(reloaded.source, "known_db");
        assert_eq!(reloaded.language_counts, scan.language_counts);
        assert_eq!(
            select_count(&reloaded.language_counts, Some("zh_tw"), 932)
                .unwrap()
                .chars_no_punct,
            325677
        );
        assert_eq!(
            select_count(&reloaded.language_counts, Some("en"), 932)
                .unwrap()
                .chars_no_punct,
            913287
        );
    }

    #[test]
    fn archive_accepts_optional_known_wordcounts_json_and_rejects_invalid_json() {
        let tmp = fixture();
        let dir = tmp.path();
        let stage = tempfile::tempdir_in(dir).unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in FILES {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"MZstub").unwrap();
        }
        let db_json = br#"{"schema_version":1,"updated_at":"2026-12-18","games":{}}"#;
        zip.start_file(
            "known_wordcounts.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(db_json).unwrap();
        extract(&zip.finish().unwrap().into_inner(), stage.path()).unwrap();
        fs::write(stage.path().join("manifest.json"), manifest()).unwrap();
        publish(dir, stage.path()).unwrap();
        assert!(status(dir).installed);
        assert_eq!(fs::read(dir.join("known_wordcounts.json")).unwrap(), db_json);

        // Corrupt JSON in known_wordcounts.json must be rejected
        let bad_stage = tempfile::tempdir_in(dir).unwrap();
        let mut bad_zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in FILES {
            bad_zip
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            bad_zip.write_all(b"MZstub").unwrap();
        }
        bad_zip
            .start_file(
                "known_wordcounts.json",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        bad_zip.write_all(b"{not valid json").unwrap();
        assert!(extract(&bad_zip.finish().unwrap().into_inner(), bad_stage.path()).is_err());
    }

    #[test]
    fn independent_handles_exclude_updates_during_scan() {
        let tmp = fixture();
        let scan_lock = runtime_lock(tmp.path()).unwrap();
        let update = File::options()
            .read(true)
            .write(true)
            .open(tmp.path().join(".runtime.lock"))
            .unwrap();
        assert!(matches!(
            update.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(scan_lock);
        update.try_lock().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn shortcut_and_batch_game_dirs() {
        let (_tmp, link, exe, _) = crate::desktop::shortcut::fixture();
        let dir = exe.parent().unwrap();
        assert_eq!(resolve_game_dir_from_path(&link).unwrap(), dir);
        assert_eq!(resolve_game_dir_from_path(&dir.join("play.bat")).unwrap(), dir);
    }

    #[test]
    fn resolve_game_dir_from_path_supports_folder_only_and_exe() {
        let root = fixture();
        let game_dir = root.path().join("MyFolderOnlyVN");
        fs::create_dir(&game_dir).unwrap();
        let exe_path = game_dir.join("game.exe");
        fs::write(&exe_path, b"MZ").unwrap();

        let expected = game_path(&game_dir).unwrap();
        // Directory path must resolve to the directory itself, NOT its parent!
        let resolved_from_dir = resolve_game_dir_from_path(&game_dir).unwrap();
        assert!(paths_equal(&resolved_from_dir, &expected));
        assert!(!paths_equal(&resolved_from_dir, root.path()));

        // Executable path must resolve to its parent game directory
        let resolved_from_exe = resolve_game_dir_from_path(&exe_path).unwrap();
        assert!(paths_equal(&resolved_from_exe, &expected));
    }

    #[test]
    #[ignore = "Requires the installed engine and a live GitHub release check"]
    fn live_installed_kirikiri() {
        let dir = root().unwrap();
        let local = local_status(&dir).unwrap();
        println!("installed: {local:?}");
        assert!(local.installed);
        let (manifest, _) = remote(&client().unwrap()).unwrap();
        let bytes = fetch(&client().unwrap(), BUNDLE_URL, 120, MAX_BUNDLE).unwrap();
        assert_eq!(sha256_hex(&bytes), manifest.sha256);
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        for name in FILES {
            let mut data = Vec::new();
            archive
                .by_name(name)
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
            assert_eq!(
                sha256_hex(&data),
                sha256_hex(&fs::read(dir.join(name)).unwrap())
            );
        }
        println!("All three installed files match the verified release ZIP.");
        let update = compare(local, manifest);
        println!("update: {update:?}");
        let game = fixture();
        let script = game.path().join("sample.ks");
        let content = "\u{feff}*start\r\nこんにちは、世界！[p]\r\nテストです。[p]\r\n";
        fs::write(&script, content).unwrap();
        let path = game_path(game.path()).unwrap();
        let result = scan(&dir, &path, None, None).unwrap();
        println!("scan: {result:?}");
        assert_eq!(result.chars_no_punct, 12);
        assert_eq!(result.engine_id, "kirikiri");
        assert_eq!(result.language, "Japanese");
        assert_eq!(fs::read_to_string(&script).unwrap(), content);
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        assert_eq!(cached(&dir, &path).unwrap().chars_no_punct, 12);
        let file = cache_path(&dir, &path).unwrap();
        println!("disk cache: {}", file.exists());
        if file.exists() {
            fs::remove_file(file).unwrap();
        }
    }

    #[test]
    #[ignore = "Downloads the live release and installs it in the user's AppData"]
    fn live_install_and_scan() {
        let dir = root().unwrap();
        let (remote_manifest, _) = remote(&client().unwrap()).unwrap();
        println!("before: {:?}", compare(status(&dir), remote_manifest));
        let installed = install(&dir, None).unwrap();
        println!("installed: {installed:?}");
        assert!(installed.installed);
        assert!(!dir.join("_staging").exists());
        let (remote_manifest, _) = remote(&client().unwrap()).unwrap();
        let after = compare(local_status(&dir).unwrap(), remote_manifest);
        println!("after: {after:?}");
        assert!(!after.has_update && after.compatible);
        let game = tempfile::Builder::new()
            .prefix("empty game ")
            .tempdir_in(&dir)
            .unwrap();
        let result = scan(&dir, game.path(), None, None).unwrap();
        println!("scan: {result:?}");
        assert_eq!(fs::read_dir(game.path()).unwrap().count(), 0);
        let path = game_path(game.path()).unwrap();
        assert_eq!(
            cached(&dir, &path).unwrap().tool_version,
            result.tool_version
        );
        fs::remove_file(cache_path(&dir, &path).unwrap()).unwrap();
    }
}
