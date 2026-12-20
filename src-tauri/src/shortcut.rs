//! Read-only launch hints. Only Windows Shell launches the actual shortcut.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

pub(crate) fn is_link(path: &Path) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("lnk"))
}

pub(crate) fn is_indirect(path: &Path) -> bool {
    is_link(path)
        || path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("bat") || s.eq_ignore_ascii_case("cmd"))
}

pub(crate) fn is_helper(lower: &str) -> bool {
    matches!(
        lower,
        "alpharomdie.exe"
            | "leproc.exe"
            | "locale.emulator.exe"
            | "ntleas.exe"
            | "ntlea.exe"
            | "cmd.exe"
            | "conhost.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "wscript.exe"
            | "cscript.exe"
            | "rundll32.exe"
            | "explorer.exe"
            | "crashpad_handler.exe"
            | "unitycrashhandler32.exe"
            | "unitycrashhandler64.exe"
            | "werfault.exe"
            | "dllhost.exe"
            | "uninstall.exe"
            | "unins000.exe"
            | "setup.exe"
    )
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LaunchTarget {
    pub exe: Option<PathBuf>,
    pub folder: Option<PathBuf>,
}

fn private_folder(path: &Path) -> bool {
    path.parent().is_some()
        && !matches!(
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "" | "desktop"
                | "downloads"
                | "start menu"
                | "programs"
                | "system32"
                | "windows"
                | "syswow64"
                | "users"
                | "program files"
                | "program files (x86)"
                | "documents"
        )
        && !std::env::var_os("USERPROFILE")
            .is_some_and(|p| crate::detector::paths_equal(path, Path::new(&p)))
}

fn game_exe(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    name.ends_with(".exe") && !is_helper(&name)
}

fn derive(link: &Path, target: &Path, args: &str, working: &Path) -> LaunchTarget {
    static EXE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r#"(?i)"([^"]+\.exe)"|"#,
            r#"(?:^|[\s=])((?:[a-z]:[\\/][^"]*?|[^\s"]+)\.exe)(?:\s|$)"#,
        ))
        .unwrap()
    });
    let working = working.is_dir().then_some(working);
    let exe = if game_exe(target) {
        Some(target.to_owned())
    } else if is_helper(
        &target
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase(),
    ) {
        EXE.captures_iter(args).find_map(|m| {
            let path = Path::new(m.get(1).or_else(|| m.get(2))?.as_str());
            if !game_exe(path) {
                return None;
            }
            if path.is_absolute() {
                return Some(path.to_owned());
            }
            Some(working.or_else(|| target.parent())?.join(path))
        })
    } else {
        None
    };
    let exe = exe.map(|p| {
        std::fs::canonicalize(&p)
            .map(|p| crate::detector::strip_verbatim_prefix(&p))
            .unwrap_or(p)
    });
    let folder = [
        exe.as_deref().and_then(Path::parent),
        working,
        link.parent(),
    ]
    .into_iter()
    .flatten()
    .find(|p| private_folder(p))
    .map(Path::to_owned);
    LaunchTarget { exe, folder }
}

#[cfg(windows)]
mod com {
    use super::*;
    use windows::core::{Interface, Result, PCWSTR};
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }

    fn with_link<T>(op: impl FnOnce(IShellLinkW, IPersistFile) -> Result<T>) -> Result<T> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            // An existing MTA belongs to the caller. Balance both S_OK and S_FALSE.
            let _guard = if hr == RPC_E_CHANGED_MODE {
                None
            } else {
                hr.ok()?;
                Some(Apartment)
            };
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let file = link.cast()?;
            op(link, file)
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    pub(super) fn read(path: &Path) -> Result<LaunchTarget> {
        with_link(|link, file| unsafe {
            file.Load(PCWSTR(wide(path).as_ptr()), STGM_READ)?;
            let mut buf = vec![0u16; 32768];
            let mut field = |get: &dyn Fn(&mut [u16]) -> Result<()>| {
                if get(&mut buf).is_err() {
                    return String::new();
                }
                String::from_utf16_lossy(
                    &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())],
                )
            };
            let target = field(&|b| link.GetPath(b, std::ptr::null_mut(), 0));
            let args = field(&|b| link.GetArguments(b));
            let working = field(&|b| link.GetWorkingDirectory(b));
            Ok(derive(path, Path::new(&target), &args, Path::new(&working)))
        })
    }

    #[cfg(test)]
    pub(crate) fn save(path: &Path, target: &Path, args: &str, working: &Path) {
        with_link(|link, file| unsafe {
            link.SetPath(PCWSTR(wide(target).as_ptr()))?;
            link.SetArguments(PCWSTR(super::super::to_wide(args).as_ptr()))?;
            link.SetWorkingDirectory(PCWSTR(wide(working).as_ptr()))?;
            file.Save(PCWSTR(wide(path).as_ptr()), true)
        })
        .unwrap();
    }
}

