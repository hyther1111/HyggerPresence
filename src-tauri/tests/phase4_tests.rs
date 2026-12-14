use hygger_presence_lib::img_protocol::{
    is_valid_md5, resolve_image_request_in, sniff_image_mime,
};
use hygger_presence_lib::tray::{badged_app_icon_rgba, base_app_icon_rgba, draw_update_badge};
use hygger_presence_lib::vndb;
use hygger_presence_lib::winframe::{
    classify_nchittest, compute_restored_geometry, LogicalRect,
};
use serde_json::json;
use std::fs;
use tauri::http::StatusCode;

#[test]
fn test_winframe_geometry_restore_and_clamping() {
    let area = (0, 0, 1920, 1040);

    // Default when no saved config
    let (w, h, pos, max) = compute_restored_geometry(None, area);
    assert_eq!((w, h), (1120, 780));
    assert_eq!(pos, None);
    assert!(!max);

    // Saved valid geometry on screen
    let saved = json!({ "w": 1280, "h": 820, "x": 100, "y": 80, "max": true });
    let (w, h, pos, max) = compute_restored_geometry(Some(&saved), area);
    assert_eq!((w, h), (1280, 820));
    assert_eq!(pos, Some((100, 80)));
    assert!(max);

    // Too small dimensions fall back to default
    let too_small = json!({ "w": 500, "h": 400, "x": 50, "y": 50, "max": false });
    let (w, h, pos, max) = compute_restored_geometry(Some(&too_small), area);
    assert_eq!((w, h), (1120, 780));
    assert_eq!(pos, Some((50, 50)));
    assert!(!max);

    // Off-screen saved position is discarded (< 300x200 visible)
    let offscreen = json!({ "w": 1120, "h": 780, "x": 2500, "y": 1500, "max": false });
    let (_, _, pos, _) = compute_restored_geometry(Some(&offscreen), area);
    assert_eq!(pos, None);
}

#[test]
fn test_winframe_nchittest_dpi_borders_and_skip_rects() {
    let skip = vec![
        LogicalRect { x: 16.0, y: 6.0, w: 28.0, h: 24.0 }, // burger
        LogicalRect { x: 1080.0, y: 5.0, w: 32.0, h: 26.0 }, // close
    ];

    // 125% DPI (ratio = 1.25), window 1400x975 physical (1120x780 logical)
    // Corners & edges when normal
    assert_eq!(classify_nchittest(2, 2, 1400, 975, 1.25, false, 38, 8.0, &skip), 13); // HTTOPLEFT
    assert_eq!(classify_nchittest(1395, 2, 1400, 975, 1.25, false, 38, 8.0, &skip), 14); // HTTOPRIGHT
    assert_eq!(classify_nchittest(2, 970, 1400, 975, 1.25, false, 38, 8.0, &skip), 16); // HTBOTTOMLEFT
    assert_eq!(classify_nchittest(1395, 970, 1400, 975, 1.25, false, 38, 8.0, &skip), 17); // HTBOTTOMRIGHT
    assert_eq!(classify_nchittest(500, 3, 1400, 975, 1.25, false, 38, 8.0, &skip), 12); // HTTOP
    assert_eq!(classify_nchittest(500, 972, 1400, 975, 1.25, false, 38, 8.0, &skip), 15); // HTBOTTOM
    assert_eq!(classify_nchittest(3, 500, 1400, 975, 1.25, false, 38, 8.0, &skip), 10); // HTLEFT
    assert_eq!(classify_nchittest(1397, 500, 1400, 975, 1.25, false, 38, 8.0, &skip), 11); // HTRIGHT

    // Titlebar drag area -> HTCAPTION (2)
    assert_eq!(classify_nchittest(400, 20, 1400, 975, 1.25, false, 38, 8.0, &skip), 2);

    // Burger button hit rect (logical 16..44 -> physical 20..55) -> HTCLIENT (1)
    assert_eq!(classify_nchittest(30, 18, 1400, 975, 1.25, false, 38, 8.0, &skip), 1);

    // Close button hit rect (logical 1080..1112 -> physical 1350..1390) -> HTCLIENT (1)
    assert_eq!(classify_nchittest(1370, 20, 1400, 975, 1.25, false, 38, 8.0, &skip), 1);

    // Maximized: top-left edge is no longer HTTOPLEFT; top bar returns HTCAPTION
    assert_eq!(classify_nchittest(2, 2, 1400, 975, 1.25, true, 38, 8.0, &skip), 2);

    // Body below title bar -> HTCLIENT (1)
    assert_eq!(classify_nchittest(400, 200, 1400, 975, 1.25, false, 38, 8.0, &skip), 1);
}

