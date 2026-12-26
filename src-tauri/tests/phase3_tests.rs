use chrono::{Local, TimeZone};
use hygger_presence_lib::core;
use hygger_presence_lib::detector::SystemEnv;
use hygger_presence_lib::discord_rpc::{ActivityPayload, RpcConnection, RpcConnector};
use hygger_presence_lib::emulators::EmulatorMatchInfo;
use hygger_presence_lib::engine::Engine;
use hygger_presence_lib::winapi::ProcEntry;
use hygger_presence_lib::hotkey::{self, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use hygger_presence_lib::ratings::{
    bgm_search_queries, fmt_bgm_subject, format_egs_row, format_ratings_summary, merge_vndb,
    norm_title, parse_bangumi_id, parse_egs_id, parse_egs_table, pick_egs_candidate,
    score_bgm_candidate,
};
use hygger_presence_lib::screenshot::{
    cached_thumb_in, default_base_dir, sanitise, thumb_cache_key, trim_bars, CaptureOptions,
    RgbaFrame, ScreenRect, ScreenshotStore, ScreenshotWatcher, FOLDER_FALLBACK,
};
use hygger_presence_lib::store;
use hygger_presence_lib::texthook::installer::sha256_hex;
use hygger_presence_lib::updater::{
    build_update_command, is_newer, parse_sha256_digest, pick_exe, safe_update_temp_path,
    updater_script_bytes, updater_script_source, validate_asset_name, validate_downloaded_exe,
    validate_github_release_url, validate_updater_path, verify_optional_digest, version_tuple,
    PendingUpdateStore, VerifiedDownload, VerifiedReleaseAsset, SAFE_UPDATE_TEMP_FILENAME,
};
use hygger_presence_lib::vndb::{
    cover_bytes_from_disk_in, cover_bytes_to_disk_in, extract_vn_info, fmt_rating, fmt_user_vote,
    is_assignable_label, parse_cover_urls, parse_vndb_id, parse_vndb_ranks_html,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::{tempdir_in, TempDir};

fn test_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    tempdir_in(&base).unwrap()
}

struct SimpleTestEnv {
    pid: u32,
    exe_name: String,
    exe_path: PathBuf,
}

impl SystemEnv for SimpleTestEnv {
    fn snapshot_processes(&self) -> Arc<Vec<ProcEntry>> {
        Arc::new(vec![ProcEntry {
            pid: self.pid,
            ppid: 1,
            name_lower: self.exe_name.clone(),
        }])
    }
    fn process_exe(&self, pid: u32) -> Option<PathBuf> {
        if pid == self.pid {
            Some(self.exe_path.clone())
        } else {
            None
        }
    }
    fn cached_proc_name(&self, pid: u32) -> String {
        if pid == self.pid {
            self.exe_name.clone()
        } else {
            String::new()
        }
    }
    fn get_foreground_pid(&self) -> Option<u32> {
        Some(self.pid)
    }
    fn foreground_window_title(&self) -> String {
        "Test VN".to_string()
    }
    fn visible_window_titles_for_pid(&self, _pid: u32) -> Vec<String> {
        Vec::new()
    }
    fn get_ancestor_pids(&self, _pid: u32) -> Vec<u32> {
        Vec::new()
    }
    fn folder_exe_names(&self, _folder: &Path) -> Arc<HashSet<String>> {
        Arc::new(HashSet::new())
    }
    fn inspect_ryujinx(&self, _pid: u32, _exe_hint: &str) -> Option<EmulatorMatchInfo> {
        None
    }
    fn inspect_eden(&self, _pid: u32, _exe_hint: &str) -> Option<EmulatorMatchInfo> {
        None
    }
    fn effective_idle_seconds(&self) -> f64 {
        0.0
    }
    fn pid_exists(&self, pid: u32) -> bool {
        pid == self.pid
    }
    fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
        let t = raw.trim();
        if t.is_empty() {
            None
        } else {
            Some(PathBuf::from(t))
        }
    }
}

