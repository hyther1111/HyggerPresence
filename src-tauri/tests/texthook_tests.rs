//! Comprehensive v2.4.6 Text Hook & i18n parity verification suite.

use hygger_presence_lib::backup::{create_backup_zip_in, restore_backup_zip_in};
use hygger_presence_lib::stats::StatsStore;
use hygger_presence_lib::store::default_config;
use hygger_presence_lib::texthook::build_auto_copy_payload;
use hygger_presence_lib::texthook::config::{
    classify_wow64_machines, detect_process_arch, load_profiles_from, normalize_auto_copy_lines,
    route_binaries, save_profiles_to, upsert_game_profile_in_list, GameHookProfile,
    HookHostSettings, ProcessArch, SavedThreadMatcher, TextHookSettings, CODEPAGE_BIG5,
    CODEPAGE_GBK, CODEPAGE_LATIN1, CODEPAGE_SHIFT_JIS, CODEPAGE_UTF8,
};
use hygger_presence_lib::texthook::filters::{
    apply_filter_chain, dedup_char_repeat, dedup_line_repeat, dedup_prefix_grow,
    dedup_sentence_repeat, dedup_suffix_shrink, default_text_filters, extract_brackets_only,
    filter_ascii_punct, filter_control_chars, filter_digits, filter_enabled, filter_latin_letters,
    filter_line_breaks, filter_non_shift_jis, filter_remove_spaces, normalize_filter_chain,
    strip_html_tags, strip_ruby_braces, string_replace, truncate_lines, unicode_normalize,
    validate_regex_pattern, FilterKind, ReplaceRule, TextFilterRule, ALL_FILTER_KINDS,
};
use hygger_presence_lib::texthook::history::{
    append_history_line, clear_history_file, export_history_to_txt, extend_history_line,
    format_last_n_from_file,
    history_file_in, read_history_page_from_file, safe_game_id, BurstGuard,
};
use hygger_presence_lib::texthook::host_worker::{
    build_luna_settings_params, build_luna_settings_params_from_host, CThreadParam,
};
use hygger_presence_lib::texthook::installer::{
    extract_lunahook_from_zip, extract_lunahook_from_zip_with_limit, inspect_runtime_in,
    match_required_zip_entry, sha256_hex, uninstall_runtime_in, validate_lunahook_asset,
    verify_lunahook_archive_digest, RuntimeInstallStatus, MAX_LUNA_ARCHIVE_BYTES,
    MAX_LUNA_UNPACKED_BYTES, REQUIRED_RUNTIME_FILES,
};
use hygger_presence_lib::texthook::jiten::{
    fetch_jiten_for_game_in, load_jiten_cache, lookup_cache_entry, parse_by_link_id_response,
    parse_deck_detail_response, parse_search_decks_response, save_jiten_cache, select_best_deck,
    store_cache_entry, JitenCacheFile, JitenLookupResult, JITEN_CACHE_TTL_SECONDS,
};
use hygger_presence_lib::texthook::pipeline::{
    clean_text_line, cleanup_whitespace, collapse_repeated_chars, exceeds_max_output_len,
    pre_cleanup_hard_cap, truncate_head_chars, truncate_tail_chars, HistoryBuffer, LineAction,
    LineDeduplicator, PipelineConfig, SignatureMatch, ThreadCoalescer, ThreadKey, ThreadSignature,
    DEFAULT_MAX_HISTORY_LINES,
};
use hygger_presence_lib::texthook::stats::{
    clamp_cn_ratio, compute_progress_metrics, compute_reading_speed_cph, count_jiten_chars,
    hash_normalized_line, normalize_for_counting, HookGameStatsRow, HookLogBuffer, ProgressMode,
    ReadingAnalyticsTracker, SkipDetector, DEFAULT_CN_RATIO, MAX_HOOK_LOG_ENTRIES,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;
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

fn make_fake_pe(tag: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 128];
    bytes[0] = b'M';
    bytes[1] = b'Z';
    let copy_len = tag.len().min(64);
    bytes[64..64 + copy_len].copy_from_slice(&tag[..copy_len]);
    bytes
}

#[test]
fn whitespace_options_are_independent() {
    let raw = "「へぇ……じゃないでしょッ！ 自分でおかし\nいこと言ってることに気づきなさいよッ！」";
    for (merge, spaces, expected) in [
        (false, false, raw.to_owned()),
        (true, false, raw.replace('\n', "")),
        (false, true, raw.replace(' ', "")),
        (true, true, raw.replace([' ', '\n'], "")),
    ] {
        let cfg = PipelineConfig { merge_line_breaks: merge, remove_spaces: spaces, ..Default::default() };
        assert_eq!(cleanup_whitespace(raw, merge, spaces), expected);
        assert_eq!(clean_text_line(raw, &cfg), expected);
        assert_eq!(cleanup_whitespace(" \t\r\n　\u{a0}", merge, spaces), "");
    }
    for sep in ["\r\n", "\r", "\n", "\u{2028}", "\u{2029}"] {
        assert_eq!(cleanup_whitespace(&format!("Hello{sep}world{sep}猫{sep}。"), true, false), "Hello world猫。");
        assert_eq!(cleanup_whitespace(&format!(" 甲 {sep}\t乙 "), false, true), format!("甲{sep}乙"));
    }
    assert_eq!(cleanup_whitespace("俺の HP は 50", false, true), "俺のHPは50");
    assert_eq!(cleanup_whitespace("　 A\t \u{a0}　B  2 , ３　", false, true), "A B 2,３");
    assert_eq!(cleanup_whitespace("Hello \r\n\t world", true, true), "Hello world");
}

#[test]
fn legacy_cleanup_defaults_and_roundtrip() {
    let mut legacy = TextHookSettings::default().to_value();
    for field in ["merge_line_breaks", "remove_spaces"] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    let mut settings: TextHookSettings = serde_json::from_value(legacy.clone()).unwrap();
    assert!(!settings.merge_line_breaks && !settings.remove_spaces);
    assert_eq!(TextHookSettings::from_config(&json!({"texthook":legacy})), settings);
    settings.remove_spaces = true;
    assert_eq!(TextHookSettings::from_config(&json!({"texthook":settings.to_value()})), settings);
}

#[test]
fn test_thread_coalescer_debounce_and_flush() {
    let mut coalescer = ThreadCoalescer::new();
    let t1 = ThreadKey {
        pid: 1001,
        addr: 0x401000,
        ctx: 0x11,
        ctx2: 0,
    };
    let t2 = ThreadKey {
        pid: 1001,
        addr: 0x402000,
        ctx: 0x22,
        ctx2: 0,
    };

    // Character-by-character VN emissions arriving every 30ms.
    coalescer.push_chunk(t1, "こ", 100);
    coalescer.push_chunk(t1, "ん", 130);
    coalescer.push_chunk(t1, "に", 160);
    coalescer.push_chunk(t1, "ち", 190);
    coalescer.push_chunk(t1, "は", 220);

    // Separate thread emits a line later.
    coalescer.push_chunk(t2, "メニュー", 350);

    // At t=410ms (190ms after t1's last chunk), debounce (200ms) has not elapsed yet.
    assert!(coalescer.collect_due(410, 200).is_empty());

    // At t=420ms (200ms after t1's last chunk), t1 flushes while t2 remains pending.
    let due = coalescer.collect_due(420, 200);
    assert_eq!(due, vec![(t1, "こんにちは".to_string())]);
    assert_eq!(coalescer.pending_count(), 1);

    // At t=550ms, t2 flushes cleanly.
    let due2 = coalescer.collect_due(550, 200);
    assert_eq!(due2, vec![(t2, "メニュー".to_string())]);
    assert_eq!(coalescer.pending_count(), 0);

    // Growing-prefix re-emission engines ("おは" -> "おはよ" -> "おはよう") should not duplicate prefixes.
    coalescer.push_chunk(t1, "おは", 1000);
    coalescer.push_chunk(t1, "おはよ", 1040);
    coalescer.push_chunk(t1, "おはよう", 1080);
    let flushed = coalescer.collect_due(1300, 200);
    assert_eq!(flushed, vec![(t1, "おはよう".to_string())]);
}

#[test]
fn test_repeated_character_dedup_and_duplicate_line_suppression() {
    // Classic 2x and 3x VN repeated-character artifacts.
    assert_eq!(collapse_repeated_chars("ここんんににちちはは"), "こんにちは");
    assert_eq!(
        collapse_repeated_chars("こここんんんにににちちちははは"),
        "こんにちは"
    );
    assert_eq!(
        collapse_repeated_chars("「ここんんににちちはは」"),
        "「こんにちは」"
    );
    assert_eq!(
        collapse_repeated_chars("「「ここんんににちちはは」」"),
        "「こんにちは」"
    );
    assert_eq!(collapse_repeated_chars("HHeelllloo"), "Hello");

    // Back-to-back duplicated whole phrase.
    assert_eq!(
        collapse_repeated_chars("おはようございます！おはようございます！"),
        "おはようございます！"
    );

    // Normal prose with natural double letters MUST NOT be corrupted.
    assert_eq!(collapse_repeated_chars("こんにちは"), "こんにちは");
    assert_eq!(collapse_repeated_chars("ああ、そうだね"), "ああ、そうだね");
    assert_eq!(
        collapse_repeated_chars("Hello, bookkeeper!"),
        "Hello, bookkeeper!"
    );
    assert_eq!(collapse_repeated_chars("すごいっ！！"), "すごいっ！！");

    // Control characters, CRLF, zero-width chars, excess blank lines.
    let cfg = PipelineConfig::default();
    let dirty = "\u{FEFF}\x01ここんんににちちはは\r\n\r\n\r\n\u{200B}せせかかいぃ\x07  ";
    let cleaned = clean_text_line(dirty, &cfg);
    assert_eq!(cleaned, "こんにちは\n\nせせかかいぃ");

    // Toggle off repeated-char dedup.
    let mut no_dedup = cfg.clone();
    no_dedup.dedup_repeated_chars = false;
    assert_eq!(
        clean_text_line("ここんんににちちはは", &no_dedup),
        "ここんんににちちはは"
    );

    // Consecutive duplicate line suppression.
    let mut dedup = LineDeduplicator::new();
    assert_eq!(
        dedup.process("ここんんににちちはは", &cfg),
        Some("こんにちは".to_string())
    );
    assert_eq!(dedup.process("こんにちは", &cfg), None);
    assert_eq!(
        dedup.process("次のセリフ", &cfg),
        Some("次のセリフ".to_string())
    );
    assert_eq!(
        dedup.process("こんにちは", &cfg),
        Some("こんにちは".to_string())
    );
}

#[test]
fn embed_krkr_z_captures_and_clean_kirikiri_z_agree() {
    let captures = [
        (
            "「それとも、プレレゼゼンントトをを無無下下ににすすするるっってていいううのの？？」」",
            "「それとも、プレゼントを無下にするっていうの？」",
        ),
        (
            "「そういうわわけけ、、どどううししてててもも納納得得ででききなないいなならら、、こここれれががアアタタシシかかららののククリリススママススププレレゼゼンントトっっててこここととににししてて♪♪」」",
            "「そういうわけ、どうしても納得できないなら、これがアタシからのクリスマスプレゼントってことにして♪」",
        ),
    ];
    for merge_line_breaks in [false, true] {
        for remove_spaces in [false, true] {
            let mut cfg = PipelineConfig {
                merge_line_breaks,
                remove_spaces,
                ..Default::default()
            };
            for (raw, clean) in captures {
                assert_eq!(clean_text_line(raw, &cfg), clean);
                assert_eq!(clean_text_line(clean, &cfg), clean);
            }
            for (sep, enabled) in [(" ", remove_spaces), ("\n", merge_line_breaks)] {
                let kept = if enabled { "" } else { sep };
                for raw in ["前ここんん_ににちちはは後", "前ここん_んににちちはは後"] {
                    assert_eq!(
                        clean_text_line(&raw.replace('_', sep), &cfg),
                        format!("前こん{kept}にちは後")
                    );
                }
                for raw in ["いいいいこ_ことと", "いいいいこ_こことと"] {
                    assert_eq!(
                        clean_text_line(&raw.replace('_', sep), &cfg),
                        format!("いいこ{kept}と")
                    );
                }
            }
            cfg.dedup_repeated_chars = false;
            for (raw, _) in captures {
                assert_eq!(clean_text_line(raw, &cfg), raw);
            }
        }
    }
}

#[test]
fn partial_redraws_preserve_natural_multiples() {
    for k in [2, 3, 4, 8] {
        let noisy: String = "こんにちは".chars().flat_map(|c| std::iter::repeat_n(c, k)).collect();
        assert_eq!(collapse_repeated_chars(&noisy), "こんにちは");
        assert_eq!(collapse_repeated_chars(&format!("前{noisy}後")), "前こんにちは後");
    }
    for (raw, clean) in [
        ("ここんんににちちはは、元気？", "こんにちは、元気？"),
        ("前ここんんにににちちはは後", "前こんにちは後"),
        ("前こここんんんにににちちちははは後", "前こんにちは後"),
        ("前いいいいこここととだだよよ………………後", "前いいことだよ………後"),
        ("前ああ…………いいいいううええ後", "前あ……いいうえ後"),
        ("いいいいこことと", "いいこと"),
        ("いいいいここことと", "いいこと"),
        ("前ここんんににちちははとせせかかいいでですす", "前こんにちはとせかいです"),
    ] {
        assert_eq!(collapse_repeated_chars(raw), clean, "{raw}");
    }
}

