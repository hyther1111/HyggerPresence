//! Shared update preferences and startup installation guards.
use crate::{
    core::{APP_DIR, APP_VERSION},
    store, updater, AppState,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Serialize, Deserialize, Debug)]
#[serde(default)]
pub(crate) struct Preferences {
    check_on_startup: bool,
    auto_update: bool,
    #[serde(alias = "dismissed_version", alias = "dismissed")]
    skipped_version: String,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            auto_update: false,
            skipped_version: String::new(),
        }
    }
}

impl Preferences {
    pub fn startup(&self) -> bool {
        self.check_on_startup || self.auto_update
    }
    pub fn eligible(&self, current: &str, latest: &str) -> bool {
        let local = version(current);
        self.auto_update
            && !local.is_empty()
            && version(latest) > local
            && version(latest) != version(&self.skipped_version)
    }
}

// Some release tags have four components and optional trailing zeros.
pub fn version(tag: &str) -> Vec<u64> {
    let mut parts = updater::version_tuple(tag);
    while parts.last() == Some(&0) {
        parts.pop();
    }
    parts
}

// Explicit empty skips take precedence over the legacy cache after a clear.
pub fn migrate(config: &Value, dir: &Path) -> Value {
    let mut out = json!({});
    for key in ["app", "lunahook", "wordcount"] {
        let raw = &config["updates"][key];
        let mut prefs: Preferences = serde_json::from_value(raw.clone()).unwrap_or_default();
        if key == "app" && !raw["check_on_startup"].is_boolean() {
            prefs.check_on_startup = config["auto_check"].as_bool().unwrap_or(true);
        }
        if !["skipped_version", "dismissed_version", "dismissed"]
            .iter()
            .any(|k| raw[*k].is_string())
        {
            prefs.skipped_version = if key == "app" {
                config["skip_version"].as_str().unwrap_or_default().into()
            } else {
                std::fs::read(dir.join(format!("{key}-update.json")))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .and_then(|v| v["dismissed"].as_str().map(str::to_owned))
                    .unwrap_or_default()
            };
        }
        out[key] = json!(prefs);
    }
    out
}

pub fn preferences(key: &str) -> Preferences {
    serde_json::from_value(store::load_config()["updates"][key].clone()).unwrap_or_default()
}

pub fn still_allowed(key: &str, expected: &str, actual: &str, current: &str) -> bool {
    actual == expected && preferences(key).eligible(current, actual)
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Installed,
    Scheduled,
    Game,
    Hook,
    Scan,
    Blocked,
}

pub fn guard(key: &str, game: bool, hook: bool, scan: bool) -> Option<Outcome> {
    match key {
        "app" if game => Some(Outcome::Game),
        "app" | "lunahook" if hook => Some(Outcome::Hook),
        "wordcount" if scan => Some(Outcome::Scan),
        _ => None,
    }
}

fn app_guard(state: &AppState) -> Option<Outcome> {
    let game = state
        .engine_service
        .engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_game()
        .is_some();
    guard("app", game, state.texthook.runtime_busy(), false)
}

pub fn auto_app(state: &AppState, info: &Value) -> Option<Outcome> {
    let latest = info["version"].as_str()?;
    if !preferences("app").eligible(APP_VERSION, latest) {
        return None;
    }
    let marker = APP_DIR.join("last-auto-install.json");
    let attempt = json!([APP_VERSION, latest]);
    if cfg!(debug_assertions)
        || tauri::is_dev()
        || !updater::can_self_update()
        || state.pending_update.get().is_some()
        || std::fs::read(&marker)
            .ok()
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
            == Some(attempt.clone())
    {
        return Some(Outcome::Blocked);
    }
    if let Some(reason) = app_guard(state) {
        return Some(reason);
    }
    let release = state.pending_update.get_verified_release()?;
    if !release.name.eq_ignore_ascii_case(updater::PRIMARY_EXE_ASSET)
        || release.version != latest
    {
        return Some(Outcome::Blocked);
    }
    let downloaded = updater::download_verified_update(&release, None).ok()?;
    if let Some(reason) = app_guard(state) {
        return Some(reason);
    }
    if !still_allowed("app", latest, latest, APP_VERSION) || state.pending_update.has_scheduled() {
        return None;
    }
    // A mislabeled binary must not start an endless chain of replacements.
    store::write_json_atomic(&marker, &attempt).ok()?;
    state.pending_update.record_verified_download(downloaded, true);
    Some(Outcome::Scheduled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_migration_and_clear_survive_save() {
        let dir =
            tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path,r#"{"auto_check":false,"skip_version":"v2","updates":{"wordcount":{"auto_update":true,"check_on_startup":false}}}"#).unwrap();
        std::fs::write(
            dir.path().join("lunahook-update.json"),
            r#"{"dismissed":"v3"}"#,
        )
        .unwrap();
        let mut cfg = store::load_config_from(&path);
        let updates = &mut cfg["updates"];
        assert_eq!(
            updates["app"],
            json!({"check_on_startup":false,"auto_update":false,"skipped_version":"v2"})
        );
        assert_eq!(updates["lunahook"]["skipped_version"], "v3");
        assert_eq!(updates["lunahook"]["check_on_startup"], true);
        assert_eq!(updates["wordcount"]["skipped_version"], "");
        assert_eq!(updates["wordcount"]["auto_update"], true);
        for key in ["app", "wordcount", "lunahook"] {
            updates[key]["skipped_version"] = json!("");
        }
        store::save_config_to(&path, &cfg).unwrap();
        assert_eq!(store::load_config_from(&path)["updates"], cfg["updates"]);
    }

    #[test]
    fn independent_startup_skips_and_guards() {
        for key in ["app", "wordcount", "lunahook"] {
            let mut prefs: Preferences = serde_json::from_value(
                migrate(
                    &json!({}),
                    tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))
                        .unwrap()
                        .path(),
                )[key]
                    .clone(),
            )
            .unwrap();
            assert!(prefs.startup());
            assert!(!prefs.eligible("1", "2"));
            prefs.check_on_startup = false;
            assert!(!prefs.startup());
            prefs.auto_update = true;
            assert!(prefs.startup());
            prefs.skipped_version = "v2".into();
            assert!(!prefs.eligible("1", "2.0"));
            assert!(!prefs.eligible("", "3"));
            assert!(!prefs.eligible("3", "3"));
            assert!(prefs.eligible("1", "3"));
            prefs.skipped_version.clear();
            assert!(prefs.eligible("1", "2"));
        }
        assert_eq!(guard("app", true, false, false), Some(Outcome::Game));
        assert_eq!(guard("app", false, true, false), Some(Outcome::Hook));
        assert_eq!(guard("lunahook", true, true, false), Some(Outcome::Hook));
        assert_eq!(guard("wordcount", false, false, true), Some(Outcome::Scan));
        assert_eq!(guard("wordcount", true, true, false), None);
    }
}
