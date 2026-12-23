use chrono::Local;
use hygger_presence_lib::backup::{
    backup_status_in, create_backup_zip_in, prune_auto_backups_in, restore_backup_zip_in,
    run_daily_auto_backup_in, validate_and_extract_zip, MAX_AUTO_BACKUPS,
};
use hygger_presence_lib::egs_webview::{
    build_egs_batch_scraper_script, build_egs_scraper_script, build_egs_search_url,
    build_initial_egs_batch_url, build_initial_egs_single_url, egs_shared_js_helpers, EgsJsTask,
    EGS_BATCH_DELAY_MS,
};
use hygger_presence_lib::ratings::{
    bangumi_subject_url, build_bangumi_headers, egs_cache_get_in, egs_cache_put_in,
    egs_cached_entry_complete, fetch_all_ratings_for_site, fetch_bangumi,
    fetch_bangumi_with_context, fetch_bulk_ratings_for_site, fetch_bulk_ratings_with_opts,
    fmt_bgm_subject, is_bgm_game_subject, merge_vndb, parse_bangumi_subject_html,
    parse_bangumi_subject_html_for_targets, parse_egs_detail_html, pick_best_bgm_candidate,
    pick_best_egs_candidate_with_r18, plan_game_backfill, plan_game_backfill_for_site,
    plan_game_backfill_for_site_with_auth, score_bgm_candidate_split, search_bgm_v0_only,
    verify_bangumi_token, EgsCandidate, RatingSiteFilter,
};
use hygger_presence_lib::stats::{compute_streaks, DayStat, StatsStore};
use hygger_presence_lib::store::{
    default_config, extract_bangumi_token, load_config_from, save_config_to,
};
use hygger_presence_lib::vndb::{
    build_vndb_batch_payload, build_vndb_release_batch_payload, extract_vn_info,
    fetch_complete_release_enrichment_batch, parse_retry_after_secs, parse_vndb_ranks_html,
    select_release_enrichment, VNDB_BATCH_CHUNK,
};
use serde_json::json;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use tempfile::{tempdir_in, TempDir};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn test_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    tempdir_in(&base).unwrap()
}

#[test]
fn test_vndb_dual_score_votes_and_egs_detail_parsing() {
    // 1. Both weighted (`rating`) and raw (`average`) present on 0-100 scale + votecount
    let both = extract_vn_info(
        &json!({
            "id": "v1234",
            "title": "Sample VN",
            "average": 78.4,
            "rating": 75.2,
            "votecount": 1234,
            "length_minutes": 1820,
            "length_votes": 64
        }),
        None,
    );
    assert_eq!(both["rating_weighted"], "7.52");
    assert_eq!(both["rating_average"], "7.84");
    assert_eq!(both["vndb_votes"], "1234");
    assert_eq!(both["length_minutes"], 1820);
    assert_eq!(both["length_votes"], 64);

    // 2. Weighted present, average null -> graceful fallback
    let weighted_only = extract_vn_info(
        &json!({
            "id": "v2",
            "title": "Weighted Only",
            "average": null,
            "rating": 81.5
        }),
        None,
    );
    assert_eq!(weighted_only["rating_weighted"], "8.15");
    assert_eq!(weighted_only["rating_average"], "8.15");

    // 3. Average present, weighted null -> graceful fallback
    let avg_only = extract_vn_info(
        &json!({
            "id": "v3",
            "title": "Average Only",
            "average": 7.65,
            "rating": null
        }),
        None,
    );
    assert_eq!(avg_only["rating_weighted"], "7.65");
    assert_eq!(avg_only["rating_average"], "7.65");

    // 4. Nested rating object blob
    let blob = extract_vn_info(
        &json!({
            "id": "v4",
            "title": "Nested",
            "rating": { "average": 84.0, "bayesian": 82.1 }
        }),
        None,
    );
    assert_eq!(blob["rating_weighted"], "8.21");
    assert_eq!(blob["rating_average"], "8.40");

    // 5. Neither present -> N/A
    let none = extract_vn_info(&json!({ "id": "v5", "title": "Unrated" }), None);
    assert_eq!(none["rating_weighted"], "N/A");
    assert_eq!(none["rating_average"], "N/A");

    // 6. VNDB votegraph HTML parser handles comma-formatted vote counts + rank
    let vg_html = r#"
        <table class="votegraph">
            <tfoot>
                <tr><td>1,234 votes (rank 890), 7.50 average (rank 1370)</td></tr>
            </tfoot>
        </table>
    "#;
    let ranks = parse_vndb_ranks_html(vg_html);
    assert_eq!(ranks["vndb_rank"], "#1370");
    assert_eq!(ranks["vndb_popularity"], "#890");
    assert_eq!(ranks["vndb_votes"], "1234");

    // 7. Bangumi subject formatter captures score, rank, and rating.total votes
    let bgm = fmt_bgm_subject(&json!({
        "id": 98765,
        "rating": { "score": 6.8, "rank": 4436, "total": 512 }
    }));
    assert_eq!(bgm["bangumi_id"], "98765");
    assert_eq!(bgm["bangumi_rating"], "6.8");
    assert_eq!(bgm["bangumi_rank"], "#4436");
    assert_eq!(bgm["bangumi_votes"], "512");

    // 8. EGS detail HTML parser extracts median, average, and vote count cleanly
    let egs_html = r#"
        <table>
            <tr id="median"><th>中央値</th><td>82</td></tr>
            <tr id="average"><th>平均値</th><td>81</td></tr>
            <tr id="count"><th>データ数</th><td>123</td></tr>
        </table>
    "#;
    let detail = parse_egs_detail_html(egs_html);
    assert_eq!(detail.median.as_deref(), Some("82"));
    assert_eq!(detail.average.as_deref(), Some("81"));
    assert_eq!(detail.count.as_deref(), Some("123"));

    // 9. merge_vndb preserves existing positive length_minutes and updates votes cleanly
    let mut game = json!({
        "title": "Test",
        "length_minutes": "1800"
    });
    merge_vndb(
        &mut game,
        &json!({
            "length_minutes": 0,
            "vndb_votes": "1234",
            "bangumi_votes": "512",
            "egs_votes": "123"
        }),
    );
    assert_eq!(game["length_minutes"], "1800");
    assert_eq!(game["vndb_votes"], "1234");
    assert_eq!(game["bangumi_votes"], "512");
    assert_eq!(game["egs_votes"], "123");

    // 10. Experimental show_playtime_hint removed from default config
    assert!(default_config().get("show_playtime_hint").is_none());
}

#[test]
fn test_vndb_batch_query_100_and_egs_batch_script() {
    assert_eq!(VNDB_BATCH_CHUNK, 100);

    // Single ID filter
    let single = build_vndb_batch_payload(&["v17".to_string()]);
    assert_eq!(single["filters"], json!(["id", "=", "v17"]));
    assert_eq!(single["results"], 1);
    let fields = single["fields"].as_str().unwrap();
    for required in [
        "rating",
        "average",
        "votecount",
        "image.url",
        "released",
        "developers.name",
        "titles.title",
    ] {
        assert!(fields.contains(required), "VN_FIELDS missing {required}");
    }

    // 100-ID batch uses ["or", ["id", "=", ...]] with results=100
    let hundred: Vec<String> = (1..=100).map(|i| format!("v{i}")).collect();
    let payload = build_vndb_batch_payload(&hundred);
    assert_eq!(payload["results"], 100);
    let flt = payload["filters"].as_array().unwrap();
    assert_eq!(flt.len(), 101);
    assert_eq!(flt[0], "or");
    assert_eq!(flt[1], json!(["id", "=", "v1"]));
    assert_eq!(flt[100], json!(["id", "=", "v100"]));

    // Retry-After header parsing + clamping
    assert_eq!(parse_retry_after_secs(Some("4")), Some(4));
    assert_eq!(parse_retry_after_secs(Some("99")), Some(15));
    assert_eq!(parse_retry_after_secs(Some("0")), Some(1));
    assert_eq!(parse_retry_after_secs(None), None);

    // Reusable single WebView2 EGS batch script embeds tasks, credentials: 'include', and 250ms spacing
    let tasks = vec![EgsJsTask {
        task_idx: 0,
        target_names: vec!["テスト作品".to_string()],
        release_date: "2024-06-28".to_string(),
        queries: vec!["テスト作品".to_string()],
        explicit_egs_id: String::new(),
        has_r18_release: true,
    }];
    let script = build_egs_batch_scraper_script(&tasks, EGS_BATCH_DELAY_MS);
    assert!(script.contains("credentials: 'include'"));
    assert!(script.contains("__HYGGER_EGS_ITEM__:"));
    assert!(script.contains("__HYGGER_EGS_BATCH_DONE__"));
    assert!(script.contains("__HYGGER_EGS_SERVER_ERR__:"));
    assert!(script.contains("__HYGGER_EGS_CF__"));
    assert!(script.contains("isEgsServerErrorPage"));
    assert!(script.contains("\"initialQuery\":\"テスト作品\""));
    assert!(script.contains("\"delayMs\":250"));

    // Single-game scraper script also detects PHP warnings / server errors cleanly
    let single_script = build_egs_scraper_script(
        &["テスト作品".to_string()],
        "2024-06-28",
        &["テスト作品".to_string()],
        "",
    );
    assert!(single_script.contains("isEgsServerErrorPage"));
    assert!(single_script.contains("__HYGGER_EGS_SERVER_ERR__:"));
    assert!(single_script.contains("__HYGGER_EGS_CF__"));
}