#[test]
fn test_tray_icon_decoding_and_update_badge() {
    let (base, w, h) = base_app_icon_rgba();
    assert_eq!((w, h), (32, 32));
    assert_eq!(base.len(), 32 * 32 * 4);

    let (badged, bw, bh) = badged_app_icon_rgba();
    assert_eq!((bw, bh), (32, 32));
    assert_ne!(base, badged);

    // Verify red badge center pixel in bottom-right corner (~25, 25) is #e5484d
    let clean = vec![0u8; 32 * 32 * 4];
    let dot_only = draw_update_badge(&clean, 32, 32);
    let idx = (25 * 32 + 25) * 4;
    assert_eq!(dot_only[idx], 229);
    assert_eq!(dot_only[idx + 1], 72);
    assert_eq!(dot_only[idx + 2], 77);
    assert_eq!(dot_only[idx + 3], 255);
}

#[test]
fn test_img_protocol_routes_and_security() {
    assert!(is_valid_md5("0123456789abcdef0123456789abcdef"));
    assert!(!is_valid_md5("../etc/passwd"));
    assert!(!is_valid_md5("short"));

    assert_eq!(sniff_image_mime(b"\x89PNG\r\n\x1a\nxxxx", None), "image/png");
    assert_eq!(sniff_image_mime(b"\xFF\xD8\xFF\xE0xxxx", None), "image/jpeg");
    assert_eq!(sniff_image_mime(b"RIFF\x00\x00\x00\x00WEBP", None), "image/webp");

    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::tempdir_in(&base).unwrap();
    let cover_dir = tmp.path().join("covers");
    let thumb_dir = tmp.path().join("thumbs");
    fs::create_dir_all(&cover_dir).unwrap();
    fs::create_dir_all(&thumb_dir).unwrap();

    // 1. /app-icon returns 200 image/png
    let resp = resolve_image_request_in(&cover_dir, &thumb_dir, "/app-icon", None);
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "image/png");
    assert!(resp.body().starts_with(b"\x89PNG\r\n\x1a\n"));

    // 2. Invalid cover MD5 rejected with 400
    let bad = resolve_image_request_in(&cover_dir, &thumb_dir, "/cover/..%2fsecret", None);
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // 3. Real cached cover served directly from disk
    let test_url = "https://example.invalid/hygger_phase4_test_cover.png";
    let digest = format!("{:x}", md5::compute(test_url.as_bytes()));
    let png_bytes = {
        let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([91, 141, 239, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    };
    let cache_path = vndb::cover_cache_file_in(&cover_dir, test_url);
    fs::write(&cache_path, &png_bytes).unwrap();

    let cover_resp =
        resolve_image_request_in(&cover_dir, &thumb_dir, &format!("/cover/{digest}"), None);
    assert_eq!(cover_resp.status(), StatusCode::OK);
    assert_eq!(cover_resp.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(cover_resp.body(), &png_bytes);

    // 4. Local screenshot via /shot?path=... and on-demand thumbnail via /thumb/<md5>?path=...
    let shot_path = tmp.path().join("shot.png");
    fs::write(&shot_path, &png_bytes).unwrap();
    let q = format!("path={}", urlencoding::encode(&shot_path.to_string_lossy()));
    let shot_resp = resolve_image_request_in(&cover_dir, &thumb_dir, "/shot", Some(&q));
    assert_eq!(shot_resp.status(), StatusCode::OK);
    assert_eq!(shot_resp.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(shot_resp.body(), &png_bytes);

    let thumb_q = format!(
        "path={}&w=64&h=64",
        urlencoding::encode(&shot_path.to_string_lossy())
    );
    let thumb_resp = resolve_image_request_in(
        &cover_dir,
        &thumb_dir,
        &format!("/thumb/{digest}"),
        Some(&thumb_q),
    );
    assert_eq!(thumb_resp.status(), StatusCode::OK);
    assert_eq!(thumb_resp.headers().get("content-type").unwrap(), "image/png");
    assert!(thumb_resp.body().starts_with(b"\x89PNG\r\n\x1a\n"));

    // Non-image files are rejected
    let txt_path = tmp.path().join("secret.txt");
    fs::write(&txt_path, b"nope").unwrap();
    let bad_q = format!("path={}", urlencoding::encode(&txt_path.to_string_lossy()));
    let denied = resolve_image_request_in(&cover_dir, &thumb_dir, "/shot", Some(&bad_q));
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
}

#[cfg(windows)]
#[test]
fn test_subclass_chaining_single_instance_and_winframe() {
    use hygger_presence_lib::{single_instance, winframe};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WM_NCCALCSIZE,
        WS_OVERLAPPEDWINDOW,
    };

    let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let title: Vec<u16> = "HP_SubclassTest\0".encode_utf16().collect();
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            200,
            200,
            None,
            None,
            None,
            None,
        )
        .expect("CreateWindowExW failed")
    };
    let hwnd_raw = hwnd.0 as isize;

    let woke = Arc::new(AtomicBool::new(false));
    let woke_clone = Arc::clone(&woke);
    assert!(single_instance::install_wake_listener(hwnd_raw, move || {
        woke_clone.store(true, Ordering::SeqCst);
    }));
    assert!(winframe::install_winframe(hwnd_raw, 36));

    // Dispatch wake message: must pass through winframe -> single_instance
    let wake_msg = single_instance::show_window_message();
    assert_ne!(wake_msg, 0);
    unsafe {
        SendMessageW(hwnd, wake_msg, WPARAM(0), LPARAM(0));
    }
    assert!(woke.load(Ordering::SeqCst));

    // Dispatch WM_NCCALCSIZE(0, 0): must be handled cleanly by winframe returning 0
    let res = unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, WPARAM(0), LPARAM(0)) };
    assert_eq!(res.0, 0);

    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