struct NoopRpcConn;
impl RpcConnection for NoopRpcConn {
    fn is_alive(&self) -> bool {
        true
    }
    fn update(&mut self, _payload: &ActivityPayload) -> Result<(), String> {
        Ok(())
    }
    fn clear(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn close(self: Box<Self>) {}
}

struct NoopRpcConnector;
impl RpcConnector for NoopRpcConnector {
    fn connect(&self, _client_id: &str) -> Result<Box<dyn RpcConnection>, String> {
        Ok(Box::new(NoopRpcConn))
    }
}

#[test]
fn test_vndb_parsing_extract_ranks_covers_and_labels() {
    // parse_vndb_id
    assert_eq!(parse_vndb_id("v17").as_deref(), Some("v17"));
    assert_eq!(parse_vndb_id("  V2002 ").as_deref(), Some("v2002"));
    assert_eq!(
        parse_vndb_id("https://vndb.org/v7771/cv").as_deref(),
        Some("v7771")
    );
    assert_eq!(parse_vndb_id("not-a-vn"), None);
    assert_eq!(parse_vndb_id(""), None);

    // parse_cover_urls (deduplicates, preserves order)
    let html = r#"
        <img src="https://t.vndb.org/cv/12/3456.jpg" />
        <img src="https://t.vndb.org/cv/99/8888.jpg" />
        <img src="https://t.vndb.org/cv/12/3456.jpg" />
        <img src="https://example.com/other.jpg" />
    "#;
    assert_eq!(
        parse_cover_urls(html),
        vec![
            "https://t.vndb.org/cv/12/3456.jpg".to_string(),
            "https://t.vndb.org/cv/99/8888.jpg".to_string(),
        ]
    );

    // fmt_rating
    assert_eq!(fmt_rating(Some(&json!(85.4))), "8.54");
    assert_eq!(fmt_rating(Some(&json!(8.75))), "8.75");
    assert_eq!(fmt_rating(Some(&json!("91.2"))), "9.12");
    assert_eq!(fmt_rating(Some(&json!("N/A"))), "N/A");
    assert_eq!(fmt_rating(None), "N/A");

    // extract_vn_info
    let vn = json!({
        "id": "v2002",
        "title": "Steins;Gate",
        "alttitle": "シュタインズ・ゲート",
        "titles": [
            {"lang": "en", "title": "Steins;Gate"},
            {"lang": "ja", "title": "STEINS;GATE"}
        ],
        "image": {"url": "https://t.vndb.org/cv/01/2002.jpg"},
        "released": "2009-10-15",
        "developers": [{"name": "5pb."}, {"name": "Nitroplus"}],
        "average": 89.2,
        "rating": 88.7,
        "votecount": 18234,
        "length_minutes": 1800,
        "length_votes": 500
    });
    let info = extract_vn_info(&vn, None);
    assert_eq!(info["id"], "v2002");
    assert_eq!(info["title"], "STEINS;GATE");
    assert_eq!(info["original"], "STEINS;GATE");
    assert_eq!(info["romanized"], "Steins;Gate");
    assert_eq!(info["developer"], "5pb. & Nitroplus");
    assert_eq!(info["year"], "2009");
    assert_eq!(info["rating_average"], "8.92");
    assert_eq!(info["rating_weighted"], "8.87");
    assert_eq!(info["vndb_votes"], "18234");
    assert_eq!(info["length_minutes"], 1800);
    assert_eq!(info["length_votes"], 500);

    // parse_vndb_ranks_html
    let rank_html = r#"
        <table class="votegraph">
          <tbody><tr><td>bars</td></tr></tbody>
          <tfoot>
            <tr><td>18234 votes (rank 3)</td></tr>
            <tr><td>8.92 average (rank 5)</td></tr>
          </tfoot>
        </table>
    "#;
    let ranks = parse_vndb_ranks_html(rank_html);
    assert_eq!(ranks["vndb_popularity"], "#3");
    assert_eq!(ranks["vndb_votes"], "18234");
    assert_eq!(ranks["vndb_rank"], "#5");

    let empty_ranks = parse_vndb_ranks_html("<html>no votegraph</html>");
    assert_eq!(empty_ranks["vndb_rank"], "N/A");
    assert_eq!(empty_ranks["vndb_popularity"], "N/A");

    // is_assignable_label & fmt_user_vote
    assert!(is_assignable_label(&json!({"id": 1, "label": "Playing"})));
    assert!(!is_assignable_label(&json!({"id": 7, "label": "Voted"})));
    assert!(!is_assignable_label(&json!({"id": 0, "label": "No label"})));
    assert!(!is_assignable_label(
        &json!({"id": 9, "label": "Blacklisted"})
    ));
    assert_eq!(fmt_user_vote(Some(&json!(85))), "8.5");
    assert_eq!(fmt_user_vote(None), "");

    // Cover disk cache LRU pruning by mtime
    let dir = test_tempdir();
    for i in 0..5 {
        let url = format!("https://t.vndb.org/cv/00/{i}.jpg");
        cover_bytes_to_disk_in(dir.path(), &url, format!("img-{i}").as_bytes(), 3).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let remaining: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("img"))
        .collect();
    assert_eq!(remaining.len(), 3);
    assert!(cover_bytes_from_disk_in(dir.path(), "https://t.vndb.org/cv/00/0.jpg").is_none());
    assert_eq!(
        cover_bytes_from_disk_in(dir.path(), "https://t.vndb.org/cv/00/4.jpg"),
        Some(b"img-4".to_vec())
    );
}

#[test]
fn test_ratings_parsing_scoring_merge_and_summary() {
    // ID parsers
    assert_eq!(parse_bangumi_id("12345"), "12345");
    assert_eq!(parse_bangumi_id("https://bgm.tv/subject/3154"), "3154");
    assert_eq!(parse_bangumi_id("https://bangumi.tv/subject/9876"), "9876");
    assert_eq!(parse_bangumi_id("v12345"), "");

    assert_eq!(parse_egs_id("4200"), "4200");
    assert_eq!(
        parse_egs_id("https://erogamescape.dyndns.org/~ap2/ero/toukei_kaiseki/game.php?game=15832"),
        "15832"
    );
    assert_eq!(parse_egs_id("subject/123"), "");

    // NFKC normalization & punctuation-trimmed queries
    assert_eq!(norm_title("Ｆａｔｅ／ｓｔａｙ　ｎｉｇｈｔ！"), "fate/staynight");
    assert_eq!(norm_title("「White Album 2」 -Closing Chapter-"), "whitealbum2closingchapter");

    let qs = bgm_search_queries(&[
        "Clannad - After Story!".to_string(),
        "クラナド？完全版".to_string(),
    ]);
    assert!(qs.contains(&"Clannad - After Story!".to_string()));
    assert!(qs.contains(&"Clannad".to_string()));
    assert!(qs.contains(&"クラナド".to_string()));

    // Bangumi subject formatting (v0 vs legacy top-level rank)
    let v0_sub = json!({
        "id": 3154,
        "rating": {"score": 8.83, "rank": 12, "total": 9500}
    });
    let fmt_v0 = fmt_bgm_subject(&v0_sub);
    assert_eq!(fmt_v0["bangumi_id"], "3154");
    assert_eq!(fmt_v0["bangumi_rating"], "8.8");
    assert_eq!(fmt_v0["bangumi_rank"], "#12");
    assert_eq!(fmt_v0["bangumi_votes"], "9500");

    let legacy_sub = json!({
        "id": 3154,
        "rank": 15,
        "rating": {"score": 8.7, "total": 4000}
    });
    let fmt_leg = fmt_bgm_subject(&legacy_sub);
    assert_eq!(fmt_leg["bangumi_rank"], "#15");

    // Candidate scoring
    let exact_item = json!({
        "name": "White Album 2",
        "name_cn": "白色相簿2",
        "date": "2010-03-26",
        "rating": {"total": 2000}
    });
    let partial_item = json!({
        "name": "White Album 2 Mini After Story",
        "date": "2014-12-25",
        "rating": {"total": 500}
    });
    let unrelated_item = json!({
        "name": "Completely Different Game",
        "date": "2010-03-26",
        "rating": {"total": 9999}
    });
    let queries = vec!["White Album 2".to_string()];
    assert_eq!(score_bgm_candidate(&exact_item, &queries, "2010"), 145);
    assert_eq!(score_bgm_candidate(&partial_item, &queries, "2010"), 45);
    assert_eq!(score_bgm_candidate(&unrelated_item, &queries, "2010"), 0);

    // ErogameScape HTML table parsing + candidate picker
    let egs_html = r#"
        <table>
          <tr><th>id</th><th>gamename</th><th>sellday</th><th>median</th><th>average2</th><th>count2</th><th>rank</th></tr>
          <tr><td>100</td><td><b>White Album 2 &amp; Extra</b></td><td>2011-12-22</td><td>85</td><td>84</td><td>300</td><td>50</td></tr>
          <tr><td>200</td><td>WHITE ALBUM2 -closing chapter-</td><td>2011-12-22</td><td>92</td><td>91</td><td>2500</td><td>3</td></tr>
        </table>
    "#;
    let table = parse_egs_table(egs_html);
    assert_eq!(table.len(), 3);
    assert_eq!(table[1][1], "White Album 2 & Extra");
    let data_rows: Vec<Vec<String>> = table[1..].to_vec();
    let chosen = pick_egs_candidate(
        &data_rows,
        &["WHITE ALBUM2 -closing chapter-".to_string()],
        "2011",
    );
    let formatted = format_egs_row(chosen);
    assert_eq!(formatted["egs_id"], "200");
    assert_eq!(formatted["egs_median"], "92");
    assert_eq!(formatted["egs_average"], "91");
    assert_eq!(formatted["egs_votes"], "2500");
    assert_eq!(formatted["egs_rank"], "#3");

    // merge_vndb preserves existing cover & non-N/A values
    let mut game = json!({
        "title": "Old Title",
        "image": "https://custom.cover/keep.jpg",
        "rating_weighted": "8.90",
        "vndb_rank": "#10"
    });
    let patch = json!({
        "title": "New Title",
        "image": "https://other.cover/ignore.jpg",
        "rating_weighted": "N/A",
        "vndb_rank": "N/A",
        "bangumi_rating": "8.8",
        "bangumi_rank": "#12",
        "egs_median": "92",
        "egs_rank": "#3",
        "vndb_labels": ["Playing"]
    });
    assert!(merge_vndb(&mut game, &patch));
    assert_eq!(game["title"], "New Title");
    assert_eq!(game["image"], "https://custom.cover/keep.jpg");
    assert_eq!(game["rating_weighted"], "8.90");
    assert_eq!(game["vndb_rank"], "#10");
    assert_eq!(game["bangumi_rating"], "8.8");
    assert_eq!(game["egs_median"], "92");
    assert_eq!(game["vndb_labels"], json!(["Playing"]));
    assert!(!merge_vndb(&mut game, &patch));

    // format_ratings_summary verbatim format
    assert_eq!(
        format_ratings_summary(&game),
        "VNDB 8.90 (#10)  \u{00B7}  Bangumi 8.8 (#12)  \u{00B7}  EGS 92 (#3)"
    );
    let no_egs = json!({
        "rating_average": "8.10",
        "bangumi_rating": "8.2"
    });
    assert_eq!(
        format_ratings_summary(&no_egs),
        "VNDB 8.10  \u{00B7}  Bangumi 8.2  \u{00B7}  EGS N/A"
    );
    assert_eq!(format_ratings_summary(&json!({})), "");
}

#[test]
fn test_screenshot_trim_bars_sanitise_store_and_thumb_cache() {
    // sanitise
    assert_eq!(sanitise("  Fate/stay: night*? ", FOLDER_FALLBACK), "Fate_stay_ night__");
    assert_eq!(sanitise("...   ...", FOLDER_FALLBACK), FOLDER_FALLBACK);
    assert_eq!(sanitise("A   B\t\tC", FOLDER_FALLBACK), "A B C");
    let long_name = "x".repeat(120);
    assert_eq!(sanitise(&long_name, FOLDER_FALLBACK).len(), 80);

    // ScreenRect Qt-compatible geometry
    let r = ScreenRect::new(10, 20, 100, 50);
    assert_eq!(r.right(), 109);
    assert_eq!(r.bottom(), 69);
    assert!(r.contains(10, 20));
    assert!(r.contains(109, 69));
    assert!(!r.contains(110, 20));

    // trim_bars: pillarboxed 120x80 with 20px black bars on left and right
    let w = 120u32;
    let h = 80u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            if x >= 20 && x < 100 {
                rgba[idx] = 200;
                rgba[idx + 1] = 150;
                rgba[idx + 2] = 100;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 5;
                rgba[idx + 1] = 5;
                rgba[idx + 2] = 5;
                rgba[idx + 3] = 255;
            }
        }
    }
    let frame = RgbaFrame::new(w, h, rgba).unwrap();
    let trimmed = trim_bars(&frame, 12, 4).expect("should trim pillarbox bars");
    assert_eq!(trimmed.width, 80);
    assert_eq!(trimmed.height, 80);
    assert_eq!(trimmed.pixel_rgb(0, 0), (200, 150, 100));

    // trim_bars: letterboxed 100x100 with 2px bright window border inset + 14px dark top/bottom bars
    let mut lb_rgba = vec![255u8; 100 * 100 * 4];
    for y in 0..100usize {
        for x in 0..100usize {
            let idx = (y * 100 + x) * 4;
            let in_top_bar = (2..16).contains(&y);
            let in_bot_bar = (84..98).contains(&y);
            if in_top_bar || in_bot_bar {
                lb_rgba[idx] = 10;
                lb_rgba[idx + 1] = 10;
                lb_rgba[idx + 2] = 10;
            }
        }
    }
    let lb_frame = RgbaFrame::new(100, 100, lb_rgba).unwrap();
    let lb_trimmed = trim_bars(&lb_frame, 12, 4).expect("should trim letterbox bars with inset");
    assert_eq!(lb_trimmed.width, 100);
    assert_eq!(lb_trimmed.height, 100 - 14 - 14);

    // trim_bars: clean bright image returns None
    let bright = RgbaFrame::new(80, 60, vec![220u8; 80 * 60 * 4]).unwrap();
    assert!(trim_bars(&bright, 12, 4).is_none());

    // trim_bars: too small (< 48px) returns None
    let tiny = RgbaFrame::new(32, 32, vec![0u8; 32 * 32 * 4]).unwrap();
    assert!(trim_bars(&tiny, 12, 4).is_none());

    // ScreenshotStore + fast PNG + same-second suffix + games_with_shots + shots_for + delete
    let dir = test_tempdir();
    let store = ScreenshotStore::new(Some(dir.path().to_path_buf()));
    let fixed_dt = Local.with_ymd_and_hms(2026, 10, 19, 14, 7, 33).unwrap();
    let p1 = store.save(&trimmed, "Steins:Gate", Some(fixed_dt)).unwrap();
    assert!(p1.to_string_lossy().ends_with("2026-10-19-14-07-33.png"));
    std::thread::sleep(Duration::from_millis(20));
    let p2 = store.save(&trimmed, "Steins:Gate", Some(fixed_dt)).unwrap();
    assert!(p2.to_string_lossy().ends_with("2026-10-19-14-07-33_2.png"));
    let p3 = store.next_path("Steins:Gate", Some(fixed_dt)).unwrap();
    assert!(p3.to_string_lossy().ends_with("2026-10-19-14-07-33_3.png"));

    let folders = store.games_with_shots();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].folder, "Steins_Gate");
    assert_eq!(folders[0].count, 2);

    let shots = store.shots_for("Steins_Gate");
    assert_eq!(shots.len(), 2);
    assert_eq!(shots[0], p2); // newest first
    assert_eq!(shots[1], p1);

    // Thumbnail cache key & generation
    let thumb_dir = test_tempdir();
    let t1 = cached_thumb_in(thumb_dir.path(), &p1, 40, 40).unwrap();
    assert!(t1.exists());
    let t2 = cached_thumb_in(thumb_dir.path(), &p1, 40, 40).unwrap();
    assert_eq!(t1, t2);
    assert_eq!(
        thumb_cache_key(Path::new("C:\\shots\\a.png"), 123456, 789, 200, 120),
        format!("{:x}", md5::compute(b"C:\\shots\\a.png|123456|789|200x120"))
    );

    assert!(ScreenshotStore::delete(&p1));
    assert!(!p1.exists());
}

