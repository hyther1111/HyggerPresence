//! Hygger Presence - multi-platform VN ratings and rankings (VNDB + Bangumi + ErogameScape).
//!
//! 1:1 port of `hp2/ratings.py` plus `merge_vndb()` and `format_ratings_summary()`
//! from `hp2/ui.py`.

use crate::core::APP_DIR;
use crate::egs_webview::{fetch_batch_via_webview, fetch_via_webview_with_opts, EgsBatchItem};
use crate::vndb::{
    fetch_vndb, fetch_vndb_batch_cancellable, fetch_vndb_ranks_cancellable, parse_vndb_id,
    send_with_backoff, shared_http_client,
};
use crate::winapi::monotonic_secs;
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, USER_AGENT as HDR_USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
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

static EGS_BLOCKED_UNTIL: Mutex<f64> = Mutex::new(0.0);
static EGS_CACHE_LOCK: Mutex<()> = Mutex::new(());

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
    Regex::new(r#"(?si)Bangumi[^<]{0,40}Ranked[^#]{0,40}#(\d+)"#).unwrap()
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

/// Parse live score, rank, and vote count from `https://bgm.tv/subject/{id}` HTML.
/// Returns `None` if the page is a login wall / error page without rating markup.
pub fn parse_bangumi_subject_html(html: &str, subject_id: &str) -> Option<Value> {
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

fn bgm_headers(json_body: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(HDR_USER_AGENT, HeaderValue::from_static(BANGUMI_UA));
    if json_body {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    headers
}

fn bgm_web_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(HDR_USER_AGENT, HeaderValue::from_static(BANGUMI_WEB_UA));
    headers
}

fn fetch_bangumi_subject_html(
    bid: &str,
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
    parse_bangumi_subject_html(&html, bid)
}

/// Fetch live subject stats from `GET /v0/subjects/{id}`, falling back to parsing
/// the live `https://bgm.tv/subject/{id}` HTML when the API is unavailable or incomplete.
fn fetch_bangumi_subject_live(
    bid: &str,
    timeout_secs: u64,
    client: &Client,
    cancel: Option<&AtomicBool>,
) -> Option<(Value, Option<Value>)> {
    if bid.is_empty() {
        return None;
    }
    let subj_url = format!("{BANGUMI_API}/subjects/{bid}");
    if let Ok(resp) = send_with_backoff(
        || {
            client
                .get(&subj_url)
                .headers(bgm_headers(false))
                .timeout(Duration::from_secs(timeout_secs))
        },
        2,
        cancel,
    ) {
        if resp.status().is_success() {
            if let Ok(data) = resp.json::<Value>() {
                let mut formatted = fmt_bgm_subject(&data);
                // If API returned a score but is missing votes/rank, check live HTML to fill fresher stats
                let missing_votes = formatted.get("bangumi_votes").and_then(Value::as_str) == Some("N/A");
                if missing_votes {
                    if let Some(html_stats) = fetch_bangumi_subject_html(bid, timeout_secs, client, cancel) {
                        formatted = html_stats;
                    }
                }
                return Some((formatted, Some(data)));
            }
        }
    }

    // Fallback to live subject HTML when /v0/subjects/{id} fails (non-200 / error)
    fetch_bangumi_subject_html(bid, timeout_secs, client, cancel).map(|v| (v, None))
}

fn bgm_needs_search(subject: &Value, titles: &[String], short: &[String], year: &str) -> bool {
    let names = item_bgm_names(subject);
    if titles.iter().any(|t| names.contains(&norm_title(t))) {
        return false;
    }
    // A cached base game is suspect even when the release date is unavailable.
    names.is_empty()
        || short.iter().any(|t| names.contains(&norm_title(t)))
        || parse_four_digit_year(year)
            .zip(parse_four_digit_year(item_bgm_date(subject)))
            .is_some_and(|(a, b)| (a - b).abs() >= 2)
}

fn legacy_bgm_search(
    query: &str,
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
                .headers(bgm_headers(false))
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
        .unwrap_or_default()
}

fn search_best_bgm_candidate(
    raw_titles: &[String],
    fallback_queries: &[String],
    year: &str,
    stored_id: &str,
    timeout_secs: u64,
    http: &Client,
    cancel: Option<&AtomicBool>,
) -> Option<(Value, i64)> {
    // Keep the native base title within the search budget even with multiple aliases.
    let queries: Vec<_> = raw_titles.iter().take(1)
        .chain(fallback_queries.iter().take(1))
        .chain(raw_titles.iter().skip(1))
        .chain(fallback_queries.iter().skip(1))
        .collect();
    if queries.is_empty() {
        return None;
    }

    let mut best_item: Option<Value> = None;
    let mut best_score: i64 = -1;
    let mut stored_item = None;

    // Legacy search includes NSFW subjects (eroge) that /v0/search/subjects hides when unauthenticated.
    for &query in queries.iter().take(3) {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return None;
        }
        for item in legacy_bgm_search(query, timeout_secs, http, cancel) {
            if !stored_id.is_empty() && item_id_str(&item) == stored_id {
                stored_item = Some(item.clone());
            }
            let s = score_bgm_candidate_split(&item, raw_titles, fallback_queries, year);
            if s > best_score {
                best_score = s;
                best_item = Some(item);
            }
        }
        if best_score >= 100 {
            break;
        }
    }

    if best_item.is_none() || best_score < 50 {
        let search_url = format!("{BANGUMI_API}/search/subjects?limit=8");
        for &query in queries.iter().take(2) {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return None;
            }
            let payload = json!({
                "keyword": query,
                "filter": {"type": [4]},
            });
            let Ok(resp) = send_with_backoff(
                || {
                    http.post(&search_url)
                        .headers(bgm_headers(true))
                        .json(&payload)
                        .timeout(Duration::from_secs(timeout_secs))
                },
                2,
                cancel,
            ) else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(data) = resp.json::<Value>() else {
                continue;
            };
            if let Some(items) = data.get("data").and_then(Value::as_array) {
                for item in items {
                    let s = score_bgm_candidate_split(item, raw_titles, fallback_queries, year);
                    if s > best_score {
                        best_score = s;
                        best_item = Some(item.clone());
                    }
                }
            }
            if best_score >= 100 {
                break;
            }
        }
    }

    // Some subjects are only visible through legacy search. Keep the explicit
    // ID as a fallback, but only after comparing all candidates for a full match.
    if best_score < 100 {
        if let Some(item) = stored_item {
            let score = score_bgm_candidate_split(&item, raw_titles, fallback_queries, year);
            return Some((item, score));
        }
    }
    best_item.map(|item| (item, best_score))
}

