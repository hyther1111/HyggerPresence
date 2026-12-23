//! Hygger Presence - multi-platform VN ratings and rankings (VNDB + Bangumi + ErogameScape).
//!
//! 1:1 port of `hp2/ratings.py` plus `merge_vndb()` and `format_ratings_summary()`
//! from `hp2/ui.py`.

use crate::core::APP_DIR;
use crate::egs_webview::{fetch_batch_via_webview, fetch_via_webview_with_r18, EgsBatchItem};
use crate::vndb::{
    fetch_complete_release_enrichment, fetch_complete_release_enrichment_batch, fetch_vndb,
    fetch_vndb_batch_cancellable, fetch_vndb_ranks_cancellable, parse_vndb_id, send_with_backoff,
    shared_http_client, VnReleaseEnrichment,
};
use crate::winapi::monotonic_secs;
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT as HDR_USER_AGENT,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

// ====================== CONSTANTS (VERBATIM FROM hp2/ratings.py) ======================

pub const BANGUMI_API: &str = "https://api.bgm.tv/v0";
pub const BANGUMI_UA: &str =
    "hyther1111/HyggerPresence (https://github.com/hyther1111/HyggerPresence)";
const BANGUMI_WEB_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
pub const EGS_SQL_URL: &str =
    "https://erogamescape.dyndns.org/~ap2/ero/toukei_kaiseki/sql_for_erogamer_form.php";
pub const EGS_UA: &str =
    "HyggerPresence/2.4.0 (+https://github.com/hyther1111/HyggerPresence)";

pub const EGS_COOLDOWN: f64 = 120.0;
pub const EGS_MATCHED_CACHE_DAYS: u64 = 21;
pub const EGS_UNMATCHED_CACHE_DAYS: u64 = 3;
pub const EGS_MATCHER_VERSION: u32 = 2;

static EGS_BLOCKED_UNTIL: Mutex<f64> = Mutex::new(0.0);
static EGS_CACHE_LOCK: Mutex<()> = Mutex::new(());
static RUNTIME_BANGUMI_TOKEN: LazyLock<RwLock<String>> =
    LazyLock::new(|| RwLock::new(String::new()));

/// Update the in-memory runtime Bangumi token (called on startup and config save; never logged).
pub fn set_runtime_bangumi_token(token: &str) {
    let clean = token.trim().to_string();
    *RUNTIME_BANGUMI_TOKEN
        .write()
        .unwrap_or_else(|e| e.into_inner()) = clean;
}

/// Read the current in-memory runtime Bangumi token (empty if unconfigured).
pub fn runtime_bangumi_token() -> String {
    RUNTIME_BANGUMI_TOKEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

static EGS_EDITION_JP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\s+[^ ]*?(?:スペシャルプライス版|体験版|ダウンロード版|パッケージ版|限定版|通常版|廉価版|復刻版|初回.*?版|描き下ろし|DVDPG.*|DVD.*?版|Windows版|リニューアル|完全版|リメイク版).*$",
    )
    .unwrap()
});
static EGS_EDITION_EN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s+(?:Memorial Edition|WORLD'S END COMPLETE)$").unwrap()
});
static EGS_PAREN_ASCII_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(.*?\)").unwrap());
static EGS_PAREN_FULL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"（.*?）").unwrap());
static EGS_ANGLE_FULL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"＜.+?＞").unwrap());
static EGS_ANGLE_ASCII_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<.+?>").unwrap());
static EGS_PUNCT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[-－―～〜━\[\]『』「」~'…！？!？。♥❤☆/♡★‥○,，、【】◆●∽＋‼＿◯※♠×▼％#∞’&:：＇"＊*＆`_¨◇♪･@＠─|+．・]"#)
        .unwrap()
});
static EGS_COMPARE_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[\s\-－―～〜~━_・．.,，、!！?？:：;；'"’`()（）\[\]【】「」『』＜＞<>☆★♥♡♪/\\|+=]+"#)
        .unwrap()
});
static EGS_X_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i) x ").unwrap());
static EGS_WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());
static DATE_FULL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d{4})[-/年.](\d{1,2})(?:[-/月.](\d{1,2}))?").unwrap());
static DATE_YEAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(19\d{2}|20\d{2})\b").unwrap());
static EGS_NUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)").unwrap());
static EGS_TOOLTIP_DIV_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?si)<div[^>]*class=["'][^"']*tooltip[^"']*["'][^>]*>.*?</div>"#).unwrap());
static EGS_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?si)<a[^>]*href=["']([^"']*game\.php\?game=(\d+)[^"']*)["'][^>]*>"#).unwrap());
static EGS_DETAIL_MEDIAN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?si)id=["']median["'][^>]*>.*?<td[^>]*>(.*?)</td>"#).unwrap());
static EGS_DETAIL_AVG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?si)id=["']average["'][^>]*>.*?<td[^>]*>(.*?)</td>"#).unwrap());
static EGS_DETAIL_COUNT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?si)id=["']count["'][^>]*>.*?<td[^>]*>(.*?)</td>"#).unwrap());

static BGM_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:bgm\.tv|bangumi\.tv)/subject/(\d+)|subject/(\d+)").unwrap());
static BGM_HTML_AVG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?si)property=["']v:average["'][^>]*>\s*([0-9]+(?:\.[0-9]+)?)\s*<"#).unwrap()
});
static BGM_HTML_VOTES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?si)property=["']v:votes["'][^>]*>\s*([0-9,]+)\s*<"#).unwrap()
});
static BGM_HTML_RANK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?si)Bangumi\s+Game\s+Ranked[^#]{0,40}#(\d+)"#).unwrap()
});
static BGM_HTML_NON_GAME_RANK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?si)Bangumi\s+(?:Music|Anime|Book|Real)\s+Ranked"#).unwrap()
});
static BGM_HTML_NON_GAME_NAV_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?si)(?:href=["']/(?:music|anime|book|real)["'][^>]*class=["'][^"']*focus|class=["'][^"']*focus[^"']*["'][^>]*href=["']/(?:music|anime|book|real)["']|chl_(?:music|anime|book|real)[^"']*focus|focus[^"']*chl_(?:music|anime|book|real))"#)
        .unwrap()
});
static BGM_HTML_H1_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?si)<h1[^>]*class=["'][^"']*nameSingle[^"']*["'][^>]*>(.*?)</h1>"#).unwrap()
});
static BGM_HTML_TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?si)<title[^>]*>(.*?)</title>"#).unwrap());
static BGM_SEARCH_PUNCT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[－―～〜━\[\]『』「」~'…！？!？。♥❤☆♡★‥○,，、【】◆×▼’&＇"＊*?:：♪・．]"#)
        .unwrap()
});
static BGM_TRAILING_DASH_SUB_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+-[^-]+-$").unwrap());
static ASCII_CONSOLE_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^a-z0-9])(ps4|ps3|ps2|vita|switch)(?:$|[^a-z0-9])").unwrap()
});
static BGM_ASCII_MEDIA_PENALTY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^a-z0-9])(ost|soundtrack|vocal\s*co?llection|drama\s*cd|original\s+sound|append|trial|demo)(?:$|[^a-z0-9])")
        .unwrap()
});
static EGS_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:game\.php\?)?game=(\d+)").unwrap());
static TR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?si)<tr[^>]*>(.*?)</tr>").unwrap());
static TD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?si)<t[dh][^>]*>(.*?)</t[dh]>").unwrap());
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static NORM_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[\s\-_~〜・:：!！?？'"「」『』()（）\[\]【】.,。、]+"#).unwrap()
});
static BGM_TRIM_SPLIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+[-－―～〜~]|\s*[!！?？/／～〜]+").unwrap());

pub const VNDB_FIELDS: &[&str] = &[
    "title",
    "original",
    "romanized",
    "developer",
    "year",
    "rating_average",
    "rating_weighted",
];

pub const RATING_FIELDS: &[&str] = &[
    "vndb_rank",
    "vndb_popularity",
    "vndb_votes",
    "bangumi_id",
    "bangumi_url",
    "bangumi_checked_id",
    "bangumi_rating",
    "bangumi_rank",
    "bangumi_votes",
    "egs_id",
    "egs_median",
    "egs_average",
    "egs_rank",
    "egs_votes",
    "vndb_vote",
    "vndb_started",
    "vndb_finished",
    "vndb_notes",
    "length_minutes",
    "length_votes",
];

// ====================== NORMALIZATION & ID PARSING ======================

/// Normalize a title for fuzzy comparison across platforms (NFKC + lowercase + strip punctuation).
pub fn norm_title(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    let lower = nfkc.to_lowercase();
    NORM_STRIP_RE.replace_all(&lower, "").into_owned()
}

/// Extract numeric Bangumi subject ID from a URL or bare digit string.
pub fn parse_bangumi_id(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() {
        return String::new();
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return text.to_string();
    }
    if text.to_lowercase().contains("subject/") {
        if let Some(caps) = BGM_ID_RE.captures(text) {
            if let Some(m) = caps.get(1).or_else(|| caps.get(2)) {
                return m.as_str().to_string();
            }
        }
    }
    String::new()
}

/// Extract numeric ErogameScape game ID from a URL or bare digit string.
pub fn parse_egs_id(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() {
        return String::new();
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        return text.to_string();
    }
    if text.to_lowercase().contains("game=") {
        if let Some(caps) = EGS_ID_RE.captures(text) {
            if let Some(m) = caps.get(1) {
                return m.as_str().to_string();
            }
        }
    }
    String::new()
}

// ====================== BANGUMI ======================

pub fn bangumi_subject_url(id: &str) -> String {
    let bid = parse_bangumi_id(id);
    if bid.is_empty() {
        String::new()
    } else {
        format!("https://bgm.tv/subject/{bid}")
    }
}

pub fn fmt_bgm_subject(subject: &Value) -> Value {
    let rating = subject.get("rating").and_then(Value::as_object);
    let score = rating.and_then(|r| r.get("score")).and_then(Value::as_f64);
    // v0 subjects put rank inside rating; legacy search puts rank at top level.
    let rank = rating
        .and_then(|r| r.get("rank"))
        .filter(|v| !v.is_null())
        .or_else(|| subject.get("rank").filter(|v| !v.is_null()))
        .and_then(Value::as_i64);
    let total = rating.and_then(|r| r.get("total")).and_then(Value::as_i64);

    let score_text = match score {
        Some(s) if s > 0.0 => format!("{s:.1}"),
        _ => "N/A".to_string(),
    };
    let rank_text = match rank {
        Some(r) if r > 0 => format!("#{r}"),
        _ => "N/A".to_string(),
    };
    let votes_text = match total {
        Some(t) if t > 0 => t.to_string(),
        _ => "N/A".to_string(),
    };
    let id_text = match subject.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let url_text = bangumi_subject_url(&id_text);
    json!({
        "bangumi_id": id_text,
        "bangumi_url": url_text,
        "bangumi_rating": score_text,
        "bangumi_rank": rank_text,
        "bangumi_votes": votes_text,
    })
}

/// Strict Bangumi subject type guard: only `type == 4` (Games) is ever accepted.
pub fn is_bgm_game_subject(subject: &Value) -> bool {
    subject.get("type").and_then(Value::as_i64) == Some(4)
}

/// Build HTTP headers for Bangumi API requests, attaching `Authorization: Bearer <token>`
/// when a non-empty token is provided (never logs the token).
pub fn build_bangumi_headers(json_body: bool, bangumi_token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(HDR_USER_AGENT, HeaderValue::from_static(BANGUMI_UA));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if json_body {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    let clean = bangumi_token.trim();
    if !clean.is_empty() {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {clean}")) {
            headers.insert(AUTHORIZATION, val);
        }
    }
    headers
}

/// Verify a Bangumi Personal Access Token via `GET https://api.bgm.tv/v0/me`.
/// Never logs or echoes the token in responses or error messages.
pub fn verify_bangumi_token(token: &str, timeout_secs: u64) -> Value {
    let clean = token.trim();
    if clean.is_empty() {
        return json!({
            "ok": false,
            "username": "",
            "nickname": "",
            "error": "Token is empty."
        });
    }
    if HeaderValue::from_str(&format!("Bearer {clean}")).is_err() {
        return json!({
            "ok": false,
            "username": "",
            "nickname": "",
            "error": "Invalid Bangumi access token format."
        });
    }
    let client = crate::vndb::build_client(timeout_secs);
    let resp = match client
        .get(format!("{BANGUMI_API}/me"))
        .headers(build_bangumi_headers(false, clean))
        .timeout(Duration::from_secs(timeout_secs))
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "ok": false,
                "username": "",
                "nickname": "",
                "error": format!("Network error: {}", e.without_url())
            });
        }
    };
    let status = resp.status().as_u16();
    if status == 401 {
        return json!({
            "ok": false,
            "username": "",
            "nickname": "",
            "error": "Invalid or expired Bangumi access token (401)."
        });
    }
    if status == 403 {
        return json!({
            "ok": false,
            "username": "",
            "nickname": "",
            "error": "Bangumi access token lacks required permission (403)."
        });
    }
    if !resp.status().is_success() {
        return json!({
            "ok": false,
            "username": "",
            "nickname": "",
            "error": format!("Bangumi API returned HTTP {status}.")
        });
    }
    let data = match resp.json::<Value>() {
        Ok(d) => d,
        Err(_) => {
            return json!({
                "ok": false,
                "username": "",
                "nickname": "",
                "error": "Unexpected response from Bangumi API."
            });
        }
    };
    let username = data
        .get("username")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .or_else(|| data.get("id").and_then(Value::as_i64).map(|n| n.to_string()))
        .unwrap_or_default();
    let nickname = data
        .get("nickname")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| username.clone());
    json!({
        "ok": true,
        "username": username,
        "nickname": nickname,
        "error": ""
    })
}