#[test]
fn test_hotkey_parse_and_describe() {
    assert_eq!(hotkey::parse("F12"), Some((0, 0x7B)));
    assert_eq!(hotkey::describe(0, 0x7B), "F12");

    assert_eq!(
        hotkey::parse("Ctrl+Alt+Shift+Win+PrintScreen"),
        Some((MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN, 0x2C))
    );
    assert_eq!(
        hotkey::describe(MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN, 0x2C),
        "Ctrl+Alt+Shift+Win+PrintScreen"
    );

    assert_eq!(
        hotkey::parse("control + meta + f1"),
        Some((MOD_CONTROL | MOD_WIN, 0x70))
    );
    assert_eq!(hotkey::describe(MOD_CONTROL | MOD_WIN, 0x70), "Ctrl+Win+F1");

    assert_eq!(hotkey::parse("Shift+A"), Some((MOD_SHIFT, 0x41)));
    assert_eq!(hotkey::parse("Alt+9"), Some((MOD_ALT, 0x39)));
    assert_eq!(hotkey::parse("Insert"), Some((0, 0x2D)));
    assert_eq!(hotkey::parse("Delete"), Some((0, 0x2E)));
    assert_eq!(hotkey::parse("Home"), Some((0, 0x24)));
    assert_eq!(hotkey::parse("End"), Some((0, 0x23)));
    assert_eq!(hotkey::parse("PageUp"), Some((0, 0x21)));
    assert_eq!(hotkey::parse("PageDown"), Some((0, 0x22)));

    assert_eq!(hotkey::parse(""), None);
    assert_eq!(hotkey::parse("Ctrl+"), None);
    assert_eq!(hotkey::parse("F13"), None);
    assert_eq!(hotkey::parse("Space"), None);
}