#[test]
fn natural_doubles_and_punctuation_are_not_redraws() {
    for clean in [
        "いいこと", "ここにある", "おおきい", "ままにする", "ちょっと待って",
        "あっ、ちょっと待って", "……そうか", "ああああああ", "っっ", "「……ッ！」",
        "ｗｗｗｗｗ", "ねぇねぇ", "balloon", "committee", "bookkeeper", "coffee",
        "mississippi", "Hello world", "前ああいいああいい後", "……！！？？～～",
        "ああいいああいい", "いい、いい、いい", "ああ、ええ、ああ",
    ] {
        assert_eq!(collapse_repeated_chars(clean), clean, "{clean}");
    }
}

#[test]
fn test_post_flush_redraws_and_natural_prose() {
    let cfg = PipelineConfig::default();
    for (input, expected) in [
        ("「ここんんににちちはは」", "「こんにちは」"),
        ("“おおおお、きき いい……！”", "“おお、き い……！”"),
        ("こんにちはこんにちは", "こんにちは"),
        ("こんこんにちにちはは", "こんにちは"),
        ("ここんこんにこんにちは", "こんにちは"),
        ("「ここんこんにこんにちは」", "「こんにちは」"),
        ("「こんにちは」「こんにちは」", "「こんにちは」"),
    ] {
        assert_eq!(clean_text_line(input, &cfg), expected, "{input}");
    }
    for s in ["「やっぱり、そうだったんだ……」", "慢慢來", "おおきい", "……", "人人都有，慢慢來。"] {
        assert_eq!(clean_text_line(s, &cfg), s);
    }
    for k in 2..=7 {
        let noisy: String = "おおきい".chars().flat_map(|c| std::iter::repeat_n(c, k)).collect();
        assert_eq!(clean_text_line(&noisy, &cfg), "おおきい");
    }
    let key = ThreadKey { pid: 1, addr: 1, ctx: 0, ctx2: 0 };
    let mut coalescer = ThreadCoalescer::new();
    for parts in [
        ["こ", "こん", "こんに", "こんにちは"],
        ["ここん", "んに", "にちち", "はは"],
        ["こん", "こん", "にちにち", "はは"],
        ["こん", "こんにちにちはは", "", ""],
    ] {
        for part in parts {
            coalescer.push_chunk(key, part, 0);
        }
        let raw = coalescer.collect_due(200, 200).pop().unwrap().1;
        assert_eq!(clean_text_line(&raw, &cfg), "こんにちは");
    }
}

#[test]
fn test_log_burst_forward_reverse_and_short_replies() {
    let tmp = test_tempdir();
    let path = tmp.path().join("history.jsonl");
    let mut guard = LineDeduplicator::new();
    let mut stats = ReadingAnalyticsTracker::empty(CODEPAGE_SHIFT_JIS);
    let mut tail = VecDeque::new();
    let mut copies = Vec::new();
    let a = "「明日は図書館で待っているよ」";
    let b = "「帰る前に必ず電話してね」";
    let forward = format!("{a}{b}");
    let reverse = format!("LOG {b}\n{a}");
    let cfg = PipelineConfig::default();
    for (i, raw) in [a, b, &forward, &reverse, "「うん」", "「うん」"].iter().enumerate() {
        let Some(text) = guard.process(raw, &cfg) else {
            assert!(matches!(i, 2 | 3));
            continue;
        };
        stats.observe_line(&text, i as u64 * 1000, false);
        append_history_line(&path, i as i64, "s", &text).unwrap();
        tail.push_back(text);
        copies.push(build_auto_copy_payload(&tail, 1));
    }
    let total = count_jiten_chars(a) + count_jiten_chars(b) + 4;
    assert_eq!((stats.row.total_chars_read, stats.row.unique_chars_read), (total, total));
    assert_eq!(copies, [a, b, "「うん」", "「うん」"]);
    let page = read_history_page_from_file(&path, "test", None, 20).unwrap();
    assert_eq!(page.entries.into_iter().map(|e| e.text).collect::<Vec<_>>(), copies);
}

#[test]
fn test_log_boundaries_distinct_coverage_eviction_and_session_reset() {
    let mut guard = LineDeduplicator::new();
    let cfg = PipelineConfig::default();
    let a = "甲乙丙丁戊己庚辛壬癸子丑";
    guard.process(a, &cfg).unwrap();
    guard.reset_stream();
    assert_eq!(guard.classify(&format!("1234567{a}……"), &cfg), LineAction::Append); // 19
    // One quotation (even at 60%), two tiny replies or repeated copies of
    // the same phrase are all possible in ordinary narration.
    assert_eq!(guard.classify(&format!("12345678{a}"), &cfg), LineAction::Append);
    assert_eq!(guard.classify(&format!("123456789{a}"), &cfg), LineAction::Append);
    guard.process("はい", &cfg).unwrap();
    guard.process("嗯", &cfg).unwrap();
    assert_eq!(guard.classify("はい12345678901234567890嗯", &cfg), LineAction::Append);
    guard.process("abcdefghij", &cfg).unwrap();
    assert_eq!(guard.classify("ABCDEFGHIJabcdefghij", &cfg), LineAction::Append);
    let dump = format!("{a}abcdefghij");
    assert!(matches!(guard.classify(&dump, &cfg), LineAction::Replay { .. }));
    guard.reset();
    assert_eq!(guard.classify(&dump, &cfg), LineAction::Append);
    let b = "abcdefgh";
    let c = "星空を見上げる夜空色";
    guard.process(b, &cfg).unwrap();
    guard.process(c, &cfg).unwrap();
    guard.reset_stream();
    let boundary = format!("{b}123456789012{c}");
    assert_eq!(guard.classify(&boundary, &cfg), LineAction::Replay { matched: 2, coverage_pct: 60 });
    assert_eq!(guard.classify(&format!("{boundary}0"), &cfg), LineAction::Append);
    for i in 0..400 {
        guard.process(&format!("行{i:04}"), &cfg).unwrap();
    }
    assert_eq!(guard.classify(&boundary, &cfg), LineAction::Append);
}

#[test]
fn replay_requires_disjoint_substantial_lines() {
    let cfg = PipelineConfig::default();
    let mut guard = LineDeduplicator::new();
    for line in ["abcdefghij", "fghijklmno", "「あいうえおかき」", "ABCDEFGHIJ"] {
        guard.remember(line, false);
    }
    assert_eq!(guard.classify("abcdefghijklmno12345", &cfg), LineAction::Append);
    assert_eq!(guard.classify("abcdefghij123あいうえおかき", &cfg), LineAction::Append);
    assert_eq!(guard.classify("abcdefghijabcdefghij", &cfg), LineAction::Append);
    assert_eq!(guard.classify("abcdefghijfghijklmno", &cfg),
        LineAction::Replay { matched: 2, coverage_pct: 100 });
}

#[test]
fn test_prefix_replacement_across_sqlite_flush_and_history_tail() {
    let tmp = test_tempdir();
    let path = tmp.path().join("test.jsonl");
    let store = StatsStore::open(&tmp.path().join("test.db"));
    let mut stats = ReadingAnalyticsTracker::new(
        HookGameStatsRow::new_for_game("test", CODEPAGE_SHIFT_JIS), Default::default(),
    );
    let cfg = PipelineConfig::default();
    let mut guard = LineDeduplicator::new();
    let prefix = "今日はいい天気だから公園まで散歩に行こう";
    let full = format!("{prefix}と思う。");
    guard.process(prefix, &cfg).unwrap();
    assert_eq!(guard.classify(&full, &cfg), LineAction::Replace);
    let (old, _) = append_history_line(&path, 1, "s", prefix).unwrap();
    let (new, size) = extend_history_line(&path, &old, &full).unwrap();
    assert_eq!(old.id, new.id);
    assert_eq!(size, fs::metadata(&path).unwrap().len());
    assert!(extend_history_line(&path, &old, &full).is_err());
    assert_eq!(read_history_page_from_file(&path, "test", None, 10).unwrap().entries, [new]);

    stats.observe_line(prefix, 100, false);
    let (row, add, del) = stats.take_flush_batch().unwrap();
    assert!(store.save_hook_game_changes(&row, &add, &del));
    stats.replace_last_line(&full, 200, false);
    let (row, add, del) = stats.take_flush_batch().unwrap();
    assert!(store.save_hook_game_changes(&row, &add, &del));
    let (row, hashes) = store.load_hook_game_state("test", CODEPAGE_SHIFT_JIS);
    let n = count_jiten_chars(&full);
    assert_eq!((row.total_chars_read, row.unique_chars_read), (n, n));
    assert_eq!(hashes.len(), 1);
    assert!(hashes.contains(&hash_normalized_line(&normalize_for_counting(&full))));
}

#[test]
fn test_engine_hook_preferred_for_ambiguous_saved_code() {
    let script = ThreadSignature::new("Circus", "HCode", 1, 2);
    let gdi = ThreadSignature::new("GetGlyphOutlineW", "HCode", 3, 4);
    assert!(script.selection_rank("|HCode|0|0") > gdi.selection_rank("|HCode|0|0"));
    let circus = ThreadSignature::new("Circus", "engine-code", 0, 0);
    assert!(circus.selection_rank(&gdi.canonical()) > gdi.selection_rank(&gdi.canonical()));
    assert!(gdi.selection_rank(&circus.canonical()).is_none());
    assert!(circus.selection_rank("").is_none());
}

#[test]
fn test_rolling_50_line_history_and_ai_context_formatting() {
    let mut buf = HistoryBuffer::new(DEFAULT_MAX_HISTORY_LINES);
    assert_eq!(DEFAULT_MAX_HISTORY_LINES, 50);

    for i in 1..=65 {
        buf.push(format!("Line {i}"), "Hook|HSN@1|0|0".to_string(), i * 1000);
    }

    // Rolling cap strictly keeps the most recent 50 lines (16..=65).
    assert_eq!(buf.len(), 50);
    let entries = buf.entries();
    assert_eq!(entries.first().unwrap().text, "Line 16");
    assert_eq!(entries.last().unwrap().text, "Line 65");

    // Copy last 5 lines (oldest -> newest joined with newline).
    let last5 = buf.format_last_n(5);
    assert_eq!(last5, "Line 61\nLine 62\nLine 63\nLine 64\nLine 65");

    // Copy last 10 lines.
    let last10 = buf.format_last_n(10);
    assert_eq!(
        last10,
        "Line 56\nLine 57\nLine 58\nLine 59\nLine 60\nLine 61\nLine 62\nLine 63\nLine 64\nLine 65"
    );

    // Individual line lookup by ID.
    let last_id = entries.last().unwrap().id;
    assert_eq!(buf.get_by_id(last_id).unwrap().text, "Line 65");

    buf.clear();
    assert!(buf.is_empty());
    assert_eq!(buf.format_last_n(5), "");
}

