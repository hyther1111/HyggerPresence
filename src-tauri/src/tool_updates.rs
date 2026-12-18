//! Metadata-only checks for installed optional tools. Each tool has its own
//! cache and lock, independent of the main application updater.
use crate::{core::APP_DIR, store::write_json_atomic, texthook::installer, updater, wordcount};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Mutex};

const COOLDOWN: i64 = 8 * 60 * 60;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Tool {
    Lunahook,
    Wordcount,
}

impl Tool {
    fn cache(self) -> (PathBuf, &'static Mutex<()>) {
        static LUNA: Mutex<()> = Mutex::new(());
        static WORDCOUNT: Mutex<()> = Mutex::new(());
        match self {
            Self::Lunahook => (APP_DIR.join("lunahook-update.json"), &LUNA),
            Self::Wordcount => (APP_DIR.join("wordcount-update.json"), &WORDCOUNT),
        }
    }

    fn installed(self) -> Result<Option<String>, String> {
        match self {
            Self::Lunahook => Ok(
                match installer::inspect_runtime_in(&installer::default_hook_dir()) {
                    installer::RuntimeInstallStatus::Installed { version, .. } => Some(version),
                    _ => None,
                },
            ),
            Self::Wordcount => wordcount::installed_version(),
        }
    }

    fn latest(self) -> Result<String, String> {
        match self {
            Self::Lunahook => installer::latest_version(),
            Self::Wordcount => wordcount::latest_version(),
        }
    }

    fn with_cache<T>(self, f: impl FnOnce(&mut Cache) -> T) -> Result<T, String> {
        let (path, lock) = self.cache();
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache: Cache = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let previous = cache.clone();
        let result = f(&mut cache);
        if previous != cache {
            write_json_atomic(
                &path,
                &serde_json::to_value(cache).map_err(|e| e.to_string())?,
            )?;
        }
        Ok(result)
    }
}

#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Cache {
    last_checked_at: i64,
    latest: String,
    dismissed: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct Notice {
    current: String,
    latest: String,
    dismissed: bool,
}

// Release tags can have four numeric components. Match the installer's
// numeric ordering and ignore redundant trailing zeros.
fn version(tag: &str) -> Vec<u64> {
    let mut parts = updater::version_tuple(tag);
    while parts.last() == Some(&0) {
        parts.pop();
    }
    parts
}

impl Cache {
    fn check(
        &mut self,
        current: String,
        now: i64,
        manual: bool,
        fetch: impl FnOnce() -> Result<String, String>,
    ) -> Result<Option<Notice>, String> {
        if manual
            || self.last_checked_at <= 0
            || now < self.last_checked_at
            || now - self.last_checked_at >= COOLDOWN
        {
            // Throttle failed attempts too. Offline starts retain the last known update.
            self.last_checked_at = now;
            match fetch() {
                Ok(tag) if !version(&tag).is_empty() => self.latest = tag,
                Ok(_) if manual => return Err("Invalid release version".into()),
                Err(e) if manual => return Err(e),
                _ => {}
            }
        }
        let latest = version(&self.latest);
        let local = version(&current);
        Ok((!local.is_empty() && latest > local).then(|| Notice {
            current,
            latest: self.latest.clone(),
            dismissed: latest <= version(&self.dismissed),
        }))
    }
}

#[tauri::command]
pub(crate) async fn check_tool_update(tool: Tool, manual: bool) -> Result<Option<Notice>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(current) = tool.installed()? else {
            return Ok(None);
        };
        tool.with_cache(|cache| {
            cache.check(current, chrono::Utc::now().timestamp(), manual, || {
                tool.latest()
            })
        })?
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn dismiss_tool_update(tool: Tool, version: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || tool.with_cache(|cache| cache.dismissed = version))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_per_tool_dismissal() {
        let mut cache: Cache = serde_json::from_str("{}").unwrap();
        let mut other = Cache::default();
        assert_eq!(version("v0.1.4"), version("0.1.4.0"));
        assert!(version("v10.2.10.1") > version("10.2.9.12"));
        cache.dismissed = "v0.1.5".into();
        let check = |c: &mut Cache, tag: &str| {
            c.check("0.1.4".into(), 100, true, || Ok(tag.into()))
                .unwrap()
        };
        assert!(check(&mut cache, "0.1.5").unwrap().dismissed);
        assert!(!check(&mut other, "0.1.5").unwrap().dismissed);
        assert!(!check(&mut cache, "v0.1.6").unwrap().dismissed);
        assert!(check(&mut cache, "v0.1.4").is_none());
        assert!(check(&mut cache, "v0.1.3").is_none());
    }

    #[test]
    fn cooldown_failure_and_manual_bypass() {
        let mut cache = Cache::default();
        assert!(cache
            .check("1".into(), 10, false, || Err("offline".into()))
            .unwrap()
            .is_none());
        assert!(cache
            .check("1".into(), 11, false, || panic!())
            .unwrap()
            .is_none());
        assert!(cache
            .check("1".into(), 12, true, || Err("offline".into()))
            .is_err());
        assert!(cache
            .check("1".into(), 13, true, || Ok("v2".into()))
            .unwrap()
            .is_some());
        let mut cache: Cache =
            serde_json::from_value(serde_json::to_value(cache).unwrap()).unwrap();
        assert!(cache
            .check("1".into(), 12 + COOLDOWN, false, || panic!())
            .unwrap()
            .is_some());
        assert!(cache
            .check("2".into(), 12 + COOLDOWN, false, || panic!())
            .unwrap()
            .is_none());
        assert!(cache
            .check("2".into(), 13 + COOLDOWN, false, || Ok("3".into()))
            .unwrap()
            .is_some());
    }
}