fn item_id_str(item: &Value) -> String {
    match item.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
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
    let empty = json!({
        "bangumi_rating": "N/A",
        "bangumi_rank": "N/A",
        "bangumi_votes": "N/A",
    });
    let http = client.unwrap_or_else(|| shared_http_client());
    let bid = parse_bangumi_id(bangumi_id);
    let (raw_titles, fallback_queries) = bgm_split_queries(titles);
    let live = |id: &str| fetch_bangumi_subject_live(id, timeout_secs, http, cancel);
    let cached = if bid.is_empty() { None } else { live(&bid) };
    if let Some((stats, raw)) = &cached {
        if raw_titles.is_empty() || raw.as_ref().is_some_and(|subject| {
            !bgm_needs_search(subject, &raw_titles, &fallback_queries, year)
        }) {
            return checked_bgm(stats.clone());
        }
    }

    // HTML has no reliable subject identity. Compare candidates before accepting
    // its stats or falling back to a legacy search row with the old ID.
    let best = search_best_bgm_candidate(
        &raw_titles, &fallback_queries, year, &bid, timeout_secs, http, cancel,
    );
    if let Some((item, score)) = best {
        let id = item_id_str(&item);
        if id == bid && !bid.is_empty() {
            let stats = cached.map(|(stats, _)| stats).unwrap_or_else(|| fmt_bgm_subject(&item));
            return if bgm_needs_search(&item, &raw_titles, &fallback_queries, year) {
                stats
            } else {
                checked_bgm(stats)
            };
        }
        let correct_year = parse_four_digit_year(year)
            .zip(parse_four_digit_year(item_bgm_date(&item)))
            .is_none_or(|(a, b)| a == b);
        // Replacing a stored ID requires an exact full title and compatible date.
        // Partial matches can score at most 50 + 25 + 20.
        let replace = if bid.is_empty() { score >= 20 } else { score >= 100 && correct_year };
        if !id.is_empty() && replace {
            let stats = live(&id).map(|(stats, _)| stats).unwrap_or_else(|| fmt_bgm_subject(&item));
            return checked_bgm(stats);
        }
    }
    // Do not mark a suspect ID verified on network failure. Keep it retryable.
    cached.map(|(stats, _)| stats).unwrap_or(empty)
}