#[test]
fn test_hook_config_persistence_signature_matching_and_arch_routing() {
    // 1. Default config includes disabled texthook block with auto_copy OFF by default.
    let cfg = default_config();
    let th = TextHookSettings::from_config(&cfg);
    assert!(!th.enabled);
    assert!(th.auto_attach);
    assert!(!th.auto_copy);
    assert_eq!(th.auto_copy_lines, 1);
    assert!(!th.copy_paused);
    assert_eq!(th.flush_delay_ms, 200);
    assert_eq!(th.codepage, CODEPAGE_SHIFT_JIS);
    assert!(th.dedup_repeated_chars);
    assert!(th.drop_consecutive_duplicates);

    // Clamping flush delay and host settings bounds.
    let clamped = TextHookSettings::from_config(&json!({
        "texthook": {
            "flush_delay_ms": 99999,
            "max_buffer_size": 10,
            "max_cache_len": 50,
            "max_output_len": 500000,
            "inject_delay_ms": 99999,
            "enabled": true
        }
    }));
    assert_eq!(clamped.flush_delay_ms, 10_000);
    assert_eq!(clamped.max_buffer_size, 64);
    assert_eq!(clamped.max_cache_len, 100);
    assert_eq!(clamped.max_output_len, 100_000);
    assert_eq!(clamped.inject_delay_ms, 30_000);
    assert!(clamped.enabled);

    // 2. Per-game hook profile persistence in games.json entries and standalone profiles file.
    let mut games: Vec<Value> = vec![
        json!({ "title": "Game A", "exe": "C:\\VN\\GameA\\gamea.exe", "vndb_id": "v100" }),
        json!({ "title": "Game B", "exe": "C:\\VN\\GameB\\gameb.exe", "vndb_id": "v200" }),
    ];
    let mut profile = GameHookProfile::default();
    let sig = ThreadSignature::new("TextOutA", "HSN-4@123456:gamea.exe", 0xABCD, 0x12);
    profile.selected_thread_sig = Some(sig.canonical());
    profile.add_selected_thread(SavedThreadMatcher::from_legacy_sig(&sig.canonical()).unwrap());
    assert!(profile.add_hook_code("HSN-4@123456:gamea.exe"));
    assert!(!profile.add_hook_code("HSN-4@123456:gamea.exe")); // no duplicates
    profile.codepage = Some(932);

    assert!(upsert_game_profile_in_list(
        &mut games,
        "c:\\vn\\gamea\\gamea.exe",
        "v100",
        &profile
    ));
    let restored = GameHookProfile::from_game_value(&games[0]);
    assert_eq!(restored, profile);
    assert!(GameHookProfile::from_game_value(&games[1]).is_empty());

    // Standalone atomic persistence round-trip.
    let tmp = test_tempdir();
    let pfile = tmp.path().join("texthook_profiles.json");
    let mut map = HashMap::new();
    map.insert("v100".to_string(), profile.clone());
    save_profiles_to(&pfile, &map).unwrap();
    let loaded = load_profiles_from(&pfile);
    assert_eq!(loaded.get("v100"), Some(&profile));

    // 3. ThreadSignature matching across ASLR restarts.
    let same_ctx = ThreadSignature::new("TextOutA", "HSN-4@123456:gamea.exe", 0xABCD, 0x12);
    let diff_ctx = ThreadSignature::new("TextOutA", "HSN-4@123456:gamea.exe", 0x9999, 0x0);
    let other_hook = ThreadSignature::new("DrawTextW", "HW@777777:gamea.exe", 0xABCD, 0x12);
    let saved = sig.canonical();
    assert_eq!(same_ctx.match_saved(&saved), SignatureMatch::Exact);
    assert_eq!(diff_ctx.match_saved(&saved), SignatureMatch::HookCodeOnly);
    assert_eq!(other_hook.match_saved(&saved), SignatureMatch::None);

    // 4. 32-bit vs 64-bit Windows IsWow64Process2 classification and binary routing.
    assert_eq!(classify_wow64_machines(0x014c, 0x8664), ProcessArch::X86); // WOW64 x86 on x64 OS
    assert_eq!(classify_wow64_machines(0x0000, 0x8664), ProcessArch::X64); // Native x64 on x64 OS
    assert_eq!(classify_wow64_machines(0x0000, 0xAA64), ProcessArch::X64); // Native ARM64
    assert_eq!(classify_wow64_machines(0x0000, 0x014c), ProcessArch::X86); // Native 32-bit OS

    let hook_dir = Path::new("C:\\AppData\\HyggerPresence\\hook");
    let r32 = route_binaries(ProcessArch::X86, hook_dir);
    assert_eq!(r32.host_dll, hook_dir.join("LunaHost64.dll"));
    assert_eq!(r32.injector_exe, hook_dir.join("LunaSubprocess32.exe"));
    assert_eq!(r32.hook_dll, hook_dir.join("LunaHook32.dll"));

    let r64 = route_binaries(ProcessArch::X64, hook_dir);
    assert_eq!(r64.host_dll, hook_dir.join("LunaHost64.dll"));
    assert_eq!(r64.injector_exe, hook_dir.join("LunaSubprocess64.exe"));
    assert_eq!(r64.hook_dll, hook_dir.join("LunaHook64.dll"));

    // Live self-process bitness check (64-bit Windows test binary -> X64).
    #[cfg(all(windows, target_pointer_width = "64"))]
    assert_eq!(
        detect_process_arch(std::process::id()).unwrap(),
        ProcessArch::X64
    );

    // Exact LunaHost C ABI struct size verification (`DWORD + pad + 3 * uint64_t == 32`).
    assert_eq!(std::mem::size_of::<CThreadParam>(), 32);
}

#[test]
fn test_sha256_and_on_demand_runtime_install_integrity_uninstall() {
    // NIST FIPS 180-4 SHA-256 test vectors.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // ZIP entry matching (case-insensitive nested paths from LunaTranslator_x64.zip).
    assert_eq!(
        match_required_zip_entry("LunaTranslator/files/LunaHook/LunaHost64.dll"),
        Some("LunaHost64.dll")
    );
    assert_eq!(
        match_required_zip_entry("LunaTranslator/files/LunaSubProcess32.exe"),
        Some("LunaSubprocess32.exe")
    );
    assert_eq!(
        match_required_zip_entry("LunaTranslator/files/python311.dll"),
        None
    );

    let tmp = test_tempdir();
    let hook_dir = tmp.path().join("hook");
    let zip_path = tmp.path().join("LunaTranslator_x64.zip");

    // 1. Not installed initially.
    assert!(matches!(
        inspect_runtime_in(&hook_dir),
        RuntimeInstallStatus::NotInstalled { .. }
    ));

    // 2. Build a synthetic official ZIP containing the 5 required PE binaries + unrelated files.
    {
        let file = File::create(&zip_path).unwrap();
        let mut zw = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let zip_entries = [
            ("LunaTranslator/files/LunaHook/LunaHost64.dll", b"HOST64".as_slice()),
            ("LunaTranslator/files/LunaHook/LunaHook32.dll", b"HOOK32".as_slice()),
            ("LunaTranslator/files/LunaHook/LunaHook64.dll", b"HOOK64".as_slice()),
            ("LunaTranslator/files/LunaSubprocess32.exe", b"SUB32".as_slice()),
            ("LunaTranslator/files/LunaSubprocess64.exe", b"SUB64".as_slice()),
            ("LunaTranslator/README.txt", b"ignored extra file".as_slice()),
        ];
        for (name, tag) in zip_entries {
            zw.start_file(name, opts).unwrap();
            if name.ends_with(".txt") {
                zw.write_all(tag).unwrap();
            } else {
                zw.write_all(&make_fake_pe(tag)).unwrap();
            }
        }
        zw.finish().unwrap();
    }

    // 3. Extract selectively and verify manifest + status.
    let mut progress_stages = Vec::new();
    let manifest = extract_lunahook_from_zip(
        &zip_path,
        &hook_dir,
        "v12.1.4.9",
        "LunaTranslator_x64.zip",
        &mut |p| progress_stages.push(p.stage),
    )
    .unwrap();
    assert_eq!(manifest.version, "v12.1.4.9");
    assert_eq!(manifest.files.len(), REQUIRED_RUNTIME_FILES.len());
    assert!(!hook_dir.join("README.txt").exists());
    assert!(progress_stages.iter().any(|s| s == "done"));
    assert!(matches!(
        inspect_runtime_in(&hook_dir),
        RuntimeInstallStatus::Installed { ref version, .. } if version == "v12.1.4.9"
    ));

    // 4. Simulate antivirus quarantining LunaHook32.dll -> CorruptedOrBlocked reported!
    fs::remove_file(hook_dir.join("LunaHook32.dll")).unwrap();
    match inspect_runtime_in(&hook_dir) {
        RuntimeInstallStatus::CorruptedOrBlocked { missing_files, .. } => {
            assert_eq!(missing_files, vec!["LunaHook32.dll".to_string()]);
        }
        other => panic!("expected CorruptedOrBlocked, got {other:?}"),
    }

    // 5. Clean uninstall leaves directory cleanly removed / NotInstalled.
    uninstall_runtime_in(&hook_dir).unwrap();
    assert!(matches!(
        inspect_runtime_in(&hook_dir),
        RuntimeInstallStatus::NotInstalled { .. }
    ));
}

#[test]
fn test_full_i18n_key_parity_across_all_locales() {
    let locales_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("locales");

    let load_keys = |filename: &str| -> BTreeSet<String> {
        let raw = fs::read_to_string(locales_dir.join(filename))
            .unwrap_or_else(|e| panic!("failed reading {filename}: {e}"));
        let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let val: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("invalid JSON in {filename}: {e}"));
        let map = val
            .as_object()
            .unwrap_or_else(|| panic!("{filename} root must be a JSON object"));
        for (k, v) in map {
            let s = v.as_str().unwrap_or("");
            assert!(
                !s.trim().is_empty(),
                "empty translation value for key '{k}' in {filename}"
            );
        }
        map.keys().cloned().collect()
    };

    let en = load_keys("en.json");
    let raw = fs::read_to_string(locales_dir.join("en.json")).unwrap();
    let english: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap();
    assert!(english["Collapse repeated-character artifacts"].as_str().unwrap()
        .contains("(e.g., ここんんににちちはは → こんにちは)"));
    let zh_tw = load_keys("zh_TW.json");
    let zh_cn = load_keys("zh_CN.json");

    assert!(en.contains("Text Hook"));
    assert!(en.contains("Download / Enable Text Hook"));
    assert!(en.contains("Copy last 1"));
    assert!(en.contains("Copy last 5 lines"));
    assert!(en.contains("Copy last 10 lines"));
    assert!(en.contains("Game text encoding"));
    assert!(en.contains("Auto-copy line count"));
    assert!(en.contains("Export .txt"));
    assert!(en.contains("Open history folder"));
    assert!(en.contains("Clear history"));
    assert!(en.contains("Session Chars"));
    assert!(en.contains("Reading Speed"));
    assert!(en.contains("Unique Chars"));
    assert!(en.contains("Skip Filtered"));
    assert!(en.contains("Fetch from Jiten"));
    assert!(en.contains("Japanese (Jiten)"));
    assert!(en.contains("Chinese (Chars Only)"));
    assert!(en.contains("Chinese (~Est. from Jiten)"));
    assert!(en.contains("Custom Target"));
    assert!(en.contains("Count skipped lines toward unique progress"));
    assert!(en.contains("Hook Log"));
    assert!(en.contains("Copy Log"));
    assert!(en.contains("Clear Log"));

    // Preserve zh_TW `紀錄` and zh_CN `记录` terminology conventions.
    let tw_raw = fs::read_to_string(locales_dir.join("zh_TW.json")).unwrap();
    let tw_json: Value = serde_json::from_str(tw_raw.strip_prefix('\u{feff}').unwrap_or(&tw_raw)).unwrap();
    let cn_raw = fs::read_to_string(locales_dir.join("zh_CN.json")).unwrap();
    let cn_json: Value = serde_json::from_str(cn_raw.strip_prefix('\u{feff}').unwrap_or(&cn_raw)).unwrap();
    assert!(tw_json["Dialogue History"].as_str().unwrap().contains("紀錄"));
    assert!(cn_json["Dialogue History"].as_str().unwrap().contains("记录"));
    assert!(tw_json["Chinese (Chars Only)"].as_str().unwrap().contains("紀錄"));
    assert!(cn_json["Chinese (Chars Only)"].as_str().unwrap().contains("记录"));

    let missing_tw: Vec<_> = en.difference(&zh_tw).collect();
    let extra_tw: Vec<_> = zh_tw.difference(&en).collect();
    assert!(
        missing_tw.is_empty() && extra_tw.is_empty(),
        "zh_TW.json parity mismatch: missing={missing_tw:?}, extra={extra_tw:?}"
    );

    let missing_cn: Vec<_> = en.difference(&zh_cn).collect();
    let extra_cn: Vec<_> = zh_cn.difference(&en).collect();
    assert!(
        missing_cn.is_empty() && extra_cn.is_empty(),
        "zh_CN.json parity mismatch: missing={missing_cn:?}, extra={extra_cn:?}"
    );
}

#[test]
fn test_per_game_codepage_persistence_and_luna_settings_propagation() {
    // Default codepage is 932 (Shift-JIS); Luna_Settings propagates exact ABI arguments
    // without double-buffering `flush_delay_ms`.
    let p_default = build_luna_settings_params(200, CODEPAGE_SHIFT_JIS);
    assert_eq!(p_default.default_codepage, 932);
    assert_eq!(p_default.text_thread_delay, 20);
    assert_eq!(p_default.max_buffer_size, 3000);
    assert_eq!(p_default.max_history_size, 1000);
    assert!(!p_default.filter_repetition);

    for cp in [
        CODEPAGE_SHIFT_JIS,
        CODEPAGE_GBK,
        CODEPAGE_BIG5,
        CODEPAGE_UTF8,
        CODEPAGE_LATIN1,
    ] {
        let p = build_luna_settings_params(40, cp);
        assert_eq!(p.default_codepage, cp as i32);
        assert_eq!(p.text_thread_delay, 20);
    }
    // Zero codepage falls back safely to Shift-JIS (932), and 0ms flush delay stays 0ms.
    assert_eq!(build_luna_settings_params(0, 0).default_codepage, 932);
    assert_eq!(build_luna_settings_params(0, 0).text_thread_delay, 0);
    assert_eq!(build_luna_settings_params(10, 0).text_thread_delay, 10);

    let full = build_luna_settings_params_from_host(HookHostSettings {
        codepage: 950,
        flush_delay_ms: 500,
        max_buffer_size: 4096,
        max_cache_len: 2500,
        max_output_len: 1200,
        inject_delay_ms: 1500,
        win32_generic_hooks: true,
    });
    assert_eq!(full.default_codepage, 950);
    assert_eq!(full.text_thread_delay, 20);
    assert_eq!(full.max_buffer_size, 4096);
    assert_eq!(full.max_history_size, 2500);
    assert!(!full.filter_repetition);

    // Per-game codepage persistence across games.json & standalone profiles file.
    let mut games = vec![
        json!({ "title": "ShiinaRio CN", "exe": "C:\\VN\\ShiinaCN\\game.exe", "vndb_id": "v9001" }),
        json!({ "title": "JP Original", "exe": "C:\\VN\\JP\\game.exe", "vndb_id": "v9002" }),
    ];

    let mut cn_profile = GameHookProfile::default();
    cn_profile.codepage = Some(CODEPAGE_GBK);
    cn_profile.selected_thread_sig = Some("GetGlyphOutlineA|HSN@1|0|0".to_string());
    assert!(upsert_game_profile_in_list(
        &mut games,
        "c:\\vn\\shiinacn\\game.exe",
        "v9001",
        &cn_profile
    ));

    let mut tw_profile = GameHookProfile::default();
    tw_profile.codepage = Some(CODEPAGE_BIG5);
    assert!(upsert_game_profile_in_list(
        &mut games,
        "c:\\vn\\jp\\game.exe",
        "v9002",
        &tw_profile
    ));

    assert_eq!(GameHookProfile::from_game_value(&games[0]).codepage, Some(936));
    assert_eq!(GameHookProfile::from_game_value(&games[1]).codepage, Some(950));

    // Switching to UTF-8 (65001) persists cleanly.
    cn_profile.codepage = Some(CODEPAGE_UTF8);
    assert!(upsert_game_profile_in_list(
        &mut games,
        "c:\\vn\\shiinacn\\game.exe",
        "v9001",
        &cn_profile
    ));
    assert_eq!(
        GameHookProfile::from_game_value(&games[0]).codepage,
        Some(65001)
    );
}