#[test]
fn test_egs_initial_webview_url_always_has_required_query_params() {
    let assert_valid_search_url = |url: &str| {
        assert!(
            url.starts_with("https://erogamescape.org/~ap2/ero/toukei_kaiseki/kensaku.php?"),
            "Expected kensaku.php with query string, got: {url}"
        );
        let parsed = tauri::Url::parse(url).expect("valid URL");
        let params: std::collections::HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(params.get("category").map(String::as_str), Some("game"));
        assert_eq!(params.get("word_category").map(String::as_str), Some("name"));
        assert_eq!(params.get("mode").map(String::as_str), Some("normal"));
        let word = params.get("word").map(String::as_str).unwrap_or("");
        assert!(!word.trim().is_empty(), "word query parameter must be non-empty in {url}");
    };

    // 1. Direct search URL builder rejects empty/whitespace queries and encodes valid ones
    assert!(build_egs_search_url("").is_none());
    assert!(build_egs_search_url("   ").is_none());
    let u1 = build_egs_search_url("ホワイトアルバム2").unwrap();
    assert_valid_search_url(&u1);

    // 2. Single-game initial URL uses valid search params when no explicit EGS ID is given
    let single_u = build_initial_egs_single_url(&["サクラノ詩".to_string()], "").unwrap();
    assert_valid_search_url(&single_u);
    assert!(build_initial_egs_single_url(&[], "").is_none());

    // 3. Batch warm-up URL uses first queued game's normalized query (zero wasted request)
    let batch_tasks = vec![
        EgsJsTask {
            task_idx: 0,
            target_names: vec!["サクラノ詩".to_string()],
            release_date: "2015-10-23".to_string(),
            queries: vec!["サクラノ詩".to_string()],
            explicit_egs_id: String::new(),
            has_r18_release: true,
        },
        EgsJsTask {
            task_idx: 1,
            target_names: vec!["素晴らしき日々".to_string()],
            release_date: "2010-03-26".to_string(),
            queries: vec!["素晴らしき日々".to_string()],
            explicit_egs_id: String::new(),
            has_r18_release: true,
        },
    ];
    let batch_u = build_initial_egs_batch_url(&batch_tasks);
    assert_valid_search_url(&batch_u);
    assert!(batch_u.contains(&urlencoding::encode("サクラノ詩").into_owned()));

    // 4. Even if tasks only have explicit IDs with empty queries, warm-up URL still never loads bare kensaku.php
    let id_only_tasks = vec![EgsJsTask {
        task_idx: 0,
        target_names: vec![],
        release_date: String::new(),
        queries: vec![],
        explicit_egs_id: "12345".to_string(),
        has_r18_release: true,
    }];
    let fallback_u = build_initial_egs_batch_url(&id_only_tasks);
    assert_valid_search_url(&fallback_u);
}

#[test]
fn test_smart_missing_field_backfill_and_cache_upgrade() {
    let complete_game = json!({
        "title": "Complete VN",
        "original": "Complete VN",
        "developer": "Studio",
        "year": "2024",
        "vndb_id": "v100",
        "rating_weighted": "8.10",
        "rating_average": "8.20",
        "vndb_rank": "#200",
        "vndb_votes": "1500",
        "bangumi_id": "12345",
        "bangumi_rating": "7.9",
        "bangumi_rank": "#300",
        "bangumi_votes": "800",
        "egs_id": "54321",
        "egs_median": "82",
        "egs_average": "80",
        "egs_votes": "240"
    });

    // Complete entry is skipped in smart backfill mode
    let plan_smart = plan_game_backfill(&complete_game, true, true, true, false);
    assert!(plan_smart.is_empty());

    // Force refresh always targets all enabled platforms
    let plan_force = plan_game_backfill(&complete_game, true, true, true, true);
    assert!(plan_force.need_vndb_meta);
    assert!(plan_force.need_vndb_rank);
    assert!(plan_force.need_bangumi);
    assert!(plan_force.need_egs);

    // Missing VNDB votecount backfills VNDB only, skipping Bangumi & EGS
    let mut missing_vndb_votes = complete_game.clone();
    missing_vndb_votes["vndb_votes"] = json!("N/A");
    let p1 = plan_game_backfill(&missing_vndb_votes, true, true, true, false);
    assert!(p1.need_vndb_meta);
    assert!(p1.need_vndb_rank);
    assert!(!p1.need_bangumi);
    assert!(!p1.need_egs);

    // Missing Bangumi votes backfills Bangumi only
    let mut missing_bgm_votes = complete_game.clone();
    missing_bgm_votes["bangumi_votes"] = json!("");
    let p2 = plan_game_backfill(&missing_bgm_votes, true, true, true, false);
    assert!(!p2.need_vndb_meta);
    assert!(!p2.need_vndb_rank);
    assert!(p2.need_bangumi);
    assert!(!p2.need_egs);

    // Missing EGS votes backfills EGS only
    let mut missing_egs_votes = complete_game.clone();
    missing_egs_votes["egs_votes"] = json!("N/A");
    let p3 = plan_game_backfill(&missing_egs_votes, true, true, true, false);
    assert!(!p3.need_vndb_meta);
    assert!(!p3.need_vndb_rank);
    assert!(!p3.need_bangumi);
    assert!(p3.need_egs);

    // EGS cache completeness check upgrades legacy entries missing votes or average
    assert!(!egs_cached_entry_complete(&json!({
        "egs_median": "75",
        "egs_average": "74",
        "egs_votes": "N/A"
    })));
    assert!(!egs_cached_entry_complete(&json!({
        "egs_median": "75",
        "egs_average": "N/A",
        "egs_votes": "80"
    })));
    assert!(egs_cached_entry_complete(&json!({
        "egs_median": "75",
        "egs_average": "74",
        "egs_votes": "80"
    })));
    assert!(egs_cached_entry_complete(&json!({
        "egs_median": "N/A",
        "egs_average": "N/A",
        "egs_votes": "N/A"
    })));

    // Bulk smart-backfill on already-complete library returns instantly with 0 network calls
    let batch = vec![complete_game.clone(), complete_game.clone(), complete_game];
    let res = fetch_bulk_ratings_with_opts(&batch, "", true, true, true, false, None, None, 6);
    assert_eq!(res.skipped, 3);
    assert!(res.results.is_empty());
    assert_eq!(res.failed, 0);
    assert!(!res.cancelled);
    assert!(res.elapsed_ms < 250);
}