/// Parse live score, rank, and vote count from `https://bgm.tv/subject/{id}` HTML.
/// Rejects login walls, error pages, non-game pages (Music/Book/Anime/Real), and audio/CD titles.
pub fn parse_bangumi_subject_html(html: &str, subject_id: &str) -> Option<Value> {
    parse_bangumi_subject_html_for_targets(html, subject_id, &[])
}

pub fn parse_bangumi_subject_html_for_targets(
    html: &str,
    subject_id: &str,
    target_titles: &[String],
) -> Option<Value> {
    if BGM_HTML_NON_GAME_RANK_RE.is_match(html) || BGM_HTML_NON_GAME_NAV_RE.is_match(html) {
        return None;
    }
    let page_title = BGM_HTML_H1_RE
        .captures(html)
        .or_else(|| BGM_HTML_TITLE_RE.captures(html))
        .and_then(|c| c.get(1))
        .map(|m| {
            let dec = html_escape::decode_html_entities(m.as_str());
            TAG_RE.replace_all(&dec, " ").trim().to_string()
        })
        .unwrap_or_default();
    if !page_title.is_empty() && bgm_append_or_ost_penalty(&[page_title.as_str()], target_titles) < 0.0
    {
        return None;
    }

    let score = BGM_HTML_AVG_RE
        .captures(html)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().trim().parse::<f64>().ok())
        .filter(|&v| v > 0.0);
    let votes = BGM_HTML_VOTES_RE
        .captures(html)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().replace(',', "").trim().parse::<i64>().ok())
        .filter(|&v| v > 0);
    let rank = BGM_HTML_RANK_RE
        .captures(html)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().trim().parse::<i64>().ok())
        .filter(|&v| v > 0);

    if score.is_none() && votes.is_none() && rank.is_none() {
        return None;
    }

    let bid = parse_bangumi_id(subject_id);
    let score_text = match score {
        Some(s) => format!("{s:.1}"),
        None => "N/A".to_string(),
    };
    let rank_text = match rank {
        Some(r) => format!("#{r}"),
        None => "N/A".to_string(),
    };
    let votes_text = match votes {
        Some(v) => v.to_string(),
        None => "N/A".to_string(),
    };
    Some(json!({
        "bangumi_id": bid,
        "bangumi_url": bangumi_subject_url(&bid),
        "bangumi_rating": score_text,
        "bangumi_rank": rank_text,
        "bangumi_votes": votes_text,
    }))
}

fn parse_four_digit_year(s: &str) -> Option<i32> {
    let year = s.trim().get(..4)?.parse::<i32>().ok()?;
    (1000..=9999).contains(&year).then_some(year)
}

fn item_bgm_names(item: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for key in ["name", "name_cn"] {
        if let Some(s) = item.get(key).and_then(Value::as_str) {
            let n = norm_title(s);
            if !n.is_empty() {
                names.push(n);
            }
        }
    }
    names
}

fn item_bgm_date(item: &Value) -> &str {
    item.get("date")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| item.get("air_date").and_then(Value::as_str))
        .unwrap_or("")
}

pub fn score_bgm_candidate_split(
    item: &Value,
    raw_titles: &[String],
    fallback_queries: &[String],
    year: &str,
) -> i64 {
    let names = item_bgm_names(item);
    let mut title_score: i64 = 0;

    for q in raw_titles {
        let nq = norm_title(q);
        if nq.is_empty() {
            continue;
        }
        if names.iter().any(|n| n == &nq) {
            title_score = title_score.max(100);
            break;
        }
        if names.iter().any(|n| n.contains(&nq) || nq.contains(n)) {
            title_score = title_score.max(35);
        }
    }

    if title_score < 100 {
        for q in fallback_queries {
            let nq = norm_title(q);
            if nq.is_empty() {
                continue;
            }
            if names.iter().any(|n| n == &nq) {
                title_score = title_score.max(50);
            } else if names.iter().any(|n| n.contains(&nq) || nq.contains(n)) {
                title_score = title_score.max(20);
            }
        }
    }

    // Require an actual title match so release year + vote count never pick an unrelated subject.
    if title_score <= 0 {
        return 0;
    }

    let mut score = title_score;
    let target_year = parse_four_digit_year(year);
    let item_year = parse_four_digit_year(item_bgm_date(item));
    if let (Some(ty), Some(iy)) = (target_year, item_year) {
        if ty == iy {
            score += 25;
        }
    }
    let total = item
        .get("rating")
        .and_then(|r| r.get("total"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    score += 20_i64.min(total / 50);
    score
}

pub fn score_bgm_candidate(item: &Value, queries: &[String], year: &str) -> i64 {
    score_bgm_candidate_split(item, queries, &[], year)
}

/// Build ordered search keywords including punctuation-trimmed fallbacks.
pub fn bgm_search_queries(titles: &[String]) -> Vec<String> {
    let mut raw = Vec::new();
    for t in titles {
        let clean = t.trim().to_string();
        if !clean.is_empty() && !raw.contains(&clean) {
            raw.push(clean);
        }
    }
    let mut queries = raw.clone();
    for clean in &raw {
        if let Some(first) = BGM_TRIM_SPLIT_RE.split(clean).next() {
            let trimmed = first.trim().to_string();
            if trimmed.chars().count() >= 2 && !queries.contains(&trimmed) {
                queries.push(trimmed);
            }
        }
    }
    queries
}

#[cfg(test)]
fn bgm_split_queries(titles: &[String]) -> (Vec<String>, Vec<String>) {
    let mut raw = Vec::new();
    for t in titles {
        let clean = t.trim().to_string();
        if !clean.is_empty() && !raw.contains(&clean) {
            raw.push(clean);
        }
    }
    let mut fallbacks = Vec::new();
    for clean in &raw {
        if let Some(first) = BGM_TRIM_SPLIT_RE.split(clean).next() {
            let trimmed = first.trim().to_string();
            if trimmed.chars().count() >= 2 && !raw.contains(&trimmed) && !fallbacks.contains(&trimmed) {
                fallbacks.push(trimmed);
            }
        }
    }
    (raw, fallbacks)
}

fn bgm_web_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(HDR_USER_AGENT, HeaderValue::from_static(BANGUMI_WEB_UA));
    headers
}

/// Normalize a title into a Bangumi search keyword (`vndb-external-scores.user.js` parity).
pub fn normalize_bgm_search_query(raw: &str) -> String {
    let mut q = to_half_width(raw);
    if let (Some(first), Some(last)) = (q.find('～'), q.rfind('～')) {
        if first != last {
            let p1 = q[..first + '～'.len_utf8()].replace('～', " ");
            let p2 = &q[first + '～'.len_utf8()..last];
            let p3 = q[last..].replace('～', " ");
            q = format!("{p1}{p2}{p3}");
        }
    }
    q = q.replace(['＝', '='], " ");
    q = EGS_PAREN_ASCII_RE.replace_all(&q, " ").into_owned();
    q = EGS_PAREN_FULL_RE.replace_all(&q, " ").into_owned();
    q = EGS_ANGLE_FULL_RE.replace_all(&q, " ").into_owned();
    q = EGS_ANGLE_ASCII_RE.replace_all(&q, " ").into_owned();
    q = BGM_SEARCH_PUNCT_RE.replace_all(&q, " ").into_owned();
    q = q.replace("...", " ");
    if let Some(idx) = q.find("～っ") {
        q.truncate(idx);
    }
    q = BGM_TRAILING_DASH_SUB_RE.replace(&q, "").into_owned();
    q = EGS_WS_RE.replace_all(&q, " ").into_owned();
    let trimmed = q.trim();
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
        return raw.trim().to_string();
    }
    trimmed.to_string()
}

/// Strong penalty (`-55.0`) on append/trial/OST/soundtrack/vocal-collection/drama-CD/fanbook
/// Bangumi candidates when none of the target VN titles contain that term.
pub fn bgm_append_or_ost_penalty(cand_names: &[&str], target_names: &[String]) -> f64 {
    const CJK_TERMS: &[&str] = &[
        "アペンドディスク",
        "アペンド",
        "追加ディスク",
        "体験版",
        "デモ版",
        "特典ディスク",
        "サウンドトラック",
        "ファンブック",
        "ボーカルコレクション",
        "キャラクターソング",
        "キャラソン",
        "ドラマcd",
        "テーマソング",
        "マキシシングル",
        "主題歌",
    ];
    let target_lows: Vec<String> = target_names
        .iter()
        .map(|t| to_half_width(t).to_lowercase())
        .collect();
    for raw_cand in cand_names {
        let cand = to_half_width(raw_cand).to_lowercase();
        if cand.is_empty() {
            continue;
        }
        for &term in CJK_TERMS {
            if cand.contains(term) && !target_lows.iter().any(|t| t.contains(term)) {
                return -55.0;
            }
        }
        for caps in BGM_ASCII_MEDIA_PENALTY_RE.captures_iter(&cand) {
            if let Some(m) = caps.get(1) {
                let tok = m.as_str().to_lowercase();
                if !target_lows.iter().any(|t| t.contains(&tok)) {
                    return -55.0;
                }
            }
        }
    }
    0.0
}

fn build_bgm_queries_and_targets(
    titles: &[String],
    release_aliases: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut full_targets = Vec::new();
    let mut add_full = |raw: &str| {
        let clean = raw.trim();
        if clean.chars().count() >= 2 && !full_targets.iter().any(|s: &String| s == clean) {
            full_targets.push(clean.to_string());
        }
    };
    if let Some(first) = titles.first() {
        add_full(first);
        let stripped = strip_edition_suffix(first);
        add_full(&stripped);
    }
    for alias in release_aliases {
        add_full(alias);
    }
    for t in titles.iter().skip(1) {
        add_full(t);
        let stripped = strip_edition_suffix(t);
        add_full(&stripped);
    }

    let mut split_targets = Vec::new();
    let mut add_split = |raw: &str| {
        let clean = raw.trim();
        if clean.chars().count() >= 2
            && !full_targets.iter().any(|s| s == clean)
            && !split_targets.iter().any(|s: &String| s == clean)
        {
            split_targets.push(clean.to_string());
        }
    };
    for t in &full_targets {
        if let Some(main) = split_title_and_subtitle(t).first() {
            add_split(main);
        }
        if let Some(first) = BGM_TRIM_SPLIT_RE.split(t).next() {
            add_split(first);
        }
    }

    // Deduplicated normalized queries: [native_title, split_main_title, release_aliases, en_title]
    let mut queries = Vec::new();
    let mut add_query = |raw: &str| {
        let norm = normalize_bgm_search_query(raw);
        if norm.chars().count() >= 2 && !queries.contains(&norm) {
            queries.push(norm);
        }
    };
    if let Some(native) = titles.first() {
        add_query(native);
    }
    if let Some(split_main) = split_targets.first() {
        add_query(split_main);
    }
    for alias in release_aliases {
        add_query(alias);
    }
    for t in titles.iter().skip(1) {
        add_query(t);
    }
    queries.truncate(4);
    (queries, full_targets, split_targets)
}

fn item_bgm_raw_names(item: &Value) -> Vec<&str> {
    let mut out = Vec::new();
    for key in ["name", "name_cn"] {
        if let Some(s) = item.get(key).and_then(Value::as_str).map(str::trim) {
            if !s.is_empty() {
                out.push(s);
            }
        }
    }
    out
}