#[test]
fn test_auto_copy_defaults_and_multiline_payload_across_sessions() {
    let def = TextHookSettings::default();
    assert!(!def.auto_copy, "auto_copy must default to false");
    assert_eq!(def.auto_copy_lines, 1);

    // Allowed presets: 1, 3, 5, 10; invalid values normalize to 1.
    assert_eq!(normalize_auto_copy_lines(1), 1);
    assert_eq!(normalize_auto_copy_lines(3), 3);
    assert_eq!(normalize_auto_copy_lines(5), 5);
    assert_eq!(normalize_auto_copy_lines(10), 10);
    assert_eq!(normalize_auto_copy_lines(0), 1);
    assert_eq!(normalize_auto_copy_lines(7), 1);

    let parsed = TextHookSettings::from_config(&json!({
        "texthook": { "auto_copy": true, "auto_copy_lines": 5 }
    }));
    assert!(parsed.auto_copy);
    assert_eq!(parsed.auto_copy_lines, 5);

    // Simulate two separate play sessions in the same game's `.jsonl` history file.
    let tmp = test_tempdir();
    let path = history_file_in(tmp.path(), "v12345");
    for i in 1..=8 {
        append_history_line(&path, 1_700_000_000_000 + i * 1000, "s-1", &format!("S1-{i}")).unwrap();
    }
    for i in 9..=12 {
        append_history_line(&path, 1_700_086_400_000 + i * 1000, "s-2", &format!("S2-{i}")).unwrap();
    }

    // Build recent_tail from file (as attach_pid does on restart) and verify 1/3/5/10 payloads
    // match `format_last_n_from_file` identically across session boundaries.
    let page = read_history_page_from_file(&path, "v12345", None, 20).unwrap();
    let tail: VecDeque<String> = page.entries.into_iter().map(|e| e.text).collect();

    for n in [1usize, 3, 5, 10] {
        let from_tail = build_auto_copy_payload(&tail, n);
        let (from_file, count) = format_last_n_from_file(&path, n).unwrap();
        assert_eq!(count, n);
        assert_eq!(from_tail, from_file);
    }

    assert_eq!(build_auto_copy_payload(&tail, 1), "S2-12");
    assert_eq!(build_auto_copy_payload(&tail, 3), "S2-10\nS2-11\nS2-12");
    assert_eq!(
        build_auto_copy_payload(&tail, 5),
        "S1-8\nS2-9\nS2-10\nS2-11\nS2-12"
    );
    assert_eq!(
        build_auto_copy_payload(&tail, 10),
        "S1-3\nS1-4\nS1-5\nS1-6\nS1-7\nS1-8\nS2-9\nS2-10\nS2-11\nS2-12"
    );
}

#[test]
fn test_persistent_jsonl_history_pagination_sessions_burst_clear_and_export() {
    // Collision-resistant safe_game_id.
    assert_eq!(safe_game_id("v12345"), "v12345");
    assert_ne!(
        safe_game_id("c:\\vn\\gamea\\game.exe"),
        safe_game_id("c:\\vn\\gameb\\game.exe")
    );

    let tmp = test_tempdir();
    let path = history_file_in(tmp.path(), "v777");

    // Append 350 lines across 3 simulated restarts/sessions.
    for i in 1..=350usize {
        let session = if i <= 120 {
            "s-day1"
        } else if i <= 250 {
            "s-day2"
        } else {
            "s-day3"
        };
        let ts = 1_765_800_000_000i64 + (i as i64) * 1500;
        let text = format!("「セリフ #{i}」中文测试ライン");
        append_history_line(&path, ts, session, &text).unwrap();
    }

    // Page 1: tail 150 lines (201..=350).
    let p1 = read_history_page_from_file(&path, "v777", None, 150).unwrap();
    assert_eq!(p1.entries.len(), 150);
    assert!(p1.has_more);
    assert!(p1.next_before_offset > 0);
    assert_eq!(p1.entries.first().unwrap().text, "「セリフ #201」中文测试ライン");
    assert_eq!(p1.entries.last().unwrap().text, "「セリフ #350」中文测试ライン");
    assert_eq!(p1.entries.first().unwrap().session, "s-day2");
    assert_eq!(p1.entries.last().unwrap().session, "s-day3");

    // Page 2: previous 100 lines (101..=200), strictly non-overlapping & chronological.
    let p2 = read_history_page_from_file(&path, "v777", Some(p1.next_before_offset), 100).unwrap();
    assert_eq!(p2.entries.len(), 100);
    assert!(p2.has_more);
    assert_eq!(p2.entries.first().unwrap().text, "「セリフ #101」中文测试ライン");
    assert_eq!(p2.entries.last().unwrap().text, "「セリフ #200」中文测试ライン");
    assert!(p2.entries.last().unwrap().id < p1.entries.first().unwrap().id);

    // Page 3: remaining 100 lines (1..=100), reaching byte 0.
    let p3 = read_history_page_from_file(&path, "v777", Some(p2.next_before_offset), 100).unwrap();
    assert_eq!(p3.entries.len(), 100);
    assert!(!p3.has_more);
    assert_eq!(p3.next_before_offset, 0);
    assert_eq!(p3.entries.first().unwrap().text, "「セリフ #1」中文测试ライン");
    assert_eq!(p3.entries.last().unwrap().text, "「セリフ #100」中文测试ライン");

    // Export readable session-grouped .txt.
    let exported = export_history_to_txt(&path, "Test VN").unwrap();
    assert!(exported.contains("# Test VN"));
    assert!(exported.contains("s-day1"));
    assert!(exported.contains("s-day2"));
    assert!(exported.contains("s-day3"));
    assert!(exported.contains("「セリフ #1」中文测试ライン"));
    assert!(exported.contains("「セリフ #350」中文测试ライン"));

    // Burst guard: >20 lines within 1000 ms throttles writes and flags is_throttled.
    let mut guard = BurstGuard::new();
    for i in 0..20 {
        assert!(guard.allow_write(1000 + i * 10));
    }
    assert!(!guard.allow_write(1250));
    assert!(guard.is_throttled(1250));
    assert_eq!(guard.dropped_count(), 1);
    // After cooldown expires (3000ms) and window clears, writes resume cleanly.
    assert!(!guard.is_throttled(5000));
    assert!(guard.allow_write(5000));

    // Clear deletes the .jsonl file cleanly.
    clear_history_file(&path).unwrap();
    assert!(!path.exists());
    let empty = read_history_page_from_file(&path, "v777", None, 150).unwrap();
    assert!(empty.entries.is_empty());
    assert!(!empty.has_more);
}

#[test]
fn test_50000_line_history_stress_benchmark() {
    let tmp = test_tempdir();
    let path = history_file_in(tmp.path(), "stress_50k");

    // Generate a realistic 50,000-line Japanese/Chinese .jsonl history file (~6-8 MB).
    {
        let file = File::create(&path).unwrap();
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let base_ts: i64 = 1_765_000_000_000;
        for i in 1..=50_000usize {
            let session_idx = (i - 1) / 5_000 + 1;
            let text = if i % 2 == 0 {
                format!(
                    "「第{i}行」夜の静寂の中で、彼女は何も言わずにただ窓の外の星空を見つめていた。"
                )
            } else {
                format!(
                    "「第{i}句」在寂静的夜色中，她一言不发，只是静静地凝视着窗外闪烁的繁星与远方的灯火。"
                )
            };
            writeln!(
                writer,
                "{{\"ts\":{},\"session\":\"s-{session_idx}\",\"text\":\"{}\"}}",
                base_ts + (i as i64) * 1000,
                text
            )
            .unwrap();
        }
        writer.flush().unwrap();
    }

    let file_size = fs::metadata(&path).unwrap().len();
    assert!(
        file_size >= 5_500_000,
        "expected ~6-8 MB 50k-line file, got {file_size} bytes"
    );

    // (a) Reading the tail 150 lines must complete in < 15 ms.
    let t_tail = Instant::now();
    let tail_page = read_history_page_from_file(&path, "stress_50k", None, 150).unwrap();
    let tail_ms = t_tail.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(tail_page.entries.len(), 150);
    assert!(tail_page.has_more);
    assert!(tail_page.entries.first().unwrap().text.starts_with("「第49851句」"));
    assert!(tail_page.entries.last().unwrap().text.starts_with("「第50000行」"));

    // (b) Paging back an older 100-line chunk must complete in < 15 ms.
    let t_older = Instant::now();
    let older_page = read_history_page_from_file(
        &path,
        "stress_50k",
        Some(tail_page.next_before_offset),
        100,
    )
    .unwrap();
    let older_ms = t_older.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(older_page.entries.len(), 100);
    assert!(older_page.has_more);
    assert!(older_page.entries.first().unwrap().text.starts_with("「第49751句」"));
    assert!(older_page.entries.last().unwrap().text.starts_with("「第49850行」"));

    // (c) Appending a new line to the 50,000-line file must complete in < 5 ms.
    let t_append = Instant::now();
    let (appended, new_size) = append_history_line(
        &path,
        1_765_999_999_999,
        "s-11",
        "「第50001句」新会话追加测试文本，验证追加写入恒定延迟。",
    )
    .unwrap();
    let append_ms = t_append.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(appended.id, file_size);
    assert!(new_size > file_size);

    println!(
        "[50k-stress] file_size={:.2} MB ({file_size} bytes) | tail_150={tail_ms:.3} ms | older_100={older_ms:.3} ms | append_1={append_ms:.3} ms",
        file_size as f64 / (1024.0 * 1024.0)
    );

    assert!(
        tail_ms < 15.0,
        "tail 150 read exceeded 15 ms budget: {tail_ms:.3} ms"
    );
    assert!(
        older_ms < 15.0,
        "older 100 page read exceeded 15 ms budget: {older_ms:.3} ms"
    );
    assert!(
        append_ms < 5.0,
        "append line exceeded 5 ms budget: {append_ms:.3} ms"
    );
}

#[test]
fn test_jiten_char_counting_and_duplicate_aware_unique_vs_total_jp_cn() {
    // Punctuation, quotes, brackets, ellipses, spaces, and control chars are stripped;
    // kana (incl. katakana prolonged sound mark ー), kanji/hanzi, and iteration marks (々) count.
    assert_eq!(count_jiten_chars("「こんにちは……！」\u{3000}\n\x07"), 5);
    assert_eq!(count_jiten_chars("『シュタインズ・ゲート』（）()"), 9); // シ ュ タ イ ン ズ ゲ ー ト
    assert_eq!(count_jiten_chars("「日々、コーヒーを飲む。」"), 9); // 日々コーヒーを飲む
    assert_eq!(count_jiten_chars("「你好，世界……！？」\t "), 4); // 你好世界
    assert_eq!(count_jiten_chars("「……！？　―─()」"), 0);
    assert_eq!(
        normalize_for_counting("「今日はいい天気だね……！」"),
        "今日はいい天気だね"
    );
    assert_eq!(
        hash_normalized_line("今日はいい天気だね"),
        hash_normalized_line("今日はいい天気だね")
    );

    // Dual counters: total_chars_read vs unique_chars_read (>6 char dedup, <=6 short interjections).
    let mut tracker = ReadingAnalyticsTracker::new(
        HookGameStatsRow::new_for_game("v2002", CODEPAGE_SHIFT_JIS),
        std::collections::HashSet::new(),
    );

    // Long JP line (9 chars > 6) read twice (e.g., backlog / save reload):
    let o1 = tracker.observe_line("「今日はいい天気だね。」", 1_000, false);
    assert_eq!(o1.char_count, 9);
    assert!(o1.counted_total && o1.counted_unique && !o1.duplicate_filtered);

    let o2 = tracker.observe_line("今日はいい天気だね！", 4_000, false);
    assert_eq!(o2.char_count, 9);
    assert!(o2.counted_total);
    assert!(!o2.counted_unique);
    assert!(o2.duplicate_filtered);

    // Long CN line (10 chars > 6) read twice:
    let o3 = tracker.observe_line("「窗外的星空闪烁着光芒。」", 7_000, false);
    assert_eq!(o3.char_count, 10);
    assert!(o3.counted_total && o3.counted_unique);

    let o4 = tracker.observe_line("窗外的星空闪烁着光芒……", 10_000, false);
    assert!(o4.counted_total && !o4.counted_unique && o4.duplicate_filtered);

    // Short natural interjections (<= 6 chars) MUST count every time without dedup distortion.
    let s1 = tracker.observe_line("「うん。」", 13_000, false);
    let s2 = tracker.observe_line("「うん……」", 16_000, false);
    let s3 = tracker.observe_line("「嗯！」", 19_000, false);
    let s4 = tracker.observe_line("「嗯。」", 22_000, false);
    assert!(s1.counted_unique && s2.counted_unique && s3.counted_unique && s4.counted_unique);

    // Total = 9 + 9 + 10 + 10 + 2 + 2 + 1 + 1 = 44
    // Unique = 9 + 10 + 2 + 2 + 1 + 1 = 25
    assert_eq!(tracker.row.total_chars_read, 44);
    assert_eq!(tracker.row.unique_chars_read, 25);
    assert_eq!(tracker.session_total_chars, 44);
    assert_eq!(tracker.session_unique_chars, 25);
}

