use chrono::{Local, TimeZone};
use hygger_presence_lib::{core, i18n, single_instance, stats, store};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{tempdir_in, TempDir};

fn test_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    tempdir_in(&base).unwrap()
}

// =====================================================================
// CORE: format_time & parse_time_input & logging & paths & crash log
// =====================================================================

#[test]
fn test_format_time_smart_default_and_auto() {
    // 0s -> "0s"
    assert_eq!(core::format_time(0.0, None), "0s");
    assert_eq!(core::format_time(-42.5, None), "0s");
    assert_eq!(core::format_time(f64::NAN, None), "0s");
    // < 1 minute -> "{s}s"
    assert_eq!(core::format_time(5.9, None), "5s");
    assert_eq!(core::format_time(59.0, Some("")), "59s");
    assert_eq!(core::format_time(59.0, Some("auto")), "59s");
    assert_eq!(core::format_time(59.0, Some("  AUTO  ")), "59s");
    // >= 1 minute, < 1 hour -> "{m}m {ss}s"
    assert_eq!(core::format_time(60.0, None), "1m 00s");
    assert_eq!(core::format_time(727.0, None), "12m 07s");
    assert_eq!(core::format_time(3599.0, None), "59m 59s");
    // >= 1 hour -> "{h}h {mm}m {ss}s"
    assert_eq!(core::format_time(3600.0, None), "1h 00m 00s");
    assert_eq!(core::format_time(3725.0, None), "1h 02m 05s");
    assert_eq!(core::format_time(360000.0, None), "100h 00m 00s");
}

#[test]
fn test_format_time_all_tokens_and_conditionals() {
    // Basic zero-padded and unpadded tokens
    assert_eq!(
        core::format_time(3725.0, Some("{hh}:{mm}:{ss} ({h}/{m}/{s})")),
        "01:02:05 (1/2/5)"
    );
    // Convenience colon tokens (> 0 vs == 0)
    assert_eq!(
        core::format_time(3725.0, Some("{h:}{mm:}{ss}")),
        "1:02:05"
    );
    assert_eq!(
        core::format_time(3725.0, Some("{hh:}{m:}{s:}")),
        "01:2:5:"
    );
    assert_eq!(
        core::format_time(65.0, Some("{h:}{mm}:{ss}")),
        "01:05"
    );
    assert_eq!(
        core::format_time(3605.0, Some("{hh:}{mm:}{ss:}")),
        "01:05:"
    );
    assert_eq!(
        core::format_time(0.0, Some("{h:}{hh:}{m:}{mm:}{s:}{ss:}done")),
        "done"
    );

    // Conditional {h?}, {m?}, {s?} and inverted {!h}, {!m}, {!s}
    let tmpl = "{h?}H={h} {/h}{!h}NOH {/!h}{m?}M={m} {/m}{!m}NOM {/!m}{s?}S={s}{/s}{!s}NOS{/!s}";
    assert_eq!(core::format_time(0.0, Some(tmpl)), "NOH NOM NOS");
    assert_eq!(core::format_time(3661.0, Some(tmpl)), "H=1 M=1 S=1");
    assert_eq!(core::format_time(3600.0, Some(tmpl)), "H=1 NOM NOS");

    // Multiline conditional blocks (DOTALL parity with Python re.DOTALL)
    assert_eq!(
        core::format_time(3600.0, Some("{h?}line1\n{h}h{/h}")),
        "line1\n1h"
    );
}

#[test]
fn test_parse_time_input() {
    assert_eq!(core::parse_time_input(""), 0);
    assert_eq!(core::parse_time_input("   "), 0);
    assert_eq!(core::parse_time_input("727"), 727);
    assert_eq!(core::parse_time_input("12:07"), 727);
    assert_eq!(core::parse_time_input("1:02:05"), 3725);
    assert_eq!(core::parse_time_input("3:15:00"), 11700);
    assert_eq!(core::parse_time_input("1h 30m"), 5400);
    assert_eq!(core::parse_time_input("3h15m"), 11700);
    assert_eq!(core::parse_time_input("195m"), 11700);
    assert_eq!(core::parse_time_input("1H 2M 3S"), 3723);
    assert_eq!(core::parse_time_input("45s"), 45);
    assert_eq!(core::parse_time_input("1h 30"), 3630);
    assert_eq!(core::parse_time_input("not a time"), 0);
}

#[test]
fn test_debug_env_and_log_rotation() {
    assert!(!core::parse_debug_env(None));
    assert!(!core::parse_debug_env(Some("")));
    assert!(!core::parse_debug_env(Some("0")));
    assert!(!core::parse_debug_env(Some("false")));
    assert!(!core::parse_debug_env(Some("NO")));
    assert!(!core::parse_debug_env(Some(" off ")));
    assert!(core::parse_debug_env(Some("1")));
    assert!(core::parse_debug_env(Some("true")));
    assert!(core::parse_debug_env(Some("yes")));

    let dir = test_tempdir();
    let log_path = dir.path().join("presence_debug.log");

    // Disabled -> file not created
    core::debug_log_to(&log_path, false, 100, "ignored");
    assert!(!log_path.exists());

    // Enabled -> appends lines
    core::debug_log_to(&log_path, true, 100, "first line");
    core::debug_log_to(&log_path, true, 100, "second line");
    let content = fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("first line"));
    assert!(content.contains("second line"));

    // Exceed max_bytes -> rotated (old content unlinked, new line written fresh)
    let big = "x".repeat(200);
    fs::write(&log_path, &big).unwrap();
    core::debug_log_to(&log_path, true, 100, "after rotation");
    let rotated = fs::read_to_string(&log_path).unwrap();
    assert!(!rotated.contains("xxxx"));
    assert!(rotated.contains("after rotation"));
}