// Only metadata is checked on a cache hit. Never hold the lock during Shell calls.
static CACHE: LazyLock<Mutex<HashMap<PathBuf, (SystemTime, LaunchTarget)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn resolve(path: &Path) -> LaunchTarget {
    if !is_link(path) {
        return LaunchTarget {
            exe: None,
            folder: path.parent().map(Path::to_owned),
        };
    }
    let fallback = || derive(path, Path::new(""), "", Path::new(""));
    let Ok(stamp) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return fallback();
    };
    let cache = || CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, hit)) = cache().get(path).filter(|(time, _)| *time == stamp) {
        return hit.clone();
    }
    #[cfg(windows)]
    let result = com::read(path).unwrap_or_else(|_| fallback());
    #[cfg(not(windows))]
    let result = fallback();
    let mut entries = cache();
    if entries.len() >= 4096 {
        entries.clear();
    }
    entries.insert(path.to_owned(), (stamp, result.clone()));
    result
}

#[cfg(all(test, windows))]
pub(crate) fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test_tmp");
    std::fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::tempdir_in(base).unwrap();
    let folder = tmp.path().join("MyVN");
    let desk = tmp.path().join("Desktop");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&desk).unwrap();
    let exe = folder.join("game.exe");
    let wrapper = tmp.path().join("AlphaROMdiE.exe");
    let link = desk.join("遊戲 link.lnk");
    for file in [&exe, &wrapper] {
        std::fs::write(file, b"MZ").unwrap();
    }
    com::save(
        &link,
        &wrapper,
        &format!("-patch \"{}\"", exe.display()),
        tmp.path(),
    );
    (tmp, link, exe, wrapper)
}

#[cfg(all(test, windows))]
#[test]
fn shell_link_wrapper_normal_and_mtime_refresh() {
    let (tmp, link, exe, _) = fixture();
    let first = resolve(&link);
    assert_eq!(first.exe.as_ref(), Some(&exe));
    assert_eq!(first.folder.as_deref(), exe.parent());
    let unquoted = format!("-runas guid {} /flag", exe.display());
    assert_eq!(
        derive(&link, Path::new("LEProc.exe"), &unquoted, tmp.path())
            .exe
            .as_ref(),
        Some(&exe)
    );
    assert_eq!(
        super::resolve_open_in_folder_target(&link.to_string_lossy()).unwrap(),
        super::OpenFolderTarget::RevealFile(link.clone())
    );
    let batch = exe.with_extension("bat");
    std::fs::write(&batch, b"@echo off").unwrap();
    assert_eq!(
        super::resolve_open_in_folder_target(&batch.to_string_lossy()).unwrap(),
        super::OpenFolderTarget::RevealFile(batch)
    );
    let old = std::fs::metadata(&link).unwrap().modified().unwrap();
    let normal = tmp.path().join("normal.exe");
    std::fs::write(&normal, b"MZ").unwrap();
    com::save(&link, &normal, "", tmp.path());
    std::fs::File::options()
        .write(true)
        .open(&link)
        .unwrap()
        .set_modified(old + std::time::Duration::from_secs(10))
        .unwrap();
    let second = resolve(&link);
    assert_eq!(second.exe.as_ref(), Some(&normal));
    assert_eq!(second.folder.as_deref(), normal.parent());
    assert_eq!(
        derive(
            &link,
            Path::new("LEProc.exe"),
            "-runas abc MyVN\\game.exe",
            tmp.path()
        )
        .exe,
        Some(exe)
    );
    assert!(derive(
        &link,
        Path::new("cmd.exe"),
        "/c echo",
        link.parent().unwrap()
    )
    .folder
    .is_none());
}