#[test]
fn test_ctrl_skip_burst_detection_and_progress_toggle() {
    // 1. Default config has count_skipped_in_progress = false.
    let def = TextHookSettings::from_config(&default_config());
    assert!(!def.count_skipped_in_progress);

    // 2. SkipDetector triggers on 3+ consecutive lines with gap < 250ms.
    let mut det = SkipDetector::new();
    assert!(!det.observe_line(1_000, 15));
    assert!(!det.observe_line(1_150, 15)); // 1st fast gap (<250ms)
    assert!(det.observe_line(1_300, 15)); // 2nd fast gap -> 3rd rapid line => SKIP!
    assert!(det.is_skipping(1_800));
    assert!(!det.is_skipping(2_500));

    // 3. SkipDetector triggers on burst rate > 120 chars/sec across 2+ lines in <=1s.
    let mut det2 = SkipDetector::new();
    assert!(!det2.observe_line(10_000, 70));
    assert!(det2.observe_line(10_500, 70)); // 140 chars in 500ms (>120 chars/sec) => SKIP!

    // 4. Skipped lines are excluded from reading speed; count_skipped_in_progress controls unique progress.
    let mut t_default = ReadingAnalyticsTracker::new(
        HookGameStatsRow::new_for_game("v100", CODEPAGE_SHIFT_JIS),
        std::collections::HashSet::new(),
    );
    // Normal reading line + 3 rapid Ctrl-Skip lines (each 13 countable chars).
    t_default.observe_line("普通に読んでいるセリフです。", 1_000, false); // 13 chars
    t_default.observe_line("スキップ一行目の文章ですよ。", 5_000, false); // 13 chars (starts fast sequence)
    t_default.observe_line("スキップ二行目の文章ですよ。", 5_120, false); // 13 chars (gap 120ms)
    let skip_out = t_default.observe_line("スキップ三行目の文章ですよ。", 5_240, false); // 13 chars (SKIP!)
    assert!(skip_out.skipped);
    assert!(!skip_out.counted_total);
    assert!(!skip_out.counted_unique);
    assert_eq!(t_default.row.skipped_lines, 1);
    assert_eq!(t_default.row.total_chars_read, 39);
    assert_eq!(t_default.row.unique_chars_read, 39);

    // With count_skipped_in_progress = true, skipped lines still stay OUT of reading speed (`total_chars_read`)
    // while advancing `unique_chars_read`.
    let skip_out_count =
        t_default.observe_line("スキップ四行目のユニーク文章です。", 5_360, true); // 16 chars (SKIP!)
    assert!(skip_out_count.skipped);
    assert!(!skip_out_count.counted_total);
    assert!(skip_out_count.counted_unique);
    assert_eq!(t_default.row.skipped_lines, 2);
    assert_eq!(t_default.row.total_chars_read, 39);
    assert_eq!(t_default.row.unique_chars_read, 55);
}

#[test]
fn test_hook_reading_seconds_isolation_and_speed_minimum_sample() {
    // Below minimum sample (<30s or <50 chars) -> None (no wild line-1 spikes).
    assert_eq!(compute_reading_speed_cph(49, 60.0), None);
    assert_eq!(compute_reading_speed_cph(500, 29.9), None);
    assert_eq!(compute_reading_speed_cph(500, 30.0), Some(60_000));
    assert_eq!(compute_reading_speed_cph(15_000, 3600.0), Some(15_000));

    let mut tracker = ReadingAnalyticsTracker::new(
        HookGameStatsRow::new_for_game("v555", CODEPAGE_SHIFT_JIS),
        std::collections::HashSet::new(),
    );

    // Even if legacy playtime had 100 hours in `sessions`, `hook_reading_seconds` starts at 0
    // and ONLY advances when `is_reading == true` and NOT in a skip burst.
    tracker.advance_reading_time(5.0, false, 1_000); // Paused/Idle -> ignored
    assert_eq!(tracker.row.hook_reading_seconds, 0.0);

    for step in 0..12 {
        tracker.advance_reading_time(3.0, true, 2_000 + step * 3_000);
    }
    assert!((tracker.row.hook_reading_seconds - 36.0).abs() < 1e-6);

    // Trigger Ctrl-Skip burst -> reading time MUST pause while `is_skipping` is active.
    tracker.observe_line("一行目のテキストです。", 50_000, false);
    tracker.observe_line("二行目のテキストです。", 50_100, false);
    let skipped = tracker.observe_line("三行目のテキストです。", 50_200, false);
    assert!(skipped.skipped);
    tracker.advance_reading_time(4.0, true, 50_500);
    assert!((tracker.row.hook_reading_seconds - 36.0).abs() < 1e-6);

    // Add enough normal chars (>= 50) -> accurate speed computed solely from `hook_reading_seconds`.
    tracker.observe_line(
        "夜の静寂の中で、彼女は何も言わずにただ窓の外の星空を見つめていた。とても美しい夜だった。",
        55_000,
        false,
    );
    let snap = tracker.snapshot(55_000);
    assert!(snap.total_chars_read >= 50);
    let expected = ((snap.total_chars_read as f64) / (36.0 / 3600.0)).round() as u64;
    assert_eq!(snap.session_speed_cph, Some(expected));
    assert_eq!(snap.overall_speed_cph, Some(expected));
}

#[test]
fn test_progress_modes_japanese_chinese_estimated_and_custom_target() {
    // Auto-default mode based on codepage.
    assert_eq!(
        ProgressMode::default_for_codepage(CODEPAGE_SHIFT_JIS),
        ProgressMode::JapaneseJiten
    );
    assert_eq!(
        ProgressMode::default_for_codepage(CODEPAGE_GBK),
        ProgressMode::ChineseCharsOnly
    );
    assert_eq!(
        ProgressMode::default_for_codepage(CODEPAGE_BIG5),
        ProgressMode::ChineseCharsOnly
    );

    // 1. japanese_jiten: exact Jiten JP denominator + est. remaining time.
    let mut row = HookGameStatsRow::new_for_game("v2002", CODEPAGE_SHIFT_JIS);
    row.unique_chars_read = 200_000;
    row.jiten_chars = 800_000;
    let p_jp = compute_progress_metrics(&row, Some(20_000));
    assert_eq!(p_jp.target_chars, Some(800_000));
    assert!(!p_jp.is_estimated);
    assert!((p_jp.progress_percent.unwrap() - 25.0).abs() < 1e-6);
    assert_eq!(p_jp.remaining_chars, Some(600_000));
    // 600,000 / 20,000 = 30 hours = 108,000 seconds.
    assert!((p_jp.estimated_remaining_seconds.unwrap() - 108_000.0).abs() < 1e-3);

    // Clamped at 100% if unique_chars_read exceeds target.
    row.unique_chars_read = 900_000;
    let p_clamped = compute_progress_metrics(&row, Some(20_000));
    assert_eq!(p_clamped.progress_percent, Some(100.0));
    assert_eq!(p_clamped.remaining_chars, Some(0));
    assert_eq!(p_clamped.estimated_remaining_seconds, Some(0.0));

    // 2. chinese_chars_only: no misleading JP denominator percentage.
    row.unique_chars_read = 100_000;
    row.progress_mode = ProgressMode::ChineseCharsOnly;
    let p_cn_only = compute_progress_metrics(&row, Some(20_000));
    assert_eq!(p_cn_only.target_chars, None);
    assert_eq!(p_cn_only.progress_percent, None);
    assert_eq!(p_cn_only.estimated_remaining_seconds, None);

    // 3. chinese_estimated: default 0.50 ratio, badged `is_estimated = true`, ratio clamped 0.35..=0.75.
    row.progress_mode = ProgressMode::ChineseEstimated;
    row.cn_ratio = DEFAULT_CN_RATIO;
    let p_cn_est = compute_progress_metrics(&row, Some(15_000));
    assert_eq!(p_cn_est.target_chars, Some(400_000)); // round(800_000 * 0.50)
    assert!(p_cn_est.is_estimated);
    assert!((p_cn_est.progress_percent.unwrap() - 25.0).abs() < 1e-6);
    assert_eq!(clamp_cn_ratio(0.10), 0.35);
    assert_eq!(clamp_cn_ratio(0.95), 0.75);

    // 4. custom_target: user-specified exact target char count.
    row.progress_mode = ProgressMode::CustomTarget;
    row.custom_target_chars = 500_000;
    let p_custom = compute_progress_metrics(&row, Some(10_000));
    assert_eq!(p_custom.target_chars, Some(500_000));
    assert!(!p_custom.is_estimated);
    assert!((p_custom.progress_percent.unwrap() - 20.0).abs() < 1e-6);
    assert_eq!(p_custom.remaining_chars, Some(400_000));
}

#[test]
fn test_jiten_response_parsing_candidate_selection_and_local_cache_ttl() {
    // 1. Parse by-link-id array.
    let ids = parse_by_link_id_response("[283, 162400]").unwrap();
    assert_eq!(ids, vec![283, 162400]);

    // 2. Parse /detail response.
    let detail_json = r#"{
        "data": {
            "parentDeck": null,
            "mainDeck": {
                "deckId": 283,
                "mediaType": 7,
                "originalTitle": "STEINS;GATE",
                "romajiTitle": "STEINS;GATE",
                "englishTitle": "Steins;Gate",
                "characterCount": 695712,
                "parentDeckId": null,
                "links": [{"linkId": 186, "linkType": 2, "url": "https://vndb.org/v2002", "deckId": 283}],
                "aliases": []
            }
        }
    }"#;
    let main = parse_deck_detail_response(detail_json).unwrap().unwrap();
    assert_eq!(main.deck_id, 283);
    assert_eq!(main.character_count, 695_712);
    assert_eq!(main.vndb_ids, vec!["v2002".to_string()]);

    // 3. Parse search response & prefer VN (mediaType=7) over drama CD (mediaType=9) and original over reboot.
    let search_json = r#"{
        "data": [
            {
                "deckId": 118920,
                "mediaType": 9,
                "originalTitle": "シュタインズ・ゲート - 哀心迷図のバベル",
                "romajiTitle": "Steins;Gate Drama",
                "englishTitle": null,
                "characterCount": 59392,
                "parentDeckId": null,
                "links": [],
                "aliases": []
            },
            {
                "deckId": 162400,
                "mediaType": 7,
                "originalTitle": "STEINS;GATE RE:BOOT",
                "romajiTitle": "STEINS;GATE RE:BOOT",
                "englishTitle": "STEINS;GATE RE:BOOT",
                "characterCount": 554359,
                "parentDeckId": null,
                "links": [{"linkType": 2, "url": "https://vndb.org/v2002"}],
                "aliases": []
            },
            {
                "deckId": 283,
                "mediaType": 7,
                "originalTitle": "STEINS;GATE",
                "romajiTitle": "STEINS;GATE",
                "englishTitle": "Steins;Gate",
                "characterCount": 695712,
                "parentDeckId": null,
                "links": [{"linkType": 2, "url": "https://vndb.org/v2002"}],
                "aliases": []
            }
        ]
    }"#;
    let candidates = parse_search_decks_response(search_json).unwrap();
    let best = select_best_deck(&candidates, Some("v2002"), Some("STEINS;GATE")).unwrap();
    assert_eq!(best.deck_id, 283);
    assert_eq!(best.character_count, 695_712);
    let lookup_res = best.to_lookup_result(1_765_000_000);
    assert_eq!(lookup_res.url, "https://jiten.moe/decks/media/283/detail");

    // 4. Local cache persistence + 14-day TTL behavior.
    let tmp = test_tempdir();
    let cache_path = tmp.path().join("jiten_cache.json");
    let mut cache = JitenCacheFile::default();
    store_cache_entry(&mut cache, Some("v2002"), Some("STEINS;GATE"), &lookup_res);
    save_jiten_cache(&cache_path, &cache).unwrap();

    let reloaded = load_jiten_cache(&cache_path);
    // Fresh hit (within 14 days).
    let hit = lookup_cache_entry(
        &reloaded,
        Some("v2002"),
        Some("STEINS;GATE"),
        1_765_000_000 + 86_400,
    )
    .unwrap();
    assert!(hit.from_cache);
    assert_eq!(hit.character_count, 695_712);

    // Expired after 14 days.
    let expired = lookup_cache_entry(
        &reloaded,
        Some("v2002"),
        Some("STEINS;GATE"),
        1_765_000_000 + JITEN_CACHE_TTL_SECONDS + 1,
    );
    assert!(expired.is_none());

    // Ensure non-expired cache satisfies fetch_jiten_for_game_in offline with zero network calls.
    let now_ts = chrono::Utc::now().timestamp();
    let fresh_res = JitenLookupResult {
        fetched_at: now_ts,
        ..lookup_res
    };
    let mut fresh_cache = JitenCacheFile::default();
    store_cache_entry(&mut fresh_cache, Some("v2002"), Some("STEINS;GATE"), &fresh_res);
    save_jiten_cache(&cache_path, &fresh_cache).unwrap();
    let offline_hit = fetch_jiten_for_game_in(
        &cache_path,
        Some("v2002"),
        Some("STEINS;GATE"),
        None,
        false,
    )
    .unwrap();
    assert!(offline_hit.from_cache);
    assert_eq!(offline_hit.character_count, 695_712);
}