/// Score a Bangumi candidate with strict `type == 4` guard, Dice bigram similarity,
/// release-date matching (`+45` YMD / `+25` YM / `+8` Y / `-18` mismatch), vote tiebreaker
/// (`+min(5.0, log10(votes + 1))`), and `-55` append/trial/OST/drama-CD penalty.
/// Returns `None` if `subject.type != 4`.
pub fn score_bgm_candidate_dice(
    item: &Value,
    full_targets: &[String],
    split_targets: &[String],
    preferred_release_date: &str,
    vn_release_date: &str,
) -> Option<(f64, f64, i32, f64)> {
    if !is_bgm_game_subject(item) {
        return None;
    }
    let cand_names = item_bgm_raw_names(item);
    if cand_names.is_empty() {
        return None;
    }

    let mut best_full_sim = 0.0_f64;
    for target in full_targets {
        for cand in &cand_names {
            let sim = dice_similarity(target, cand);
            if sim > best_full_sim {
                best_full_sim = sim;
            }
        }
    }
    let mut best_split_sim = 0.0_f64;
    for target in split_targets {
        for cand in &cand_names {
            let sim = dice_similarity(target, cand);
            if sim > best_split_sim {
                best_split_sim = sim;
            }
        }
    }
    let effective_sim = best_full_sim.max(best_split_sim * 0.85);

    let item_date = item_bgm_date(item);
    let primary_date = if !preferred_release_date.trim().is_empty() {
        preferred_release_date.trim()
    } else {
        vn_release_date.trim()
    };
    let d_score = if !primary_date.is_empty() && !item_date.is_empty() {
        date_match_score(item_date, primary_date)
    } else {
        0
    };
    let mut date_bonus = match d_score {
        3 => 45.0,
        2 => 25.0,
        1 => 8.0,
        -1 => -18.0,
        _ => 0.0,
    };
    // Secondary check against VN-level release date only softens a mismatch without ever
    // tying with the preferred complete PC/R18 release date.
    if d_score == -1
        && !preferred_release_date.trim().is_empty()
        && !vn_release_date.trim().is_empty()
        && !item_date.is_empty()
        && date_match_score(item_date, vn_release_date) >= 2
    {
        date_bonus = 0.0;
    }

    let votes = item
        .get("rating")
        .and_then(|r| r.get("total"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let vote_bonus = if votes > 0.0 {
        (votes + 1.0).log10().min(5.0)
    } else {
        0.0
    };
    let penalty = bgm_append_or_ost_penalty(&cand_names, full_targets);
    let total = effective_sim * 100.0 + date_bonus + vote_bonus + penalty;
    Some((total, effective_sim, d_score, penalty))
}

fn bgm_candidate_passes_threshold(effective_sim: f64, d_score: i32, penalty: f64) -> bool {
    if penalty < 0.0 {
        return false;
    }
    if d_score == 3 && effective_sim >= 0.45 {
        return true;
    }
    if d_score == 2 && effective_sim >= 0.55 {
        return true;
    }
    effective_sim >= 0.60
}

/// Pick the best Bangumi `type == 4` game candidate from `items`, enforcing strict non-game
/// rejection, OST/append penalties, and minimum similarity thresholds.
pub fn pick_best_bgm_candidate<'a>(
    items: &'a [Value],
    full_targets: &[String],
    split_targets: &[String],
    preferred_release_date: &str,
    vn_release_date: &str,
) -> Option<(&'a Value, f64, f64, i32)> {
    let mut best: Option<(&Value, f64, f64, i32, f64)> = None;
    for item in items {
        let Some((total, eff_sim, d_score, penalty)) = score_bgm_candidate_dice(
            item,
            full_targets,
            split_targets,
            preferred_release_date,
            vn_release_date,
        ) else {
            continue;
        };
        if best.is_none_or(|(_, prev_total, _, _, _)| total > prev_total) {
            best = Some((item, total, eff_sim, d_score, penalty));
        }
    }
    let (item, total, eff_sim, d_score, penalty) = best?;
    if bgm_candidate_passes_threshold(eff_sim, d_score, penalty) {
        Some((item, total, eff_sim, d_score))
    } else {
        None
    }
}

fn fetch_bangumi_subject_html(
    bid: &str,
    target_titles: &[String],
    timeout_secs: u64,
    client: &Client,
    cancel: Option<&AtomicBool>,
) -> Option<Value> {
    let page_url = bangumi_subject_url(bid);
    if page_url.is_empty() {
        return None;
    }
    let resp = send_with_backoff(
        || {
            client
                .get(&page_url)
                .headers(bgm_web_headers())
                .timeout(Duration::from_secs(timeout_secs))
        },
        1,
        cancel,
    )
    .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = resp.text().ok()?;
    parse_bangumi_subject_html_for_targets(&html, bid, target_titles)
}

enum StoredBgmFetch {
    Game(Value, Option<Value>),
    RejectedNonGame,
    Unavailable,
}

/// Fetch live subject stats from `GET /v0/subjects/{id}` (with optional Bearer token).
/// Hard-rejects any subject where `type != 4` (never falling back to HTML on non-games).
fn fetch_bangumi_subject_live(
    bid: &str,
    bangumi_token: &str,
    target_titles: &[String],
    timeout_secs: u64,
    client: &Client,
    cancel: Option<&AtomicBool>,
) -> StoredBgmFetch {
    if bid.is_empty() {
        return StoredBgmFetch::Unavailable;
    }
    let subj_url = format!("{BANGUMI_API}/subjects/{bid}");
    if let Ok(resp) = send_with_backoff(
        || {
            client
                .get(&subj_url)
                .headers(build_bangumi_headers(false, bangumi_token))
                .timeout(Duration::from_secs(timeout_secs))
        },
        2,
        cancel,
    ) {
        if resp.status().is_success() {
            if let Ok(data) = resp.json::<Value>() {
                if !is_bgm_game_subject(&data) {
                    return StoredBgmFetch::RejectedNonGame;
                }
                let mut formatted = fmt_bgm_subject(&data);
                let missing_votes =
                    formatted.get("bangumi_votes").and_then(Value::as_str) == Some("N/A");
                if missing_votes {
                    if let Some(html_stats) =
                        fetch_bangumi_subject_html(bid, target_titles, timeout_secs, client, cancel)
                    {
                        formatted = html_stats;
                    }
                }
                return StoredBgmFetch::Game(formatted, Some(data));
            }
        } else if resp.status().as_u16() == 404 {
            // 404 typically means NSFW hidden without token or deleted subject.
            return StoredBgmFetch::Unavailable;
        }
    }

    // Fallback to live subject HTML only on transport/5xx error (still rejects non-game pages).
    match fetch_bangumi_subject_html(bid, target_titles, timeout_secs, client, cancel) {
        Some(v) => StoredBgmFetch::Game(v, None),
        None => StoredBgmFetch::Unavailable,
    }
}

fn bgm_needs_search(subject: &Value, titles: &[String], short: &[String], year: &str) -> bool {
    if subject.get("type").is_some() && !is_bgm_game_subject(subject) {
        return true;
    }
    let raw_names = item_bgm_raw_names(subject);
    if bgm_append_or_ost_penalty(&raw_names, titles) < 0.0 {
        return true;
    }
    let names = item_bgm_names(subject);
    if titles.iter().any(|t| names.contains(&norm_title(t))) {
        let date_mismatch = parse_four_digit_year(year)
            .zip(parse_four_digit_year(item_bgm_date(subject)))
            .is_some_and(|(a, b)| a != b);
        return date_mismatch && titles.len() > 1;
    }
    // A cached base game is suspect even when the release date is unavailable.
    names.is_empty()
        || short.iter().any(|t| names.contains(&norm_title(t)))
        || parse_four_digit_year(year)
            .zip(parse_four_digit_year(item_bgm_date(subject)))
            .is_some_and(|(a, b)| (a - b).abs() >= 2)
}

fn bgm_subject_is_hard_mismatch(subject: &Value, full_targets: &[String]) -> bool {
    if !is_bgm_game_subject(subject) {
        return true;
    }
    if full_targets.is_empty() {
        return false;
    }
    let raw_names = item_bgm_raw_names(subject);
    if raw_names.is_empty() || bgm_append_or_ost_penalty(&raw_names, full_targets) < 0.0 {
        return true;
    }
    let mut best_sim = 0.0_f64;
    for target in full_targets {
        for cand in &raw_names {
            best_sim = best_sim.max(dice_similarity(target, cand));
        }
    }
    best_sim < 0.50
}

fn v0_bgm_search(
    query: &str,
    bangumi_token: &str,
    timeout_secs: u64,
    client: &Client,
    cancel: Option<&AtomicBool>,
) -> Vec<Value> {
    let search_url = format!("{BANGUMI_API}/search/subjects?limit=10");
    // Omitting `filter.nsfw` allows BOTH SFW and R18/NSFW results when authenticated with Bearer token,
    // while strictly restricting results to games (`type: [4]`).
    let payload = json!({
        "keyword": query,
        "filter": { "type": [4] },
    });
    let Ok(resp) = send_with_backoff(
        || {
            client
                .post(&search_url)
                .headers(build_bangumi_headers(true, bangumi_token))
                .json(&payload)
                .timeout(Duration::from_secs(timeout_secs))
        },
        2,
        cancel,
    ) else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(data) = resp.json::<Value>() else {
        return Vec::new();
    };
    data.get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|item| is_bgm_game_subject(item))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn legacy_bgm_search(
    query: &str,
    bangumi_token: &str,
    timeout_secs: u64,
    client: &Client,
    cancel: Option<&AtomicBool>,
) -> Vec<Value> {
    let encoded = urlencoding::encode(query);
    let url = format!("https://api.bgm.tv/search/subject/{encoded}?type=4&responseGroup=large");
    let Ok(resp) = send_with_backoff(
        || {
            client
                .get(&url)
                .headers(build_bangumi_headers(false, bangumi_token))
                .timeout(Duration::from_secs(timeout_secs))
        },
        2,
        cancel,
    ) else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    resp.json::<Value>()
        .ok()
        .and_then(|v| v.get("list").and_then(Value::as_array).cloned())
        .map(|arr| {
            arr.into_iter()
                .filter(|item| is_bgm_game_subject(item))
                .collect()
        })
        .unwrap_or_default()
}

/// Query ONLY `POST https://api.bgm.tv/v0/search/subjects` with `filter: { "type": [4] }`
/// and strict Dice/date/OST scoring (useful for both authed v0 search and unauthed tests).
pub fn search_bgm_v0_only(
    titles: &[String],
    release_aliases: &[String],
    preferred_release_date: &str,
    vn_release_date: &str,
    bangumi_token: &str,
    timeout_secs: u64,
    client: Option<&Client>,
    cancel: Option<&AtomicBool>,
) -> Option<Value> {
    let http = client.unwrap_or_else(|| shared_http_client());
    let (queries, full_targets, split_targets) =
        build_bgm_queries_and_targets(titles, release_aliases);
    if queries.is_empty() {
        return None;
    }
    let mut pool: Vec<Value> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for query in queries.iter().take(3) {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return None;
        }
        for item in v0_bgm_search(query, bangumi_token, timeout_secs, http, cancel) {
            let id = item_id_str(&item);
            if !id.is_empty() && seen_ids.insert(id) {
                pool.push(item);
            }
        }
        if let Some((best, total, _, d_score)) = pick_best_bgm_candidate(
            &pool,
            &full_targets,
            &split_targets,
            preferred_release_date,
            vn_release_date,
        ) {
            if total >= 130.0 || (d_score == 3 && total >= 110.0) {
                return Some(best.clone());
            }
        }
    }
    pick_best_bgm_candidate(
        &pool,
        &full_targets,
        &split_targets,
        preferred_release_date,
        vn_release_date,
    )
    .map(|(item, _, _, _)| item.clone())
}

fn search_best_bgm_candidate_v2(
    queries: &[String],
    full_targets: &[String],
    split_targets: &[String],
    preferred_release_date: &str,
    vn_release_date: &str,
    stored_id: &str,
    stored_invalid: bool,
    bangumi_token: &str,
    timeout_secs: u64,
    http: &Client,
    cancel: Option<&AtomicBool>,
) -> Option<(Value, f64, f64, i32)> {
    if queries.is_empty() {
        return None;
    }
    let authed = !bangumi_token.trim().is_empty();
    let mut pool: Vec<Value> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    let mut stored_item: Option<Value> = None;

    fn ingest_items(
        pool: &mut Vec<Value>,
        seen_ids: &mut std::collections::HashSet<String>,
        stored_item: &mut Option<Value>,
        stored_id: &str,
        stored_invalid: bool,
        items: Vec<Value>,
    ) {
        for item in items {
            if !is_bgm_game_subject(&item) {
                continue;
            }
            let id = item_id_str(&item);
            if id.is_empty() {
                continue;
            }
            if !stored_invalid && !stored_id.is_empty() && id == stored_id {
                *stored_item = Some(item.clone());
            }
            if seen_ids.insert(id) {
                pool.push(item);
            }
        }
    }

    if authed {
        // Authenticated: official v0 search returns BOTH SFW and R18/NSFW games directly!
        for query in queries.iter().take(3) {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return None;
            }
            ingest_items(
                &mut pool,
                &mut seen_ids,
                &mut stored_item,
                stored_id,
                stored_invalid,
                v0_bgm_search(query, bangumi_token, timeout_secs, http, cancel),
            );
            if let Some((_, total, _, d_score)) = pick_best_bgm_candidate(
                &pool,
                full_targets,
                split_targets,
                preferred_release_date,
                vn_release_date,
            ) {
                if total >= 135.0 || (d_score == 3 && total >= 115.0) {
                    break;
                }
            }
        }
        // Fallback to legacy search only if v0 did not yield a strong match.
        let best_so_far = pick_best_bgm_candidate(
            &pool,
            full_targets,
            split_targets,
            preferred_release_date,
            vn_release_date,
        )
        .map(|(_, t, _, _)| t)
        .unwrap_or(0.0);
        if best_so_far < 110.0 {
            for query in queries.iter().take(2) {
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return None;
                }
                ingest_items(
                    &mut pool,
                    &mut seen_ids,
                    &mut stored_item,
                    stored_id,
                    stored_invalid,
                    legacy_bgm_search(query, bangumi_token, timeout_secs, http, cancel),
                );
            }
        }
    } else {
        // Unauthenticated: try v0 first, then legacy fallback (both strictly enforcing type == 4).
        for query in queries.iter().take(2) {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return None;
            }
            ingest_items(
                &mut pool,
                &mut seen_ids,
                &mut stored_item,
                stored_id,
                stored_invalid,
                v0_bgm_search(query, "", timeout_secs, http, cancel),
            );
        }
        let best_v0 = pick_best_bgm_candidate(
            &pool,
            full_targets,
            split_targets,
            preferred_release_date,
            vn_release_date,
        )
        .map(|(_, t, _, _)| t)
        .unwrap_or(0.0);
        if best_v0 < 120.0 {
            for query in queries.iter().take(3) {
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return None;
                }
                ingest_items(
                    &mut pool,
                    &mut seen_ids,
                    &mut stored_item,
                    stored_id,
                    stored_invalid,
                    legacy_bgm_search(query, "", timeout_secs, http, cancel),
                );
                if let Some((_, total, _, d_score)) = pick_best_bgm_candidate(
                    &pool,
                    full_targets,
                    split_targets,
                    preferred_release_date,
                    vn_release_date,
                ) {
                    if total >= 135.0 || (d_score == 3 && total >= 115.0) {
                        break;
                    }
                }
            }
        }
    }

    if let Some((best, total, eff_sim, d_score)) = pick_best_bgm_candidate(
        &pool,
        full_targets,
        split_targets,
        preferred_release_date,
        vn_release_date,
    ) {
        return Some((best.clone(), total, eff_sim, d_score));
    }

    // Only keep the previously stored ID from legacy results if it is a valid `type == 4` game
    // and passes our non-mismatch guard.
    if let Some(item) = stored_item {
        if let Some((total, eff_sim, d_score, penalty)) = score_bgm_candidate_dice(
            &item,
            full_targets,
            split_targets,
            preferred_release_date,
            vn_release_date,
        ) {
            if bgm_candidate_passes_threshold(eff_sim, d_score, penalty) {
                return Some((item, total, eff_sim, d_score));
            }
        }
    }
    None
}