#[test]
fn test_complete_i18n_keys_across_all_locales() {
    let locales_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("locales");
    let load = |name: &str| -> serde_json::Map<String, serde_json::Value> {
        let raw = fs::read_to_string(locales_dir.join(name)).unwrap();
        serde_json::from_str::<serde_json::Value>(&raw)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    };
    let en = load("en.json");
    let tw = load("zh_TW.json");
    let cn = load("zh_CN.json");

    let required_keys = [
        // ReadingHeatmap & Stats
        "READING ACTIVITY",
        "%d active days",
        "%d d",
        "Current streak",
        "Longest streak",
        "Past 52 weeks",
        "Less",
        "More",
        "Mon",
        "Wed",
        "Fri",
        "Jan",
        "Dec",
        // ShareDialog
        "Reading heatmap & streak",
        "LAYOUT",
        "CONTENT",
        "APPEARANCE",
        "Customize layout",
        "Done editing",
        "Copied!",
        // CoverCropModal & CoverPickerDialog
        "Cover & Discord 1:1 framing",
        "Frame Discord artwork (1:1)",
        "Frame for Discord (1:1)\u{2026}",
        "APP COVER (UNCROPPED)",
        "DISCORD PREVIEW (1:1 CROPPED)",
        "Apply cover",
        "Apply Discord crop",
        "Zoom",
        // Detection & GameDialogs ratings
        "VNDB (Weighted / Average)",
        "ErogameScape (Median / Average)",
        "%s votes",
        // Settings Backup & Restore
        "Backup & Restore",
        "Export Backup (.zip)",
        "Restore Backup (.zip)",
        "Open backups folder",
        // Library smart backfill / force refresh
        "Backfill missing ratings",
        "Force refresh all ratings",
        // Per-site Fetch & View on submenus
        "Fetch info & ratings",
        "All sites",
        "VNDB only",
        "Bangumi only",
        "ErogameScape only",
        "Force refresh all sites",
        "View on\u{2026}",
        "VNDB (Search)",
        "Bangumi (Search)",
        "ErogameScape (Search)",
        // Custom DatePicker
        "Select date",
        "Choose month & year",
        "Previous month",
        "Next month",
        "Su",
        "Mo",
        "Tu",
        "We",
        "Th",
        "Fr",
        "Sa",
        "January",
        "November",
        "December",
        // Tray
        "Hide",
        // Option A: Bangumi token settings & upgraded token guide dialogs
        "How to get a token?",
        "Bangumi access token (optional)",
        "How to get a Bangumi access token?",
        "No Bangumi token linked (optional).",
        "365 days",
    ];

    for key in required_keys {
        let v_en = en.get(key).and_then(|v| v.as_str()).unwrap_or("");
        let v_tw = tw.get(key).and_then(|v| v.as_str()).unwrap_or("");
        let v_cn = cn.get(key).and_then(|v| v.as_str()).unwrap_or("");
        assert!(!v_en.is_empty(), "Missing in en.json: {key}");
        assert!(!v_tw.is_empty(), "Missing in zh_TW.json: {key}");
        assert!(!v_cn.is_empty(), "Missing in zh_CN.json: {key}");
    }
    // Verify Chinese locales actually translate key labels (not copied verbatim from English)
    assert_ne!(tw["READING ACTIVITY"], "READING ACTIVITY");
    assert_ne!(cn["READING ACTIVITY"], "READING ACTIVITY");
    assert_ne!(tw["Backup & Restore"], "Backup & Restore");
    assert_ne!(cn["Backup & Restore"], "Backup & Restore");
    assert_ne!(tw["APP COVER (UNCROPPED)"], "APP COVER (UNCROPPED)");
    assert_ne!(cn["APP COVER (UNCROPPED)"], "APP COVER (UNCROPPED)");
    assert_ne!(tw["Hide"], "Hide");
    assert_ne!(cn["Hide"], "Hide");
    assert_ne!(tw["%s votes"], "%s votes");
    assert_ne!(cn["%s votes"], "%s votes");

    // Verify embedded fallback supplies newly added translations even if on-disk locales are stale/older
    let stale_dir = test_tempdir();
    fs::write(
        stale_dir.path().join("zh_TW.json"),
        r#"{"Settings": "舊版設定"}"#,
    )
    .unwrap();
    let loc = hygger_presence_lib::i18n::I18n::with_embedded_and_dir(stale_dir.path().to_path_buf());
    loc.set_language("zh_TW");
    assert_eq!(loc.tr("Settings"), "舊版設定"); // disk override still honored
    assert_eq!(loc.tr("Backup & Restore"), "備份與還原"); // embedded fallback fills missing new keys
    assert_eq!(loc.tr("READING ACTIVITY"), "閱讀活動");
    assert_eq!(loc.tr("%s votes"), "%s 票");

    // Verify terminology consistency: no `工作階段` in zh_TW.json, no `工作阶段`/`会话` in zh_CN.json
    let raw_tw = fs::read_to_string(locales_dir.join("zh_TW.json")).unwrap();
    let raw_cn = fs::read_to_string(locales_dir.join("zh_CN.json")).unwrap();
    assert!(
        !raw_tw.contains("工作階段"),
        "zh_TW.json must use 紀錄 instead of 工作階段"
    );
    assert_eq!(tw["%d sessions"], "%d 筆紀錄");
    assert!(
        !raw_cn.contains("工作阶段") && !raw_cn.contains("会话"),
        "zh_CN.json must use 记录 instead of 工作阶段/会话"
    );
    assert_eq!(cn["%d sessions"], "%d 条记录");

    // Verify standalone binary mode: zero external resources/ directory still serves all embedded locales
    let empty_dir = test_tempdir();
    let standalone =
        hygger_presence_lib::i18n::I18n::with_embedded_and_dir(empty_dir.path().join("missing"));
    standalone.set_language("zh_TW");
    assert_eq!(standalone.tr("%d sessions"), "%d 筆紀錄");
    assert_eq!(standalone.tr("Fetch info & ratings"), "取得資訊與評分");
    assert_eq!(standalone.tr("View on\u{2026}"), "在網站檢視…");
    standalone.set_language("zh_CN");
    assert_eq!(standalone.tr("%d sessions"), "%d 条记录");
    assert_eq!(standalone.tr("Fetch info & ratings"), "获取信息与评分");
    standalone.set_language("en");
    assert_eq!(standalone.tr("Fetch info & ratings"), "Fetch info & ratings");
}

#[test]
fn test_bangumi_live_html_parsing_candidate_scoring_and_site_filter() {
    // 1. Live Bangumi HTML subject parsing (.global_score v:average, v:votes, Bangumi Game Ranked #N)
    let live_html = r#"
        <div class="global_score">
            <span class="number" property="v:average">6.3</span>
            <div>
                <span class="description">还行</span>
                <small class="alarm">#5799</small>
            </div>
        </div>
        <p class="rateInfo">Bangumi Game Ranked: <small class="alarm">#5799</small></p>
        <div class="chart_desc"><small class="grey"><span property="v:votes">22</span> votes</small></div>
    "#;
    let parsed = parse_bangumi_subject_html(live_html, "593796").expect("live HTML parsed");
    assert_eq!(parsed["bangumi_id"], "593796");
    assert_eq!(parsed["bangumi_url"], "https://bgm.tv/subject/593796");
    assert_eq!(parsed["bangumi_rating"], "6.3");
    assert_eq!(parsed["bangumi_rank"], "#5799");
    assert_eq!(parsed["bangumi_votes"], "22");
    assert_eq!(bangumi_subject_url("593796"), "https://bgm.tv/subject/593796");

    // Login-wall / error page HTML returns None cleanly
    let login_wall = "<html><head><title>Bangumi 番组计划</title></head><body>请登录</body></html>";
    assert!(parse_bangumi_subject_html(login_wall, "707790").is_none());

    // 2. Split candidate scoring distinguishes full title match (2026 VN) over trimmed fallback (2019 game)
    let old_mobile = json!({
        "id": 294837,
        "name": "偽りのアリス",
        "air_date": "2019-10-03",
        "rating": { "score": 6.8, "total": 4 }
    });
    let new_vn = json!({
        "id": 593796,
        "name": "偽りのアリス -Retold Tale-",
        "air_date": "2026-11-27",
        "rating": { "score": 6.3, "total": 22 },
        "rank": 5799
    });
    let raw = vec!["偽りのアリス -Retold Tale-".to_string()];
    let fallbacks = vec!["偽りのアリス".to_string()];
    let s_old = score_bgm_candidate_split(&old_mobile, &raw, &fallbacks, "2026");
    let s_new = score_bgm_candidate_split(&new_vn, &raw, &fallbacks, "2026");
    assert!(s_new > s_old, "2026 exact match ({s_new}) must beat 2019 trimmed fallback ({s_old})");
    // Even without year, exact raw title match beats trimmed fallback
    let s_old_noyear = score_bgm_candidate_split(&old_mobile, &raw, &fallbacks, "");
    let s_new_noyear = score_bgm_candidate_split(&new_vn, &raw, &fallbacks, "");
    assert!(s_new_noyear > s_old_noyear);

    // 3. Authoritative Bangumi refresh overwrites stale score, rank, votes, id, and url
    let mut cached_game = json!({
        "title": "転性魔王さまは勇者に勝てない！2",
        "bangumi_id": "707790",
        "bangumi_rating": "6.5",
        "bangumi_rank": "#5133",
        "bangumi_votes": "26"
    });
    let fresh = fmt_bgm_subject(&json!({
        "id": 707790,
        "rating": { "score": 6.5, "rank": 6014, "total": 56 }
    }));
    assert!(merge_vndb(&mut cached_game, &fresh));
    assert_eq!(cached_game["bangumi_id"], "707790");
    assert_eq!(cached_game["bangumi_url"], "https://bgm.tv/subject/707790");
    assert_eq!(cached_game["bangumi_rating"], "6.5");
    assert_eq!(cached_game["bangumi_rank"], "#6014");
    assert_eq!(cached_game["bangumi_votes"], "56");

    // 4. Per-site filter strictly isolates target site (zero work scheduled for the other two)
    assert_eq!(RatingSiteFilter::from_opt(None), RatingSiteFilter::All);
    assert_eq!(RatingSiteFilter::from_opt(Some("all")), RatingSiteFilter::All);
    assert_eq!(RatingSiteFilter::from_opt(Some("vndb")), RatingSiteFilter::Vndb);
    assert_eq!(RatingSiteFilter::from_opt(Some("bangumi")), RatingSiteFilter::Bangumi);
    assert_eq!(RatingSiteFilter::from_opt(Some("egs")), RatingSiteFilter::Egs);
    assert_eq!(RatingSiteFilter::from_opt(Some("erogamescape")), RatingSiteFilter::Egs);

    let sample_game = json!({
        "title": "Sample VN",
        "vndb_id": "v59728",
        "bangumi_id": "593796",
        "egs_id": "12345"
    });
    let plan_vndb = plan_game_backfill_for_site(&sample_game, RatingSiteFilter::Vndb, true, true, true, true);
    assert!(plan_vndb.need_vndb_meta && plan_vndb.need_vndb_rank);
    assert!(!plan_vndb.need_bangumi && !plan_vndb.need_egs);

    let plan_bgm = plan_game_backfill_for_site(&sample_game, RatingSiteFilter::Bangumi, true, true, true, true);
    assert!(plan_bgm.need_bangumi);
    assert!(!plan_bgm.need_vndb_meta && !plan_bgm.need_vndb_rank && !plan_bgm.need_egs);

    let plan_egs = plan_game_backfill_for_site(&sample_game, RatingSiteFilter::Egs, true, true, true, true);
    assert!(plan_egs.need_egs);
    assert!(!plan_egs.need_vndb_meta && !plan_egs.need_vndb_rank && !plan_egs.need_bangumi);
}