#[test]
#[ignore]
fn test_jiten_live_api_steins_gate() {
    let tmp = test_tempdir();
    let cache_path = tmp.path().join("jiten_live_cache.json");
    let res = fetch_jiten_for_game_in(
        &cache_path,
        Some("v2002"),
        Some("STEINS;GATE"),
        None,
        true,
    )
    .expect("live Jiten lookup for Steins;Gate should succeed");
    assert_eq!(res.deck_id, 283);
    assert!(res.character_count > 600_000);
    assert_eq!(res.url, "https://jiten.moe/decks/media/283/detail");
}

#[test]
fn test_sqlite_hook_analytics_persistence_and_backup_restore_compatibility() {
    let tmp = test_tempdir();
    let base_dir = tmp.path();
    let db_path = base_dir.join("stats.db");
    let store = StatsStore::open(&db_path);

    // Seed normal playtime session alongside hook analytics so backup validation checks both.
    assert!(store.add("v2002", "STEINS;GATE", "game.exe", 1_765_000_000, 1_765_003_600, 3600.0, 5.0));

    let mut tracker = ReadingAnalyticsTracker::new(
        HookGameStatsRow::new_for_game("v2002", CODEPAGE_SHIFT_JIS),
        std::collections::HashSet::new(),
    );
    tracker.observe_line("「エル・プサイ・コングルゥ。」", 1_000, false); // 10 chars (>6, hashed)
    tracker.observe_line("「エル・プサイ・コングルゥ！」", 5_000, false); // duplicate (>6, total only)
    tracker.observe_line("「うん。」", 9_000, false); // 2 chars (<=6)
    tracker.advance_reading_time(5.0, true, 10_000);
    tracker.row.jiten_chars = 695_712;
    tracker.row.jiten_url = "https://jiten.moe/decks/media/283/detail".to_string();
    tracker.row.jiten_title = "STEINS;GATE".to_string();
    tracker.row.jiten_fetched_at = 1_765_000_100;
    tracker.row.progress_mode = ProgressMode::ChineseEstimated;
    tracker.row.cn_ratio = 0.55;
    tracker.row.custom_target_chars = 400_000;

    let (row, hashes, removed) = tracker.take_flush_batch().expect("dirty batch expected");
    assert!(removed.is_empty());
    assert_eq!(hashes.len(), 1);
    assert!(store.save_hook_game_batch(&row, &hashes));
    assert!(!tracker.is_dirty());

    // Reload from SQLite and verify seen hash persists across restarts (prevents duplicate inflation).
    let (loaded_row, loaded_hashes) = store.load_hook_game_state("v2002", CODEPAGE_SHIFT_JIS);
    assert_eq!(loaded_row.total_chars_read, 22);
    assert_eq!(loaded_row.unique_chars_read, 12);
    assert_eq!(loaded_row.jiten_chars, 695_712);
    assert_eq!(loaded_row.progress_mode, ProgressMode::ChineseEstimated);
    assert!((loaded_row.cn_ratio - 0.55).abs() < 1e-6);
    assert_eq!(loaded_hashes.len(), 1);

    let mut reloaded_tracker = ReadingAnalyticsTracker::new(loaded_row, loaded_hashes);
    let dup_after_restart =
        reloaded_tracker.observe_line("エル・プサイ・コングルゥ", 15_000, false);
    assert!(dup_after_restart.duplicate_filtered);
    assert_eq!(reloaded_tracker.row.unique_chars_read, 12);
    assert_eq!(reloaded_tracker.row.total_chars_read, 32);

    // Export portable .zip backup (via VACUUM INTO), mutate live DB, then restore and confirm full fidelity.
    fs::write(base_dir.join("games.json"), "[]").unwrap();
    fs::write(base_dir.join("config.json"), "{}").unwrap();
    let zip_path = base_dir.join("backup_test.zip");
    let files = create_backup_zip_in(base_dir, &store, &zip_path).unwrap();
    assert!(files.contains(&"stats.db".to_string()));

    // Overwrite live row to simulate post-backup divergence.
    let wiped = HookGameStatsRow::new_for_game("v2002", CODEPAGE_SHIFT_JIS);
    assert!(store.save_hook_game_batch(&wiped, &[]));
    assert_eq!(store.get_hook_game_stats("v2002").unwrap().unique_chars_read, 0);

    // Restore from .zip backup -> hook_game_stats & hook_seen_hashes restored intact!
    let summary = restore_backup_zip_in(base_dir, &store, &zip_path).unwrap();
    assert!(summary.restored_files.contains(&"stats.db".to_string()));
    let (restored_row, restored_hashes) = store.load_hook_game_state("v2002", CODEPAGE_SHIFT_JIS);
    assert_eq!(restored_row.unique_chars_read, 12);
    assert_eq!(restored_row.jiten_chars, 695_712);
    assert_eq!(restored_hashes.len(), 1);

    // Reset stats for v2002: clears counters + hook_seen_hashes, preserves Jiten metadata & sessions playtime!
    let mut reset_tracker = ReadingAnalyticsTracker::new(restored_row, restored_hashes);
    reset_tracker.reset_counters();
    assert!(store.reset_hook_game_stats(&reset_tracker.row));
    let (after_reset_row, after_reset_hashes) =
        store.load_hook_game_state("v2002", CODEPAGE_SHIFT_JIS);
    assert_eq!(after_reset_row.total_chars_read, 0);
    assert_eq!(after_reset_row.unique_chars_read, 0);
    assert_eq!(after_reset_row.skipped_lines, 0);
    assert_eq!(after_reset_row.hook_reading_seconds, 0.0);
    assert_eq!(after_reset_row.jiten_chars, 695_712);
    assert_eq!(after_reset_row.progress_mode, ProgressMode::ChineseEstimated);
    assert!(after_reset_hashes.is_empty());
    // Playtime sessions remain completely untouched.
    assert_eq!(store.sum_seconds("STEINS;GATE", "v2002"), Some(3600.0));
}

#[test]
fn test_hook_log_ring_buffer_bounds() {
    let mut buf = HookLogBuffer::default();
    for i in 1..=350u64 {
        buf.push(i as i64 * 100, "info", "lunahook", format!("msg {i}"));
    }
    assert_eq!(buf.len(), MAX_HOOK_LOG_ENTRIES);
    let entries = buf.entries();
    assert_eq!(entries.first().unwrap().message, "msg 51");
    assert_eq!(entries.last().unwrap().message, "msg 350");
    buf.clear();
    assert!(buf.is_empty());
}

#[test]
fn test_reading_speed_idle_rollback_respects_idle_after_and_record_time_off() {
    // 1. Verify Idle after = 10s uncounts 10s, and Idle after = 100s uncounts 100s,
    //    restoring exact pre-AFK reading speed (just like session time).
    for idle_after in [10.0_f64, 60.0_f64, 100.0_f64] {
        let mut tracker = ReadingAnalyticsTracker::new(
            HookGameStatsRow::new_for_game("v2002", CODEPAGE_SHIFT_JIS),
            std::collections::HashSet::new(),
        );
        // Active reading for 120s with 600 chars => exact speed 18,000 chars/hr.
        for i in 0..40 {
            tracker.advance_reading_time(3.0, true, 1_000 + i * 3_000);
        }
        for i in 0..10 {
            tracker.observe_line(
                &format!("第{i}回夜の静寂の中で彼女は何も言わずにただ窓の外の星空を見つめていた美しい景色が目の前に広がっている"),
                150_000 + i * 4_000,
                false,
            );
        }
        let speed_before_afk = tracker.snapshot(200_000).session_speed_cph.unwrap();
        let secs_before_afk = tracker.row.hook_reading_seconds;
        assert!((secs_before_afk - 120.0).abs() < 1e-6);

        // User walks away for `idle_after` seconds while status is still "Reading".
        let steps = (idle_after / 2.0) as u64;
        for i in 0..steps {
            tracker.advance_reading_time(2.0, true, 210_000 + i * 2_000);
        }
        assert!((tracker.row.hook_reading_seconds - (120.0 + idle_after)).abs() < 1e-6);
        let speed_during_afk = tracker.snapshot(400_000).session_speed_cph.unwrap();
        assert!(speed_during_afk < speed_before_afk);

        // Engine enters Idle and rolls back `idle_after` seconds -> exact pre-AFK time & speed restored!
        let rolled = tracker.rollback_idle_time(idle_after);
        assert!((rolled - idle_after).abs() < 1e-6);
        assert!((tracker.row.hook_reading_seconds - 120.0).abs() < 1e-6);
        assert!((tracker.session_reading_seconds - 120.0).abs() < 1e-6);
        assert_eq!(
            tracker.snapshot(400_000).session_speed_cph,
            Some(speed_before_afk)
        );

        // Repeated Idle notifications MUST NOT double-subtract.
        assert_eq!(tracker.rollback_idle_time(idle_after), 0.0);
        assert!((tracker.row.hook_reading_seconds - 120.0).abs() < 1e-6);
    }

    // 2. Retroactive idle rollback clamps to the current continuous reading segment
    //    (e.g. if hook was attached mid-game or after a Pause, earlier reading is never touched).
    let mut seg_tracker = ReadingAnalyticsTracker::new(
        HookGameStatsRow::new_for_game("v3003", CODEPAGE_SHIFT_JIS),
        std::collections::HashSet::new(),
    );
    // Segment 1: 60s reading, then Paused (`end_reading_segment`).
    for i in 0..20 {
        seg_tracker.advance_reading_time(3.0, true, 1_000 + i * 3_000);
    }
    seg_tracker.end_reading_segment();
    // Segment 2: 12s reading, then Idle rollback of 60s arrives -> only 12s is subtracted!
    for i in 0..4 {
        seg_tracker.advance_reading_time(3.0, true, 100_000 + i * 3_000);
    }
    let clamped = seg_tracker.rollback_idle_time(60.0);
    assert!((clamped - 12.0).abs() < 1e-6);
    assert!((seg_tracker.row.hook_reading_seconds - 60.0).abs() < 1e-6);

    // 3. When Record Time is OFF (`is_reading = status == Reading && record_time == false`),
    //    `advance_reading_time(..., false, ...)` never advances and reading speed stays frozen.
    let before = seg_tracker.row.hook_reading_seconds;
    seg_tracker.advance_reading_time(5.0, false, 200_000);
    assert!((seg_tracker.row.hook_reading_seconds - before).abs() < 1e-6);
}