fn item_id_str(item: &Value) -> String {
    match item.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn empty_bgm(authed: bool) -> Value {
    json!({
        "bangumi_rating": "N/A",
        "bangumi_rank": "N/A",
        "bangumi_votes": "N/A",
        "bangumi_checked_authed": authed,
    })
}

fn cleared_bgm(stale_id: &str, authed: bool) -> Value {
    json!({
        "bangumi_id": "",
        "bangumi_url": "",
        "bangumi_checked_id": "",
        "bangumi_checked_authed": authed,
        "bangumi_rating": "N/A",
        "bangumi_rank": "N/A",
        "bangumi_votes": "N/A",
        "bangumi_cleared": true,
        "bangumi_cleared_from": stale_id,
    })
}

fn checked_bgm(mut stats: Value, authed: bool) -> Value {
    stats["bangumi_checked_id"] = stats["bangumi_id"].clone();
    stats["bangumi_checked_authed"] = json!(authed);
    stats
}

/// Fetch Bangumi score, rank, and vote count for a visual novel.
pub fn fetch_bangumi(
    titles: &[String],
    year: &str,
    bangumi_id: &str,
    timeout_secs: u64,
    client: Option<&Client>,
) -> Value {
    fetch_bangumi_cancellable(titles, year, bangumi_id, timeout_secs, client, None)
}

pub fn fetch_bangumi_cancellable(
    titles: &[String],
    year: &str,
    bangumi_id: &str,
    timeout_secs: u64,
    client: Option<&Client>,
    cancel: Option<&AtomicBool>,
) -> Value {
    fetch_bangumi_with_context(
        titles,
        &[],
        year,
        year,
        bangumi_id,
        "",
        timeout_secs,
        client,
        cancel,
    )
}

/// Full release-aware & token-aware Bangumi fetch with strict `type == 4` guard and self-healing.
#[allow(clippy::too_many_arguments)]
pub fn fetch_bangumi_with_context(
    titles: &[String],
    release_aliases: &[String],
    preferred_release_date: &str,
    vn_release_date: &str,
    bangumi_id: &str,
    bangumi_token: &str,
    timeout_secs: u64,
    client: Option<&Client>,
    cancel: Option<&AtomicBool>,
) -> Value {
    let authed = !bangumi_token.trim().is_empty();
    let http = client.unwrap_or_else(|| shared_http_client());
    let bid = parse_bangumi_id(bangumi_id);
    let (queries, full_targets, split_targets) =
        build_bgm_queries_and_targets(titles, release_aliases);
    let primary_date = if !preferred_release_date.trim().is_empty() {
        preferred_release_date.trim()
    } else {
        vn_release_date.trim()
    };

    let mut stored_stats: Option<Value> = None;
    let mut stored_raw: Option<Value> = None;
    let mut stored_invalid = false;

    if !bid.is_empty() {
        match fetch_bangumi_subject_live(
            &bid,
            bangumi_token,
            &full_targets,
            timeout_secs,
            http,
            cancel,
        ) {
            StoredBgmFetch::Game(stats, raw) => {
                let verified = full_targets.is_empty()
                    || raw.as_ref().is_some_and(|subject| {
                        !bgm_needs_search(subject, &full_targets, &split_targets, primary_date)
                            && !bgm_subject_is_hard_mismatch(subject, &full_targets)
                    });
                if verified {
                    return checked_bgm(stats, authed);
                }
                if raw
                    .as_ref()
                    .is_some_and(|s| bgm_subject_is_hard_mismatch(s, &full_targets))
                {
                    stored_invalid = true;
                }
                stored_stats = Some(stats);
                stored_raw = raw;
            }
            StoredBgmFetch::RejectedNonGame => {
                // Hard-rejected (e.g., music CD `type == 3`): discard stale ID and re-search.
                stored_invalid = true;
            }
            StoredBgmFetch::Unavailable => {}
        }
    }

    let best = search_best_bgm_candidate_v2(
        &queries,
        &full_targets,
        &split_targets,
        preferred_release_date,
        vn_release_date,
        &bid,
        stored_invalid,
        bangumi_token,
        timeout_secs,
        http,
        cancel,
    );

    if let Some((item, best_total, _, _)) = best {
        let id = item_id_str(&item);
        if id == bid && !bid.is_empty() && !stored_invalid {
            let stats = stored_stats.unwrap_or_else(|| fmt_bgm_subject(&item));
            return if bgm_needs_search(&item, &full_targets, &split_targets, primary_date) {
                let mut s = stats;
                s["bangumi_checked_authed"] = json!(authed);
                s
            } else {
                checked_bgm(stats, authed)
            };
        }
        let stored_total = stored_raw
            .as_ref()
            .and_then(|s| {
                score_bgm_candidate_dice(
                    s,
                    &full_targets,
                    &split_targets,
                    preferred_release_date,
                    vn_release_date,
                )
            })
            .map(|(t, _, _, _)| t)
            .unwrap_or(-1.0);
        let replace = bid.is_empty() || stored_invalid || best_total > stored_total + 5.0;
        if !id.is_empty() && replace {
            let live_stats = match fetch_bangumi_subject_live(
                &id,
                bangumi_token,
                &full_targets,
                timeout_secs,
                http,
                cancel,
            ) {
                StoredBgmFetch::Game(stats, _) => stats,
                StoredBgmFetch::RejectedNonGame => {
                    return if !bid.is_empty() && stored_invalid {
                        cleared_bgm(&bid, authed)
                    } else {
                        empty_bgm(authed)
                    };
                }
                StoredBgmFetch::Unavailable => fmt_bgm_subject(&item),
            };
            return checked_bgm(live_stats, authed);
        }
    }

    if !bid.is_empty() && stored_invalid {
        return cleared_bgm(&bid, authed);
    }
    if let Some(mut stats) = stored_stats {
        stats["bangumi_checked_authed"] = json!(authed);
        return stats;
    }
    empty_bgm(authed)
}

#[test]
fn stale_base_subject_requires_search_even_without_a_year() {
    let game = json!({
        "original": "偽りのアリス -Retold Tale-",
        "title": "偽りのアリス -Retold Tale-",
        "romanized": "Itsuwari no Alice -Retold Tale-",
        "year": "????", "released": "2026-11-27",
        "bangumi_id": "294837"
    });
    let (raw, short) = bgm_split_queries(&collect_titles(None, &game));
    let old = json!({"name": "偽りのアリス", "date": "2019-10-03"});
    let vn = json!({"name": game["original"], "date": "2026-11-27"});
    assert_eq!(resolve_year(None, &game), "2026");
    assert_eq!(resolve_year(None, &json!({"year": 2026})), "2026");
    for year in ["2026", ""] {
        assert!(bgm_needs_search(&old, &raw, &short, year));
        assert!(!bgm_needs_search(&vn, &raw, &short, year));
    }
}

// ====================== EROGAMESCAPE ======================

pub fn set_egs_blocked_until(until_mono: f64) {
    *EGS_BLOCKED_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = until_mono;
}

pub fn egs_blocked_until() -> f64 {
    *EGS_BLOCKED_UNTIL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Extract rows of cells from ErogameScape's SQL result HTML table.
pub fn parse_egs_table(html: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for tr_caps in TR_RE.captures_iter(html) {
        let Some(tr_inner) = tr_caps.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let mut cells = Vec::new();
        for td_caps in TD_RE.captures_iter(tr_inner) {
            if let Some(td_inner) = td_caps.get(1).map(|m| m.as_str()) {
                let decoded = html_escape::decode_html_entities(td_inner);
                let stripped = TAG_RE.replace_all(&decoded, "");
                cells.push(stripped.trim().to_string());
            }
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    rows
}

/// Fuzzy candidate picker over ErogameScape table data rows.
pub fn pick_egs_candidate<'a>(
    data_rows: &'a [Vec<String>],
    queries: &[String],
    year: &str,
) -> &'a Vec<String> {
    let mut chosen = &data_rows[0];
    let mut best_score: i64 = -1;
    for row in data_rows {
        let nr = norm_title(&row[1]);
        let mut s: i64 = 0;
        for q in queries {
            let nq = norm_title(q);
            if !nq.is_empty() && nr == nq {
                s += 100;
            } else if !nq.is_empty() && (nr.contains(&nq) || nq.contains(&nr)) {
                s += 30;
            }
        }
        if !year.is_empty() && row[2].starts_with(year) {
            s += 25;
        }
        if let Ok(votes) = row[5].parse::<i64>() {
            s += 20_i64.min(votes / 50);
        }
        if s > best_score {
            best_score = s;
            chosen = row;
        }
    }
    chosen
}

pub fn format_egs_row(chosen: &[String]) -> Value {
    let norm_val = |v: &str| {
        if v.is_empty() || v.eq_ignore_ascii_case("null") {
            "N/A".to_string()
        } else {
            v.to_string()
        }
    };
    let rank_text = if !chosen[6].is_empty() && chosen[6].chars().all(|c| c.is_ascii_digit()) {
        format!("#{}", chosen[6])
    } else {
        "N/A".to_string()
    };
    json!({
        "egs_id": chosen[0],
        "egs_median": norm_val(&chosen[3]),
        "egs_average": norm_val(&chosen[4]),
        "egs_votes": norm_val(&chosen[5]),
        "egs_rank": rank_text,
    })
}

/// Detect Cloudflare anti-bot challenge or protection responses so we fail fast
/// with cooldown rather than hanging or repeatedly hammering blocked endpoints.
pub fn is_cloudflare_challenge(status: u16, cf_mitigated: Option<&str>, html: &str) -> bool {
    if matches!(status, 403 | 429 | 503 | 520..=530) {
        return true;
    }
    if cf_mitigated
        .map(|v| v.trim().eq_ignore_ascii_case("challenge"))
        .unwrap_or(false)
    {
        return true;
    }
    let lower = html.to_ascii_lowercase();
    lower.contains("just a moment...")
        || lower.contains("cf-browser-verification")
        || lower.contains("id=\"challenge-running\"")
        || lower.contains("id=\"challenge-form\"")
        || lower.contains("/cdn-cgi/challenge-platform")
        || (lower.contains("_cf_chl_opt") && lower.contains("challenge-platform"))
        || lower.contains("__cf_chl_")
        || lower.contains("attention required!")
        || lower.contains("enable javascript and cookies to continue")
        || html.contains("請稍候")
        || html.contains("请稍候")
}

// ====================== EGS NORMALIZATION, DICE MATCHING & CACHE ======================

/// Convert full-width ASCII alphanumeric, full-width space, and Roman numerals to half-width.
pub fn to_half_width(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\u{FF21}'..='\u{FF3A}' | '\u{FF41}'..='\u{FF5A}' | '\u{FF10}'..='\u{FF19}' => {
                if let Some(hw) = char::from_u32(ch as u32 - 0xFEE0) {
                    out.push(hw);
                }
            }
            '\u{3000}' => out.push(' '),
            'Ⅰ' => out.push('I'),
            'Ⅱ' => out.push_str("II"),
            'Ⅲ' => out.push_str("III"),
            'Ⅳ' => out.push_str("IV"),
            'Ⅴ' => out.push('V'),
            'Ⅵ' => out.push_str("VI"),
            'Ⅶ' => out.push_str("VII"),
            'Ⅷ' => out.push_str("VIII"),
            'Ⅸ' => out.push_str("IX"),
            'Ⅹ' => out.push('X'),
            _ => out.push(ch),
        }
    }
    out
}

/// Strip Japanese & English re-release / edition suffixes.
pub fn strip_edition_suffix(s: &str) -> String {
    let step1 = EGS_EDITION_JP_RE.replace(s, "");
    let step2 = EGS_EDITION_EN_RE.replace(&step1, "");
    step2.trim().to_string()
}

/// Split `Main Title ～Subtitle～` (and similar bracket pairs) into `[main, sub]`.
pub fn split_title_and_subtitle(raw: &str) -> Vec<String> {
    let s = raw.trim();
    const PAIRS: &[(char, char)] = &[
        ('～', '～'),
        ('~', '~'),
        ('－', '－'),
        ('─', '─'),
        ('-', '-'),
        ('＜', '＞'),
        ('<', '>'),
    ];
    for &(open, close) in PAIRS {
        if let Some(without_close) = s.strip_suffix(close) {
            if let Some(idx) = without_close.rfind(open) {
                if idx > 0 {
                    let main = without_close[..idx].trim();
                    let sub = without_close[idx + open.len_utf8()..].trim();
                    if !main.is_empty() && !sub.is_empty() {
                        return vec![main.to_string(), sub.to_string()];
                    }
                }
            }
        }
    }
    Vec::new()
}

/// Normalize a VN title into an ErogameScape search query (`kensaku.php`).
pub fn normalize_egs_query(raw: &str) -> String {
    let mut q = to_half_width(raw);
    // Replace outer ～ delimiters when at least two ～ exist
    if let (Some(first), Some(last)) = (q.find('～'), q.rfind('～')) {
        if first != last {
            let p1 = q[..first + '～'.len_utf8()].replace('～', " ");
            let p2 = &q[first + '～'.len_utf8()..last];
            let p3 = q[last..].replace('～', " ");
            q = format!("{p1}{p2}{p3}");
        }
    }
    q = EGS_PAREN_ASCII_RE.replace_all(&q, " ").into_owned();
    q = EGS_PAREN_FULL_RE.replace_all(&q, " ").into_owned();
    q = EGS_ANGLE_FULL_RE.replace_all(&q, " ").into_owned();
    q = EGS_ANGLE_ASCII_RE.replace_all(&q, " ").into_owned();
    q = EGS_PUNCT_RE.replace_all(&q, " ").into_owned();
    q = q.replace("°C", "℃");
    q = EGS_X_RE.replace_all(&q, " ").into_owned();
    q = EGS_WS_RE.replace_all(&q, " ").into_owned();
    q.trim().to_string()
}