fn cached_retold_tale() -> serde_json::Value {
    json!({
        "original": "偽りのアリス -Retold Tale-", "title": "偽りのアリス -Retold Tale-",
        "romanized": "Itsuwari no Alice -Retold Tale-", "year": "2026", "released": null,
        "developer": "team Aeca", "vndb_id": "v59728", "manual": true, "vndb_synced": true,
        "rating_weighted": "6.42", "rating_average": "6.50", "vndb_rank": "#12094", "vndb_votes": "24",
        "bangumi_id": "294837", "bangumi_url": "https://bgm.tv/subject/294837",
        "bangumi_rating": "6.8", "bangumi_rank": "N/A", "bangumi_votes": "4",
        "egs_id": "41845", "egs_median": "80", "egs_average": "80", "egs_votes": "7"
    })
}

fn assert_retold_persisted(info: &serde_json::Value) {
    use hygger_presence_lib::store::{load_games_from, save_games_to};
    let dir = test_tempdir();
    let path = dir.path().join("games.json");
    save_games_to(&path, &[cached_retold_tale()]).unwrap();
    let mut games = load_games_from(&path);
    assert!(merge_vndb(&mut games[0], info));
    save_games_to(&path, &games).unwrap();
    let saved = &load_games_from(&path)[0];
    assert_eq!(saved["bangumi_id"], "593796");
    assert_eq!(saved["bangumi_url"], "https://bgm.tv/subject/593796");
    assert_eq!(saved["bangumi_rating"], "6.3");
    assert_eq!(saved["bangumi_rank"], "#5799");
    assert_eq!(saved["bangumi_votes"], "22");
    assert_eq!(saved["egs_votes"], "7");
    assert_eq!(saved["vndb_votes"], "24");
    assert!(plan_game_backfill(saved, true, true, true, false).is_empty());
}

#[test]
fn cached_bangumi_smart_backfill_and_disk_merge() {
    let mut stale = cached_retold_tale();
    let plan = plan_game_backfill(&stale, true, true, true, false);
    assert!(plan.need_bangumi && !plan.need_vndb_meta && !plan.need_vndb_rank && !plan.need_egs);
    // A verified, legitimately unranked game must not cause repeated background requests.
    stale["bangumi_checked_id"] = json!("294837");
    assert!(plan_game_backfill(&stale, true, true, true, false).is_empty());
    assert_retold_persisted(&fmt_bgm_subject(&json!({
        "id": 593796, "rating": {"score": 6.3, "rank": 5799, "total": 22}
    })));
}

#[test]
#[ignore = "uses live Bangumi data"]
fn live_cached_bangumi_command_paths() {
    let stale = cached_retold_tale();
    let site = RatingSiteFilter::from_opt(Some("bangumi"));
    let single = fetch_all_ratings_for_site(
        &stale, "", site, true, true, true, true, true, None, None,
    );
    println!("Single: {single}");
    assert_retold_persisted(&single);
    for (filter, force) in [(site, true), (RatingSiteFilter::All, false)] {
        let bulk = fetch_bulk_ratings_for_site(
            std::slice::from_ref(&stale), "", filter, true, true, true, force, None, None, 6,
        );
        assert_eq!(bulk.results.len(), 1);
        let result = &bulk.results[0];
        assert_eq!(result.index, 0);
        println!("Bulk {filter:?}: {}", result.info);
        assert_retold_persisted(&result.info);
    }
}

#[test]
#[ignore]
fn test_live_bangumi_2026_titles_exact_numbers() {
    // Title 1: 偽りのアリス -Retold Tale- (fresh search -> live subject 593796)
    let t1 = vec!["偽りのアリス -Retold Tale-".to_string()];
    let r1 = fetch_bangumi(&t1, "2026", "", 10, None);
    println!("LIVE Title 1 (fresh): {r1}");
    assert_eq!(r1["bangumi_id"], "593796");
    assert_eq!(r1["bangumi_url"], "https://bgm.tv/subject/593796");
    assert_eq!(r1["bangumi_rating"], "6.3");
    assert_eq!(r1["bangumi_rank"], "#5799");
    assert_eq!(r1["bangumi_votes"], "22");

    // Title 1 self-heal when stale 2019 ID 294837 was previously cached
    let r1_heal = fetch_bangumi(&t1, "2026", "294837", 10, None);
    println!("LIVE Title 1 (self-heal from 294837): {r1_heal}");
    assert_eq!(r1_heal["bangumi_id"], "593796");
    assert_eq!(r1_heal["bangumi_rating"], "6.3");
    assert_eq!(r1_heal["bangumi_rank"], "#5799");
    assert_eq!(r1_heal["bangumi_votes"], "22");

    // Title 2: 転性魔王さまは勇者に勝てない！2 (NSFW subject 707790 via Bangumi-only site filter)
    let g2 = json!({
        "title": "転性魔王さまは勇者に勝てない！2",
        "original": "転性魔王さまは勇者に勝てない！2",
        "year": "2026",
        "vndb_id": "v69295",
        "bangumi_id": "707790"
    });
    let r2 = fetch_all_ratings_for_site(
        &g2,
        "",
        RatingSiteFilter::Bangumi,
        true,
        true,
        true,
        true,
        true,
        None,
        None,
    );
    println!("LIVE Title 2 (Bangumi-only filter): {r2}");
    assert_eq!(r2["bangumi_id"], "707790");
    assert_eq!(r2["bangumi_url"], "https://bgm.tv/subject/707790");
    assert_eq!(r2["bangumi_rating"], "6.5");
    assert_eq!(r2["bangumi_rank"], "#6014");
    assert_eq!(r2["bangumi_votes"], "56");
    // Confirm ZERO VNDB or EGS fields returned when site == Bangumi
    assert!(r2.get("vndb_rank").is_none());
    assert!(r2.get("rating_weighted").is_none());
    assert!(r2.get("egs_median").is_none());
}