#[test]
fn test_lunahook_installer_https_allowlist_zip_cap_and_digest_verification() {
    assert_eq!(MAX_LUNA_UNPACKED_BYTES, 128 * 1024 * 1024);

    // 1. HTTPS & GitHub host allowlist + archive download size cap
    for ok_url in [
        "https://github.com/HIllya51/LunaTranslator/releases/download/v12.1.4.10/LunaTranslator_x64.zip",
        "https://objects.githubusercontent.com/github-production-release-asset/1/LunaTranslator_x64.zip",
        "https://release-assets.githubusercontent.com/github-production-release-asset/1/LunaTranslator_x64.zip",
    ] {
        assert!(validate_lunahook_asset(ok_url, 10_000_000, None).is_ok());
    }
    for bad_url in [
        "http://github.com/HIllya51/LunaTranslator/releases/download/v12/LunaTranslator_x64.zip",
        "https://evil.example/LunaTranslator_x64.zip",
        "https://github.com.evil.com/HIllya51/LunaTranslator/LunaTranslator_x64.zip",
    ] {
        assert!(validate_lunahook_asset(bad_url, 10_000_000, None).is_err());
    }
    assert!(validate_lunahook_asset(
        "https://github.com/HIllya51/LunaTranslator/releases/download/v12/LunaTranslator_x64.zip",
        MAX_LUNA_ARCHIVE_BYTES + 1,
        None,
    )
    .is_err());
    assert!(validate_lunahook_asset(
        "https://github.com/HIllya51/LunaTranslator/releases/download/v12/LunaTranslator_x64.zip",
        1024,
        Some(&json!("sha256:not-valid-hex")),
    )
    .is_err());

    // 2. Build a synthetic valid LunaHook ZIP archive for digest & uncompressed cap tests
    let tmp = test_tempdir();
    let hook_dir = tmp.path().join("hook");
    let zip_path = tmp.path().join("LunaTranslator_x64.zip");
    {
        let file = File::create(&zip_path).unwrap();
        let mut zw = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, tag) in [
            ("LunaTranslator/files/LunaHook/LunaHost64.dll", b"HOST64".as_slice()),
            ("LunaTranslator/files/LunaHook/LunaHook32.dll", b"HOOK32".as_slice()),
            ("LunaTranslator/files/LunaHook/LunaHook64.dll", b"HOOK64".as_slice()),
            ("LunaTranslator/files/LunaHook/LunaSubprocess32.exe", b"SUB32".as_slice()),
            ("LunaTranslator/files/LunaHook/LunaSubprocess64.exe", b"SUB64".as_slice()),
        ] {
            zw.start_file(name, opts).unwrap();
            let mut pe = make_fake_pe(tag);
            pe.resize(2048, 0);
            zw.write_all(&pe).unwrap();
        }
        zw.finish().unwrap();
    }

    // 3. Asset digest verification: matching passes, absent/null passes, mismatch/malformed fails closed
    let zip_bytes = fs::read(&zip_path).unwrap();
    let expected_hash = sha256_hex(&zip_bytes);
    assert_eq!(
        verify_lunahook_archive_digest(&zip_path, Some(&json!(format!("sha256:{expected_hash}"))))
            .unwrap(),
        expected_hash
    );
    assert!(verify_lunahook_archive_digest(&zip_path, None).is_ok());
    assert!(verify_lunahook_archive_digest(&zip_path, Some(&Value::Null)).is_ok());
    assert!(verify_lunahook_archive_digest(
        &zip_path,
        Some(&json!(format!("sha256:{}", "a".repeat(64))))
    )
    .is_err());
    assert!(verify_lunahook_archive_digest(&zip_path, Some(&json!("md5:1234"))).is_err());

    // 4. Total uncompressed ZIP extraction size cap (5 * 2048 = 10240 bytes)
    let err = extract_lunahook_from_zip_with_limit(
        &zip_path,
        &hook_dir,
        "v12.1.4.10",
        "LunaTranslator_x64.zip",
        4096,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        err.contains("uncompressed size limit"),
        "unexpected error: {err}"
    );
    assert!(
        !hook_dir.join(".staging").exists(),
        "staging directory must be cleaned up after rejecting oversized ZIP"
    );
    assert!(matches!(
        inspect_runtime_in(&hook_dir),
        RuntimeInstallStatus::NotInstalled { .. }
    ));

    // Succeeds when total uncompressed size fits within limit
    let manifest = extract_lunahook_from_zip_with_limit(
        &zip_path,
        &hook_dir,
        "v12.1.4.10",
        "LunaTranslator_x64.zip",
        10_240,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(manifest.files.len(), REQUIRED_RUNTIME_FILES.len());
}

#[test]
fn test_legacy_v247_profile_and_settings_migration_zero_data_loss() {
    let old = json!({"texthook": {"collapse_repeated_chars": false,
        "merge_line_breaks": true, "remove_spaces": true}});
    let migrated = TextHookSettings::from_config(&old);
    assert!(!migrated.dedup_repeated_chars);
    assert!(migrated.merge_line_breaks && migrated.remove_spaces);
    assert_eq!(serde_json::from_value::<TextHookSettings>(old["texthook"].clone()).unwrap(), migrated);
    assert_eq!(serde_json::from_value::<TextHookSettings>(migrated.to_value()).unwrap(), migrated);
    // 1. Legacy v2.4.7 global config without Step 1 fields deserializes cleanly with defaults.
    let legacy_cfg = json!({
        "texthook": {
            "enabled": true,
            "auto_attach": true,
            "auto_copy": false,
            "auto_copy_lines": 3,
            "copy_paused": false,
            "pause_hotkey": "Ctrl+Shift+P",
            "flush_delay_ms": 250,
            "dedup_repeated_chars": true,
            "merge_line_breaks": true,
            "remove_spaces": false,
            "drop_consecutive_duplicates": true,
            "codepage": 936,
            "count_skipped_in_progress": true
        }
    });
    let settings = TextHookSettings::from_config(&legacy_cfg);
    assert!(settings.enabled);
    assert_eq!(settings.flush_delay_ms, 250);
    assert_eq!(settings.codepage, 936);
    assert_eq!(settings.max_buffer_size, 3000);
    assert_eq!(settings.max_cache_len, 1000);
    assert_eq!(settings.max_output_len, 1000);
    assert_eq!(settings.inject_delay_ms, 0);
    assert!(!settings.win32_generic_hooks);
    assert!(!settings.auto_select_matching_contexts);

    // Also direct serde deserialization of legacy texthook object succeeds.
    let serde_settings: TextHookSettings =
        serde_json::from_value(legacy_cfg["texthook"].clone()).unwrap();
    assert_eq!(serde_settings, settings);

    // 2. Legacy game profile with `selected_thread` (string) + single `custom_hook_code` + `codepage`.
    let legacy_game_str = json!({
        "title": "D.C.II",
        "exe": "C:\\VN\\DC2\\DC2TYC.exe",
        "texthook": {
            "selected_thread": "Circus1_2|EDNHS8@1CC90:DC2TYC.exe|1234|56",
            "custom_hook_code": "EDNHS8@1CC90:DC2TYC.exe",
            "codepage": 932
        }
    });
    let migrated_str = GameHookProfile::from_game_value(&legacy_game_str);
    assert_eq!(migrated_str.custom_hook_codes, vec!["EDNHS8@1CC90:DC2TYC.exe"]);
    assert_eq!(migrated_str.selected_threads.len(), 1);
    assert_eq!(migrated_str.selected_threads[0].hookname, "Circus1_2");
    assert_eq!(migrated_str.selected_threads[0].hookcode, "EDNHS8@1CC90:DC2TYC.exe");
    assert_eq!(migrated_str.selected_threads[0].ctx, 0x1234);
    assert_eq!(migrated_str.selected_threads[0].ctx2, 0x56);
    assert_eq!(migrated_str.codepage, Some(932));

    // 3. Legacy game profile with `selected_thread` object + `selected_thread_sig` + multiple codes.
    let legacy_game_obj = json!({
        "title": "Test VN",
        "exe": "C:\\VN\\Test\\game.exe",
        "texthook": {
            "selected_thread": {
                "hook_name": "UserHook0",
                "hook_code": "HSN-4@123456:game.exe",
                "ctx": 4096,
                "ctx2": 0
            },
            "custom_hook_code": "HSN-4@123456:game.exe",
            "custom_hook_codes": [
                "HSN-4@123456:game.exe",
                "R10@20000:game.exe",
                "HQ@0:JIT:UNITY:Assembly-CSharp:Text:set_text"
            ],
            "codepage": 950
        }
    });
    let migrated_obj = GameHookProfile::from_game_value(&legacy_game_obj);
    assert_eq!(migrated_obj.custom_hook_codes.len(), 3); // deduplicated
    assert_eq!(migrated_obj.selected_threads.len(), 1);
    assert_eq!(migrated_obj.selected_threads[0].ctx, 4096);
    // Legacy per-game codepage override is honored even when `use_custom_hook_settings` is false.
    let global = TextHookSettings::default();
    assert_eq!(migrated_obj.effective_host_settings(&global).codepage, 950);
    assert_eq!(migrated_obj.effective_host_settings(&global).flush_delay_ms, 200);
}

#[test]
fn test_utf8_char_truncation_and_pre_cleanup_hard_cap() {
    // Multibyte CJK + 4-byte emoji truncation never panics at any boundary.
    let sample = "日本語テスト🌸🎮漢字かなカナABC123";
    let total = sample.chars().count();
    for limit in 0..=total + 5 {
        let tail = truncate_tail_chars(sample, limit);
        assert!(tail.chars().count() <= limit);
        assert!(sample.ends_with(&tail));
        let head = truncate_head_chars(sample, limit);
        assert!(head.chars().count() <= limit);
        assert!(sample.starts_with(&head));
    }

    assert_eq!(pre_cleanup_hard_cap(3000, 0), None);
    assert_eq!(pre_cleanup_hard_cap(3000, 1000), Some(8000));
    assert_eq!(pre_cleanup_hard_cap(10_000, 1000), Some(10_000));
    assert!(!exceeds_max_output_len("あ".repeat(5000).as_str(), 0));
    assert!(!exceeds_max_output_len("あ".repeat(1000).as_str(), 1000));
    assert!(exceeds_max_output_len("あ".repeat(1001).as_str(), 1000));
}

#[test]
fn test_per_game_override_vs_global_default_resolution() {
    let global = TextHookSettings {
        codepage: 932,
        flush_delay_ms: 200,
        max_buffer_size: 3000,
        max_cache_len: 1000,
        max_output_len: 1000,
        inject_delay_ms: 500,
        win32_generic_hooks: false,
        ..Default::default()
    };
    let mut profile = GameHookProfile::default();
    assert_eq!(profile.effective_host_settings(&global), global.host_settings());

    // Custom override enabled -> all 7 fields come from per-game host_settings (clamped).
    profile.use_custom_hook_settings = true;
    profile.host_settings = Some(HookHostSettings {
        codepage: 1252,
        flush_delay_ms: 15_000, // clamped to 10_000
        max_buffer_size: 32,    // clamped to 64
        max_cache_len: 10,      // clamped to 100
        max_output_len: 0,      // unlimited
        inject_delay_ms: 50_000, // clamped to 30_000
        win32_generic_hooks: true,
    });
    let eff = profile.effective_host_settings(&global);
    assert_eq!(eff.codepage, CODEPAGE_LATIN1);
    assert_eq!(eff.flush_delay_ms, 10_000);
    assert_eq!(eff.max_buffer_size, 64);
    assert_eq!(eff.max_cache_len, 100);
    assert_eq!(eff.max_output_len, 0);
    assert_eq!(eff.inject_delay_ms, 30_000);
    assert!(eff.win32_generic_hooks);

    // Toggle override off -> immediately falls back to global defaults!
    profile.use_custom_hook_settings = false;
    assert_eq!(profile.effective_host_settings(&global), global.host_settings());
}

#[test]
fn filter_work_and_replacement_growth_are_bounded() {
    let unique: String = (0x3400..0x9800).filter_map(char::from_u32).collect();
    assert_eq!(dedup_sentence_repeat(&unique), unique);
    assert_eq!(dedup_suffix_shrink(&unique), unique);
    assert_eq!(dedup_prefix_grow(&unique), unique);
    let repeated = "あ".repeat(100_000);
    assert_eq!(dedup_suffix_shrink(&repeated), repeated);
    for malformed in ["", "{漢字/}{", "}{<", "「「」", "」あ「", "<🌸", "}}}}>>>>"] {
        for kind in ALL_FILTER_KINDS {
            let mut rule = TextFilterRule::default_for(kind);
            rule.enabled = true;
            let _ = apply_filter_chain(malformed, &[rule]);
        }
    }
    let regex = ReplaceRule { pattern: "(.+)".into(), replacement: "$1".repeat(100),
        is_regex: true, ..Default::default() };
    assert!(string_replace(&repeated, &[regex]).is_empty());
    let literal = ReplaceRule { pattern: "あ".into(), replacement: "あ".repeat(100),
        ..Default::default() };
    assert!(string_replace(&repeated, &[literal]).is_empty());
    let digits = ReplaceRule { pattern: r"\d+".into(), is_regex: true, ..Default::default() };
    assert_eq!(string_replace(&"1a".repeat(20_000), &[digits]), "a".repeat(20_000));
    let costly = ReplaceRule { pattern: ".*z|a".into(), replacement: "x".into(),
        is_regex: true, ..Default::default() };
    assert!(string_replace(&"a".repeat(50_000), &[costly]).is_empty());
    assert!(validate_regex_pattern("(?i)hello").is_ok());
    assert!(validate_regex_pattern(&"a".repeat(20_000)).is_err());
}