/// Build up to 3 prioritized ErogameScape search queries (full, stripped main title, subtitle/aliases).
pub fn build_egs_queries(titles: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |raw: &str, min_chars: usize| {
        let norm = normalize_egs_query(raw);
        if norm.chars().count() >= min_chars && !out.contains(&norm) {
            out.push(norm);
        }
    };

    if let Some(primary) = titles.first() {
        let cleaned = strip_edition_suffix(primary);
        add(&cleaned, 2);
        add(primary, 2);
        let parts = split_title_and_subtitle(&cleaned);
        if let Some(main) = parts.first() {
            add(main, 3);
        }
        if let Some(sub) = parts.get(1) {
            add(sub, 4);
        }
    }
    for alias in titles.iter().skip(1) {
        let cleaned = strip_edition_suffix(alias);
        if cleaned.chars().count() >= 4 {
            add(&cleaned, 4);
        }
    }
    out.truncate(3);
    out
}

pub fn parse_date_parts(s: &str) -> Option<(u32, u32, u32)> {
    if s.trim().is_empty() {
        return None;
    }
    if let Some(caps) = DATE_FULL_RE.captures(s) {
        let y = caps.get(1)?.as_str().parse::<u32>().ok()?;
        let m = caps.get(2).and_then(|v| v.as_str().parse::<u32>().ok()).unwrap_or(0);
        let d = caps.get(3).and_then(|v| v.as_str().parse::<u32>().ok()).unwrap_or(0);
        return Some((y, m, d));
    }
    if let Some(caps) = DATE_YEAR_RE.captures(s) {
        let y = caps.get(1)?.as_str().parse::<u32>().ok()?;
        return Some((y, 0, 0));
    }
    None
}

pub fn format_date_ymd(s: &str) -> String {
    let Some((y, m, d)) = parse_date_parts(s) else {
        return String::new();
    };
    if m == 0 {
        return format!("{y}");
    }
    if d == 0 {
        return format!("{y}-{m:02}");
    }
    format!("{y}-{m:02}-{d:02}")
}

pub fn date_match_score(d1: &str, d2: &str) -> i32 {
    let (Some((y1, m1, day1)), Some((y2, m2, day2))) = (parse_date_parts(d1), parse_date_parts(d2))
    else {
        return 0;
    };
    if y1 == y2 && m1 > 0 && m2 > 0 && m1 == m2 && day1 > 0 && day2 > 0 && day1 == day2 {
        return 3;
    }
    if y1 == y2 && m1 > 0 && m2 > 0 && m1 == m2 {
        return 2;
    }
    if y1 == y2 {
        return 1;
    }
    -1
}

pub fn normalize_for_compare(raw: &str) -> String {
    let hw = to_half_width(raw).to_lowercase();
    EGS_COMPARE_STRIP_RE.replace_all(&hw, "").into_owned()
}