#[test]
fn test_updater_version_pick_exe_validation_and_script() {
    assert_eq!(version_tuple("v2.4.6"), vec![2, 4, 6]);
    assert_eq!(version_tuple("2.4.4-rc1"), vec![2, 4, 4, 1]);
    assert_eq!(version_tuple(""), vec![0]);

    assert!(is_newer("v2.4.6", "2.4.5"));
    assert!(is_newer("2.5", "2.4.9"));
    assert!(!is_newer("2.4.4", "2.4.4"));
    assert!(!is_newer("2.4.3", "2.4.4"));

    // 1. HTTPS & GitHub host allowlist
    for valid_url in [
        "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe",
        "https://api.github.com/repos/hyther1111/HyggerPresence/releases/latest",
        "https://objects.githubusercontent.com/github-production-release-asset/12345/HyggerPresence.exe",
        "https://release-assets.githubusercontent.com/github-production-release-asset/12345/HyggerPresence.exe",
    ] {
        assert!(
            validate_github_release_url(valid_url).is_ok(),
            "expected allowed URL: {valid_url}"
        );
    }
    for bad_url in [
        "http://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe",
        "https://evil.com/HyggerPresence.exe",
        "https://github.com.evil.com/HyggerPresence.exe",
        "https://evil-github.com/HyggerPresence.exe",
        "https://sub.objects.githubusercontent.com/HyggerPresence.exe",
        "https://user:pass@github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe",
        "https://github.com:8443/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe",
        "file:///C:/Temp/HyggerPresence.exe",
        "",
    ] {
        assert!(
            validate_github_release_url(bad_url).is_err(),
            "expected rejected URL: {bad_url}"
        );
    }

    // 2. pick_exe prefers HyggerPresence.exe, rejects installer/setup .exes & unsafe names/URLs
    let release = json!({
        "version": "2.4.6",
        "tag": "v2.4.6",
        "assets": [
            {
                "name": "Hygger-Presence_2.4.6_x64-setup.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/Hygger-Presence_2.4.6_x64-setup.exe"
            },
            {
                "name": "hygger-presence.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/hygger-presence.exe"
            },
            {
                "name": "HyggerPresence.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe"
            }
        ]
    });
    let picked = pick_exe(&release).unwrap();
    assert_eq!(picked["name"], "HyggerPresence.exe");

    let only_installers = json!({
        "assets": [
            {
                "name": "Hygger-Presence_2.4.6_x64-setup.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/Hygger-Presence_2.4.6_x64-setup.exe"
            },
            {
                "name": "HyggerPresence-installer.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence-installer.exe"
            },
            {
                "name": "setup.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/setup.exe"
            }
        ]
    });
    assert!(pick_exe(&only_installers).is_none());

    let untrusted_and_traversal = json!({
        "assets": [
            {
                "name": "..\\HyggerPresence.exe",
                "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe"
            },
            {
                "name": "HyggerPresence.exe",
                "browser_download_url": "https://github.com.evil.com/HyggerPresence.exe"
            }
        ]
    });
    assert!(pick_exe(&untrusted_and_traversal).is_none());

    let no_exe = json!({"assets": [{"name": "notes.zip"}]});
    assert!(pick_exe(&no_exe).is_none());

    // 3. validate_downloaded_exe: <100KB, Content-Length mismatch, non-MZ, valid MZ
    let dir = test_tempdir();
    let small = dir.path().join("small.exe");
    fs::write(&small, b"MZtiny").unwrap();
    assert!(validate_downloaded_exe(&small, None, 0).is_err());

    let bad_hdr = dir.path().join("bad.exe");
    fs::write(&bad_hdr, vec![b'P'; 120_000]).unwrap();
    assert!(validate_downloaded_exe(&bad_hdr, Some(120_000), 120_000).is_err());

    let good = dir.path().join("good.exe");
    let mut payload = vec![0u8; 120_000];
    payload[0] = b'M';
    payload[1] = b'Z';
    fs::write(&good, &payload).unwrap();
    assert!(validate_downloaded_exe(&good, Some(120_000), 120_000).is_ok());
    assert!(validate_downloaded_exe(&good, Some(120_000), 130_000).is_err());

    // 4. GitHub API digest verification (without requiring SHA256SUMS.txt)
    let actual_hash = sha256_hex(&payload);
    let good_digest = json!(format!("sha256:{}", actual_hash.to_ascii_uppercase()));
    assert!(verify_optional_digest(&actual_hash, Some(&good_digest)).is_ok());
    // Missing / null digest (no SHA256SUMS.txt) must NOT break updates
    assert!(verify_optional_digest(&actual_hash, None).is_ok());
    assert!(verify_optional_digest(&actual_hash, Some(&Value::Null)).is_ok());
    // Mismatched or malformed digest must fail closed
    let wrong_digest = json!(format!("sha256:{}", "0".repeat(64)));
    assert!(verify_optional_digest(&actual_hash, Some(&wrong_digest)).is_err());
    for malformed in [
        json!(""),
        json!("md5:d41d8cd98f00b204e9800998ecf8427e"),
        json!("sha256:short"),
        json!(format!("sha256:{}", "z".repeat(64))),
        json!(actual_hash.clone()),
        json!(12345),
    ] {
        assert!(
            verify_optional_digest(&actual_hash, Some(&malformed)).is_err(),
            "expected malformed digest rejected: {malformed}"
        );
    }
    assert!(parse_sha256_digest(&format!("sha256:{actual_hash}")).is_ok());

    // 5. Server-side release / download / install path enforcement
    let safe_path = safe_update_temp_path();
    assert_eq!(
        safe_path.file_name().and_then(|n| n.to_str()),
        Some(SAFE_UPDATE_TEMP_FILENAME)
    );
    assert!(!SAFE_UPDATE_TEMP_FILENAME.contains('/') && !SAFE_UPDATE_TEMP_FILENAME.contains('\\'));
    for bad_name in [
        "../HyggerPresence.exe",
        "sub/HyggerPresence.exe",
        "sub\\HyggerPresence.exe",
        "C:HyggerPresence.exe",
        "HyggerPresence.exe\n",
        "HyggerPresence-setup.exe",
    ] {
        assert!(
            validate_asset_name(bad_name).is_err(),
            "expected unsafe asset name rejected: {bad_name}"
        );
    }

    let valid_release = VerifiedReleaseAsset::from_release(
        &json!({"version": "2.4.6", "tag": "v2.4.6"}),
        &json!({
            "name": "HyggerPresence.exe",
            "browser_download_url": "https://github.com/hyther1111/HyggerPresence/releases/download/v2.4.6/HyggerPresence.exe",
            "size": 120_000,
            "digest": format!("sha256:{actual_hash}"),
        }),
    )
    .unwrap();
    assert_eq!(valid_release.name, "HyggerPresence.exe");
    assert_eq!(valid_release.sha256_digest.as_deref(), Some(actual_hash.as_str()));

    assert!(VerifiedReleaseAsset::from_release(
        &json!({"version": "2.4.6", "tag": "v2.4.6"}),
        &json!({
            "name": "HyggerPresence.exe",
            "browser_download_url": "https://evil.example/HyggerPresence.exe",
        }),
    )
    .is_err());

    let store = PendingUpdateStore::new();
    // Scheduling without a verified download must fail closed
    assert!(store.schedule_verified_download().is_err());
    store.record_verified_download(
        VerifiedDownload {
            path: good.clone(),
            sha256: actual_hash.clone(),
            version: "2.4.6".to_string(),
        },
        false,
    );
    let scheduled = store.schedule_verified_download().unwrap();
    assert_eq!(scheduled.path, good);
    assert!(store.has_scheduled());

    // Tampering with the downloaded file on disk must cause schedule & exit install to fail closed
    let mut tampered = payload.clone();
    tampered[64] ^= 0xFF;
    fs::write(&good, &tampered).unwrap();
    assert!(store.schedule_verified_download().is_err());
    assert!(!store.has_scheduled());

    // Re-record tampered hash check on take_verified_for_install
    store.record_verified_download(
        VerifiedDownload {
            path: good.clone(),
            sha256: actual_hash,
            version: "2.4.6".to_string(),
        },
        true,
    );
    assert!(store.take_verified_for_install().is_none());

    // 6. Unicode (CJK) & batch-metacharacter paths in static PowerShell updater launcher
    let script_bytes = updater_script_bytes();
    assert_eq!(&script_bytes[..3], &[0xEF, 0xBB, 0xBF], "script must start with UTF-8 BOM");
    let script_src = updater_script_source();
    assert!(script_src.contains("$env:NEW_EXE"));
    assert!(script_src.contains("$env:TARGET_EXE"));
    assert!(script_src.contains("$env:TARGET_DIR"));
    assert!(script_src.contains("$env:PARENT_PID"));
    assert!(script_src.contains("Move-Item -LiteralPath $newExe -Destination $targetExe -Force"));
    assert!(script_src.contains("Start-Process -FilePath $targetExe -WorkingDirectory $targetDir"));

    let unicode_target = Path::new("C:\\Apps\\測試\\遊戲\\a&b%TEMP%^c!d (v2)\\hygger-presence.exe");
    let unicode_new = Path::new("C:\\Apps\\測試\\暫存\\HyggerPresence-update.exe");
    let script_path = dir.path().join("hygger_update.ps1");
    fs::write(&script_path, &script_bytes).unwrap();

    assert!(validate_updater_path(unicode_target).is_ok());
    assert!(validate_updater_path(Path::new("C:\\Apps\\bad\r\npath.exe")).is_err());
    assert!(validate_updater_path(Path::new("C:\\Apps\\bad\0path.exe")).is_err());

    let cmd = build_update_command(&script_path, unicode_new, unicode_target, 4242).unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"-NoProfile".to_string()));
    assert!(args.contains(&"-ExecutionPolicy".to_string()));
    assert!(args.contains(&"Bypass".to_string()));
    assert!(args.contains(&"-File".to_string()));
    assert!(args.contains(&script_path.to_string_lossy().into_owned()));

    let env_map: std::collections::HashMap<String, String> = cmd
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert_eq!(
        env_map.get("NEW_EXE").map(String::as_str),
        Some("C:\\Apps\\測試\\暫存\\HyggerPresence-update.exe")
    );
    assert_eq!(
        env_map.get("TARGET_EXE").map(String::as_str),
        Some("C:\\Apps\\測試\\遊戲\\a&b%TEMP%^c!d (v2)\\hygger-presence.exe")
    );
    assert_eq!(
        env_map.get("TARGET_DIR").map(String::as_str),
        Some("C:\\Apps\\測試\\遊戲\\a&b%TEMP%^c!d (v2)")
    );
    assert_eq!(env_map.get("PARENT_PID").map(String::as_str), Some("4242"));

    // Verify PowerShell parser accepts the static UTF-8 BOM script with zero syntax errors on Windows
    #[cfg(windows)]
    {
        let ps = hygger_presence_lib::updater::powershell_exe_path();
        let output = std::process::Command::new(ps)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile($env:TEST_PS1, [ref]$null, [ref]$e); if ($e.Count -gt 0) { $e | Out-String; exit 1 }",
            ])
            .env("TEST_PS1", script_path.as_os_str())
            .output()
            .expect("PowerShell syntax check failed to launch");
        assert!(
            output.status.success(),
            "PowerShell syntax errors in updater script: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn test_engine_phase3_wiring_and_api() {
    // 1. Production Engine::new wires live meta_fetcher and auto_mark_playing_hook (zero stubs)
    let mut prod_engine = Engine::new(
        String::new(),
        json!({}),
        json!({}),
        json!({}),
        None,
        Some(300.0),
        true,
    );
    assert!(prod_engine.meta_fetcher.is_some());
    assert!(prod_engine.auto_mark_playing_hook.is_some());
    // Required UI-facing methods exist and operate cleanly
    assert!(prod_engine.running_games().is_empty());
    prod_engine.set_pin(Some("C:\\Games\\vn.exe".to_string()));
    assert_eq!(prod_engine.pinned_exe.as_deref(), Some("C:\\Games\\vn.exe"));
    prod_engine.clear_now();
    assert!(!prod_engine.ensure_presence());

    core::set_debug_enabled(false);
    assert_eq!(prod_engine.debug_state(), "");
    core::set_debug_enabled(true);
    let dbg = prod_engine.debug_state();
    assert!(dbg.contains("st="));
    assert!(dbg.contains("pin=C:\\Games\\vn.exe"));
    core::set_debug_enabled(false);
    prod_engine.close();

    // 2. Verify auto_mark_playing hook integrates via merge_vndb (preserving cover + non-N/A ratings)
    let env = Arc::new(SimpleTestEnv {
        pid: 100,
        exe_name: "game.exe".to_string(),
        exe_path: PathBuf::from("C:\\Games\\VN\\game.exe"),
    });

    let rpc_mock = Arc::new(NoopRpcConnector);
    let mut eng = Engine::with_backends(
        "12345".to_string(),
        json!({}),
        json!({}),
        json!({
            "auto_fetch_vndb": true,
            "vndb": {"auto_mark_playing": false, "api_token": ""},
            "ratings": {"fetch_vndb_rank": true, "fetch_bangumi": true, "fetch_erogamescape": true}
        }),
        None,
        Some(300.0),
        true,
        env,
        rpc_mock,
    );
    eng.games = vec![json!({
        "exe": "C:\\Games\\VN\\game.exe",
        "title": "Test VN",
        "original": "Test VN",
        "vndb_id": "v17",
        "image": "https://custom.cover/keep.jpg",
        "rating_weighted": "8.50",
        "total_seconds": 0.0
    })];
    eng.games.push(json!({
        "exe": eng.games[0]["exe"], "title": "Other title", "vndb_id": "v18"
    }));
    eng.auto_mark_playing_hook = Some(Arc::new(|_game: &Value, _cfg: &Value| {
        Some(json!({
            "image": "https://should.not.overwrite.jpg",
            "rating_weighted": "N/A",
            "bangumi_rating": "8.4",
            "bangumi_rank": "#88",
            "vndb_labels": ["Playing"]
        }))
    }));

    eng.tick_at(1000.0);
    // Allow background auto-mark thread to send its patch back to engine
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(15));
        eng.tick_at(1001.5);
        if eng.games[0].get("bangumi_rating").and_then(Value::as_str) == Some("8.4") {
            break;
        }
    }
    assert_eq!(eng.games[0]["bangumi_rating"], "8.4");
    assert_eq!(eng.games[0]["bangumi_rank"], "#88");
    assert!(eng.games[1].get("bangumi_rating").is_none());
    assert!(eng.games[1].get("vndb_labels").is_none());
    assert_eq!(eng.games[0]["rating_weighted"], "8.50");
    assert_eq!(eng.games[0]["image"], "https://custom.cover/keep.jpg");
    assert_eq!(eng.games[0]["vndb_labels"], json!(["Playing"]));
    eng.close();
}