fn checked_bgm(mut stats: Value) -> Value {
    stats["bangumi_checked_id"] = stats["bangumi_id"].clone();
    stats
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

/// Rank `kensaku.php` candidates using Dice bigram similarity + release date bonus
/// (`YYYY-MM-DD` +45, `YYYY-MM` +25, `YYYY` +8, mismatch -18).
pub fn pick_best_egs_candidate<'a>(
    items: &'a [EgsCandidate],
    target_names: &[String],
    release_date: &str,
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
        if let Some(main) = split_title_and_subtitle(t).first() {
            if !expanded_targets.contains(main) {
                expanded_targets.push(main.clone());
            }
        }
    }

    let mut best: Option<(&EgsCandidate, f64, i32, f64)> = None;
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
        let mut total = best_sim * 100.0;
        match d_score {
            3 => total += 45.0,
            2 => total += 25.0,
            1 => total += 8.0,
            -1 => total -= 18.0,
            _ => {}
        }
        let votes = item.count.parse::<f64>().unwrap_or(0.0);
        if votes > 0.0 {
            total += (votes + 1.0).log10().min(5.0);
        }
        if best.is_none_or(|(_, _, _, prev)| total > prev) {
            best = Some((item, best_sim, d_score, total));
        }
    }

    let (top_item, best_sim, d_score, _) = best?;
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
    if entry.expires_at > unix_secs_now() {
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
    map.retain(|_, v| v.expires_at > now);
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
    if let Some(wv_val) =
        fetch_via_webview_with_opts(titles, year, egs_id, skip_if_blocked, force_refresh)
    {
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
        pick_egs_candidate(&data_rows, &queries, year)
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

    // Revalidate legacy unranked entries once. A genuine unranked subject must
    // not generate a new request on every subsequent smart backfill.
    let unchecked_unranked = is_missing_field(game, "bangumi_rank")
        && game.get("bangumi_checked_id") != game.get("bangumi_id");
    let need_bangumi = allow_bgm
        && (has_title || has_vndb || has_bgm_ref)
        && (is_missing_field(game, "bangumi_rating")
            || is_missing_field(game, "bangumi_votes")
            || !has_bgm_ref
            || unchecked_unranked);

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

    let info_val = Value::Object(info.clone());
    let titles = collect_titles(Some(&info_val), game);
    let year = resolve_year(Some(&info_val), game);
    let release_date = resolve_release_date(Some(&info_val), game, &year);
    let bgm_id = game_bangumi_ref(game);
    let egs_id = game
        .get("egs_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // Run VNDB rank, Bangumi, and ErogameScape concurrently on the shared keep-alive client
    let (ranks_opt, bgm_opt, egs_opt) = std::thread::scope(|s| {
        let vid_ref = vid_opt.as_deref();
        let titles_ref = titles.as_slice();
        let year_ref = year.as_str();
        let rel_ref = release_date.as_str();
        let bgm_ref = bgm_id.as_str();
        let egs_ref = egs_id.as_str();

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
                Some(fetch_bangumi_cancellable(
                    titles_ref, year_ref, bgm_ref, 6, Some(http), None,
                ))
            } else {
                None
            }
        });
        let h_egs = s.spawn(move || {
            if run_egs {
                Some(fetch_erogamescape_with_opts(
                    titles_ref,
                    rel_ref,
                    egs_ref,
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

    // 1. Compute smart backfill plans per game (strictly filtered by `site`)
    let plans: Vec<GameBackfillPlan> = games
        .iter()
        .map(|g| {
            plan_game_backfill_for_site(
                g,
                site,
                fetch_vndb_rank,
                fetch_bangumi_flag,
                fetch_egs_flag,
                force_refresh,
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

    // 2. Batched VNDB API v2 query (up to 100 VN IDs per POST /kana/vn call)
    let vids_to_fetch: Vec<String> = games
        .iter()
        .zip(plans.iter())
        .filter(|(_, p)| p.need_vndb_meta)
        .filter_map(|(g, _)| g.get("vndb_id").and_then(Value::as_str))
        .filter_map(parse_vndb_id)
        .collect();
    let vn_map = if !vids_to_fetch.is_empty() {
        fetch_vndb_batch_cancellable(&vids_to_fetch, Some(token), 15, Some(http), cancel)
    } else {
        HashMap::new()
    };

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

    let mut rank_jobs: VecDeque<(usize, String)> = VecDeque::new();
    let mut bgm_jobs: VecDeque<(usize, Vec<String>, String, String)> = VecDeque::new();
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

        let titles = collect_titles(pre, game);
        let year = resolve_year(pre, game);
        let release_date = resolve_release_date(pre, game, &year);

        if plan.need_vndb_rank {
            if let Some(v) = vid {
                rank_jobs.push_back((idx, v));
            } else {
                remaining_stages[idx].fetch_sub(1, Ordering::AcqRel);
            }
        }
        if plan.need_bangumi {
            let bgm_id = game_bangumi_ref(game);
            bgm_jobs.push_back((idx, titles.clone(), year.clone(), bgm_id));
        }
        if plan.need_egs {
            let egs_id = game
                .get("egs_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            egs_jobs.push(EgsBatchItem {
                index: idx,
                titles,
                release_date,
                egs_id,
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
                    let Some((idx, titles, year, bgm_id)) = next else {
                        break;
                    };
                    let bgm = fetch_bangumi_cancellable(
                        &titles, &year, &bgm_id, 6, Some(http), cancel,
                    );
                    {
                        let mut m = infos[idx].lock().unwrap_or_else(|e| e.into_inner());
                        merge_object(&mut m, &bgm);
                    }
                    done_fn(idx);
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
                        let val = fetch_erogamescape_with_opts(
                            &item.titles,
                            &item.release_date,
                            &item.egs_id,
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

    for &key in RATING_FIELDS {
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