/// Dice bigram similarity matching `vndb-external-scores.user.js`.
pub fn dice_similarity(a: &str, b: &str) -> f64 {
    let s1 = normalize_for_compare(a);
    let s2 = normalize_for_compare(b);
    if s1.is_empty() || s2.is_empty() {
        return 0.0;
    }
    if s1 == s2 {
        return 1.0;
    }
    let c1: Vec<char> = s1.chars().collect();
    let c2: Vec<char> = s2.chars().collect();
    if c1.len() < 2 || c2.len() < 2 {
        return if s1.contains(&s2) || s2.contains(&s1) {
            0.75
        } else {
            0.0
        };
    }
    let mut bigrams: HashMap<(char, char), usize> = HashMap::new();
    for pair in c1.windows(2) {
        *bigrams.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for pair in c2.windows(2) {
        if let Some(cnt) = bigrams.get_mut(&(pair[0], pair[1])) {
            if *cnt > 0 {
                overlap += 1;
                *cnt -= 1;
            }
        }
    }
    let mut score = (2.0 * overlap as f64) / ((c1.len() - 1 + c2.len() - 1) as f64);
    if s1.contains(&s2) || s2.contains(&s1) {
        score = score.max(0.72);
    }
    score
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgsCandidate {
    pub name: String,
    pub url: String,
    pub egs_id: String,
    pub release_date: String,
    pub median: Option<String>,
    pub count: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgsDetailStats {
    pub median: Option<String>,
    pub average: Option<String>,
    pub count: Option<String>,
}

fn parse_egs_number(s: &str) -> Option<String> {
    let cleaned = s.replace(',', "");
    EGS_NUM_RE
        .captures(cleaned.trim())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Parse ErogameScape `kensaku.php` `#result table tr` rows (stripping `div.tooltip` from title cell).
pub fn parse_egs_search_html(html: &str) -> Vec<EgsCandidate> {
    let mut items = Vec::new();
    for tr_caps in TR_RE.captures_iter(html) {
        let Some(tr_inner) = tr_caps.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let tds: Vec<&str> = TD_RE
            .captures_iter(tr_inner)
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect();
        if tds.len() < 4 {
            continue;
        }
        let Some(link_caps) = EGS_LINK_RE.captures(tds[0]) else {
            continue;
        };
        let href = link_caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let egs_id = link_caps.get(2).map(|m| m.as_str()).unwrap_or("").to_string();
        let abs_url = if href.starts_with("http://") || href.starts_with("https://") {
            href.split('#').next().unwrap_or(href).to_string()
        } else {
            format!(
                "https://erogamescape.org/~ap2/ero/toukei_kaiseki/{}",
                href.trim_start_matches("./").trim_start_matches('/')
            )
        };

        let td1_no_tip = EGS_TOOLTIP_DIV_RE.replace_all(tds[0], "");
        let td1_decoded = html_escape::decode_html_entities(&td1_no_tip);
        let name = TAG_RE.replace_all(&td1_decoded, "").trim().to_string();
        if name.is_empty() {
            continue;
        }

        let td3_dec = html_escape::decode_html_entities(tds[2]);
        let td3_text = TAG_RE.replace_all(&td3_dec, "");
        let release_date = format_date_ymd(&td3_text);
        let td4_dec = html_escape::decode_html_entities(tds[3]);
        let td4_text = TAG_RE.replace_all(&td4_dec, "");
        let median = parse_egs_number(&td4_text);
        let count = tds
            .get(5)
            .and_then(|td6| {
                let td6_dec = html_escape::decode_html_entities(td6);
                let txt = TAG_RE.replace_all(&td6_dec, "");
                parse_egs_number(&txt)
            })
            .unwrap_or_else(|| "0".to_string());

        items.push(EgsCandidate {
            name,
            url: abs_url,
            egs_id,
            release_date,
            median,
            count,
        });
    }
    items
}

/// Parse ErogameScape `game.php` detail stats (`#median > td`, `#average > td`, `#count > td`).
pub fn parse_egs_detail_html(html: &str) -> EgsDetailStats {
    let extract = |re: &Regex| -> Option<String> {
        let raw = re.captures(html)?.get(1)?.as_str();
        let decoded = html_escape::decode_html_entities(raw);
        let stripped = TAG_RE.replace_all(&decoded, "");
        parse_egs_number(&stripped)
    };
    EgsDetailStats {
        median: extract(&EGS_DETAIL_MEDIAN_RE),
        average: extract(&EGS_DETAIL_AVG_RE),
        count: extract(&EGS_DETAIL_COUNT_RE),
    }
}

/// Append / Trial / Bonus penalty (`-55.0`) on ErogameScape candidates whenever the
/// target VN title itself does not contain those terms.
pub fn egs_append_penalty(cand_name: &str, target_names: &[String]) -> f64 {
    const TERMS: &[&str] = &[
        "アペンドディスク",
        "アペンド",
        "追加ディスク",
        "体験版",
        "デモ版",
        "特典ディスク",
        "サウンドトラック",
        "ファンブック",
    ];
    let cand_low = to_half_width(cand_name).to_lowercase();
    let target_lows: Vec<String> = target_names
        .iter()
        .map(|t| to_half_width(t).to_lowercase())
        .collect();
    for &term in TERMS {
        if cand_low.contains(term) && !target_lows.iter().any(|t| t.contains(term)) {
            return -55.0;
        }
    }
    0.0
}

/// Non-R18 / Console-Port penalty (`-35.0`) on ErogameScape candidates unless the target VN
/// is confirmed strictly all-ages (`has_r18_release == false`) or explicitly includes that tag.
pub fn egs_non_r18_penalty(
    cand_name: &str,
    target_names: &[String],
    has_r18_release: bool,
) -> f64 {
    if !has_r18_release {
        return 0.0;
    }
    const CJK_TAGS: &[&str] = &["(非18禁)", "非18禁", "全年齢", "コンシューマ", "steam版"];
    let cand_low = to_half_width(cand_name).to_lowercase();
    let target_lows: Vec<String> = target_names
        .iter()
        .map(|t| to_half_width(t).to_lowercase())
        .collect();
    for &tag in CJK_TAGS {
        if cand_low.contains(tag) && !target_lows.iter().any(|t| t.contains(tag)) {
            return -35.0;
        }
    }
    for caps in ASCII_CONSOLE_TAG_RE.captures_iter(&cand_low) {
        if let Some(m) = caps.get(1) {
            let tag = m.as_str().to_lowercase();
            let target_has_tag = target_lows.iter().any(|t| {
                ASCII_CONSOLE_TAG_RE
                    .captures_iter(t)
                    .any(|tc| tc.get(1).is_some_and(|tm| tm.as_str().eq_ignore_ascii_case(&tag)))
            });
            if !target_has_tag {
                return -35.0;
            }
        }
    }
    0.0
}

/// Rank `kensaku.php` candidates using Dice bigram similarity + release date bonus
/// (`YYYY-MM-DD` +45, `YYYY-MM` +25, `YYYY` +8, mismatch -18), append/trial penalty (`-55`),
/// non-R18/console-port penalty (`-35`), and vote confidence tiebreaker (`+min(8.0, log10(v+1)*2.5)`).
pub fn pick_best_egs_candidate<'a>(
    items: &'a [EgsCandidate],
    target_names: &[String],
    release_date: &str,
) -> Option<&'a EgsCandidate> {
    pick_best_egs_candidate_with_r18(items, target_names, release_date, true)
}

pub fn pick_best_egs_candidate_with_r18<'a>(
    items: &'a [EgsCandidate],
    target_names: &[String],
    release_date: &str,
    has_r18_release: bool,
) -> Option<&'a EgsCandidate> {
    if items.is_empty() {
        return None;
    }
    let mut expanded_targets: Vec<String> = target_names
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| s.chars().count() >= 2)
        .collect();
    for t in target_names {
        let stripped = strip_edition_suffix(t);
        if stripped.chars().count() >= 2 && !expanded_targets.contains(&stripped) {
            expanded_targets.push(stripped.clone());
        }
        if let Some(main) = split_title_and_subtitle(t).first() {
            if main.chars().count() >= 2 && !expanded_targets.contains(main) {
                expanded_targets.push(main.clone());
            }
        }
    }

    let mut preliminary: Vec<(&EgsCandidate, f64, i32, f64, f64)> = Vec::with_capacity(items.len());
    for item in items {
        let mut best_sim = 0.0_f64;
        for target in &expanded_targets {
            let sim = dice_similarity(target, &item.name);
            if sim > best_sim {
                best_sim = sim;
            }
        }
        let d_score = if !release_date.trim().is_empty() && !item.release_date.is_empty() {
            date_match_score(&item.release_date, release_date)
        } else {
            0
        };
        let append_pen = egs_append_penalty(&item.name, &expanded_targets);
        let non_r18_pen = egs_non_r18_penalty(&item.name, &expanded_targets, has_r18_release);
        preliminary.push((item, best_sim, d_score, append_pen, non_r18_pen));
    }

    let has_clean_r18_peer = has_r18_release
        && preliminary
            .iter()
            .any(|(_, sim, _, append_pen, non_r18_pen)| {
                *append_pen == 0.0 && *non_r18_pen == 0.0 && *sim >= 0.72
            });

    let mut best: Option<(&EgsCandidate, f64, i32, f64, f64)> = None;
    for (item, best_sim, d_score, append_pen, non_r18_pen) in preliminary {
        let mut total = best_sim * 100.0;
        let suppress_pos_date = non_r18_pen < 0.0 && has_clean_r18_peer;
        match d_score {
            3 if !suppress_pos_date => total += 45.0,
            2 if !suppress_pos_date => total += 25.0,
            1 if !suppress_pos_date => total += 8.0,
            -1 => total -= 18.0,
            _ => {}
        }
        total += append_pen + non_r18_pen;
        let votes = item.count.parse::<f64>().unwrap_or(0.0);
        if votes > 0.0 {
            total += ((votes + 1.0).log10() * 2.5).min(8.0);
        }
        if best.is_none_or(|(_, _, _, _, prev)| total > prev) {
            best = Some((item, best_sim, d_score, append_pen, total));
        }
    }

    let (top_item, best_sim, d_score, append_pen, _) = best?;
    if append_pen < 0.0 {
        return None;
    }
    if d_score == 3 && (best_sim >= 0.15 || items.len() <= 5) {
        return Some(top_item);
    }
    if d_score == 2 && best_sim >= 0.35 {
        return Some(top_item);
    }
    if best_sim >= 0.45 {
        return Some(top_item);
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EgsCacheEntry {
    data: Value,
    expires_at: u64,
    #[serde(default)]
    matcher_version: u32,
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn egs_cache_path() -> PathBuf {
    APP_DIR.join("egs_cache.json")
}

pub fn egs_cache_key(titles: &[String], release_date: &str, egs_id: &str) -> String {
    let eid = parse_egs_id(egs_id);
    if !eid.is_empty() {
        return format!("id:{eid}");
    }
    let primary = titles
        .first()
        .map(|t| normalize_for_compare(t))
        .unwrap_or_default();
    let date_norm = format_date_ymd(release_date);
    format!("q:{primary}|{date_norm}")
}

pub fn egs_cache_get_in(path: &std::path::Path, key: &str) -> Option<Value> {
    let _guard = EGS_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = std::fs::read_to_string(path).ok()?;
    let map: HashMap<String, EgsCacheEntry> = serde_json::from_str(&text).ok()?;
    let entry = map.get(key)?;
    if entry.matcher_version == EGS_MATCHER_VERSION && entry.expires_at > unix_secs_now() {
        Some(entry.data.clone())
    } else {
        None
    }
}

pub fn egs_cache_put_in(path: &std::path::Path, key: &str, data: &Value, matched: bool) {
    let _guard = EGS_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let now = unix_secs_now();
    let mut map: HashMap<String, EgsCacheEntry> = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    map.retain(|_, v| v.matcher_version == EGS_MATCHER_VERSION && v.expires_at > now);
    let ttl_days = if matched {
        EGS_MATCHED_CACHE_DAYS
    } else {
        EGS_UNMATCHED_CACHE_DAYS
    };
    map.insert(
        key.to_string(),
        EgsCacheEntry {
            data: data.clone(),
            expires_at: now + ttl_days * 86_400,
            matcher_version: EGS_MATCHER_VERSION,
        },
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json_str) = serde_json::to_string_pretty(&map) {
        let _ = crate::store::replace_bytes(path, json_str.as_bytes());
    }
}

pub fn egs_cache_get(key: &str) -> Option<Value> {
    egs_cache_get_in(&egs_cache_path(), key)
}

pub fn egs_cache_put(key: &str, data: &Value, matched: bool) {
    egs_cache_put_in(&egs_cache_path(), key, data, matched);
}

/// Check whether a cached EGS entry already includes all required fields.
/// Matched entries missing newly added fields (`egs_votes`, `egs_average`) are treated as incomplete
/// so smart cache upgrade backfills them automatically. Unmatched negative-cache entries stay valid until TTL.
pub fn egs_cached_entry_complete(val: &Value) -> bool {
    let med = val_as_str(val.get("egs_median"));
    if med.is_empty() || med == "N/A" {
        return true;
    }
    let avg = val_as_str(val.get("egs_average"));
    let votes = val_as_str(val.get("egs_votes"));
    !avg.is_empty() && avg != "N/A" && !votes.is_empty() && votes != "N/A"
}

/// Fetch ErogameScape median, average, and votes.
/// Uses the invisible WebView2 scraper + local cache when running inside Tauri; falls back to
/// direct HTTP SQL endpoint only in headless/unit-test environments without a Tauri `AppHandle`.
pub fn fetch_erogamescape(
    titles: &[String],
    year: &str,
    egs_id: &str,
    timeout_secs: u64,
    skip_if_blocked: bool,
    client: Option<&Client>,
) -> Value {
    fetch_erogamescape_with_opts(titles, year, egs_id, timeout_secs, skip_if_blocked, false, client)
}

pub fn fetch_erogamescape_with_opts(
    titles: &[String],
    year: &str,
    egs_id: &str,
    timeout_secs: u64,
    skip_if_blocked: bool,
    force_refresh: bool,
    client: Option<&Client>,
) -> Value {
    fetch_erogamescape_with_r18(
        titles,
        year,
        egs_id,
        true,
        timeout_secs,
        skip_if_blocked,
        force_refresh,
        client,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_erogamescape_with_r18(
    titles: &[String],
    year: &str,
    egs_id: &str,
    has_r18_release: bool,
    timeout_secs: u64,
    skip_if_blocked: bool,
    force_refresh: bool,
    client: Option<&Client>,
) -> Value {
    if let Some(wv_val) = fetch_via_webview_with_r18(
        titles,
        year,
        egs_id,
        has_r18_release,
        skip_if_blocked,
        force_refresh,
    ) {
        return wv_val;
    }

    let empty = json!({
        "egs_median": "N/A",
        "egs_average": "N/A",
        "egs_rank": "N/A",
        "egs_votes": "N/A",
    });
    if skip_if_blocked && monotonic_secs() < egs_blocked_until() {
        return empty;
    }

    let eid = parse_egs_id(egs_id);
    let mut queries = Vec::new();
    for t in titles {
        let clean = t.trim().to_string();
        if !clean.is_empty() && !queries.contains(&clean) {
            queries.push(clean);
        }
    }
    if eid.is_empty() && queries.is_empty() {
        return empty;
    }

    let where_clause = if !eid.is_empty() {
        let Ok(id_num) = eid.parse::<i64>() else {
            return empty;
        };
        format!("g.id = {id_num}")
    } else {
        let escaped = queries[0].replace('\'', "''");
        format!("g.gamename ILIKE '%{escaped}%'")
    };
    let sql = format!(
        "SELECT g.id, g.gamename, g.sellday, g.median, g.average2, g.count2, \
        (SELECT COUNT(*) + 1 FROM gamelist x \
         WHERE x.median IS NOT NULL AND (x.median > g.median \
           OR (x.median = g.median AND COALESCE(x.average2,0) > COALESCE(g.average2,0)))) AS rank \
        FROM gamelist g \
        WHERE {where_clause} AND g.median IS NOT NULL \
        ORDER BY g.count2 DESC NULLS LAST LIMIT 8"
    );

    let http = client.unwrap_or_else(|| shared_http_client());

    let resp = match http
        .post(EGS_SQL_URL)
        .header(HDR_USER_AGENT, EGS_UA)
        .form(&[("sql", sql.as_str())])
        .timeout(Duration::from_secs(timeout_secs))
        .send()
    {
        Ok(r) => r,
        Err(err) => {
            if err.is_timeout() || err.is_connect() || err.is_request() {
                set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
            }
            return empty;
        }
    };
    let status = resp.status().as_u16();
    let cf_mitigated = resp
        .headers()
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if is_cloudflare_challenge(status, cf_mitigated.as_deref(), "") {
        set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
        return empty;
    }
    if !resp.status().is_success() {
        return empty;
    }

    let html = match resp.text() {
        Ok(t) => t,
        Err(err) => {
            if err.is_timeout() || err.is_connect() {
                set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
            }
            return empty;
        }
    };
    if is_cloudflare_challenge(status, cf_mitigated.as_deref(), &html) {
        set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
        return empty;
    }
    set_egs_blocked_until(0.0);
    let table = parse_egs_table(&html);
    if table.len() < 2 {
        return empty;
    }
    let data_rows: Vec<Vec<String>> = table[1..]
        .iter()
        .filter(|row| row.len() >= 7 && !row[0].is_empty() && row[0].chars().all(|c| c.is_ascii_digit()))
        .cloned()
        .collect();
    if data_rows.is_empty() {
        return empty;
    }

    let chosen = if !eid.is_empty() {
        &data_rows[0]
    } else {
        let candidates: Vec<EgsCandidate> = data_rows
            .iter()
            .map(|row| EgsCandidate {
                name: row[1].clone(),
                url: format!(
                    "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game={}",
                    row[0]
                ),
                egs_id: row[0].clone(),
                release_date: format_date_ymd(&row[2]),
                median: (!row[3].is_empty() && !row[3].eq_ignore_ascii_case("null"))
                    .then(|| row[3].clone()),
                count: row[5].clone(),
            })
            .collect();
        match pick_best_egs_candidate_with_r18(&candidates, &queries, year, has_r18_release) {
            Some(best) => data_rows
                .iter()
                .find(|r| r[0] == best.egs_id)
                .unwrap_or(&data_rows[0]),
            None => return empty,
        }
    };
    format_egs_row(chosen)
}

// ====================== SMART CACHE UPGRADE / MISSING-FIELD BACKFILL ======================

fn is_missing_field(game: &Value, key: &str) -> bool {
    let s = val_as_str(game.get(key));
    let t = s.trim();
    t.is_empty() || t == "N/A" || t == "null" || t == "undefined" || t == "????"
}

/// Site filter for targeted per-site metadata/rating fetches.
/// Choosing a single site guarantees zero HTTP/WebView2 traffic to the other two sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RatingSiteFilter {
    #[default]
    All,
    Vndb,
    Bangumi,
    Egs,
}

impl RatingSiteFilter {
    pub fn from_opt(raw: Option<&str>) -> Self {
        match raw
            .unwrap_or("all")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "vndb" => Self::Vndb,
            "bangumi" | "bgm" => Self::Bangumi,
            "egs" | "erogamescape" => Self::Egs,
            _ => Self::All,
        }
    }

    pub fn includes_vndb(self) -> bool {
        matches!(self, Self::All | Self::Vndb)
    }

    pub fn includes_bangumi(self) -> bool {
        matches!(self, Self::All | Self::Bangumi)
    }

    pub fn includes_egs(self) -> bool {
        matches!(self, Self::All | Self::Egs)
    }
}

fn game_bangumi_ref(game: &Value) -> String {
    let raw_id = game
        .get("bangumi_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !raw_id.is_empty() {
        return raw_id.to_string();
    }
    game.get("bangumi_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Per-game work plan computed by smart backfill detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GameBackfillPlan {
    pub need_vndb_meta: bool,
    pub need_vndb_rank: bool,
    pub need_bangumi: bool,
    pub need_egs: bool,
}

impl GameBackfillPlan {
    pub fn is_empty(&self) -> bool {
        !self.need_vndb_meta && !self.need_vndb_rank && !self.need_bangumi && !self.need_egs
    }

    pub fn async_stage_count(&self) -> usize {
        (self.need_vndb_rank as usize)
            + (self.need_bangumi as usize)
            + (self.need_egs as usize)
    }
}

/// Determine which rating platforms need fetching for `game`.
/// When `force_refresh` is `false`, skips platforms whose fields are already complete
/// and targets only missing/newly added fields (VNDB `average`/`votecount`, Bangumi `votes`, EGS `votes`).
pub fn plan_game_backfill(
    game: &Value,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    force_refresh: bool,
) -> GameBackfillPlan {
    plan_game_backfill_for_site(
        game,
        RatingSiteFilter::All,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        force_refresh,
    )
}

/// Determine which rating platforms need fetching for `game` restricted strictly to `site`.
/// When a single site is selected (`Vndb`, `Bangumi`, or `Egs`), all other site flags are forced `false`.
pub fn plan_game_backfill_for_site(
    game: &Value,
    site: RatingSiteFilter,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    force_refresh: bool,
) -> GameBackfillPlan {
    plan_game_backfill_for_site_with_auth(
        game,
        site,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        force_refresh,
        false,
    )
}

/// Auth-aware smart backfill planner: when `has_bangumi_token` is `true`, previously
/// unauthenticated Bangumi records (`bangumi_checked_authed != true`) with `N/A` or
/// `bangumi_checked_id` are automatically scheduled for re-check.
pub fn plan_game_backfill_for_site_with_auth(
    game: &Value,
    site: RatingSiteFilter,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    force_refresh: bool,
    has_bangumi_token: bool,
) -> GameBackfillPlan {
    let has_vndb = game
        .get("vndb_id")
        .and_then(Value::as_str)
        .and_then(parse_vndb_id)
        .is_some();
    let has_title = ["original", "title", "romanized"].iter().any(|k| {
        game.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    });
    let has_bgm_ref = !parse_bangumi_id(&game_bangumi_ref(game)).is_empty();
    let has_egs_ref = !is_missing_field(game, "egs_id");

    let allow_vndb = site.includes_vndb();
    let allow_vndb_rank = allow_vndb && (site == RatingSiteFilter::Vndb || fetch_vndb_rank);
    let allow_bgm = site.includes_bangumi() && (site == RatingSiteFilter::Bangumi || fetch_bangumi_flag);
    let allow_egs = site.includes_egs() && (site == RatingSiteFilter::Egs || fetch_egs_flag);

    if force_refresh {
        return GameBackfillPlan {
            need_vndb_meta: allow_vndb && has_vndb,
            need_vndb_rank: allow_vndb_rank && has_vndb,
            need_bangumi: allow_bgm && (has_title || has_vndb || has_bgm_ref),
            need_egs: allow_egs && (has_title || has_vndb || has_egs_ref),
        };
    }

    let need_vndb_meta = allow_vndb
        && has_vndb
        && (is_missing_field(game, "rating_weighted")
            || is_missing_field(game, "rating_average")
            || is_missing_field(game, "vndb_votes")
            || is_missing_field(game, "title")
            || is_missing_field(game, "developer")
            || is_missing_field(game, "year"));

    let need_vndb_rank = allow_vndb_rank
        && has_vndb
        && (is_missing_field(game, "vndb_rank") || is_missing_field(game, "vndb_votes"));

    // Revalidate legacy unranked entries once. A genuine unranked or N/A subject must
    // not generate a new request on every subsequent smart backfill unless the
    // user later adds a Bangumi token (upgrading from unauthenticated to authenticated).
    let unchecked_unranked = is_missing_field(game, "bangumi_rank")
        && game.get("bangumi_checked_id") != game.get("bangumi_id");
    let checked_authed_opt = game.get("bangumi_checked_authed").and_then(Value::as_bool);
    let checked_authed = checked_authed_opt.unwrap_or(false);
    let already_checked_na_at_current_auth = !has_bgm_ref
        && is_missing_field(game, "bangumi_rating")
        && match checked_authed_opt {
            Some(true) => true,
            Some(false) => !has_bangumi_token,
            None => false,
        };
    let need_authed_upgrade = has_bangumi_token
        && !checked_authed
        && (is_missing_field(game, "bangumi_rating")
            || is_missing_field(game, "bangumi_rank")
            || is_missing_field(game, "bangumi_votes")
            || !is_missing_field(game, "bangumi_checked_id")
            || !has_bgm_ref);
    let need_bangumi = allow_bgm
        && (has_title || has_vndb || has_bgm_ref)
        && ((!already_checked_na_at_current_auth
            && (is_missing_field(game, "bangumi_rating")
                || is_missing_field(game, "bangumi_votes")
                || !has_bgm_ref
                || unchecked_unranked))
            || need_authed_upgrade);

    let need_egs = allow_egs
        && (has_title || has_vndb || has_egs_ref)
        && (is_missing_field(game, "egs_median")
            || is_missing_field(game, "egs_average")
            || is_missing_field(game, "egs_votes"));

    GameBackfillPlan {
        need_vndb_meta,
        need_vndb_rank,
        need_bangumi,
        need_egs,
    }
}

// ====================== COMBINED & BULK RATING FETCH ======================

fn merge_object(dst: &mut Map<String, Value>, src: &Value) {
    if let Some(map) = src.as_object() {
        for (k, v) in map {
            dst.insert(k.clone(), v.clone());
        }
    }
}

fn collect_titles(primary: Option<&Value>, game: &Value) -> Vec<String> {
    let mut titles = Vec::new();
    for source in [primary, Some(game)].into_iter().flatten() {
        for key in ["original", "title", "romanized"] {
            if let Some(val) = source.get(key).and_then(Value::as_str) {
                let trimmed = val.trim().to_string();
                if !trimmed.is_empty() && !titles.contains(&trimmed) {
                    titles.push(trimmed);
                }
            }
        }
    }
    titles
}

fn resolve_year(primary: Option<&Value>, game: &Value) -> String {
    [primary, Some(game)].into_iter().flatten()
        .find_map(|source| {
            ["year", "released"].iter()
                .find_map(|key| parse_four_digit_year(&val_as_str(source.get(*key))))
        })
        .map(|year| year.to_string())
        .unwrap_or_default()
}

fn resolve_release_date(primary: Option<&Value>, game: &Value, year: &str) -> String {
    primary
        .and_then(|v| v.get("released").and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .or_else(|| game.get("released").and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(year)
        .trim()
        .to_string()
}

/// Fetch VNDB + Bangumi + ErogameScape ratings/rankings concurrently for one game.
#[allow(clippy::too_many_arguments)]
pub fn fetch_all_ratings(
    game: &Value,
    token: &str,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    skip_egs_if_blocked: bool,
    prefetched_vn: Option<&Value>,
    client: Option<&Client>,
) -> Value {
    fetch_all_ratings_with_opts(
        game,
        token,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        skip_egs_if_blocked,
        false,
        prefetched_vn,
        client,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_all_ratings_with_opts(
    game: &Value,
    token: &str,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    skip_egs_if_blocked: bool,
    force_refresh: bool,
    prefetched_vn: Option<&Value>,
    client: Option<&Client>,
) -> Value {
    fetch_all_ratings_for_site(
        game,
        token,
        RatingSiteFilter::All,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        skip_egs_if_blocked,
        force_refresh,
        prefetched_vn,
        client,
    )
}

fn merge_titles_with_release_aliases(titles: &[String], release_aliases: &[String]) -> Vec<String> {
    let mut merged = Vec::with_capacity(titles.len() + release_aliases.len());
    if let Some(first) = titles.first() {
        merged.push(first.clone());
    }
    for alias in release_aliases {
        let trimmed = alias.trim();
        if !trimmed.is_empty() && !merged.iter().any(|t| t == trimmed) {
            merged.push(trimmed.to_string());
        }
    }
    for t in titles.iter().skip(1) {
        if !merged.iter().any(|existing| existing == t) {
            merged.push(t.clone());
        }
    }
    merged
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_all_ratings_for_site(
    game: &Value,
    token: &str,
    site: RatingSiteFilter,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    skip_egs_if_blocked: bool,
    force_refresh: bool,
    prefetched_vn: Option<&Value>,
    client: Option<&Client>,
) -> Value {
    let runtime_bgm = runtime_bangumi_token();
    fetch_all_ratings_for_site_with_bgm(
        game,
        token,
        &runtime_bgm,
        site,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        skip_egs_if_blocked,
        force_refresh,
        prefetched_vn,
        client,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_all_ratings_for_site_with_bgm(
    game: &Value,
    token: &str,
    bangumi_token: &str,
    site: RatingSiteFilter,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    skip_egs_if_blocked: bool,
    force_refresh: bool,
    prefetched_vn: Option<&Value>,
    client: Option<&Client>,
) -> Value {
    let http = client.unwrap_or_else(|| shared_http_client());

    let allow_vndb = site.includes_vndb();
    let run_vndb_rank = allow_vndb && (site == RatingSiteFilter::Vndb || fetch_vndb_rank);
    let run_bgm = site.includes_bangumi() && (site == RatingSiteFilter::Bangumi || fetch_bangumi_flag);
    let run_egs = site.includes_egs() && (site == RatingSiteFilter::Egs || fetch_egs_flag);

    let mut info = Map::new();
    let vndb_raw = game.get("vndb_id").and_then(Value::as_str).unwrap_or("");
    let vid_opt = parse_vndb_id(vndb_raw);
    if allow_vndb {
        if let Some(ref vid) = vid_opt {
            if let Some(pre) = prefetched_vn {
                merge_object(&mut info, pre);
            } else if let Some(vn) =
                fetch_vndb(vid, Some(token), false, Some(http), skip_egs_if_blocked)
            {
                merge_object(&mut info, &vn);
            }
        }
    }

    // Complete-release enrichment from VNDB `/kana/release` when fetching Bangumi or EGS
    let enrichment = if (run_bgm || run_egs) && vid_opt.is_some() {
        vid_opt
            .as_deref()
            .map(|vid| fetch_complete_release_enrichment(vid, Some(token), 8, Some(http), None))
            .unwrap_or_default()
    } else {
        VnReleaseEnrichment::default()
    };

    let info_val = Value::Object(info.clone());
    let base_titles = collect_titles(Some(&info_val), game);
    let egs_titles = merge_titles_with_release_aliases(&base_titles, &enrichment.release_aliases);
    let year = resolve_year(Some(&info_val), game);
    let vn_release_date = resolve_release_date(Some(&info_val), game, &year);
    let effective_release_date = if !enrichment.preferred_release_date.is_empty() {
        enrichment.preferred_release_date.clone()
    } else {
        vn_release_date.clone()
    };
    let bgm_id = game_bangumi_ref(game);
    let egs_id = game
        .get("egs_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // Run VNDB rank, Bangumi, and ErogameScape concurrently on the shared keep-alive client
    let (ranks_opt, bgm_opt, egs_opt) = std::thread::scope(|s| {
        let vid_ref = vid_opt.as_deref();
        let base_titles_ref = base_titles.as_slice();
        let aliases_ref = enrichment.release_aliases.as_slice();
        let egs_titles_ref = egs_titles.as_slice();
        let pref_date_ref = effective_release_date.as_str();
        let vn_date_ref = vn_release_date.as_str();
        let bgm_ref = bgm_id.as_str();
        let bgm_tok_ref = bangumi_token.trim();
        let egs_ref = egs_id.as_str();
        let has_r18 = enrichment.has_r18_release;

        let h_rank = s.spawn(move || {
            if run_vndb_rank {
                vid_ref.map(|vid| {
                    fetch_vndb_ranks_cancellable(vid, 5, Some(http), skip_egs_if_blocked, None)
                })
            } else {
                None
            }
        });
        let h_bgm = s.spawn(move || {
            if run_bgm {
                Some(fetch_bangumi_with_context(
                    base_titles_ref,
                    aliases_ref,
                    pref_date_ref,
                    vn_date_ref,
                    bgm_ref,
                    bgm_tok_ref,
                    8,
                    Some(http),
                    None,
                ))
            } else {
                None
            }
        });
        let h_egs = s.spawn(move || {
            if run_egs {
                Some(fetch_erogamescape_with_r18(
                    egs_titles_ref,
                    pref_date_ref,
                    egs_ref,
                    has_r18,
                    4,
                    skip_egs_if_blocked,
                    force_refresh,
                    Some(http),
                ))
            } else {
                None
            }
        });
        (
            h_rank.join().ok().flatten(),
            h_bgm.join().ok().flatten(),
            h_egs.join().ok().flatten(),
        )
    });

    if let Some(ranks) = ranks_opt {
        info.insert(
            "vndb_rank".to_string(),
            json!(ranks.get("vndb_rank").and_then(Value::as_str).unwrap_or("N/A")),
        );
        info.insert(
            "vndb_popularity".to_string(),
            json!(ranks
                .get("vndb_popularity")
                .and_then(Value::as_str)
                .unwrap_or("N/A")),
        );
        if let Some(votes) = ranks
            .get("vndb_votes")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            info.insert("vndb_votes".to_string(), json!(votes));
        }
    }
    if let Some(bgm) = bgm_opt {
        merge_object(&mut info, &bgm);
    }
    if let Some(egs) = egs_opt {
        merge_object(&mut info, &egs);
    }

    Value::Object(info)
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkRatingsItem {
    pub index: usize,
    pub game: Value,
    pub info: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkRatingsResult {
    pub results: Vec<BulkRatingsItem>,
    pub failed: usize,
    pub skipped: usize,
    pub error: String,
    pub cancelled: bool,
    pub elapsed_ms: u64,
}

/// Bulk-fetch metadata & platform ratings rapidly using:
/// 1. 100-ID batched `POST /kana/vn` metadata fetch
/// 2. Smart missing-field backfill planning (skipping already-complete entries unless `force_refresh`)
/// 3. Concurrent VNDB rank, Bangumi, and reusable-single-WebView2 EGS pipelines on a shared keep-alive client.
#[allow(clippy::too_many_arguments)]
pub fn fetch_bulk_ratings(
    games: &[Value],
    token: &str,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    cancel: Option<&AtomicBool>,
    progress_cb: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    max_workers: usize,
) -> BulkRatingsResult {
    fetch_bulk_ratings_with_opts(
        games,
        token,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        false,
        cancel,
        progress_cb,
        max_workers,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_bulk_ratings_with_opts(
    games: &[Value],
    token: &str,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    force_refresh: bool,
    cancel: Option<&AtomicBool>,
    progress_cb: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    max_workers: usize,
) -> BulkRatingsResult {
    fetch_bulk_ratings_for_site(
        games,
        token,
        RatingSiteFilter::All,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        force_refresh,
        cancel,
        progress_cb,
        max_workers,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_bulk_ratings_for_site(
    games: &[Value],
    token: &str,
    site: RatingSiteFilter,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    force_refresh: bool,
    cancel: Option<&AtomicBool>,
    progress_cb: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    max_workers: usize,
) -> BulkRatingsResult {
    let runtime_bgm = runtime_bangumi_token();
    fetch_bulk_ratings_for_site_with_bgm(
        games,
        token,
        &runtime_bgm,
        site,
        fetch_vndb_rank,
        fetch_bangumi_flag,
        fetch_egs_flag,
        force_refresh,
        cancel,
        progress_cb,
        max_workers,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fetch_bulk_ratings_for_site_with_bgm(
    games: &[Value],
    token: &str,
    bangumi_token: &str,
    site: RatingSiteFilter,
    fetch_vndb_rank: bool,
    fetch_bangumi_flag: bool,
    fetch_egs_flag: bool,
    force_refresh: bool,
    cancel: Option<&AtomicBool>,
    progress_cb: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
    max_workers: usize,
) -> BulkRatingsResult {
    let started = Instant::now();
    if games.is_empty() {
        return BulkRatingsResult {
            results: Vec::new(),
            failed: 0,
            skipped: 0,
            error: String::new(),
            cancelled: false,
            elapsed_ms: 0,
        };
    }

    let bgm_tok = bangumi_token.trim();
    let has_bgm_token = !bgm_tok.is_empty();

    // 1. Compute smart backfill plans per game (strictly filtered by `site`, auth-aware)
    let plans: Vec<GameBackfillPlan> = games
        .iter()
        .map(|g| {
            plan_game_backfill_for_site_with_auth(
                g,
                site,
                fetch_vndb_rank,
                fetch_bangumi_flag,
                fetch_egs_flag,
                force_refresh,
                has_bgm_token,
            )
        })
        .collect();

    let total = games.len();
    let skipped = plans.iter().filter(|p| p.is_empty()).count();
    let done_counter = Arc::new(AtomicUsize::new(skipped));
    if skipped > 0 {
        if let Some(cb) = progress_cb {
            cb(skipped, total);
        }
    }
    if skipped == total {
        return BulkRatingsResult {
            results: Vec::new(),
            failed: 0,
            skipped,
            error: String::new(),
            cancelled: false,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    }

    let http = shared_http_client();

    // 2. Batched VNDB API v2 metadata query + batched `/kana/release` enrichment
    let vids_to_fetch: Vec<String> = games
        .iter()
        .zip(plans.iter())
        .filter(|(_, p)| p.need_vndb_meta)
        .filter_map(|(g, _)| g.get("vndb_id").and_then(Value::as_str))
        .filter_map(parse_vndb_id)
        .collect();
    let vids_for_releases: Vec<String> = games
        .iter()
        .zip(plans.iter())
        .filter(|(_, p)| p.need_bangumi || p.need_egs)
        .filter_map(|(g, _)| g.get("vndb_id").and_then(Value::as_str))
        .filter_map(parse_vndb_id)
        .collect();

    let (vn_map, release_map) = std::thread::scope(|s| {
        let h_vn = s.spawn(|| {
            if !vids_to_fetch.is_empty() {
                fetch_vndb_batch_cancellable(&vids_to_fetch, Some(token), 15, Some(http), cancel)
            } else {
                HashMap::new()
            }
        });
        let h_rel = s.spawn(|| {
            if !vids_for_releases.is_empty() {
                fetch_complete_release_enrichment_batch(
                    &vids_for_releases,
                    Some(token),
                    12,
                    Some(http),
                    cancel,
                )
            } else {
                HashMap::new()
            }
        });
        (
            h_vn.join().unwrap_or_default(),
            h_rel.join().unwrap_or_default(),
        )
    });

    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return BulkRatingsResult {
            results: Vec::new(),
            failed: 0,
            skipped,
            error: "cancelled".to_string(),
            cancelled: true,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    }

    // 3. Seed per-game result maps with batched VNDB metadata & build per-pipeline queues
    let per_game_info: Vec<Mutex<Map<String, Value>>> = (0..total)
        .map(|_| Mutex::new(Map::new()))
        .collect();
    let remaining_stages: Vec<AtomicUsize> = plans
        .iter()
        .map(|p| AtomicUsize::new(p.async_stage_count()))
        .collect();

    struct BgmBulkJob {
        idx: usize,
        titles: Vec<String>,
        release_aliases: Vec<String>,
        preferred_date: String,
        vn_date: String,
        bgm_id: String,
    }

    let mut rank_jobs: VecDeque<(usize, String)> = VecDeque::new();
    let mut bgm_jobs: VecDeque<BgmBulkJob> = VecDeque::new();
    let mut egs_jobs: Vec<EgsBatchItem> = Vec::new();

    for (idx, (game, plan)) in games.iter().zip(plans.iter()).enumerate() {
        if plan.is_empty() {
            continue;
        }
        let vid = game
            .get("vndb_id")
            .and_then(Value::as_str)
            .and_then(parse_vndb_id);
        let pre = vid.as_deref().and_then(|v| vn_map.get(v));
        if let Some(vn) = pre {
            let mut m = per_game_info[idx].lock().unwrap_or_else(|e| e.into_inner());
            merge_object(&mut m, vn);
        }

        // If this game only needed VNDB batch metadata, it is already complete!
        if plan.async_stage_count() == 0 {
            let done_now = done_counter.fetch_add(1, Ordering::AcqRel) + 1;
            if let Some(cb) = progress_cb {
                cb(done_now, total);
            }
            continue;
        }

        let enrichment = vid
            .as_deref()
            .and_then(|v| release_map.get(v))
            .cloned()
            .unwrap_or_default();
        let base_titles = collect_titles(pre, game);
        let egs_titles = merge_titles_with_release_aliases(&base_titles, &enrichment.release_aliases);
        let year = resolve_year(pre, game);
        let vn_release_date = resolve_release_date(pre, game, &year);
        let effective_release_date = if !enrichment.preferred_release_date.is_empty() {
            enrichment.preferred_release_date.clone()
        } else {
            vn_release_date.clone()
        };

        if plan.need_vndb_rank {
            if let Some(v) = vid {
                rank_jobs.push_back((idx, v));
            } else {
                remaining_stages[idx].fetch_sub(1, Ordering::AcqRel);
            }
        }
        if plan.need_bangumi {
            let bgm_id = game_bangumi_ref(game);
            bgm_jobs.push_back(BgmBulkJob {
                idx,
                titles: base_titles,
                release_aliases: enrichment.release_aliases,
                preferred_date: effective_release_date.clone(),
                vn_date: vn_release_date,
                bgm_id,
            });
        }
        if plan.need_egs {
            let egs_id = game
                .get("egs_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            egs_jobs.push(EgsBatchItem {
                index: idx,
                titles: egs_titles,
                release_date: effective_release_date,
                egs_id,
                has_r18_release: enrichment.has_r18_release,
            });
        }
    }

    let mark_stage_done = |idx: usize| {
        if remaining_stages[idx].fetch_sub(1, Ordering::AcqRel) == 1 {
            let done_now = done_counter.fetch_add(1, Ordering::AcqRel) + 1;
            if let Some(cb) = progress_cb {
                cb(done_now, total);
            }
        }
    };

    // 4. Run VNDB rank, Bangumi, and EGS pipelines concurrently!
    let rank_workers = max_workers.clamp(1, 4).min(rank_jobs.len());
    let bgm_workers = max_workers.clamp(1, 5).min(bgm_jobs.len());
    let rank_q = Arc::new(Mutex::new(rank_jobs));
    let bgm_q = Arc::new(Mutex::new(bgm_jobs));
    let has_egs_jobs = !egs_jobs.is_empty();

    std::thread::scope(|scope| {
        // Pipeline A: VNDB votegraph ranks (bounded concurrency, shared keep-alive client)
        if rank_workers > 0 {
            for _ in 0..rank_workers {
                let q = Arc::clone(&rank_q);
                let infos = &per_game_info;
                let done_fn = &mark_stage_done;
                scope.spawn(move || loop {
                    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                        break;
                    }
                    let next = q.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    let Some((idx, vid)) = next else { break };
                    let ranks = fetch_vndb_ranks_cancellable(&vid, 5, Some(http), true, cancel);
                    {
                        let mut m = infos[idx].lock().unwrap_or_else(|e| e.into_inner());
                        m.insert(
                            "vndb_rank".to_string(),
                            json!(ranks.get("vndb_rank").and_then(Value::as_str).unwrap_or("N/A")),
                        );
                        m.insert(
                            "vndb_popularity".to_string(),
                            json!(ranks
                                .get("vndb_popularity")
                                .and_then(Value::as_str)
                                .unwrap_or("N/A")),
                        );
                        if let Some(votes) = ranks
                            .get("vndb_votes")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            m.insert("vndb_votes".to_string(), json!(votes));
                        }
                    }
                    done_fn(idx);
                });
            }
        }

        // Pipeline B: Bangumi API (bounded concurrency, shared keep-alive client, polite 429 backoff)
        if bgm_workers > 0 {
            for _ in 0..bgm_workers {
                let q = Arc::clone(&bgm_q);
                let infos = &per_game_info;
                let done_fn = &mark_stage_done;
                scope.spawn(move || loop {
                    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                        break;
                    }
                    let next = q.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    let Some(job) = next else {
                        break;
                    };
                    let bgm = fetch_bangumi_with_context(
                        &job.titles,
                        &job.release_aliases,
                        &job.preferred_date,
                        &job.vn_date,
                        &job.bgm_id,
                        bgm_tok,
                        8,
                        Some(http),
                        cancel,
                    );
                    {
                        let mut m = infos[job.idx].lock().unwrap_or_else(|e| e.into_inner());
                        merge_object(&mut m, &bgm);
                    }
                    done_fn(job.idx);
                });
            }
        }

        // Pipeline C: ErogameScape (reusable single hidden WebView2 session for the entire batch!)
        if has_egs_jobs {
            let infos = &per_game_info;
            let done_fn = &mark_stage_done;
            let egs_items = &egs_jobs;
            scope.spawn(move || {
                let on_egs_item = |idx: usize, val: &Value| {
                    {
                        let mut m = infos[idx].lock().unwrap_or_else(|e| e.into_inner());
                        merge_object(&mut m, val);
                    }
                    done_fn(idx);
                };
                if fetch_batch_via_webview(
                    egs_items,
                    true,
                    force_refresh,
                    cancel,
                    Some(&on_egs_item),
                )
                .is_none()
                {
                    // Headless fallback (unit tests without Tauri AppHandle)
                    for item in egs_items {
                        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                            break;
                        }
                        let val = fetch_erogamescape_with_r18(
                            &item.titles,
                            &item.release_date,
                            &item.egs_id,
                            item.has_r18_release,
                            4,
                            true,
                            force_refresh,
                            Some(http),
                        );
                        on_egs_item(item.index, &val);
                    }
                }
            });
        }
    });

    let cancelled = cancel.is_some_and(|c| c.load(Ordering::SeqCst));
    let mut results = Vec::new();
    let mut failed = 0usize;
    for (idx, (game, plan)) in games.iter().zip(plans.iter()).enumerate() {
        if plan.is_empty() {
            continue;
        }
        let info_map = per_game_info[idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !info_map.is_empty() {
            results.push(BulkRatingsItem {
                index: idx,
                game: game.clone(),
                info: Value::Object(info_map),
            });
        } else if !cancelled {
            failed += 1;
        }
    }

    BulkRatingsResult {
        results,
        failed,
        skipped,
        error: if cancelled {
            "cancelled".to_string()
        } else {
            String::new()
        },
        cancelled,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

// ====================== MERGE & SUMMARY (VERBATIM FROM hp2/ui.py) ======================

fn val_as_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => if *b { "True".to_string() } else { "False".to_string() },
        Some(other) => other.to_string(),
    }
}

/// Copy fetched metadata and platform ratings into a game dict (`hp2/ui.py:5888-5913`).
pub fn merge_vndb(game: &mut Value, info: &Value) -> bool {
    let Some(gmap) = game.as_object_mut() else {
        return false;
    };
    let Some(imap) = info.as_object() else {
        return false;
    };
    let mut changed = false;

    for &key in VNDB_FIELDS {
        let Some(value) = imap.get(key) else {
            continue;
        };
        if value.is_null() || value.as_str() == Some("") {
            continue;
        }
        let val_str = val_as_str(Some(value));
        let cur_str = val_as_str(gmap.get(key));
        if val_str == "N/A" && !cur_str.is_empty() && cur_str != "N/A" {
            continue;
        }
        if matches!(key, "length_minutes" | "length_votes")
            && val_str == "0"
            && !cur_str.is_empty()
            && cur_str != "0"
        {
            continue;
        }
        if cur_str != val_str {
            gmap.insert(key.to_string(), value.clone());
            changed = true;
        }
    }

    let has_fresh_bgm_subject = imap
        .get("bangumi_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !parse_bangumi_id(s).is_empty());
    let bgm_cleared = imap
        .get("bangumi_cleared")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if bgm_cleared {
        for (k, cleared_val) in [
            ("bangumi_id", ""),
            ("bangumi_url", ""),
            ("bangumi_checked_id", ""),
            ("bangumi_rating", "N/A"),
            ("bangumi_rank", "N/A"),
            ("bangumi_votes", "N/A"),
        ] {
            let cur_str = val_as_str(gmap.get(k));
            if cur_str != cleared_val {
                gmap.insert(k.to_string(), Value::String(cleared_val.to_string()));
                changed = true;
            }
        }
    }

    for &key in RATING_FIELDS {
        if bgm_cleared
            && matches!(
                key,
                "bangumi_id"
                    | "bangumi_url"
                    | "bangumi_checked_id"
                    | "bangumi_rating"
                    | "bangumi_rank"
                    | "bangumi_votes"
            )
        {
            continue;
        }
        let Some(value) = imap.get(key) else {
            continue;
        };
        if value.is_null() || (value.as_str() == Some("") && key != "vndb_vote") {
            continue;
        }
        let val_str = val_as_str(Some(value));
        let cur_str = val_as_str(gmap.get(key));
        let authoritative_bgm_stat = has_fresh_bgm_subject
            && matches!(key, "bangumi_rating" | "bangumi_rank" | "bangumi_votes");
        if val_str == "N/A" && !authoritative_bgm_stat && !cur_str.is_empty() && cur_str != "N/A" {
            continue;
        }
        if matches!(key, "length_minutes" | "length_votes")
            && val_str == "0"
            && !cur_str.is_empty()
            && cur_str != "0"
        {
            continue;
        }
        if cur_str != val_str {
            gmap.insert(key.to_string(), Value::String(val_str));
            changed = true;
        }
    }

    if let Some(authed) = imap.get("bangumi_checked_authed").and_then(Value::as_bool) {
        if gmap.get("bangumi_checked_authed").and_then(Value::as_bool) != Some(authed) {
            gmap.insert("bangumi_checked_authed".to_string(), Value::Bool(authed));
            changed = true;
        }
    }

    if let Some(labels) = imap.get("vndb_labels").and_then(Value::as_array) {
        let same = gmap
            .get("vndb_labels")
            .and_then(Value::as_array)
            .is_some_and(|cur| cur == labels);
        if !same {
            gmap.insert("vndb_labels".to_string(), Value::Array(labels.clone()));
            changed = true;
        }
    }

    changed
}

/// Compact one-line summary of VNDB, Bangumi, and ErogameScape ratings (`hp2/ui.py:5916-5938`).
pub fn format_ratings_summary(game: &Value) -> String {
    let Some(map) = game.as_object() else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let get_nonempty = |k: &str| {
        let s = val_as_str(map.get(k));
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    };

    let mut parts = Vec::new();

    let vn_score = get_nonempty("rating_weighted")
        .or_else(|| get_nonempty("rating_average"))
        .unwrap_or_else(|| "N/A".to_string());
    let vn_rank = get_nonempty("vndb_rank").unwrap_or_else(|| "N/A".to_string());
    if vn_score != "N/A" || vn_rank != "N/A" {
        if vn_rank != "N/A" {
            parts.push(format!("VNDB {vn_score} ({vn_rank})"));
        } else {
            parts.push(format!("VNDB {vn_score}"));
        }
    }

    let bgm_score = get_nonempty("bangumi_rating").unwrap_or_else(|| "N/A".to_string());
    let bgm_rank = get_nonempty("bangumi_rank").unwrap_or_else(|| "N/A".to_string());
    if bgm_score != "N/A" || bgm_rank != "N/A" {
        if bgm_rank != "N/A" {
            parts.push(format!("Bangumi {bgm_score} ({bgm_rank})"));
        } else {
            parts.push(format!("Bangumi {bgm_score}"));
        }
    }

    let egs_med = get_nonempty("egs_median").unwrap_or_else(|| "N/A".to_string());
    let egs_rank = get_nonempty("egs_rank").unwrap_or_else(|| "N/A".to_string());
    if egs_med != "N/A" || egs_rank != "N/A" {
        if egs_rank != "N/A" {
            parts.push(format!("EGS {egs_med} ({egs_rank})"));
        } else {
            parts.push(format!("EGS {egs_med}"));
        }
    } else if get_nonempty("bangumi_rating").is_some() || get_nonempty("rating_average").is_some() {
        parts.push("EGS N/A".to_string());
    }

    parts.join("  \u{00B7}  ")
}