#[test]
fn test_streak_and_heatmap_aggregation() {
    let sample = vec![
        DayStat { day: "2026-12-01".into(), seconds: 1200.0 },
        DayStat { day: "2026-12-02".into(), seconds: 2400.0 },
        DayStat { day: "2026-12-03".into(), seconds: 3600.0 },
        DayStat { day: "2026-12-04".into(), seconds: 1800.0 },
        // Gap on Dec 5
        DayStat { day: "2026-12-12".into(), seconds: 900.0 },
        DayStat { day: "2026-12-13".into(), seconds: 1500.0 },
        // Zero-second entry must not count
        DayStat { day: "2026-12-14".into(), seconds: 0.0 },
    ];

    // If today is 2026-12-14 and nothing recorded today yet, streak ending yesterday (Dec 12-13) = 2
    assert_eq!(compute_streaks(&sample, "2026-12-14"), (2, 4));
    // If today is 2026-12-15 (missed yesterday too), current streak = 0, longest = 4
    assert_eq!(compute_streaks(&sample, "2026-12-15"), (0, 4));

    // Full StatsStore::heatmap query over SQLite
    let tmp = test_tempdir();
    let store = StatsStore::open(tmp.path().join("stats.db"));
    let ts = |y: i32, m: u32, d: u32| -> i64 {
        chrono::NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .timestamp()
    };

    assert!(store.add("v1", "VN A", "a.exe", ts(2025, 11, 10), ts(2025, 11, 10) + 1800, 1800.0, 5.0));
    assert!(store.add("v1", "VN A", "a.exe", ts(2026, 12, 11), ts(2026, 12, 11) + 600, 600.0, 5.0));
    assert!(store.add("v1", "VN A", "a.exe", ts(2026, 12, 12), ts(2026, 12, 12) + 1200, 1200.0, 5.0));
    assert!(store.add("v2", "VN B", "b.exe", ts(2026, 12, 13), ts(2026, 12, 13) + 2400, 2400.0, 5.0));
    assert!(store.add("v2", "VN B", "b.exe", ts(2026, 12, 14), ts(2026, 12, 14) + 3000, 3000.0, 5.0));

    let hm = store.heatmap("2026-01-01", "2026-12-31", "2026-12-14");
    assert_eq!(hm.current_streak, 4);
    assert_eq!(hm.longest_streak, 4);
    assert_eq!(hm.active_days, 4);
    assert!((hm.total_seconds - 7200.0).abs() < 0.01);
    assert_eq!(hm.days.len(), 4);
    assert_eq!(hm.years, vec![2026, 2025]);
}

#[test]
fn test_backup_auto_rotation_and_zip_restore_roundtrip() {
    let tmp = test_tempdir();
    let base = tmp.path();

    // Seed live data (stats.db in WAL mode, games.json, config.json)
    let store = StatsStore::open(base.join("stats.db"));
    let now_ts = Local::now().timestamp();
    assert!(store.add("v100", "Original VN", "orig.exe", now_ts - 600, now_ts, 600.0, 5.0));
    fs::write(
        base.join("games.json"),
        serde_json::to_string_pretty(&json!([{"title": "Original VN", "vndb_id": "v100", "total_seconds": 600.0}]))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        base.join("config.json"),
        serde_json::to_string_pretty(&json!({"theme": "m3e_dark", "idle_seconds": 180})).unwrap(),
    )
    .unwrap();

    // 1. Export portable ZIP backup while WAL DB is open
    let exported = base.join("portable-export.zip");
    let files = create_backup_zip_in(base, &store, &exported).unwrap();
    assert!(files.contains(&"stats.db".to_string()));
    assert!(files.contains(&"games.json".to_string()));
    assert!(files.contains(&"config.json".to_string()));
    assert!(exported.is_file());

    // 2. Auto-rotating daily backups: create 7 days, verify strictly MAX_AUTO_BACKUPS (5) kept
    for day in [
        "2026-12-08",
        "2026-12-09",
        "2026-12-10",
        "2026-12-11",
        "2026-12-12",
        "2026-12-13",
        "2026-12-14",
    ] {
        let created = run_daily_auto_backup_in(base, &store, day).unwrap();
        assert!(created.is_some());
    }
    // Re-running for the same day is a no-op
    assert!(run_daily_auto_backup_in(base, &store, "2026-12-14").unwrap().is_none());

    let status = backup_status_in(base);
    assert_eq!(status.auto_backup_count, MAX_AUTO_BACKUPS);
    assert_eq!(status.last_auto_file.as_deref(), Some("auto-2026-12-14.zip"));
    assert!(status.last_auto_backup.is_some());
    assert!(!base.join("backups").join("auto-2026-12-08.zip").exists());
    assert!(!base.join("backups").join("auto-2026-12-09.zip").exists());
    assert!(base.join("backups").join("auto-2026-12-10.zip").exists());
    prune_auto_backups_in(&base.join("backups"), MAX_AUTO_BACKUPS);

    // 3. Mutate live data after export
    assert!(store.add("v200", "Mutated VN", "mut.exe", now_ts - 300, now_ts, 300.0, 5.0));
    fs::write(
        base.join("games.json"),
        serde_json::to_string_pretty(&json!([{"title": "Mutated VN", "vndb_id": "v200"}])).unwrap(),
    )
    .unwrap();
    fs::write(
        base.join("config.json"),
        serde_json::to_string_pretty(&json!({"theme": "light"})).unwrap(),
    )
    .unwrap();
    assert_eq!(store.count_sessions("2000-01-01", "2099-12-31", None, None), 2);

    // 4. Reject invalid / corrupt ZIP archive without touching live data
    let bad_zip = base.join("bad.zip");
    {
        let f = File::create(&bad_zip).unwrap();
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("stats.db", opts).unwrap();
        zw.write_all(b"not a sqlite file").unwrap();
        zw.finish().unwrap();
    }
    let stage = base.join("bad_stage");
    assert!(validate_and_extract_zip(&bad_zip, &stage).is_err());
    assert!(restore_backup_zip_in(base, &store, &bad_zip).is_err());
    // Live data must remain untouched after failed validation
    assert_eq!(store.count_sessions("2000-01-01", "2099-12-31", None, None), 2);

    // 5. Restore from valid exported ZIP -> creates pre-restore safety backup & restores original state
    let restored = restore_backup_zip_in(base, &store, &exported).unwrap();
    assert_eq!(restored.restored_files.len(), 3);
    let safety_path = restored.safety_backup_path.expect("safety backup created");
    assert!(Path::new(&safety_path).is_file());

    // Verify restored database, games.json, and config.json match original export
    assert_eq!(store.count_sessions("2000-01-01", "2099-12-31", None, None), 1);
    let restored_games: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(base.join("games.json")).unwrap()).unwrap();
    assert_eq!(restored_games[0]["title"], "Original VN");
    let restored_cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(base.join("config.json")).unwrap()).unwrap();
    assert_eq!(restored_cfg["theme"], "m3e_dark");
    assert_eq!(restored_cfg["idle_seconds"], 180);
}