#[test]
fn test_all_5_hook_deduplicators_and_false_positive_guards() {
    // 1. dedup_char_repeat: Auto (0/1) preserves v2.4.6 EmbedKrkrZ Case A & B + guards;
    //    Explicit N >= 2 collapses by exact repeat factor.
    let case_a = "「それとも、プレレゼゼンントトをを無無下下ににすすするるっってていいううのの？？」」";
    let case_a_clean = "「それとも、プレゼントを無下にするっていうの？」";
    let case_b = "「そういうわわけけ、、どどううししてててもも納納得得ででききなないいなならら、、こここれれががアアタタシシかかららののククリリススママススププレレゼゼンントトっっててこここととににししてて♪♪」」";
    let case_b_clean = "「そういうわけ、どうしても納得できないなら、これがアタシからのクリスマスプレゼントってことにして♪」";
    assert_eq!(dedup_char_repeat(case_a, 0), case_a_clean);
    assert_eq!(dedup_char_repeat(case_a, 1), case_a_clean);
    assert_eq!(dedup_char_repeat(case_b, 0), case_b_clean);
    assert_eq!(dedup_char_repeat(case_b, 1), case_b_clean);

    // Explicit N=3 (LunaTranslator doc example) & N=2.
    assert_eq!(dedup_char_repeat("恵恵恵麻麻麻さささんんん", 3), "恵麻さん");
    assert_eq!(
        dedup_char_repeat("恵恵恵麻麻麻さささんんんははは再再再びびび", 3),
        "恵麻さんは再び"
    );
    assert_eq!(dedup_char_repeat("いいいいいいこここととと", 3), "いいこと");
    assert_eq!(dedup_char_repeat("ここんんににちちはは", 2), "こんにちは");
    assert_eq!(dedup_char_repeat("HHeelllloo", 2), "Hello");
    assert_eq!(dedup_char_repeat("「恵恵恵麻麻麻」", 3), "「恵麻」");

    // 2. dedup_line_repeat: Auto & explicit N (concatenated & newline-separated).
    let emasan = "恵麻さんは再び液タブへ視線を落とす。";
    assert_eq!(dedup_line_repeat(&emasan.repeat(3), 0), emasan);
    assert_eq!(
        dedup_line_repeat(&format!("{emasan}\n{emasan}\n{emasan}"), 0),
        emasan
    );
    assert_eq!(dedup_line_repeat("ABCDABCDABCD", 0), "ABCD");
    assert_eq!(dedup_line_repeat("ABCDABCDABCD", 3), "ABCD");
    assert_eq!(dedup_line_repeat("ABCDABCD", 2), "ABCD");
    // Explicit N=3 does NOT touch 2-copy string.
    assert_eq!(dedup_line_repeat("ABCDABCD", 3), "ABCDABCD");
    assert_eq!(dedup_line_repeat("ABCD\nABCD\nABCD", 3), "ABCD");

    // 3. dedup_sentence_repeat: mixed per-sentence repeat counts (`S1×3 + S2×1 + S3×2 -> S1S2S3`).
    let s1 = "恵麻さん……";
    let s2 = "本当に";
    let s3 = "大丈夫ですか？";
    let mixed = format!("{s1}{s1}{s1}{s2}{s3}{s3}");
    assert_eq!(dedup_sentence_repeat(&mixed), format!("{s1}{s2}{s3}"));
    let mixed_nl = format!("{s1}\n{s1}\n{s1}\n{s2}\n{s3}\n{s3}");
    assert_eq!(
        dedup_sentence_repeat(&mixed_nl),
        format!("{s1}\n{s2}\n{s3}")
    );

    // 4. dedup_suffix_shrink (`ABCDBCDCDD -> ABCD`).
    assert_eq!(dedup_suffix_shrink("ABCDBCDCDD"), "ABCD");
    assert_eq!(dedup_suffix_shrink("ABCD\nBCD\nCD\nD"), "ABCD");
    assert_eq!(dedup_suffix_shrink("恵麻さん麻さんさんん"), "恵麻さん");
    assert_eq!(dedup_suffix_shrink("こんにちは"), "こんにちは");

    // 5. dedup_prefix_grow (`AABABCABCD -> ABCD`).
    assert_eq!(dedup_prefix_grow("AABABCABCD"), "ABCD");
    assert_eq!(dedup_prefix_grow("A\nAB\nABC\nABCD"), "ABCD");
    assert_eq!(
        dedup_prefix_grow("AABABCABCD\n恵恵麻恵麻さ恵麻さん"),
        "ABCD\n恵麻さん"
    );
    assert_eq!(dedup_prefix_grow("こんにちは"), "こんにちは");

    // Strict false-positive guards across ALL 5 deduplicators in Auto mode!
    let protected_samples = [
        "いいこと",
        "ここにある",
        "おおきい",
        "ドキドキ",
        "まだまだ",
        "いろいろ",
        "それぞれ",
        "だんだん",
        "……そうか",
        "ああああああ",
        "bookkeeper",
        "committee",
        "balloon",
        "mississippi",
    ];
    for sample in protected_samples {
        assert_eq!(dedup_char_repeat(sample, 0), sample, "char_repeat: {sample}");
        assert_eq!(dedup_line_repeat(sample, 0), sample, "line_repeat: {sample}");
        assert_eq!(dedup_sentence_repeat(sample), sample, "sentence_repeat: {sample}");
        assert_eq!(dedup_suffix_shrink(sample), sample, "suffix_shrink: {sample}");
        assert_eq!(dedup_prefix_grow(sample), sample, "prefix_grow: {sample}");
    }
}

#[test]
fn test_all_13_general_text_filters() {
    // 6. filter_line_breaks (default vs non-CJK space mode).
    assert_eq!(filter_line_breaks("おかし\nいこと", false), "おかしいこと");
    assert_eq!(filter_line_breaks("おかし\nいこと", true), "おかしいこと");
    assert_eq!(filter_line_breaks("Hello,\r\nworld!\nHow are you?", false), "Hello,world!How are you?");
    assert_eq!(filter_line_breaks("Hello,\r\nworld!\nHow are you?", true), "Hello, world! How are you?");

    // 7. remove_spaces.
    assert_eq!(filter_remove_spaces("　こんにちは \t 世界　"), "こんにちは世界");
    assert_eq!(filter_remove_spaces("俺の HP は 50"), "俺のHPは50");

    // 8. filter_control_chars (strips 0x00..=0x1F and 0x7F, preserving \n).
    assert_eq!(
        filter_control_chars("\x00\x01Hello\x07\tWorld\x1B\nLine2\x7F"),
        "HelloWorld\nLine2"
    );

    // 9. filter_non_shift_jis (exact LunaTranslator doc example + ASCII/newline preservation).
    assert_eq!(
        filter_non_shift_jis("エマさんԟのイԠラストは全部大好き！"),
        "エマさんのイラストは全部大好き！"
    );
    assert_eq!(
        filter_non_shift_jis("ABC 123\nエマさん🌸テスト"),
        "ABC 123\nエマさんテスト"
    );

    // 10. strip_ruby_braces (exact LunaTranslator doc example + remaining `{...}` non-greedy strip).
    assert_eq!(
        strip_ruby_braces("「{恵麻/えま}さん、まだ{起き:おき}てる？」"),
        "「恵麻さん、まだ起きてる？」"
    );
    assert_eq!(
        strip_ruby_braces("{color=red}「{漢字/かんじ}」{wait}終わり"),
        "「漢字」終わり"
    );

    // 11. strip_html_tags.
    assert_eq!(
        strip_html_tags("<div id=\"dsds\">こんにちは</div><br/><span>世界</span>"),
        "こんにちは世界"
    );
    assert_eq!(strip_html_tags("a < b and c > d"), "a  d");
    assert_eq!(strip_html_tags("a < b"), "a < b");

    // 12. unicode_normalize (NFKC).
    assert_eq!(
        unicode_normalize("？？？（Ｉ ｇｕｅｓｓ...）"),
        "???(I guess...)"
    );

    // 13. extract_brackets_only (dialogue extraction + narration preservation).
    assert_eq!(
        extract_brackets_only("こなみ「ひとめぼれってやつだよね……」"),
        "「ひとめぼれってやつだよね……」"
    );
    assert_eq!(
        extract_brackets_only("Ａ「おはよう」地の文Ｂ「こんにちは」"),
        "「おはよう」「こんにちは」"
    );
    assert_eq!(
        extract_brackets_only("春の風が優しく吹いていた。"),
        "春の風が優しく吹いていた。"
    );

    // 14. filter_ascii_punct.
    assert_eq!(
        filter_ascii_punct("Hello, [world]! (a/b) 「日本語！」"),
        "Hello world ab 「日本語！」"
    );

    // 15. filter_digits.
    assert_eq!(filter_digits("第12話: Score 980点"), "第話: Score 点");

    // 16. filter_latin_letters.
    assert_eq!(filter_latin_letters("HP500 こんにちはWorld!"), "500 こんにちは!");

    // 17. truncate_lines (from start and from end).
    let three = "line1\nline2\nline3";
    assert_eq!(truncate_lines(three, 1, false), "line1");
    assert_eq!(truncate_lines(three, 2, false), "line1\nline2");
    assert_eq!(truncate_lines(three, 1, true), "line3");
    assert_eq!(truncate_lines(three, 2, true), "line2\nline3");
    assert_eq!(truncate_lines(three, 10, false), three);

    // 18. string_replace (literal, escape, regex, invalid regex non-panic, disabled skipped).
    let rules = vec![
        ReplaceRule {
            enabled: true,
            pattern: "foo".into(),
            replacement: "bar".into(),
            is_regex: false,
            use_escape: false,
        },
        ReplaceRule {
            enabled: false,
            pattern: "bar".into(),
            replacement: "DISABLED".into(),
            is_regex: false,
            use_escape: false,
        },
        ReplaceRule {
            enabled: true,
            pattern: r"\t".into(),
            replacement: " ".into(),
            is_regex: false,
            use_escape: true,
        },
        ReplaceRule {
            enabled: true,
            pattern: r"\[invalid_regex(".into(), // invalid regex must NEVER panic!
            replacement: "X".into(),
            is_regex: true,
            use_escape: false,
        },
        ReplaceRule {
            enabled: true,
            pattern: r"\[([^\]]+)\]".into(),
            replacement: "「$1」".into(),
            is_regex: true,
            use_escape: false,
        },
    ];
    assert_eq!(string_replace("foo\t[恵麻]", &rules), "bar 「恵麻」");
    assert!(validate_regex_pattern(r"\[([^\]]+)\]").is_ok());
    assert!(validate_regex_pattern(r"[unclosed").is_err());
}

#[test]
fn test_filter_order_dependence_legacy_migration_and_utf8_stress() {
    // 1. Filter-order dependence: NFKC before ASCII punct strips fullwidth `？（...）`
    //    after normalizing them to ASCII, whereas ASCII punct before NFKC keeps `？（）`!
    let mut nfkc = TextFilterRule::default_for(FilterKind::UnicodeNormalize);
    nfkc.enabled = true;
    let mut punct = TextFilterRule::default_for(FilterKind::FilterAsciiPunct);
    punct.enabled = true;

    let sample = "？？？（Ｉ ｇｕｅｓｓ...）";
    assert_eq!(
        apply_filter_chain(sample, &[nfkc.clone(), punct.clone()]),
        "I guess"
    );
    assert_eq!(
        apply_filter_chain(sample, &[punct, nfkc]),
        "???(I guess)"
    );

    // 2. Order dependence: strip_ruby_braces vs filter_ascii_punct on `{恵麻/えま}`.
    let mut ruby = TextFilterRule::default_for(FilterKind::StripRubyBraces);
    ruby.enabled = true;
    let mut ascii_p = TextFilterRule::default_for(FilterKind::FilterAsciiPunct);
    ascii_p.enabled = true;
    assert_eq!(
        apply_filter_chain("「{恵麻/えま}さん」", &[ruby.clone(), ascii_p.clone()]),
        "「恵麻さん」"
    );
    assert_eq!(
        apply_filter_chain("「{恵麻/えま}さん」", &[ascii_p, ruby]),
        "「恵麻えまさん」"
    );

    // 3. Normalization guarantees all 18 filters are present and deduplicated.
    let partial = vec![TextFilterRule {
        kind: FilterKind::StripHtmlTags,
        enabled: true,
        ..TextFilterRule::default_for(FilterKind::StripHtmlTags)
    }];
    let normalized = normalize_filter_chain(partial);
    assert_eq!(normalized.len(), ALL_FILTER_KINDS.len());
    assert_eq!(normalized[0].kind, FilterKind::StripHtmlTags);
    assert!(normalized[0].enabled);

    // 4. Legacy v2.4.7 config migration (no `text_filters` key) maps flags into default order.
    let legacy_v247 = json!({
        "texthook": {
            "enabled": true,
            "dedup_repeated_chars": false,
            "merge_line_breaks": true,
            "remove_spaces": true
        }
    });
    let settings = TextHookSettings::from_config(&legacy_v247);
    let resolved = settings.resolved_text_filters();
    assert_eq!(resolved.len(), 18);
    assert!(!filter_enabled(&resolved, FilterKind::DedupCharRepeat));
    assert!(filter_enabled(&resolved, FilterKind::FilterLineBreaks));
    assert!(filter_enabled(&resolved, FilterKind::RemoveSpaces));
    let pipe_cfg = settings.pipeline_config();
    assert_eq!(clean_text_line("ここんん\n テスト", &pipe_cfg), "ここんんテスト");

    // 5. UTF-8 / multibyte / emoji / stress safety: zero panics on extreme inputs.
    let mut all_enabled = default_text_filters();
    for rule in &mut all_enabled {
        rule.enabled = true;
        if rule.kind == FilterKind::StringReplace {
            rule.replace_rules = vec![
                ReplaceRule {
                    enabled: true,
                    pattern: "(((".into(), // invalid regex
                    replacement: "\\".into(),
                    is_regex: true,
                    use_escape: true,
                },
                ReplaceRule {
                    enabled: true,
                    pattern: "🌸".into(),
                    replacement: "★".into(),
                    is_regex: false,
                    use_escape: false,
                },
            ];
        }
    }
    let tricky = "🌸\u{FEFF}\x00\x1F<div>こなみ「{恵麻/えま}さんԟ123ABC！」</div>\r\n🌸テスト";
    let _ = apply_filter_chain(tricky, &all_enabled);
    let huge = "あいうえお🌸".repeat(500);
    let _ = apply_filter_chain(&huge, &all_enabled);
}
