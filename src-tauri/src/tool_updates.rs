//! Per-tool release caches and independent startup checks.
use crate::{
    core::APP_DIR,
    store::write_json_atomic,
    texthook::installer,
    update_policy::{self, version, Outcome},
    wordcount, AppState,
};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager};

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
    dismissed: String, // Legacy migration source until config.json is saved.
    auto_attempted: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Notice {
    current: String,
    latest: String,
    outcome: Option<Outcome>,
}

impl Cache {
    // Auto installers fetch the release manifest again for integrity checks.
    // Reserve one attempt per check interval, even if a download fails.
    fn claim_install(&mut self, tag: &str) -> bool {
        if self.auto_attempted || self.latest != tag {
            return false;
        }
        self.auto_attempted = true;
        true
    }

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
            self.auto_attempted = true;
            match fetch() {
                Ok(tag) if !version(&tag).is_empty() => {
                    self.latest = tag;
                    self.auto_attempted = false;
                }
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
            outcome: None,
        }))
    }
}

#[tauri::command]
pub(crate) async fn check_tool_update(
    tool: Tool,
    manual: bool,
    app: AppHandle,
) -> Result<Option<Notice>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let key = match tool {
            Tool::Lunahook => "lunahook",
            Tool::Wordcount => "wordcount",
        };
        let prefs = update_policy::preferences(key);
        if !manual && !prefs.startup() {
            return Ok(None);
        }
        let scan_active = matches!(tool, Tool::Wordcount) && wordcount::scanning();
        let Some(current) = tool.installed()? else {
            if !manual {
                return Ok(None);
            }
            return Ok(Some(Notice {
                current: String::new(),
                latest: tool.latest()?,
                outcome: None,
            }));
        };
        let mut notice = tool.with_cache(|cache| {
            cache.check(current, chrono::Utc::now().timestamp(), manual, || {
                tool.latest()
            })
        })??;
        if let Some(n) = &mut notice {
            if !manual && prefs.eligible(&n.current, &n.latest) {
                let state = app.state::<AppState>();
                n.outcome = update_policy::guard(
                    key,
                    false,
                    state.texthook.runtime_busy(),
                    scan_active || wordcount::scanning(),
                );
                if n.outcome.is_some()
                    || !tool.with_cache(|cache| cache.claim_install(&n.latest))?
                {
                    return Ok(notice);
                }
                n.outcome = match tool {
                    Tool::Lunahook => state
                        .texthook
                        .install_checked(Some(&n.latest), |_| {})
                        .ok()
                        .map(|_| Outcome::Installed),
                    Tool::Wordcount => match wordcount::auto_install(&n.latest) {
                        Ok(()) => {
                            let _ = app.emit("wordcount://updated", ());
                            Some(Outcome::Installed)
                        }
                        Err(e) if e == "scan" => Some(Outcome::Scan),
                        _ => None,
                    },
                };
            }
        }
        Ok(notice)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_per_tool_dismissal() {
        let mut cache: Cache = serde_json::from_str("{}").unwrap();
        assert_eq!(version("v0.1.4"), version("0.1.4.0"));
        assert!(version("v10.2.10.1") > version("10.2.9.12"));
        cache.dismissed = "v0.1.5".into();
        let check = |c: &mut Cache, tag: &str| {
            c.check("0.1.4".into(), 100, true, || Ok(tag.into()))
                .unwrap()
        };
        // Cache still returns the offer so clearing a skip needs no new request.
        assert!(check(&mut cache, "0.1.5").is_some());
        assert!(check(&mut cache, "v0.1.6").is_some());
        assert!(check(&mut cache, "v0.1.4").is_none());
        assert!(check(&mut cache, "v0.1.3").is_none());
    }

    #[test]
    fn one_install_attempt_per_interval_and_no_retry_after_failed_check() {
        let mut cache = Cache::default();
        cache
            .check("1".into(), 1, false, || Ok("2".into()))
            .unwrap();
        assert!(cache.claim_install("2"));
        cache.check("1".into(), 2, false, || panic!()).unwrap();
        assert!(!cache.claim_install("2"));
        cache
            .check("1".into(), 1 + COOLDOWN, false, || Err("offline".into()))
            .unwrap();
        assert!(!cache.claim_install("2"));
        cache
            .check("1".into(), 2 + COOLDOWN, true, || Ok("3".into()))
            .unwrap();
        assert!(!cache.claim_install("2"));
        assert!(cache.claim_install("3"));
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