#[test]
fn test_screenshot_custom_folder_persistence_unicode_store_watcher_and_siblings() {
    let dir = test_tempdir();
    let cfg_path = dir.path().join("config.json");

    // 1. Custom folder with spaces + CJK + surrounding Explorer "Copy as path" quotes
    let custom_dir = dir.path().join("My VN Shots").join("截圖 テスト");
    let quoted_custom_dir = format!("  \"{}\"  ", custom_dir.display());
    let custom_sound = dir.path().join("sounds").join("shutter 音.wav");
    let quoted_sound = format!("\"{}\"", custom_sound.display());

    let mut cfg = store::load_config_from(&cfg_path);
    cfg["screenshot"] = json!({
        "path": quoted_custom_dir,
        "hotkey": "  Ctrl+Shift+F10  ",
        "sound": quoted_sound,
        "trim_bars": false,
        "copy_clipboard": true,
        "hide_cursor": true,
        "screen_hotkey": "F11"
    });
    store::save_config_to(&cfg_path, &cfg).unwrap();

    // 2. Full reload from disk: custom folder & every sibling setting round-trip verbatim
    let reloaded = store::load_config_from(&cfg_path);
    let expected_path = custom_dir.to_string_lossy().into_owned();
    let expected_sound = custom_sound.to_string_lossy().into_owned();
    assert_eq!(reloaded["screenshot"]["path"], expected_path);
    assert_eq!(reloaded["screenshot"]["hotkey"], "Ctrl+Shift+F10");
    assert_eq!(reloaded["screenshot"]["sound"], expected_sound);
    assert_eq!(reloaded["screenshot"]["trim_bars"], false);
    assert_eq!(reloaded["screenshot"]["copy_clipboard"], true);
    assert_eq!(reloaded["screenshot"]["hide_cursor"], true);
    assert!(reloaded["screenshot"].get("screen_hotkey").is_none());

    // 3. CaptureOptions & ScreenshotStore resolve & save screenshots under the custom folder
    let opts = CaptureOptions::from_config(&reloaded);
    assert_eq!(opts.base_dir.as_deref(), Some(custom_dir.as_path()));
    assert!(!opts.trim_bars);
    assert!(opts.copy_clipboard);
    assert!(opts.hide_cursor);
    assert_eq!(opts.sound, expected_sound);

    let resolved_root = ScreenshotStore::resolved_root_for_config(&reloaded);
    assert_eq!(resolved_root, custom_dir);
    assert!(custom_dir.is_dir());

    let store_inst = ScreenshotStore::new(opts.base_dir);
    assert_eq!(store_inst.root(), custom_dir.as_path());
    let frame = RgbaFrame::new(4, 4, vec![255; 4 * 4 * 4]).unwrap();
    let when = Local.with_ymd_and_hms(2026, 12, 26, 20, 45, 0).unwrap();
    let saved_png = store_inst.save(&frame, "終のステラ", Some(when)).unwrap();
    assert!(saved_png.starts_with(&custom_dir));
    assert!(saved_png.is_file());
    let games = store_inst.games_with_shots();
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].folder, "終のステラ");
    assert_eq!(games[0].count, 1);

    // 4. ScreenshotWatcher retargets live without leaking old watched directories
    let dir_a = dir.path().join("InitialDir");
    fs::create_dir_all(&dir_a).unwrap();
    let watcher = ScreenshotWatcher::start(dir_a.clone(), || {});
    assert!(watcher.watched_paths().contains(&dir_a));
    assert!(watcher.set_root(custom_dir.clone()));
    assert!(!watcher.set_root(custom_dir.clone()));
    let watched = watcher.watched_paths();
    assert!(!watched.contains(&dir_a));
    assert!(watched.contains(&custom_dir));
    assert!(watched.contains(&custom_dir.join("終のステラ")));

    // 5. Clearing/resetting screenshot.path restores default_base_dir() while keeping sibling settings
    let mut cleared = reloaded.clone();
    cleared["screenshot"]["path"] = json!("");
    store::save_config_to(&cfg_path, &cleared).unwrap();
    let after_clear = store::load_config_from(&cfg_path);
    assert_eq!(after_clear["screenshot"]["path"], "");
    assert_eq!(after_clear["screenshot"]["hotkey"], "Ctrl+Shift+F10");
    assert_eq!(after_clear["screenshot"]["sound"], expected_sound);
    assert_eq!(after_clear["screenshot"]["trim_bars"], false);
    assert_eq!(after_clear["screenshot"]["copy_clipboard"], true);
    assert_eq!(after_clear["screenshot"]["hide_cursor"], true);
    assert!(CaptureOptions::from_config(&after_clear).base_dir.is_none());
    assert_eq!(
        ScreenshotStore::resolved_root_for_config(&after_clear),
        default_base_dir()
    );

    // 6. Section update normalizes custom path and dropping all defaults reloads clean defaults
    store::update_config_section_in(
        &cfg_path,
        "screenshot",
        &json!({ "path": quoted_custom_dir }),
    )
    .unwrap();
    let after_section = store::load_config_from(&cfg_path);
    assert_eq!(after_section["screenshot"]["path"], expected_path);

    let mut all_defaults = after_section.clone();
    all_defaults["screenshot"] = store::default_config()["screenshot"].clone();
    store::save_config_to(&cfg_path, &all_defaults).unwrap();
    let after_reset_all = store::load_config_from(&cfg_path);
    assert_eq!(after_reset_all["screenshot"]["path"], "");
    assert_eq!(after_reset_all["screenshot"]["hotkey"], "");
    assert_eq!(after_reset_all["screenshot"]["sound"], "");
    assert_eq!(after_reset_all["screenshot"]["trim_bars"], true);
    assert_eq!(after_reset_all["screenshot"]["copy_clipboard"], false);
    assert_eq!(after_reset_all["screenshot"]["hide_cursor"], false);
}