#[test]
fn test_egs_hanahime_append_vs_main_game_and_tsukikage_r18_vs_non_r18() {
    // Case 1: ハナヒメ＊アブソリュート！ (v15727)
    // Append Disc (game=22044, 2015-07-03, 19 votes) vs Main Game (game=20866, 2016-08-26, 179 votes)
    let hanahime_cands = vec![
        EgsCandidate {
            egs_id: "22044".to_string(),
            url: "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=22044".to_string(),
            name: "ハナヒメ＊アブソリュート! アペンドディスク".to_string(),
            release_date: "2015-07-03".to_string(),
            median: Some("60".to_string()),
            count: "19".to_string(),
        },
        EgsCandidate {
            egs_id: "20866".to_string(),
            url: "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=20866".to_string(),
            name: "ハナヒメ＊アブソリュート!".to_string(),
            release_date: "2016-08-26".to_string(),
            median: Some("70".to_string()),
            count: "179".to_string(),
        },
    ];
    let hanahime_targets = vec!["ハナヒメ＊アブソリュート！".to_string()];

    // Main Game wins BOTH with legacy VN-level 2015 date AND release-enriched 2016-08-26!
    let picked_legacy =
        pick_best_egs_candidate_with_r18(&hanahime_cands, &hanahime_targets, "2015-07-03", true)
            .expect("Main game must win even with legacy 2015 date");
    assert_eq!(picked_legacy.egs_id, "20866");

    let picked_enriched =
        pick_best_egs_candidate_with_r18(&hanahime_cands, &hanahime_targets, "2016-08-26", true)
            .expect("Main game must win with enriched 2016-08-26 date");
    assert_eq!(picked_enriched.egs_id, "20866");

    // Case 2: 月影のシミュラクル (v19964)
    // Non-R18 (game=24233, 2016-10-01) vs R18 main edition 月影のシミュラクル -解放の羽- (game=24428, 2017-01-27, 513 votes)
    let tsukikage_cands = vec![
        EgsCandidate {
            egs_id: "24233".to_string(),
            url: "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=24233".to_string(),
            name: "月影のシミュラクル(非18禁)".to_string(),
            release_date: "2016-10-01".to_string(),
            median: Some("75".to_string()),
            count: "14".to_string(),
        },
        EgsCandidate {
            egs_id: "24428".to_string(),
            url: "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=24428".to_string(),
            name: "月影のシミュラクル -解放の羽-".to_string(),
            release_date: "2017-01-27".to_string(),
            median: Some("79".to_string()),
            count: "513".to_string(),
        },
    ];

    // With VNDB release-enriched alias + 2017-01-27
    let tsukikage_enriched_targets = vec![
        "月影のシミュラクル".to_string(),
        "月影のシミュラクル -解放の羽-".to_string(),
    ];
    let picked_tsuki_enriched = pick_best_egs_candidate_with_r18(
        &tsukikage_cands,
        &tsukikage_enriched_targets,
        "2017-01-27",
        true,
    )
    .expect("R18 月影のシミュラクル -解放の羽- must win");
    assert_eq!(picked_tsuki_enriched.egs_id, "24428");

    // Even with only base title + 2016-10-01, non-R18 penalty + vote confidence still prefers 24428!
    let tsukikage_base_targets = vec!["月影のシミュラクル".to_string()];
    let picked_tsuki_base = pick_best_egs_candidate_with_r18(
        &tsukikage_cands,
        &tsukikage_base_targets,
        "2016-10-01",
        true,
    )
    .expect("R18 24428 must beat non-R18 24233 even on base title");
    assert_eq!(picked_tsuki_base.egs_id, "24428");

    // Case 3: Genuine all-ages VN with ONLY a (非18禁) EGS entry still matches cleanly!
    let all_ages_cands = vec![EgsCandidate {
        egs_id: "99001".to_string(),
        url: "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=99001".to_string(),
        name: "星降る夜の約束(非18禁)".to_string(),
        release_date: "2020-04-24".to_string(),
        median: Some("81".to_string()),
        count: "185".to_string(),
    }];
    let all_ages_targets = vec!["星降る夜の約束".to_string()];
    let picked_all_ages = pick_best_egs_candidate_with_r18(
        &all_ages_cands,
        &all_ages_targets,
        "2020-04-24",
        false,
    )
    .expect("Strictly all-ages VN must match its (非18禁) EGS entry");
    assert_eq!(picked_all_ages.egs_id, "99001");

    // Even if has_r18_release is unknown (true default), a lone matching (非18禁) entry still passes threshold
    let picked_all_ages_default = pick_best_egs_candidate_with_r18(
        &all_ages_cands,
        &all_ages_targets,
        "2020-04-24",
        true,
    )
    .expect("Lone all-ages entry must still match when no R18 edition exists");
    assert_eq!(picked_all_ages_default.egs_id, "99001");
}

#[test]
fn test_vndb_release_enrichment_priority_and_r18_detection() {
    // 1. Batch release payload uses rtype=complete and OR-ed vn id filter
    let batch = build_vndb_release_batch_payload(&["v15727".to_string(), "v19964".to_string()], 1);
    assert_eq!(batch["page"], 1);
    assert_eq!(batch["results"], 100);
    assert_eq!(
        batch["filters"],
        json!([
            "and",
            ["rtype", "=", "complete"],
            ["vn", "=", ["or", ["id", "=", "v15727"], ["id", "=", "v19964"]]]
        ])
    );

    // 2. 月影のシミュラクル (v19964): ja+win+R18 complete release (2017-01-27) beats earlier all-ages (2016-10-01),
    // multi-VN bundles, and compilation packs (ヌキコレ).
    let tsuki_releases = vec![
        json!({
            "id": "r47000",
            "title": "Tsukikage no Simulacre",
            "alttitle": "月影のシミュラクル",
            "released": "2016-10-01",
            "minage": 0,
            "platforms": ["win"],
            "languages": [{"lang": "ja", "title": "月影のシミュラクル", "latin": "Tsukikage no Simulacre"}],
            "vns": [{"id": "v19964", "rtype": "complete"}]
        }),
        json!({
            "id": "r48762",
            "title": "Tsukikage no Simulacre -Kaihou no Hane- Limited Edition",
            "alttitle": "月影のシミュラクル -解放の羽- 初回限定版",
            "released": "2017-01-27",
            "minage": 18,
            "platforms": ["win"],
            "languages": [{"lang": "ja", "title": "月影のシミュラクル -解放の羽- 初回限定版", "latin": "Tsukikage no Simulacre -Kaihou no Hane-"}],
            "vns": [{"id": "v19964", "rtype": "complete"}]
        }),
        json!({
            "id": "r64110",
            "title": "Applique Twin Pack",
            "alttitle": "アプリーク ツインパック",
            "released": "2019-01-25",
            "minage": 18,
            "platforms": ["win"],
            "languages": [{"lang": "ja", "title": "アプリーク ツインパック"}],
            "vns": [{"id": "v19964", "rtype": "complete"}, {"id": "v12345", "rtype": "complete"}]
        }),
        json!({
            "id": "r157769",
            "title": "Nukikore vol.101",
            "alttitle": "ヌキコレvol.101",
            "released": "2024-01-01",
            "minage": 18,
            "platforms": ["win"],
            "languages": [{"lang": "ja", "title": "ヌキコレvol.101"}],
            "vns": [{"id": "v19964", "rtype": "complete"}]
        }),
    ];
    let tsuki = select_release_enrichment("v19964", &tsuki_releases);
    assert_eq!(tsuki.preferred_release_date, "2017-01-27");
    assert!(tsuki.has_r18_release);
    assert!(
        tsuki
            .release_aliases
            .iter()
            .any(|a| a == "月影のシミュラクル -解放の羽-"),
        "expected cleaned R18 alias, got {:?}",
        tsuki.release_aliases
    );
    assert!(
        !tsuki.release_aliases.iter().any(|a| a.contains("ヌキコレ") || a.contains("ツインパック")),
        "compilation/bundle aliases must be excluded: {:?}",
        tsuki.release_aliases
    );

    // 3. Strictly all-ages VN (with one null-minage fan patch) -> has_r18_release == false
    let all_ages_releases = vec![
        json!({
            "id": "r10",
            "title": "CLANNAD",
            "alttitle": "クラナド",
            "released": "2004-04-28",
            "minage": 0,
            "platforms": ["win"],
            "languages": [{"lang": "ja", "title": "クラナド"}],
            "vns": [{"id": "v4", "rtype": "complete"}]
        }),
        json!({
            "id": "r11",
            "title": "CLANNAD Fan Patch",
            "released": "2010-01-01",
            "minage": null,
            "platforms": ["win"],
            "languages": [{"lang": "en"}],
            "vns": [{"id": "v4", "rtype": "complete"}]
        }),
    ];
    let clannad = select_release_enrichment("v4", &all_ages_releases);
    assert_eq!(clannad.preferred_release_date, "2004-04-28");
    assert!(!clannad.has_r18_release);

    // 4. Empty releases degrades safely to has_r18_release == true
    let empty = select_release_enrichment("v99999", &[]);
    assert!(empty.preferred_release_date.is_empty());
    assert!(empty.has_r18_release);
}