#[test]
fn test_crash_log_entry_and_base_dir_migration() {
    let dir = test_tempdir();
    let crash_path = dir.path().join("crash.log");
    core::write_crash_entry(&crash_path, "boom", Some("src/main.rs:10:5"), "frame0\nframe1");
    let crash_text = fs::read_to_string(&crash_path).unwrap();
    assert!(crash_text.contains("boom"));
    assert!(crash_text.contains("src/main.rs:10:5"));
    assert!(crash_text.contains("frame0"));

    // Stack-only native SEH crash formatter (zero heap allocations, basename-only module)
    let mut stack_buf = [0u8; 512];
    let n = core::format_native_crash_entry(
        &mut stack_buf,
        core::NativeCrashTime {
            year: 2027,
            month: 1,
            day: 2,
            hour: 5,
            minute: 45,
            second: 12,
        },
        0xC000_0005,
        0x0000_7FFB_7975_633C,
        17628,
        "ntdll.dll",
        Some(0x2633C),
    );
    let native_text = std::str::from_utf8(&stack_buf[..n]).unwrap();
    assert!(native_text.contains("NATIVE CRASH 2027-01-02 05:45:12"));
    assert!(native_text.contains(&format!("(v{})", core::APP_VERSION)));
    assert!(native_text.contains("0xC0000005"));
    assert!(native_text.contains("tid=17628"));
    assert!(native_text.contains("Module: ntdll.dll+0x2633C"));

    let mut unknown_buf = [0u8; 512];
    let n2 = core::format_native_crash_entry(
        &mut unknown_buf,
        core::NativeCrashTime {
            year: 2027,
            month: 1,
            day: 2,
            hour: 6,
            minute: 0,
            second: 0,
        },
        0xC000_0374,
        0,
        99,
        "",
        None,
    );
    let unknown_text = std::str::from_utf8(&unknown_buf[..n2]).unwrap();
    assert!(unknown_text.contains("Module: <unknown>"));

    // Migration from install_dir -> HYGGER_DATA_DIR target
    let install = dir.path().join("install");
    let target = dir.path().join("appdata_override");
    fs::create_dir_all(&install).unwrap();
    fs::write(install.join("games.json"), r#"[{"title":"Migrated"}]"#).unwrap();
    fs::write(install.join("config.json"), r#"{"theme":"light"}"#).unwrap();

    let resolved = core::resolve_base_dir(
        Some(target.to_str().unwrap()),
        None,
        None,
        &install,
    );
    assert_eq!(resolved, target);
    assert!(target.join("games.json").exists());
    assert!(target.join("config.json").exists());

    // Once target/games.json exists, migration does NOT overwrite target files again
    fs::write(install.join("config.json"), r#"{"theme":"m3e_dark"}"#).unwrap();
    let moved_again = core::migrate_if_needed(&install, &target);
    assert!(moved_again.is_empty());
    let cfg_txt = fs::read_to_string(target.join("config.json")).unwrap();
    assert!(cfg_txt.contains("light"));
}

// =====================================================================
// SINGLE INSTANCE
// =====================================================================

#[test]
fn test_single_instance_mutex_and_cli_flags() {
    assert!(!single_instance::LaunchOptions::from_args(["hygger.exe"]).start_in_tray);
    assert!(single_instance::LaunchOptions::from_args(["hygger.exe", "--tray"]).start_in_tray);
    assert!(
        single_instance::LaunchOptions::from_args(["hygger.exe", "--minimized"]).start_in_tray
    );

    let unique = format!(
        "Local\\HyggerPresence_TestMutex_{}",
        std::process::id()
    );
    let first = single_instance::claim_named_mutex(&unique);
    let guard = match first {
        single_instance::SingleInstanceStatus::Acquired(g) => g,
        other => panic!("expected Acquired, got {other:?}"),
    };

    // Second claim while guard is alive must report AlreadyExists
    let second = single_instance::claim_named_mutex(&unique);
    assert!(matches!(
        second,
        single_instance::SingleInstanceStatus::AlreadyExists
    ));

    // Dropping guard releases mutex so a subsequent claim acquires again
    drop(guard);
    let third = single_instance::claim_named_mutex(&unique);
    assert!(matches!(
        third,
        single_instance::SingleInstanceStatus::Acquired(_)
    ));

    #[cfg(windows)]
    {
        let msg = single_instance::show_window_message();
        assert_ne!(msg, 0);
        assert_eq!(msg, single_instance::show_window_message());
    }
}

// =====================================================================
// STORE: config migrations, deep merge, default dropping, games, import, .lnk
// =====================================================================

#[test]
fn test_store_load_config_legacy_migrations() {
    let dir = test_tempdir();
    let cfg_path = dir.path().join("config.json");

    // Missing file returns exact defaults
    let def = store::load_config_from(&cfg_path);
    assert_eq!(def["theme"], "dark");
    assert_eq!(def["idle_seconds"], 300);
    assert_eq!(def["close_to_tray"], true);
    assert_eq!(def["record_time"], true);
    assert_eq!(def["presence"]["button_label"], "View on VNDB");
    assert_eq!(def["ratings"]["fetch_erogamescape"], true);

    // Legacy 1.x / 2.3.0 / 2.3.2 config with BOM
    let legacy = "\u{feff}".to_string()
        + &serde_json::to_string_pretty(&json!({
            "theme": "m3e_dark",
            "presence_opts": {
                "show_timer": false,
                "large_text": "Custom {title}"
            },
            "library_view": "grid",
            "upload": {"enabled": true},
            "square_cover_host": "imgur",
            "ui": "corrupted_non_dict",
            "window": 12345,
            "templates": {
                "Reading": {
                    "name": "Custom Name"
                    // missing details, state, details_enabled, state_enabled
                },
                "Paused": "corrupt_template_not_dict"
            },
            "screenshot": {
                "hotkey": "",
                "screen_hotkey": "Ctrl+Shift+S"
            }
        }))
        .unwrap();
    fs::write(&cfg_path, legacy).unwrap();

    let loaded = store::load_config_from(&cfg_path);
    assert_eq!(loaded["theme"], "m3e_dark");
    // presence_opts migrated into presence with defaults filled
    assert_eq!(loaded["presence"]["show_timer"], false);
    assert_eq!(loaded["presence"]["large_text"], "Custom {title}");
    assert_eq!(loaded["presence"]["button_enabled"], true);
    // library_view migrated into ui.library_view and removed from top level
    assert_eq!(loaded["ui"]["library_view"], "grid");
    assert!(loaded.get("library_view").is_none());
    // window reset to {}
    assert!(loaded["window"].is_object());
    // stale keys dropped
    assert!(loaded.get("upload").is_none());
    assert!(loaded.get("square_cover_host").is_none());
    // partial template filled from defaults; corrupt template replaced with default
    assert_eq!(loaded["templates"]["Reading"]["name"], "Custom Name");
    assert_eq!(loaded["templates"]["Reading"]["details"], "{developer} | {year}");
    assert_eq!(loaded["templates"]["Reading"]["state_enabled"], true);
    assert_eq!(loaded["templates"]["Paused"]["name"], "{title}");
    assert_eq!(loaded["templates"]["Idle"]["name"], "{title}");
    // screen_hotkey fell back into hotkey and was removed
    assert_eq!(loaded["screenshot"]["hotkey"], "Ctrl+Shift+S");
    assert!(loaded["screenshot"].get("screen_hotkey").is_none());
    assert_eq!(loaded["screenshot"]["trim_bars"], true);
    // vndb/ratings filled with defaults
    assert_eq!(loaded["vndb"]["enable_search"], true);
    assert_eq!(loaded["ratings"]["fetch_bangumi"], true);
}

#[test]
fn test_store_save_config_deep_merge_drop_defaults_and_bak() {
    let dir = test_tempdir();
    let cfg_path = dir.path().join("config.json");

    // Save custom values
    store::save_config_to(
        &cfg_path,
        &json!({
            "theme": "light",
            "idle_seconds": 120,
            "client_id": "123456",
            "close_to_tray": true, // equals default -> dropped
            "ui": {"library_view": "grid", "col_w": 200},
        }),
    )
    .unwrap();

    let raw_on_disk: Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(raw_on_disk["theme"], "light");
    assert_eq!(raw_on_disk["idle_seconds"], 120);
    assert!(raw_on_disk.get("close_to_tray").is_none()); // dropped default!
    assert!(!dir.path().join("config.json.tmp").exists());

    // Update one section leaves unrelated sections intact and creates .bak
    store::update_config_section_in(&cfg_path, "window", &json!({"w": 1280, "h": 800})).unwrap();
    assert!(dir.path().join("config.json.bak").exists());

    let after_sec: Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(after_sec["theme"], "light");
    assert_eq!(after_sec["window"]["w"], 1280);

    // Resetting theme back to default ("dark") must drop it from disk so reload gets "dark"
    store::save_config_to(&cfg_path, &json!({"theme": "dark"})).unwrap();
    let after_reset: Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(after_reset.get("theme").is_none());
    assert_eq!(after_reset["idle_seconds"], 120); // preserved by deep merge!
    assert_eq!(store::load_config_from(&cfg_path)["theme"], "dark");
}

#[test]
fn test_store_ui_cover_width_and_sort_defaults_and_clamping() {
    let dir = test_tempdir();
    let cfg_path = dir.path().join("config.json");

    // Missing config gets defaults for cover_width, sort_by, sort_dir
    let def = store::load_config_from(&cfg_path);
    assert_eq!(def["ui"]["cover_width"], 168);
    assert_eq!(def["ui"]["sort_by"], "default");
    assert_eq!(def["ui"]["sort_dir"], "asc");

    // Legacy config without cover_width / sort_by / sort_dir loads defaults cleanly
    fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "theme": "dark",
            "ui": {
                "library_view": "grid",
                "library_page_size": 100
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let legacy = store::load_config_from(&cfg_path);
    assert_eq!(legacy["ui"]["library_view"], "grid");
    assert_eq!(legacy["ui"]["library_page_size"], 100);
    assert_eq!(legacy["ui"]["cover_width"], 168);
    assert_eq!(legacy["ui"]["sort_by"], "default");
    assert_eq!(legacy["ui"]["sort_dir"], "asc");

    // Out-of-range cover_width values clamp safely to 110..=300
    fs::write(&cfg_path, r#"{"ui":{"cover_width":40,"sort_by":"title","sort_dir":"desc"}}"#)
        .unwrap();
    let low = store::load_config_from(&cfg_path);
    assert_eq!(low["ui"]["cover_width"], 110);
    assert_eq!(low["ui"]["sort_by"], "title");
    assert_eq!(low["ui"]["sort_dir"], "desc");

    fs::write(&cfg_path, r#"{"ui":{"cover_width":999,"sort_by":"vndb_rating","sort_dir":"asc"}}"#)
        .unwrap();
    let high = store::load_config_from(&cfg_path);
    assert_eq!(high["ui"]["cover_width"], 300);
    assert_eq!(high["ui"]["sort_by"], "vndb_rating");
    assert_eq!(high["ui"]["sort_dir"], "asc");

    // Invalid types/values fall back cleanly to defaults
    fs::write(
        &cfg_path,
        r#"{"ui":{"cover_width":"not-a-number","sort_by":"unknown_mode","sort_dir":"sideways"}}"#,
    )
    .unwrap();
    let bad = store::load_config_from(&cfg_path);
    assert_eq!(bad["ui"]["cover_width"], 168);
    assert_eq!(bad["ui"]["sort_by"], "default");
    assert_eq!(bad["ui"]["sort_dir"], "asc");

    // Saving clamps out-of-range cover_width on disk as well
    store::save_config_to(
        &cfg_path,
        &json!({"ui": {"cover_width": 500, "sort_by": "egs_rating", "sort_dir": "desc"}}),
    )
    .unwrap();
    let saved = store::load_config_from(&cfg_path);
    assert_eq!(saved["ui"]["cover_width"], 300);
    assert_eq!(saved["ui"]["sort_by"], "egs_rating");
    assert_eq!(saved["ui"]["sort_dir"], "desc");
}

#[test]
fn test_store_games_manual_inference_and_quarantine() {
    let dir = test_tempdir();
    let games_path = dir.path().join("games.json");

    // 1. Corrupt JSON triggers .corrupt-* quarantine and returns []
    fs::write(&games_path, "{broken json").unwrap();
    let loaded = store::load_games_from(&games_path);
    assert!(loaded.is_empty());
    let has_corrupt = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("games.json.corrupt-"));
    assert!(has_corrupt, "expected games.json.corrupt-* backup");

    // 2. Non-list JSON also quarantines
    fs::write(&games_path, r#"{"not":"a list"}"#).unwrap();
    assert!(store::load_games_from(&games_path).is_empty());

    // 3. Valid games infer manual flag, total_seconds, process_names
    let games_input = json!([
        {"title": "SyncedOnly", "vndb_synced": true, "exe": ""},
        {"title": "SyncedWithExe", "vndb_synced": true, "exe": "C:\\game.exe"},
        {"title": "SyncedWithTime", "vndb_synced": true, "exe": "", "total_seconds": 60},
        {"title": "ManualNoExe", "exe": ""},
        {"title": "ExplicitFalse", "exe": "C:\\x.exe", "manual": false}
    ]);
    store::save_games_to(&games_path, games_input.as_array().unwrap()).unwrap();
    let games = store::load_games_from(&games_path);
    assert_eq!(games.len(), 5);
    assert_eq!(games[0]["manual"], false);
    assert_eq!(games[0]["total_seconds"], 0);
    assert_eq!(games[0]["process_names"], json!([]));
    assert_eq!(games[1]["manual"], true);
    assert_eq!(games[2]["manual"], true);
    assert_eq!(games[3]["manual"], true);
    assert_eq!(games[4]["manual"], false);

    // 4. Saving [] over a non-empty games.json quarantines a backup copy first
    let dir2 = test_tempdir();
    let gp2 = dir2.path().join("games.json");
    store::save_games_to(&gp2, &[json!({"title": "Important VN"})]).unwrap();
    store::save_games_to(&gp2, &[]).unwrap();
    let quarantined = fs::read_dir(dir2.path())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("games.json.corrupt-"));
    assert!(quarantined.is_some());
    let backup_text = fs::read_to_string(quarantined.unwrap().path()).unwrap();
    assert!(backup_text.contains("Important VN"));
}

#[test]
fn test_store_import_legacy_and_data_summary() {
    let dir = test_tempdir();
    let legacy = dir.path().join("legacy");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&legacy).unwrap();
    fs::create_dir_all(&app_dir).unwrap();

    fs::write(legacy.join("games.json"), r#"[{"title":"VN1"}]"#).unwrap();
    fs::write(legacy.join("config.json"), r#"{"theme":"light"}"#).unwrap();
    let legacy_stats = stats::StatsStore::open(legacy.join("stats.db"));
    legacy_stats.add("v1", "VN1", "vn1.exe", 1_700_000_000, 1_700_000_600, 600.0, 5.0);
    // Keep the writer open so import must see committed WAL rows.
    assert!(legacy.join("stats.db-wal").exists());

    // Empty games.json in target can be replaced
    fs::write(app_dir.join("games.json"), "[]").unwrap();
    assert!(store::can_replace("games.json", &app_dir.join("games.json")));

    let imported = store::import_legacy_from(&legacy, &app_dir);
    assert_eq!(imported, vec!["games.json", "config.json", "stats.db"]);

    assert!(!app_dir.join("stats.db-wal").exists());
    assert!(!app_dir.join("stats.db-shm").exists());
    assert!(store::import_file_into(&legacy.join("stats.db-wal"), &app_dir).is_none());
    legacy_stats.close();
    let summary = store::data_summary_in(&app_dir);
    assert_eq!(summary.games, 1);
    assert_eq!(summary.sessions, 1);

    // Second import must NOT clobber non-empty target files
    assert!(!store::can_replace("games.json", &app_dir.join("games.json")));
    assert!(!store::can_replace("config.json", &app_dir.join("config.json")));
    assert!(!store::can_replace("stats.db", &app_dir.join("stats.db")));
    let imported2 = store::import_legacy_from(&legacy, &app_dir);
    assert!(imported2.is_empty());

    // Unknown file is rejected
    fs::write(legacy.join("random.txt"), "hi").unwrap();
    assert!(store::import_file_into(&legacy.join("random.txt"), &app_dir).is_none());
}

#[cfg(windows)]
#[test]
fn test_store_windows_startup_lnk_com_roundtrip() {
    let dir = test_tempdir();
    let lnk_path = dir.path().join("Hygger Presence.lnk");
    let fake_exe = dir.path().join("HyggerPresence.exe");
    fs::write(&fake_exe, b"MZ").unwrap();

    // Create shortcut via native COM IShellLinkW
    assert!(store::set_startup_at(
        &lnk_path,
        true,
        &fake_exe,
        "--tray",
        dir.path()
    ));
    assert!(lnk_path.exists());

    // Read target back via native COM
    let target = store::startup_target_of(&lnk_path).expect("target should resolve");
    assert_eq!(
        target.file_name().unwrap().to_string_lossy().to_lowercase(),
        "hyggerpresence.exe"
    );

    // ensure_startup_entry_with adopts existing valid target into config["startup_exe"]
    let mut cfg = store::default_config();
    let repaired = store::ensure_startup_entry_with(&mut cfg, &lnk_path, &fake_exe, true);
    assert!(!repaired);
    assert!(cfg["startup_exe"]
        .as_str()
        .unwrap_or("")
        .to_lowercase()
        .ends_with("hyggerpresence.exe"));

    // Verify runs_from_temp() detects paths inside %TEMP% and rejects temp-build repair
    if let Ok(temp_env) = std::env::var("TEMP") {
        let fake_temp_exe = Path::new(&temp_env).join("HyggerTempTest.exe");
        assert!(store::runs_from_temp(&fake_temp_exe));
    }
    assert!(!store::runs_from_temp(&fake_exe));

    // Delete original exe -> ensure_startup_entry_with repairs .lnk to point at new_exe
    fs::remove_file(&fake_exe).unwrap();
    let new_exe = dir.path().join("HyggerPresenceNew.exe");
    fs::write(&new_exe, b"MZ").unwrap();
    assert!(store::ensure_startup_entry_with(
        &mut cfg,
        &lnk_path,
        &new_exe,
        true
    ));
    let repaired_target = store::startup_target_of(&lnk_path).expect("repaired target");
    assert_eq!(
        repaired_target
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_lowercase(),
        "hyggerpresencenew.exe"
    );

    // Delete shortcut via set_startup_at(false)
    assert!(store::set_startup_at(
        &lnk_path,
        false,
        &PathBuf::new(),
        "",
        dir.path()
    ));
    assert!(!lnk_path.exists());
}

// =====================================================================
// STATS: every single SQL query and write method in stats.rs
// =====================================================================

fn ts_for_local_day(year: i32, month: u32, day: u32, hour: u32, min: u32) -> i64 {
    Local
        .with_ymd_and_hms(year, month, day, hour, min, 0)
        .single()
        .unwrap()
        .timestamp()
}

#[test]
fn test_stats_all_queries_and_mutations() {
    let dir = test_tempdir();
    let db_path = dir.path().join("stats.db");
    let st = stats::StatsStore::open(&db_path);
    assert!(st.is_open());
    assert_eq!(st.first_day(), None);
    assert_eq!(st.total("2025-01-01", "2026-12-31"), (0.0, 0));

    // Below min_seconds (5.0) is ignored
    let t0 = ts_for_local_day(2025, 11, 10, 10, 0);
    st.add("v1", "Clannad", "clannad.exe", t0, t0 + 4, 4.9, 5.0);
    assert_eq!(st.total("2025-01-01", "2026-12-31"), (0.0, 0));

    // Insert sessions across multiple days, months, games, and exes
    let t1 = ts_for_local_day(2025, 11, 10, 10, 0);
    let t2 = ts_for_local_day(2025, 11, 10, 14, 0);
    let t3 = ts_for_local_day(2025, 11, 12, 20, 0);
    let t4 = ts_for_local_day(2025, 12, 1, 21, 0);
    let t5 = ts_for_local_day(2025, 12, 2, 22, 0);

    st.add("v4", "Clannad", "clannad.exe", t1, t1 + 100, 100.0, 5.0);
    // Same VN, different exe (patched) -> by_game must merge these!
    st.add("v4", "Clannad", "clannad_hd.exe", t2, t2 + 200, 200.0, 5.0);
    st.add("v2002", "Steins;Gate", "sg.exe", t3, t3 + 500, 500.0, 5.0);
    // Game without vndb_id
    st.add("", "Local VN", "local.exe", t4, t4 + 300, 300.0, 5.0);
    // Game with empty title (falls back to exe_name)
    st.add("", "", "mystery.exe", t5, t5 + 50, 50.0, 5.0);

    // first_day
    assert_eq!(st.first_day(), Some("2025-11-10".to_string()));

    // total
    assert_eq!(st.total("2025-11-01", "2025-12-31"), (1150.0, 5));
    assert_eq!(st.total("2025-11-01", "2025-11-30"), (800.0, 3));

    // last_read (newest day wins per vn:<id>, title, exe_name)
    let lr = st.last_read();
    assert_eq!(lr.get("vn:v4").map(String::as_str), Some("2025-11-10"));
    assert_eq!(lr.get("Clannad").map(String::as_str), Some("2025-11-10"));
    assert_eq!(lr.get("clannad_hd.exe").map(String::as_str), Some("2025-11-10"));
    assert_eq!(lr.get("vn:v2002").map(String::as_str), Some("2025-11-12"));
    assert_eq!(lr.get("Local VN").map(String::as_str), Some("2025-12-01"));
    assert_eq!(lr.get("mystery.exe").map(String::as_str), Some("2025-12-02"));

    // seconds_by_game
    let sbg = st.seconds_by_game();
    assert_eq!(sbg.get("v4"), Some(&300.0));
    assert_eq!(sbg.get("v2002"), Some(&500.0));
    assert_eq!(sbg.get("Local VN"), Some(&300.0));

    // heal_totals
    let mut games = vec![
        json!({"vndb_id": "v4", "title": "Clannad", "total_seconds": 100.0}),
        json!({"vndb_id": "v2002", "title": "Steins;Gate", "total_seconds": 900.0}), // manual higher -> keep!
        json!({"title": "Local VN", "total_seconds": 299.8}), // within slack 0.5 -> keep!
        json!({"original": "Local VN", "title": "Alias", "total_seconds": 10.0}), // matches via original -> raise!
    ];
    st.heal_totals(&mut games, 0.5);
    assert_eq!(games[0]["total_seconds"].as_f64(), Some(300.0));
    assert_eq!(games[1]["total_seconds"].as_f64(), Some(900.0));
    assert_eq!(games[2]["total_seconds"].as_f64(), Some(299.8));
    assert_eq!(games[3]["total_seconds"].as_f64(), Some(300.0));

    // by_day
    let bd = st.by_day("2025-11-01", "2025-12-31");
    assert_eq!(bd.len(), 4);
    assert_eq!(bd[0].day, "2025-11-10");
    assert_eq!(bd[0].seconds, 300.0);
    assert_eq!(bd[1].day, "2025-11-12");
    assert_eq!(bd[1].seconds, 500.0);

    // by_day_game
    let bdg = st.by_day_game("2025-11-01", "2025-12-31");
    assert_eq!(bdg.len(), 4);
    assert_eq!(bdg[0].vn, "Clannad");
    assert_eq!(bdg[0].seconds, 300.0);
    assert_eq!(bdg[3].vn, "mystery.exe");

    // by_month
    let bm = st.by_month("2025-11-01", "2025-12-31");
    assert_eq!(bm.len(), 2);
    assert_eq!(bm[0].month, "2025-11");
    assert_eq!(bm[0].seconds, 800.0);
    assert_eq!(bm[1].month, "2025-12");
    assert_eq!(bm[1].seconds, 350.0);

    // sum_seconds
    assert_eq!(st.sum_seconds("Clannad", "v4"), Some(300.0));
    assert_eq!(st.sum_seconds("Local VN", ""), Some(300.0));
    assert_eq!(st.sum_seconds("Missing", "v999"), Some(0.0));

    // by_game (ordered descending by seconds, merging exes for same (title, vndb_id))
    let bg = st.by_game("2025-11-01", "2025-12-31", 10);
    assert_eq!(bg.len(), 4);
    assert_eq!(bg[0].title, "Steins;Gate");
    assert_eq!(bg[0].seconds, 500.0);
    assert_eq!(bg[0].count, 1);
    let clannad_row = bg.iter().find(|r| r.vndb_id == "v4").unwrap();
    assert_eq!(clannad_row.seconds, 300.0);
    assert_eq!(clannad_row.count, 2);

    // sessions + count_sessions + pagination + filter
    assert_eq!(st.count_sessions("2025-11-01", "2025-12-31", None, None), 5);
    let all_sess = st.sessions("2025-11-01", "2025-12-31", None, None, None, 0);
    assert_eq!(all_sess.len(), 5);
    assert_eq!(all_sess[0].title, "mystery.exe"); // newest first!

    let page1 = st.sessions("2025-11-01", "2025-12-31", Some(2), None, None, 0);
    let page2 = st.sessions("2025-11-01", "2025-12-31", Some(2), None, None, 2);
    assert_eq!(page1.len(), 2);
    assert_eq!(page2.len(), 2);
    assert_ne!(page1[0].id, page2[0].id);

    // Filter by vndb_id finds renamed game
    assert_eq!(
        st.count_sessions("2025-11-01", "2025-12-31", Some("Renamed"), Some("v4")),
        2
    );
    // Filter by fallback exe title
    assert_eq!(
        st.count_sessions("2025-11-01", "2025-12-31", Some("mystery.exe"), None),
        1
    );

    // delete_sessions
    let id_to_del = all_sess[0].id;
    assert_eq!(st.delete_sessions(&[id_to_del]), 1);
    assert_eq!(st.count_sessions("2025-11-01", "2025-12-31", None, None), 4);

    // delete_range_for (delete only v4 in Nov)
    assert_eq!(
        st.delete_range_for("2025-11-01", "2025-11-30", Some("Clannad"), Some("v4")),
        2
    );
    assert_eq!(st.count_sessions("2025-11-01", "2025-12-31", None, None), 2);

    // delete_range
    assert_eq!(st.delete_range("2025-11-01", "2025-12-31"), 2);
    assert_eq!(st.total("2025-11-01", "2025-12-31"), (0.0, 0));

    st.close();
    assert!(!st.is_open());
}

// =====================================================================
// I18N: bundled locales, BOM handling, live reload, English fallback
// =====================================================================

#[test]
fn test_i18n_bundled_locales_and_live_reload() {
    // 1. Test against real copied locales in src-tauri/resources/locales
    let loc = i18n::I18n::with_default_dir();
    assert_eq!(loc.language(), "en");
    assert_eq!(loc.tr("Settings"), "Settings");
    assert_eq!(loc.tr("Unknown Key That Does Not Exist"), "Unknown Key That Does Not Exist");

    assert_eq!(loc.set_language("zh_TW"), "zh_TW");
    assert_eq!(loc.tr("Settings"), "設定");
    assert_eq!(loc.tr("Missing Key"), "Missing Key");

    assert_eq!(loc.set_language("zh_CN"), "zh_CN");
    assert_eq!(loc.tr("Settings"), "设置");

    // Unknown language falls back to "en"
    assert_eq!(loc.set_language("fr_FR"), "en");
    assert_eq!(loc.language(), "en");

    // 2. Test UTF-8 BOM + live reload from disk + broken JSON resilience
    let dir = test_tempdir();
    fs::write(
        dir.path().join("zh_TW.json"),
        "\u{feff}{\"Hello\": \"你好\"}",
    )
    .unwrap();
    fs::write(dir.path().join("zh_CN.json"), "{broken json").unwrap();

    let custom = i18n::I18n::new(dir.path().to_path_buf());
    custom.set_language("zh_TW");
    assert_eq!(custom.tr("Hello"), "你好");

    // Edit file on disk -> cached until reload_locales()
    fs::write(dir.path().join("zh_TW.json"), "{\"Hello\": \"哈囉\"}").unwrap();
    assert_eq!(custom.tr("Hello"), "你好");
    assert_eq!(custom.reload_locales(), 0);
    assert_eq!(custom.tr("Hello"), "哈囉");

    // Malformed locale file degrades cleanly to English fallback
    custom.set_language("zh_CN");
    assert_eq!(custom.tr("Hello"), "Hello");
}

// =====================================================================
// PHASE 2: Config defaults/clamping & pure visual-only session merging
// =====================================================================

#[test]
fn test_store_phase2_finished_and_merge_config_defaults_and_clamping() {
    let dir = test_tempdir();
    let cfg_path = dir.path().join("config.json");

    // 1. Legacy config missing new keys loads safely with defaults OFF / 3 min.
    fs::write(&cfg_path, r#"{"theme":"dark"}"#).unwrap();
    let loaded = store::load_config_from(&cfg_path);
    assert_eq!(loaded["stop_counting_finished_games"], json!(false));
    assert_eq!(loaded["merge_sessions_enabled"], json!(false));
    assert_eq!(loaded["merge_sessions_gap_minutes"], json!(3));

    // 2. Out-of-bounds gap values clamp safely on load & save (1..=60).
    fs::write(
        &cfg_path,
        r#"{"stop_counting_finished_games":true,"merge_sessions_enabled":true,"merge_sessions_gap_minutes":999}"#,
    )
    .unwrap();
    let clamped_high = store::load_config_from(&cfg_path);
    assert_eq!(clamped_high["stop_counting_finished_games"], json!(true));
    assert_eq!(clamped_high["merge_sessions_enabled"], json!(true));
    assert_eq!(clamped_high["merge_sessions_gap_minutes"], json!(60));

    store::save_config_to(
        &cfg_path,
        &json!({
            "stop_counting_finished_games": true,
            "merge_sessions_enabled": true,
            "merge_sessions_gap_minutes": 0,
        }),
    )
    .unwrap();
    let clamped_low = store::load_config_from(&cfg_path);
    assert_eq!(clamped_low["merge_sessions_gap_minutes"], json!(1));

    // 3. Invalid string value falls back to default 3, and saving defaults drops redundant keys cleanly.
    assert_eq!(store::clamp_merge_sessions_gap(Some(&json!("not-a-num"))), 3);
    assert_eq!(store::clamp_merge_sessions_gap(Some(&json!("15"))), 15);
    store::save_config_to(
        &cfg_path,
        &json!({
            "stop_counting_finished_games": false,
            "merge_sessions_enabled": false,
            "merge_sessions_gap_minutes": 3,
        }),
    )
    .unwrap();
    let raw_on_disk: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(raw_on_disk.get("stop_counting_finished_games").is_none());
    assert!(raw_on_disk.get("merge_sessions_enabled").is_none());
    assert!(raw_on_disk.get("merge_sessions_gap_minutes").is_none());
}

#[test]
fn test_stats_visual_session_merging_chaining_pagination_and_atomic_delete() {
    let dir = test_tempdir();
    let store = stats::StatsStore::open(dir.path().join("stats.db"));

    // Exact user example for Game A on 2026-06-10:
    // 10s, 27s (gap 90s < 3m), 2m 10s = 130s (gap 120s < 3m) -> single merged chain of 167s (2m 47s)!
    // Then a 4th session with exact 3m (180s >= 3m) gap -> MUST split into separate visual session!
    // Then a 5th session overlapping (gap -5s <= 0) -> MUST merge with the 4th!
    let t0 = ts_for_local_day(2026, 6, 10, 14, 0);
    assert!(store.add("v100", "Novel A", "a.exe", t0, t0 + 10, 10.0, 0.0));
    assert!(store.add("v100", "Novel A", "a.exe", t0 + 100, t0 + 127, 27.0, 0.0)); // gap = 90s < 180s
    assert!(store.add("v100", "Novel A", "a.exe", t0 + 247, t0 + 377, 130.0, 0.0)); // gap = 120s < 180s
    assert!(store.add("v100", "Novel A", "a.exe", t0 + 557, t0 + 617, 60.0, 0.0)); // gap = 180s >= 180s -> SPLIT!
    assert!(store.add("v100", "Novel A", "a.exe", t0 + 612, t0 + 642, 30.0, 0.0)); // gap = -5s -> 0s < 180s -> MERGE!

    // Different game (Novel B) interleaved inside the EXACT same timestamps -> MUST NEVER merge with Novel A!
    assert!(store.add("v200", "Novel B", "b.exe", t0 + 50, t0 + 110, 60.0, 0.0));

    // Snapshot raw DB before any visual merge calls
    let raw_before = store.sessions("2026-06-01", "2026-06-30", None, None, None, 0);
    let total_before = store.total("2026-06-01", "2026-06-30");
    assert_eq!(raw_before.len(), 6);
    assert_eq!(total_before, (317.0, 6));

    // Visual merge with gap = 3 minutes across full range:
    // Expect 3 merged blocks (sorted descending by Started):
    //   [0] Novel A block 2 (t0 + 557): 60 + 30 = 90s (2 raw rows)
    //   [1] Novel B (t0 + 50): 60s (1 raw row)
    //   [2] Novel A block 1 (t0): 10 + 27 + 130 = 167s = 2m 47s (3 raw rows, AFK gaps excluded!)
    let merged_all = store.merged_sessions("2026-06-01", "2026-06-30", None, None, None, 3, None, 0);
    assert_eq!(merged_all.raw_count, 6);
    assert_eq!(merged_all.merged_count, 3);
    assert_eq!(merged_all.rows.len(), 3);

    assert_eq!(merged_all.rows[0].title, "Novel A");
    assert_eq!(merged_all.rows[0].start_ts, t0 + 557);
    assert!((merged_all.rows[0].seconds - 90.0).abs() < 1e-6);
    assert_eq!(merged_all.rows[0].raw_ids.len(), 2);

    assert_eq!(merged_all.rows[1].title, "Novel B");
    assert_eq!(merged_all.rows[1].start_ts, t0 + 50);
    assert!((merged_all.rows[1].seconds - 60.0).abs() < 1e-6);
    assert_eq!(merged_all.rows[1].raw_ids.len(), 1);

    let chain_row = &merged_all.rows[2];
    assert_eq!(chain_row.title, "Novel A");
    assert_eq!(chain_row.start_ts, t0); // earliest constituent start time
    assert!((chain_row.seconds - 167.0).abs() < 1e-6); // 10 + 27 + 130 = 167s = 2m 47s
    assert_eq!(chain_row.raw_ids.len(), 3);
    assert_eq!(chain_row.parts.len(), 3);
    assert_eq!(core::format_time(chain_row.seconds, None), "2m 47s");

    // Verify raw DB rows & totals are 100% untouched after visual merge
    assert_eq!(store.sessions("2026-06-01", "2026-06-30", None, None, None, 0), raw_before);
    assert_eq!(store.total("2026-06-01", "2026-06-30"), total_before);
    assert_eq!(store.count_merged_sessions("2026-06-01", "2026-06-30", None, None, 3), 3);

    // Verify post-merge pagination NEVER splits a merged block across page boundaries
    let page0 = store.merged_sessions("2026-06-01", "2026-06-30", None, None, None, 3, Some(1), 0);
    let page1 = store.merged_sessions("2026-06-01", "2026-06-30", None, None, None, 3, Some(1), 1);
    let page2 = store.merged_sessions("2026-06-01", "2026-06-30", None, None, None, 3, Some(1), 2);
    assert_eq!(page0.merged_count, 3);
    assert_eq!(page0.raw_count, 6);
    assert_eq!(page0.rows[0].raw_ids.len(), 2);
    assert_eq!(page1.rows[0].title, "Novel B");
    assert_eq!(page2.rows[0].raw_ids.len(), 3);
    assert!((page2.rows[0].seconds - 167.0).abs() < 1e-6);

    // Search filter + merge works cleanly
    let only_a = store.merged_sessions("2026-06-01", "2026-06-30", None, None, Some("novel a"), 3, None, 0);
    assert_eq!(only_a.merged_count, 2);
    assert_eq!(only_a.raw_count, 5);

    // Deleting the merged 3-session chain deletes ALL 3 underlying raw DB records atomically!
    let deleted = store.delete_sessions(&chain_row.raw_ids);
    assert_eq!(deleted, 3);
    assert_eq!(store.total("2026-06-01", "2026-06-30"), (150.0, 3)); // 90s (Novel A) + 60s (Novel B)
    let after_del = store.merged_sessions("2026-06-01", "2026-06-30", None, None, None, 3, None, 0);
    assert_eq!(after_del.merged_count, 2);
    assert_eq!(after_del.raw_count, 3);
}