#[test]
fn test_custom_cover_save_and_local_cover_protocol() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::tempdir_in(&base).unwrap();
    let custom_dir = tmp.path().join("custom");
    let cover_dir = tmp.path().join("covers");
    let thumb_dir = tmp.path().join("thumbs");
    fs::create_dir_all(&cover_dir).unwrap();
    fs::create_dir_all(&thumb_dir).unwrap();

    // Empty and invalid image bytes must be rejected cleanly
    assert!(vndb::save_custom_cover_in(&custom_dir, b"").is_err());
    assert!(vndb::save_custom_cover_in(&custom_dir, b"not an image").is_err());

    // Valid PNG cover saves to custom_dir and serves with Cache-Control: no-store
    let png_bytes = {
        let img = image::RgbaImage::from_pixel(24, 38, image::Rgba([182, 157, 248, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    };
    let saved = vndb::save_custom_cover_in(&custom_dir, &png_bytes).unwrap();
    assert!(saved.is_file());
    assert_eq!(saved.extension().and_then(|e| e.to_str()), Some("png"));

    let q = format!("path={}", urlencoding::encode(&saved.to_string_lossy()));
    let resp = resolve_image_request_in(&cover_dir, &thumb_dir, "/local-cover", Some(&q));
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(resp.headers().get("cache-control").unwrap(), "no-store");
    assert_eq!(resp.body(), &png_bytes);
}

#[test]
fn test_egs_cloudflare_challenge_detection() {
    use hygger_presence_lib::ratings::is_cloudflare_challenge;

    assert!(is_cloudflare_challenge(403, None, ""));
    assert!(is_cloudflare_challenge(429, None, ""));
    assert!(is_cloudflare_challenge(503, None, ""));
    assert!(is_cloudflare_challenge(522, None, ""));
    assert!(is_cloudflare_challenge(200, Some("challenge"), "<html></html>"));
    assert!(is_cloudflare_challenge(
        200,
        None,
        "<html><title>Just a moment...</title><script src='/cdn-cgi/challenge-platform/h/b'></script></html>"
    ));
    assert!(is_cloudflare_challenge(
        200,
        None,
        "<html><head><title>Attention Required! | Cloudflare</title></head></html>"
    ));
    assert!(!is_cloudflare_challenge(
        200,
        None,
        "<table><tr><th>id</th><th>gamename</th></tr><tr><td>1</td><td>Test VN</td></tr></table>"
    ));
}

#[test]
fn test_engine_session_never_exceeds_total() {
    use hygger_presence_lib::detector::SystemEnv;
    use hygger_presence_lib::discord_rpc::{ActivityPayload, RpcConnection, RpcConnector};
    use hygger_presence_lib::emulators::EmulatorMatchInfo;
    use hygger_presence_lib::engine::Engine;
    use hygger_presence_lib::winapi::ProcEntry;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct MockEnv {
        focused: AtomicBool,
    }
    impl SystemEnv for MockEnv {
        fn snapshot_processes(&self) -> Arc<Vec<ProcEntry>> {
            Arc::new(vec![ProcEntry {
                pid: 4242,
                ppid: 1,
                name_lower: "vn.exe".to_string(),
            }])
        }
        fn process_exe(&self, pid: u32) -> Option<PathBuf> {
            (pid == 4242).then(|| PathBuf::from(r"C:\Games\TestVN\vn.exe"))
        }
        fn cached_proc_name(&self, pid: u32) -> String {
            if pid == 4242 { "vn.exe".into() } else { "other.exe".into() }
        }
        fn get_foreground_pid(&self) -> Option<u32> {
            Some(if self.focused.load(Ordering::SeqCst) { 4242 } else { 9999 })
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
            pid == 4242
        }
        fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
            let t = raw.trim();
            (!t.is_empty()).then(|| PathBuf::from(t))
        }
    }

    struct DummyConn;
    impl RpcConnection for DummyConn {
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
    struct DummyConnector;
    impl RpcConnector for DummyConnector {
        fn connect(&self, _client_id: &str) -> Result<Box<dyn RpcConnection>, String> {
            Ok(Box::new(DummyConn))
        }
    }

    let env = Arc::new(MockEnv {
        focused: AtomicBool::new(true),
    });
    let mut eng = Engine::with_backends(
        String::new(),
        json!({}),
        json!({}),
        json!({}),
        None,
        Some(300.0),
        true,
        env.clone(),
        Arc::new(DummyConnector),
    );
    eng.presence_enabled = false;
    eng.games = vec![json!({
        "exe": r"C:\Games\TestVN\vn.exe",
        "title": "Test VN",
        "original": "Test VN",
        "vndb_id": "v1",
        "total_seconds": 0.0
    })];

    // 1. Read for 88 seconds
    eng.tick_at(1000.0);
    eng.tick_at(1088.0);
    assert!((eng.session_seconds - 88.0).abs() < 0.01);
    assert!(eng.total_seconds >= eng.session_seconds);

    // 2. Pause (banks 88s into game["total_seconds"])
    env.focused.store(false, Ordering::SeqCst);
    eng.tick_at(1088.0);
    assert!((eng.session_seconds - 88.0).abs() < 0.01);
    assert!((eng.total_seconds - 88.0).abs() < 0.01);

    // 3. Simulate deleting 33s of sessions from Stats (total drops from 88s -> 55s)
    eng.games[0]["total_seconds"] = json!(55.0);
    eng.sync_session_bounds();
    eng.sample_clock(Some(1090.0));
    assert!(
        eng.total_seconds >= eng.session_seconds,
        "total {} must be >= session {}",
        eng.total_seconds,
        eng.session_seconds
    );
    assert!((eng.session_seconds - 55.0).abs() < 0.01);
    assert!((eng.total_seconds - 55.0).abs() < 0.01);

    let snap = eng.state_snapshot();
    assert!(snap.total_seconds >= snap.session_seconds);
    let vars = eng.var_map(&eng.games[0], "Paused");
    assert_eq!(vars.get("session_time").map(String::as_str), Some("55s"));
    assert_eq!(vars.get("total_time").map(String::as_str), Some("55s"));

    // 4. Resume reading and flush open segment cleanly
    env.focused.store(true, Ordering::SeqCst);
    eng.tick_at(1100.0);
    eng.tick_at(1120.0);
    let _ = eng.flush_open_segment(Some(1120.0));
    assert!(eng.total_seconds >= eng.session_seconds);
    assert!((eng.session_seconds - 75.0).abs() < 0.01);
    assert!((eng.total_seconds - 75.0).abs() < 0.01);
}

#[test]
fn test_cover_upload_url_helpers_and_token_precedence() {
    assert_eq!(
        vndb::ensure_raw_image_url("https://files.hyther.net/i/abcdef012345.png"),
        "https://files.hyther.net/i/abcdef012345.png?raw=1"
    );
    assert_eq!(
        vndb::ensure_raw_image_url("https://files.hyther.net/i/abcdef012345.png?raw=1"),
        "https://files.hyther.net/i/abcdef012345.png?raw=1"
    );
    assert_eq!(
        vndb::ensure_raw_image_url("https://t.vndb.org/cv/12/3456.jpg"),
        "https://t.vndb.org/cv/12/3456.jpg"
    );
    assert_eq!(
        vndb::resolve_cover_upload_token(Some("  img_override_tok  ")).as_deref(),
        Some("img_override_tok")
    );
    // Empty or invalid bytes fail fast before any network call
    assert!(vndb::upload_custom_cover(b"", "a.png", Some("tok"), None).is_err());
    assert!(vndb::upload_custom_cover(b"not-a-png", "a.png", Some("tok"), None).is_err());
}

#[test]
fn test_egs_normalization_dice_matching_html_parsing_and_cache() {
    use hygger_presence_lib::egs_webview::build_egs_scraper_script;
    use hygger_presence_lib::ratings::{
        build_egs_queries, date_match_score, dice_similarity, egs_cache_get_in, egs_cache_key,
        egs_cache_put_in, normalize_egs_query, parse_egs_detail_html, parse_egs_search_html,
        pick_best_egs_candidate, split_title_and_subtitle, strip_edition_suffix, to_half_width,
    };

    assert_eq!(to_half_width("ＫＩＳＳ　Ⅲ　２０２６"), "KISS III 2026");
    assert_eq!(
        strip_edition_suffix("サンプルゲーム 初回限定版"),
        "サンプルゲーム"
    );
    assert_eq!(
        strip_edition_suffix("Test Novel Memorial Edition"),
        "Test Novel"
    );
    assert_eq!(
        split_title_and_subtitle(
            "彼女が俺にくれたもの。俺が彼女にあげるもの。 ～KISS My Darling:めちゃ婚case3～"
        ),
        vec![
            "彼女が俺にくれたもの。俺が彼女にあげるもの。".to_string(),
            "KISS My Darling:めちゃ婚case3".to_string()
        ]
    );
    assert!(normalize_egs_query("36.5°Cの恋（限定版）").contains("36.5℃"));

    let titles = vec![
        "彼女が俺にくれたもの。俺が彼女にあげるもの。 ～KISS My Darling:めちゃ婚case3～".to_string(),
        "Kanojo ga Ore ni Kureta Mono.".to_string(),
    ];
    let queries = build_egs_queries(&titles);
    assert!(!queries.is_empty() && queries.len() <= 3);

    assert!((dice_similarity("WHITE ALBUM2", "ＷＨＩＴＥ　ＡＬＢＵＭ２") - 1.0).abs() < 1e-6);
    assert_eq!(date_match_score("2014-07-25", "2014-07-25"), 3);
    assert_eq!(date_match_score("2014-07-25", "2014-07"), 2);
    assert_eq!(date_match_score("2014-07-25", "2014"), 1);
    assert_eq!(date_match_score("2014-07-25", "2016-01-01"), -1);

    let search_html = r#"
    <div id="result">
      <table>
        <tr><th>ゲーム名</th><th>ブランド</th><th>発売日</th><th>中央値</th><th>平均</th><th>データ数</th></tr>
        <tr>
          <td><a href="game.php?game=19823">彼女が俺にくれたもの。俺が彼女にあげるもの。 ～KISS My Darling:めちゃ婚case3～<div class="tooltip">extra tooltip noise</div></a></td>
          <td>Onomatope*</td>
          <td>2014-07-25</td>
          <td>75</td>
          <td>74</td>
          <td>312</td>
        </tr>
        <tr>
          <td><a href="game.php?game=99999">彼女が俺にくれたもの。 ダウンロード版</a></td>
          <td>Onomatope*</td>
          <td>2017-02-10</td>
          <td>60</td>
          <td>60</td>
          <td>12</td>
        </tr>
      </table>
    </div>
    "#;
    let candidates = parse_egs_search_html(search_html);
    assert_eq!(candidates.len(), 2);
    assert!(!candidates[0].name.contains("extra tooltip noise"));
    assert_eq!(candidates[0].egs_id, "19823");
    assert_eq!(candidates[0].release_date, "2014-07-25");
    assert_eq!(candidates[0].median.as_deref(), Some("75"));
    assert_eq!(candidates[0].count, "312");

    let best = pick_best_egs_candidate(&candidates, &titles, "2014-07-25").unwrap();
    assert_eq!(best.egs_id, "19823");

    let detail_html = r#"
    <table>
      <tr id="median"><th>中央値</th><td>76</td></tr>
      <tr id="average"><th>平均値</th><td>74.8</td></tr>
      <tr id="count"><th>データ数</th><td>320</td></tr>
    </table>
    "#;
    let detail = parse_egs_detail_html(detail_html);
    assert_eq!(detail.median.as_deref(), Some("76"));
    assert_eq!(detail.average.as_deref(), Some("74.8"));
    assert_eq!(detail.count.as_deref(), Some("320"));

    // Verify local EGS ratings cache read/write roundtrip
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_tmp");
    fs::create_dir_all(&base).unwrap();
    let tmp = tempfile::tempdir_in(&base).unwrap();
    let cache_file = tmp.path().join("egs_cache.json");
    let key = egs_cache_key(&titles, "2014-07-25", "");
    assert!(egs_cache_get_in(&cache_file, &key).is_none());
    let payload = json!({
        "egs_id": "19823",
        "egs_median": "76",
        "egs_average": "74.8",
        "egs_votes": "320",
        "egs_rank": "N/A"
    });
    egs_cache_put_in(&cache_file, &key, &payload, true);
    assert_eq!(egs_cache_get_in(&cache_file, &key), Some(payload));

    // Verify generated WebView2 scraper script includes required markers & selectors
    let script = build_egs_scraper_script(&titles, "2014-07-25", &queries, "");
    assert!(script.contains("#result table tr"));
    assert!(script.contains("#median > td"));
    assert!(script.contains("#average > td"));
    assert!(script.contains("#count > td"));
    assert!(script.contains("credentials: 'include'"));
    assert!(script.contains("__HYGGER_EGS_DONE__:"));
}

#[test]
fn test_tray_popup_position_clamping_above_taskbar() {
    use hygger_presence_lib::tray::clamp_popup_position;

    // Work area: 1920x1040 (40px bottom taskbar on 1920x1080 screen)
    let work = (0, 0, 1920, 1040);
    let win = (284, 236);

    // Clicking tray icon at bottom-right (1860, 1060) must open above taskbar & stay inside right edge
    let (x, y) = clamp_popup_position((1860, 1060), win, work);
    assert!(x >= 6 && x + win.0 <= 1920 - 6, "x={x} out of bounds");
    assert!(y >= 6 && y + win.1 <= 1040 - 6, "y={y} must sit above taskbar");

    // Clicking near top-left (20, 20) flips cleanly below cursor & clamps inside left edge
    let (x2, y2) = clamp_popup_position((20, 20), win, work);
    assert_eq!(x2, 6);
    assert!(y2 >= 20 && y2 + win.1 <= 1040 - 6);
}