#[test]
fn test_bangumi_strict_type4_guard_self_heal_bearer_and_auth_backfill() {
    // 1. Strict type == 4 (Games ONLY) enforcement
    assert!(is_bgm_game_subject(&json!({"id": 155757, "type": 4})));
    assert!(!is_bgm_game_subject(&json!({"id": 296754, "type": 3}))); // Music CD
    assert!(!is_bgm_game_subject(&json!({"id": 1, "type": 1}))); // Book
    assert!(!is_bgm_game_subject(&json!({"id": 2, "type": 2}))); // Anime
    assert!(!is_bgm_game_subject(&json!({"id": 3, "type": 6}))); // Real
    assert!(!is_bgm_game_subject(&json!({"id": 4}))); // Missing type

    // 2. Candidate picker hard-rejects music CD (296754, 10.0 / 1 vote) & unrelated 1-vote entries -> None (clean N/A)
    let music_cd = json!({
        "id": 296754,
        "type": 3,
        "name": "恋と恋するユートピア VOCAL CLLECTION",
        "date": "2016-06-24",
        "rating": { "score": 10.0, "total": 1 }
    });
    let unrelated = json!({
        "id": 999999,
        "type": 4,
        "name": "全然関係ない別のゲーム",
        "date": "2016-06-24",
        "rating": { "score": 10.0, "total": 1 }
    });
    let utopia_targets = vec!["恋と恋するユートピア".to_string()];
    assert!(
        pick_best_bgm_candidate(
            &[music_cd.clone(), unrelated.clone()],
            &utopia_targets,
            &[],
            "2016-06-24",
            "2016-06-24"
        )
        .is_none(),
        "Music CD and unrelated 1-vote subjects must be rejected cleanly"
    );

    // When the real R18 game (155757) is present (authed v0 search), it wins decisively
    let real_utopia = json!({
        "id": 155757,
        "type": 4,
        "name": "恋と恋するユートピア",
        "date": "2016-06-24",
        "rating": { "score": 5.8, "total": 53 }
    });
    let utopia_pool = [music_cd, unrelated, real_utopia];
    let picked = pick_best_bgm_candidate(
        &utopia_pool,
        &utopia_targets,
        &[],
        "2016-06-24",
        "2016-06-24",
    )
    .expect("Real game 155757 must win");
    assert_eq!(picked.0["id"], 155757);

    // 月影のシミュラクル: R18 196972 (2017-01-27, 2299 votes) beats non-R18 194343 (2016-10-01, 69 votes)
    let tsuki_non_r18 = json!({
        "id": 194343,
        "type": 4,
        "name": "月影のシミュラクル",
        "date": "2016-10-01",
        "rating": { "score": 6.4, "total": 69 }
    });
    let tsuki_r18 = json!({
        "id": 196972,
        "type": 4,
        "name": "月影のシミュラクル -解放の羽-",
        "date": "2017-01-27",
        "rating": { "score": 6.9, "total": 2299 }
    });
    let tsuki_pool = [tsuki_non_r18, tsuki_r18];
    let tsuki_picked = pick_best_bgm_candidate(
        &tsuki_pool,
        &[
            "月影のシミュラクル".to_string(),
            "月影のシミュラクル -解放の羽-".to_string(),
        ],
        &["月影のシミュラクル".to_string()],
        "2017-01-27",
        "2016-10-01",
    )
    .expect("R18 196972 must win");
    assert_eq!(tsuki_picked.0["id"], 196972);

    // 3. HTML fallback parser hard-rejects Music pages and VOCAL CLLECTION / SOUNDTRACK pages
    let music_html = r#"
        <html><head><title>恋と恋するユートピア VOCAL CLLECTION | Bangumi 番组计划</title></head>
        <body>
            <h1 class="nameSingle"><a href="/subject/296754">恋と恋するユートピア VOCAL CLLECTION</a></h1>
            <div class="global_score"><span class="number" property="v:average">10.0</span></div>
            <p class="rateInfo">Bangumi Music Ranked: <small class="alarm">#999</small></p>
            <span property="v:votes">1</span>
        </body></html>
    "#;
    assert!(parse_bangumi_subject_html(music_html, "296754").is_none());
    assert!(parse_bangumi_subject_html_for_targets(music_html, "296754", &utopia_targets).is_none());

    // 4. Bearer header inclusion when token set & omission when empty
    let h_unauthed = build_bangumi_headers(true, "");
    assert!(h_unauthed.get("authorization").is_none());
    assert!(h_unauthed["user-agent"].to_str().unwrap().contains("HyggerPresence"));
    let h_authed = build_bangumi_headers(true, "secret-test-tok");
    assert_eq!(h_authed["authorization"].to_str().unwrap(), "Bearer secret-test-tok");

    // Empty token verify returns ok=false cleanly without making a network request
    let empty_verify = verify_bangumi_token("   ", 2);
    assert_eq!(empty_verify["ok"], false);
    assert!(!empty_verify["error"].as_str().unwrap().is_empty());

    // 5. Self-healing stale 10.0 / 1 votes entry via merge_vndb (`bangumi_cleared: true`)
    let mut poisoned = json!({
        "title": "恋と恋するユートピア",
        "vndb_id": "v18696",
        "bangumi_id": "296754",
        "bangumi_url": "https://bgm.tv/subject/296754",
        "bangumi_checked_id": "296754",
        "bangumi_rating": "10.0",
        "bangumi_rank": "N/A",
        "bangumi_votes": "1"
    });
    let cleared_info = json!({
        "bangumi_id": "",
        "bangumi_url": "",
        "bangumi_checked_id": "",
        "bangumi_rating": "N/A",
        "bangumi_rank": "N/A",
        "bangumi_votes": "N/A",
        "bangumi_cleared": true,
        "bangumi_cleared_from": "296754",
        "bangumi_checked_authed": false
    });
    assert!(merge_vndb(&mut poisoned, &cleared_info));
    assert_eq!(poisoned["bangumi_id"], "");
    assert_eq!(poisoned["bangumi_url"], "");
    assert_eq!(poisoned["bangumi_checked_id"], "");
    assert_eq!(poisoned["bangumi_rating"], "N/A");
    assert_eq!(poisoned["bangumi_votes"], "N/A");
    assert_eq!(poisoned["bangumi_checked_authed"], false);

    // 6. Smart backfill auth trigger: when bangumi_token is later added, unauthenticated N/A game is re-checked!
    let mut unauthed_na = json!({
        "title": "恋と恋するユートピア",
        "vndb_id": "v18696",
        "developer": "LoveMatic",
        "year": "2016",
        "rating_weighted": "6.50",
        "rating_average": "6.60",
        "vndb_rank": "#8000",
        "vndb_votes": "150",
        "egs_id": "22222",
        "egs_median": "65",
        "egs_average": "63",
        "egs_votes": "104",
        "bangumi_id": "",
        "bangumi_rating": "N/A",
        "bangumi_rank": "N/A",
        "bangumi_votes": "N/A",
        "bangumi_checked_authed": false
    });
    // Without token: already checked unauthed -> skipped
    let p_no_tok = plan_game_backfill_for_site_with_auth(
        &unauthed_na,
        RatingSiteFilter::All,
        true,
        true,
        true,
        false,
        false,
    );
    assert!(!p_no_tok.need_bangumi, "unauthed N/A must not re-loop without token");

    // With token added: automatically scheduled for Bangumi backfill!
    let p_with_tok = plan_game_backfill_for_site_with_auth(
        &unauthed_na,
        RatingSiteFilter::All,
        true,
        true,
        true,
        false,
        true,
    );
    assert!(p_with_tok.need_bangumi, "adding bangumi_token must trigger smart backfill of unauthed N/A");
    assert!(!p_with_tok.need_vndb_meta && !p_with_tok.need_egs);

    // Once checked while authed, do not re-loop
    unauthed_na["bangumi_checked_authed"] = json!(true);
    let p_after_authed = plan_game_backfill_for_site_with_auth(
        &unauthed_na,
        RatingSiteFilter::All,
        true,
        true,
        true,
        false,
        true,
    );
    assert!(!p_after_authed.need_bangumi);

    // 7. store.rs bangumi_token persistence roundtrip (isolated temp config)
    let tmp = test_tempdir();
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = default_config();
    assert_eq!(extract_bangumi_token(&cfg), "");
    cfg["bangumi_token"] = json!("  bgm_tok_roundtrip_123  ");
    cfg["bangumi_username"] = json!("bgmuser");
    cfg["bangumi_nickname"] = json!("BgmNick");
    save_config_to(&cfg_path, &cfg).unwrap();
    let reloaded = load_config_from(&cfg_path);
    assert_eq!(extract_bangumi_token(&reloaded), "bgm_tok_roundtrip_123");
    assert_eq!(reloaded["bangumi_username"], "bgmuser");
    assert_eq!(reloaded["bangumi_nickname"], "BgmNick");
    // Clearing resets back to default empty string cleanly
    let mut cleared_cfg = reloaded;
    cleared_cfg["bangumi_token"] = json!("");
    save_config_to(&cfg_path, &cleared_cfg).unwrap();
    let reloaded_empty = load_config_from(&cfg_path);
    assert_eq!(extract_bangumi_token(&reloaded_empty), "");
}

#[test]
fn test_egs_cache_matcher_version_2_invalidation() {
    let tmp = test_tempdir();
    let cache_path = tmp.path().join("egs_cache.json");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    // Seed legacy v1 cache entries (missing matcher_version and matcher_version: 1)
    let legacy_cache = json!({
        "k_hanahime": {
            "ts": now,
            "matched": true,
            "data": { "egs_id": "22044", "egs_median": "60", "egs_average": "61", "egs_votes": "19" }
        },
        "k_tsukikage": {
            "ts": now,
            "matched": true,
            "matcher_version": 1,
            "data": { "egs_id": "24233", "egs_median": "75", "egs_average": "74", "egs_votes": "14" }
        }
    });
    fs::write(&cache_path, serde_json::to_string_pretty(&legacy_cache).unwrap()).unwrap();

    // Both legacy entries MUST be invalidated (return None)
    assert!(egs_cache_get_in(&cache_path, "k_hanahime").is_none());
    assert!(egs_cache_get_in(&cache_path, "k_tsukikage").is_none());

    // Storing fresh v2 entries writes matcher_version: 2 and reads back cleanly
    egs_cache_put_in(
        &cache_path,
        "k_hanahime",
        &json!({ "egs_id": "20866", "egs_median": "70", "egs_average": "66", "egs_votes": "179" }),
        true,
    );
    let raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cache_path).unwrap()).unwrap();
    assert_eq!(raw["k_hanahime"]["matcher_version"], 2);

    let hit = egs_cache_get_in(&cache_path, "k_hanahime").expect("v2 entry must hit");
    assert_eq!(hit["egs_id"], "20866");
    assert_eq!(hit["egs_votes"], "179");
}

#[test]
fn test_egs_webview_js_helpers_parity_with_rust() {
    let helpers = egs_shared_js_helpers();
    assert!(helpers.contains("egsAppendPenalty"));
    assert!(helpers.contains("egsNonR18Penalty"));
    assert!(helpers.contains("hasR18Release"));
    assert!(helpers.contains("Math.log10"));

    // Run Node directly on the exact embedded EGS WebView2 JS matcher to assert 1:1 parity with Rust!
    let script = format!(
        r#"
{helpers}
const assert = require('assert');
const hCands = [
  {{ gameId: '22044', name: 'ハナヒメ＊アブソリュート! アペンドディスク', releaseDate: '2015-07-03', median: '60', average: '61', count: '19' }},
  {{ gameId: '20866', name: 'ハナヒメ＊アブソリュート!', releaseDate: '2016-08-26', median: '70', average: '66', count: '179' }}
];
assert.strictEqual(pickBestCandidate(hCands, ['ハナヒメ＊アブソリュート！'], '2015-07-03', true)?.gameId, '20866');
assert.strictEqual(pickBestCandidate(hCands, ['ハナヒメ＊アブソリュート！'], '2016-08-26', true)?.gameId, '20866');

const tCands = [
  {{ gameId: '24233', name: '月影のシミュラクル(非18禁)', releaseDate: '2016-10-01', median: '75', average: '74', count: '14' }},
  {{ gameId: '24428', name: '月影のシミュラクル -解放の羽-', releaseDate: '2017-01-27', median: '79', average: '77', count: '513' }}
];
assert.strictEqual(pickBestCandidate(tCands, ['月影のシミュラクル', '月影のシミュラクル -解放の羽-'], '2017-01-27', true)?.gameId, '24428');
assert.strictEqual(pickBestCandidate(tCands, ['月影のシミュラクル'], '2016-10-01', true)?.gameId, '24428');

const aCands = [
  {{ gameId: '99001', name: '星降る夜の約束(非18禁)', releaseDate: '2020-04-24', median: '81', average: '80', count: '185' }}
];
assert.strictEqual(pickBestCandidate(aCands, ['星降る夜の約束'], '2020-04-24', false)?.gameId, '99001');
assert.strictEqual(pickBestCandidate(aCands, ['星降る夜の約束'], '2020-04-24', true)?.gameId, '99001');
console.log('EGS_JS_PARITY_OK');
"#
    );
    let out = std::process::Command::new("node")
        .args(["-e", &script])
        .output()
        .expect("node must be available to verify EGS JS parity");
    assert!(
        out.status.success(),
        "EGS JS parity script failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("EGS_JS_PARITY_OK"));
}

#[test]
#[ignore = "uses live VNDB /kana/release and Bangumi APIs"]
fn live_verify_option_a_four_titles_vndb_release_and_bangumi_guards() {
    let ids = vec![
        "v15727".to_string(),
        "v18696".to_string(),
        "v22152".to_string(),
        "v19964".to_string(),
    ];
    let enriched = fetch_complete_release_enrichment_batch(&ids, None, 15, None, None);

    let cases = [
        ("v15727", "ハナヒメ＊アブソリュート！", "2015-07-03", "2016-08-26", ""),
        ("v18696", "恋と恋するユートピア", "2016-06-24", "2016-06-24", "296754"),
        ("v22152", "恋するココロと魔法のコトバ", "2018-05-25", "2018-05-25", ""),
        ("v19964", "月影のシミュラクル", "2016-10-01", "2017-01-27", ""),
    ];

    println!("=== LIVE OPTION A VERIFICATION TABLE ===");
    for (vid, title, vn_date, expected_pref_date, stale_bgm_id) in cases {
        let rel = enriched
            .get(vid)
            .unwrap_or_else(|| panic!("VNDB /kana/release missing enrichment for {vid}"));
        assert_eq!(
            rel.preferred_release_date, expected_pref_date,
            "{vid} ({title}) preferred release date mismatch"
        );
        assert!(rel.has_r18_release, "{vid} ({title}) expected has_r18_release=true");
        if vid == "v19964" {
            assert!(
                rel.release_aliases
                    .iter()
                    .any(|a| a.contains("解放の羽")),
                "v19964 expected 月影のシミュラクル -解放の羽- alias, got {:?}",
                rel.release_aliases
            );
        }

        let titles = vec![title.to_string()];
        // 1. Unauthenticated v0 search must return clean None (never a music CD or 1-vote mismatch!)
        let v0_unauthed = search_bgm_v0_only(
            &titles,
            &rel.release_aliases,
            &rel.preferred_release_date,
            vn_date,
            "",
            12,
            None,
            None,
        );
        if let Some(ref item) = v0_unauthed {
            assert!(
                is_bgm_game_subject(item),
                "{vid}: v0 search returned non-game subject: {item}"
            );
            let votes = item
                .pointer("/rating/total")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            assert!(
                votes != 1,
                "{vid}: v0 search returned suspicious 1-vote mismatch: {item}"
            );
        }

        // 2. Full unauthenticated fetch_bangumi_with_context (including stale music CD 296754 heal check)
        let bgm_unauthed = fetch_bangumi_with_context(
            &titles,
            &rel.release_aliases,
            &rel.preferred_release_date,
            vn_date,
            stale_bgm_id,
            "",
            12,
            None,
            None,
        );
        assert_ne!(
            bgm_unauthed["bangumi_id"], "296754",
            "{vid}: music CD 296754 must NEVER be returned!"
        );
        assert!(
            !(bgm_unauthed["bangumi_rating"] == "10.0" && bgm_unauthed["bangumi_votes"] == "1"),
            "{vid}: bogus 10.0 / 1 votes must NEVER be returned: {bgm_unauthed}"
        );

        println!(
            "| {vid} | {title} | pref_date={} | has_r18={} | aliases={:?} | v0_unauthed={} | bgm_unauthed=id:{},score:{},votes:{} |",
            rel.preferred_release_date,
            rel.has_r18_release,
            rel.release_aliases,
            v0_unauthed
                .as_ref()
                .map(|v| format!("id={} score={}", v["id"], v["rating"]["score"]))
                .unwrap_or_else(|| "N/A".to_string()),
            bgm_unauthed["bangumi_id"].as_str().unwrap_or(""),
            bgm_unauthed["bangumi_rating"].as_str().unwrap_or("N/A"),
            bgm_unauthed["bangumi_votes"].as_str().unwrap_or("N/A"),
        );
    }
}
