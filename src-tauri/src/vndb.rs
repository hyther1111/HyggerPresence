//! Hygger Presence - VNDB Kana API v2, user list integration, and cover disk cache.
//!
//! 1:1 port of `hp2/vndb.py` + cover disk cache and 4-worker concurrent downloader
//! from `hp2/ui.py`.

use crate::core::{debug_log, APP_DIR};
use crate::winapi::monotonic_secs;
use chrono::Local;
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT as HDR_USER_AGENT};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

// ====================== CONSTANTS (VERBATIM FROM hp2/vndb.py) ======================

pub const API_BASE: &str = "https://api.vndb.org/kana";
pub const USER_AGENT: &str =
    "HyggerPresence/2.4.0 (+https://github.com/hyther1111/HyggerPresence)";

pub const VNDB_HTML_COOLDOWN: f64 = 90.0;
pub const VNDB_BATCH_CHUNK: usize = 100;
pub const VNDB_RELEASE_BATCH_CHUNK: usize = 12;
pub const COVER_WORKERS: usize = 4;
pub const COVER_CACHE_FILES: usize = 400;

pub const VN_FIELDS: &str = "id,title,alttitle,titles.title,titles.lang,image.url,\
released,developers.name,average,rating,votecount,\
length_minutes,length_votes";

pub const VNDB_RELEASE_FIELDS: &str =
    "id,title,alttitle,released,minage,platforms,languages{lang,title,latin},vns{id,rtype}";

pub const ULIST_VN_FIELDS: &str = "id,vote,started,finished,notes,labels.id,labels.label,\
releases.id,releases.title,releases.released,releases.list_status,\
vn.title,vn.alttitle,vn.titles.title,vn.titles.lang,\
vn.image.url,vn.released,vn.developers.name,\
vn.average,vn.rating,vn.votecount,vn.length_minutes,vn.length_votes";

static COVER_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https://t\.vndb\.org/cv/[A-Za-z0-9_/]+\.jpg").unwrap());
static VOTEGRAPH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<table class="votegraph".*?<tfoot>(.*?)</tfoot>"#).unwrap());
static POP_RANK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)([\d,]+)\s+votes?\s*\(rank\s+(\d+)\)").unwrap());
static AVG_RANK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)average\s*\([^)]*?rank\s+(\d+)\)").unwrap());
static VNDB_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:vndb\.org/)?(v\d+)").unwrap());
static RELEASE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^r\d+$").unwrap());

static VNDB_HTML_BLOCKED_UNTIL: Mutex<f64> = Mutex::new(0.0);
static AUTH_CACHE: LazyLock<Mutex<HashMap<String, Value>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LABELS_CACHE: LazyLock<Mutex<HashMap<(String, String), Vec<Value>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const READONLY_LABELS: &[&str] = &["no label", "voted", "blacklisted"];

// ====================== HTTP CLIENT, KEEP-ALIVE POOL & BACKOFF ======================

static SHARED_HTTP_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_else(|_| Client::new())
});

/// Process-wide shared keep-alive HTTP client (reuses TLS sessions & TCP pools across requests).
pub fn shared_http_client() -> &'static Client {
    &SHARED_HTTP_CLIENT
}

pub fn build_client(timeout_secs: u64) -> Client {
    Client::builder()
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(timeout_secs.min(10).max(4)))
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .unwrap_or_else(|_| Client::new())
}

/// Parse an HTTP `Retry-After` header delta-seconds value (clamped to `1..=15` seconds).
pub fn parse_retry_after_secs(header_val: Option<&str>) -> Option<u64> {
    let raw = header_val?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(secs.clamp(1, 15));
    }
    if let Ok(secs_f) = raw.parse::<f64>() {
        if secs_f.is_finite() && secs_f > 0.0 {
            return Some((secs_f.ceil() as u64).clamp(1, 15));
        }
    }
    None
}

/// Sleep in small cancellable slices so stopping a bulk job responds within ~100ms.
pub fn cancellable_sleep(duration: Duration, cancel: Option<&AtomicBool>) -> bool {
    let total_ms = duration.as_millis() as u64;
    let mut slept = 0u64;
    while slept < total_ms {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return false;
        }
        let step = (total_ms - slept).min(100);
        std::thread::sleep(Duration::from_millis(step));
        slept += step;
    }
    !cancel.is_some_and(|c| c.load(Ordering::SeqCst))
}

/// Execute an HTTP request builder with polite `429` / `Retry-After` backoff (up to `max_retries`).
pub fn send_with_backoff<F>(
    mut make_req: F,
    max_retries: usize,
    cancel: Option<&AtomicBool>,
) -> Result<reqwest::blocking::Response, reqwest::Error>
where
    F: FnMut() -> reqwest::blocking::RequestBuilder,
{
    let mut attempt = 0usize;
    loop {
        let resp = make_req().send()?;
        let code = resp.status().as_u16();
        if code == 429 && attempt < max_retries {
            let retry_hdr = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let wait_secs = parse_retry_after_secs(retry_hdr.as_deref())
                .unwrap_or_else(|| (1u64 << attempt).min(8));
            debug_log(&format!(
                "HTTP 429 rate-limited; backing off {wait_secs}s (attempt {})",
                attempt + 1
            ));
            if !cancellable_sleep(Duration::from_secs(wait_secs), cancel) {
                return Ok(resp);
            }
            attempt += 1;
            continue;
        }
        return Ok(resp);
    }
}

pub fn build_headers(token: Option<&str>, json_body: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Ok(ua) = HeaderValue::from_str(USER_AGENT) {
        headers.insert(HDR_USER_AGENT, ua);
    }
    if json_body {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    let clean = token.unwrap_or("").trim();
    if !clean.is_empty() {
        if let Ok(val) = HeaderValue::from_str(&format!("token {clean}")) {
            headers.insert(AUTHORIZATION, val);
        }
    }
    headers
}

// ====================== PARSING & NORMALIZATION ======================

/// Extract all cover image URLs on a VNDB `/v<id>/cv` page, de-duplicated, order kept.
pub fn parse_cover_urls(html: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for m in COVER_PATTERN.find_iter(html) {
        let u = m.as_str().to_string();
        if seen.insert(u.clone()) {
            urls.push(u);
        }
    }
    urls
}

/// Scrape covers of a VN from `https://vndb.org/<vndb_id>/cv`.
pub fn cover_urls(vndb_id: &str, timeout_secs: u64) -> Result<Vec<String>, String> {
    let client = shared_http_client();
    let url = format!("https://vndb.org/{vndb_id}/cv");
    let resp = client
        .get(&url)
        .headers(build_headers(None, false))
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .map_err(|e| e.to_string())?;
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let html = resp.text().map_err(|e| e.to_string())?;
    Ok(parse_cover_urls(&html))
}

/// Extract canonical lowercase VNDB ID (`v12345`) from a URL or raw ID string.
pub fn parse_vndb_id(url_or_id: &str) -> Option<String> {
    let trimmed = url_or_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    VNDB_ID_RE
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_lowercase())
}

pub fn fmt_rating(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "N/A".to_string(),
        Some(Value::String(s)) if s == "N/A" => "N/A".to_string(),
        Some(Value::Number(n)) => {
            if let Some(mut num) = n.as_f64() {
                if num > 10.0 {
                    num /= 10.0;
                }
                format!("{num:.2}")
            } else {
                "N/A".to_string()
            }
        }
        Some(Value::String(s)) => {
            if let Ok(mut num) = s.trim().parse::<f64>() {
                if num > 10.0 {
                    num /= 10.0;
                }
                format!("{num:.2}")
            } else {
                s.clone()
            }
        }
        Some(other) => other.to_string(),
    }
}

/// Normalize a VNDB Kana `/vn` JSON object into Hygger Presence's dict shape.
pub fn extract_vn_info(vn: &Value, vndb_id: Option<&str>) -> Value {
    let vid = vn
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(vndb_id)
        .unwrap_or("")
        .to_lowercase();

    let mut original: Option<String> = None;
    if let Some(titles) = vn.get("titles").and_then(Value::as_array) {
        for t in titles {
            if t.get("lang").and_then(Value::as_str) == Some("ja") {
                if let Some(title) = t.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    original = Some(title.to_string());
                    break;
                }
            }
        }
    }

    let alttitle = vn
        .get("alttitle")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let title_field = vn
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    let main_title = original
        .as_deref()
        .or(alttitle)
        .or(title_field)
        .unwrap_or(&vid)
        .to_string();
    let romanized = title_field
        .or(alttitle)
        .unwrap_or(&main_title)
        .to_string();

    let developer = vn
        .get("developers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()))
                .collect::<Vec<_>>()
                .join(" & ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown".to_string());

    let released = vn.get("released").and_then(Value::as_str).unwrap_or("");
    let year = if released.len() >= 4 {
        released.chars().take(4).collect::<String>()
    } else {
        "????".to_string()
    };

    let average = vn.get("average");
    let bayes = vn.get("rating");
    let (rating_average, mut rating_weighted) =
        if average.is_some_and(Value::is_object) || bayes.is_some_and(Value::is_object) {
            let blob = if average.is_some_and(Value::is_object) {
                average.unwrap()
            } else {
                bayes.unwrap()
            };
            let ra = blob
                .get("average")
                .filter(|v| !v.is_null())
                .or_else(|| blob.get("rating").filter(|v| !v.is_null()));
            let rw = blob
                .get("bayesian")
                .filter(|v| !v.is_null())
                .or_else(|| blob.get("weighted").filter(|v| !v.is_null()));
            (ra, rw)
        } else {
            let avg_present = average.is_some_and(|v| !v.is_null());
            let ra = if avg_present { average } else { bayes };
            let rw = if avg_present { bayes } else { None };
            (ra, rw)
        };
    if rating_weighted.is_none() || rating_weighted.is_some_and(Value::is_null) {
        rating_weighted = rating_average;
    }

    let votes_text = match vn.get("votecount").and_then(Value::as_f64) {
        Some(v) if v > 0.0 => (v as i64).to_string(),
        _ => "N/A".to_string(),
    };
    let length_minutes = match vn.get("length_minutes").and_then(Value::as_f64) {
        Some(v) if v > 0.0 => v as i64,
        _ => 0,
    };
    let length_votes = match vn.get("length_votes").and_then(Value::as_f64) {
        Some(v) if v > 0.0 => v as i64,
        _ => 0,
    };
    let image = vn
        .get("image")
        .and_then(|img| img.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");

    json!({
        "id": vid,
        "title": main_title,
        "original": main_title,
        "romanized": romanized,
        "image": image,
        "developer": developer,
        "year": year,
        "released": released,
        "rating_average": fmt_rating(rating_average),
        "rating_weighted": fmt_rating(rating_weighted),
        "vndb_votes": votes_text,
        "length_minutes": length_minutes,
        "length_votes": length_votes,
    })
}

/// Pure parser for VNDB HTML `votegraph` `<tfoot>` rank extraction.
pub fn parse_vndb_ranks_html(html: &str) -> Value {
    let mut map = Map::new();
    map.insert("vndb_rank".to_string(), json!("N/A"));
    map.insert("vndb_popularity".to_string(), json!("N/A"));
    if let Some(caps) = VOTEGRAPH_RE.captures(html) {
        if let Some(tfoot) = caps.get(1).map(|m| m.as_str()) {
            if let Some(pop) = POP_RANK_RE.captures(tfoot) {
                if let (Some(votes), Some(rank)) = (pop.get(1), pop.get(2)) {
                    let clean_votes: String = votes.as_str().chars().filter(|c| c.is_ascii_digit()).collect();
                    map.insert(
                        "vndb_popularity".to_string(),
                        json!(format!("#{}", rank.as_str())),
                    );
                    if !clean_votes.is_empty() {
                        map.insert("vndb_votes".to_string(), json!(clean_votes));
                    }
                }
            }
            if let Some(avg) = AVG_RANK_RE.captures(tfoot) {
                if let Some(rank) = avg.get(1) {
                    map.insert(
                        "vndb_rank".to_string(),
                        json!(format!("#{}", rank.as_str())),
                    );
                }
            }
        }
    }
    Value::Object(map)
}

pub fn set_vndb_html_blocked_until(until_mono: f64) {
    *VNDB_HTML_BLOCKED_UNTIL
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = until_mono;
}

pub fn vndb_html_blocked_until() -> f64 {
    *VNDB_HTML_BLOCKED_UNTIL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Fetch VNDB rating rank and popularity rank from the VN's page votegraph.
pub fn fetch_vndb_ranks(
    vndb_id: &str,
    timeout_secs: u64,
    client: Option<&Client>,
    skip_if_blocked: bool,
) -> Value {
    fetch_vndb_ranks_cancellable(vndb_id, timeout_secs, client, skip_if_blocked, None)
}

/// Cancellable VNDB votegraph rank fetch with shared keep-alive client & polite `429` backoff.
pub fn fetch_vndb_ranks_cancellable(
    vndb_id: &str,
    timeout_secs: u64,
    client: Option<&Client>,
    skip_if_blocked: bool,
    cancel: Option<&AtomicBool>,
) -> Value {
    let empty = json!({
        "vndb_rank": "N/A",
        "vndb_popularity": "N/A",
    });
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return empty;
    };
    if skip_if_blocked && monotonic_secs() < vndb_html_blocked_until() {
        return empty;
    }
    let http = client.unwrap_or_else(|| shared_http_client());
    let url = format!("https://vndb.org/{vid}");
    let resp = match send_with_backoff(
        || {
            http.get(&url)
                .headers(build_headers(None, false))
                .timeout(Duration::from_secs(timeout_secs))
        },
        1,
        cancel,
    ) {
        Ok(r) => r,
        Err(_) => return empty,
    };
    let status = resp.status().as_u16();
    if matches!(status, 403 | 429 | 503) {
        set_vndb_html_blocked_until(monotonic_secs() + VNDB_HTML_COOLDOWN);
        return empty;
    }
    if !resp.status().is_success() {
        return empty;
    }
    set_vndb_html_blocked_until(0.0);
    match resp.text() {
        Ok(html) => parse_vndb_ranks_html(&html),
        Err(_) => empty,
    }
}

/// Build the `POST /kana/vn` JSON request body for a chunk of up to 100 VN IDs.
pub fn build_vndb_batch_payload(chunk: &[String]) -> Value {
    let capped = &chunk[..chunk.len().min(VNDB_BATCH_CHUNK)];
    let flt = if capped.len() == 1 {
        json!(["id", "=", capped[0]])
    } else {
        let mut arr = Vec::with_capacity(capped.len() + 1);
        arr.push(json!("or"));
        for v in capped {
            arr.push(json!(["id", "=", v]));
        }
        Value::Array(arr)
    };
    json!({
        "filters": flt,
        "fields": VN_FIELDS,
        "results": capped.len(),
    })
}

/// Fetch metadata for many VNDB IDs in bulk chunks of up to 100 via `POST /kana/vn`.
pub fn fetch_vndb_batch(
    vndb_ids: &[String],
    token: Option<&str>,
    timeout_secs: u64,
    client: Option<&Client>,
) -> HashMap<String, Value> {
    fetch_vndb_batch_cancellable(vndb_ids, token, timeout_secs, client, None)
}

pub fn fetch_vndb_batch_cancellable(
    vndb_ids: &[String],
    token: Option<&str>,
    timeout_secs: u64,
    client: Option<&Client>,
    cancel: Option<&AtomicBool>,
) -> HashMap<String, Value> {
    let mut clean_ids = Vec::new();
    let mut seen = HashSet::new();
    for raw in vndb_ids {
        if let Some(vid) = parse_vndb_id(raw) {
            if seen.insert(vid.clone()) {
                clean_ids.push(vid);
            }
        }
    }
    let mut out = HashMap::new();
    if clean_ids.is_empty() {
        return out;
    }
    let http = client.unwrap_or_else(|| shared_http_client());
    let url = format!("{API_BASE}/vn");
    for chunk in clean_ids.chunks(VNDB_BATCH_CHUNK) {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            break;
        }
        let payload = build_vndb_batch_payload(chunk);
        match send_with_backoff(
            || {
                http.post(&url)
                    .headers(build_headers(token, true))
                    .json(&payload)
                    .timeout(Duration::from_secs(timeout_secs))
            },
            2,
            cancel,
        )
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>())
        {
            Ok(data) => {
                if let Some(results) = data.get("results").and_then(Value::as_array) {
                    for vn in results {
                        let info = extract_vn_info(vn, None);
                        if let Some(id) = info.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            out.insert(id.to_string(), info);
                        }
                    }
                }
            }
            Err(e) => {
                debug_log(&format!("VNDB batch error: {e}"));
            }
        }
    }
    out
}

/// Fetch one VN's metadata (and optionally votegraph ranks) from VNDB.
pub fn fetch_vndb(
    vndb_id: &str,
    token: Option<&str>,
    include_ranks: bool,
    client: Option<&Client>,
    skip_ranks_if_blocked: bool,
) -> Option<Value> {
    let vid = parse_vndb_id(vndb_id)?;
    let http = client.unwrap_or_else(|| shared_http_client());
    let payload = json!({
        "filters": ["id", "=", vid],
        "fields": VN_FIELDS,
    });
    let url = format!("{API_BASE}/vn");
    let resp = send_with_backoff(
        || {
            http.post(&url)
                .headers(build_headers(token, true))
                .json(&payload)
                .timeout(Duration::from_secs(12))
        },
        1,
        None,
    )
    .and_then(|r| r.error_for_status())
    .and_then(|r| r.json::<Value>());
    let data = match resp {
        Ok(d) => d,
        Err(e) => {
            debug_log(&format!("VNDB error: {e}"));
            return None;
        }
    };
    let first = data.get("results").and_then(Value::as_array)?.first()?;
    let mut info = extract_vn_info(first, Some(&vid));
    if include_ranks {
        let ranks = fetch_vndb_ranks(&vid, 5, Some(http), skip_ranks_if_blocked);
        if let Some(map) = info.as_object_mut() {
            map.insert(
                "vndb_rank".to_string(),
                json!(ranks.get("vndb_rank").and_then(Value::as_str).unwrap_or("N/A")),
            );
            map.insert(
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
                map.insert("vndb_votes".to_string(), json!(votes));
            }
        }
    }
    Some(info)
}

/// Search VNDB by title (or direct ID/URL shortcut) and return normalized VN dicts.
pub fn search_vndb(query: &str, token: Option<&str>, limit: usize, timeout_secs: u64) -> Vec<Value> {
    let text = query.trim();
    if text.is_empty() {
        return Vec::new();
    }
    if let Some(direct) = parse_vndb_id(text) {
        let low = text.to_lowercase();
        if low == direct
            || low == format!("https://vndb.org/{direct}")
            || low == format!("http://vndb.org/{direct}")
        {
            return match fetch_vndb(&direct, token, false, None, true) {
                Some(one) => vec![one],
                None => Vec::new(),
            };
        }
    }
    let client = build_client(timeout_secs);
    let payload = json!({
        "filters": ["search", "=", text],
        "fields": VN_FIELDS,
        "sort": "searchrank",
        "results": limit.clamp(1, 25),
    });
    match client
        .post(format!("{API_BASE}/vn"))
        .headers(build_headers(token, true))
        .json(&payload)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>())
    {
        Ok(data) => data
            .get("results")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(|vn| extract_vn_info(vn, None)).collect())
            .unwrap_or_default(),
        Err(e) => {
            debug_log(&format!("VNDB search error: {e}"));
            Vec::new()
        }
    }
}

// ====================== USER LIST APIs ======================

pub fn is_assignable_label(lb: &Value) -> bool {
    let lid = lb.get("id").and_then(Value::as_i64);
    let Some(id) = lid else {
        return false;
    };
    if id <= 0 {
        return false;
    }
    let name = lb
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    !READONLY_LABELS.contains(&name.as_str())
}

/// Validate a VNDB API token via `GET /kana/authinfo`.
pub fn verify_token(token: &str, timeout_secs: u64, use_cache: bool) -> Value {
    let clean = token.trim();
    if clean.is_empty() {
        return json!({"ok": false, "error": "Token is empty."});
    }
    if use_cache {
        if let Some(cached) = AUTH_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(clean)
            .cloned()
        {
            return cached;
        }
    }
    let client = build_client(timeout_secs);
    let resp = match client
        .get(format!("{API_BASE}/authinfo"))
        .headers(build_headers(Some(clean), false))
        .timeout(Duration::from_secs(timeout_secs))
        .send()
    {
        Ok(r) => r,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    if resp.status().as_u16() == 401 {
        AUTH_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(clean);
        return json!({"ok": false, "error": "Invalid or revoked VNDB token (401)."});
    }
    let resp = match resp.error_for_status() {
        Ok(r) => r,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let data = match resp.json::<Value>() {
        Ok(d) => d,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let res = json!({
        "ok": true,
        "id": data.get("id").and_then(Value::as_str).unwrap_or(""),
        "username": data.get("username").and_then(Value::as_str).unwrap_or(""),
        "permissions": data.get("permissions").and_then(Value::as_array).cloned().unwrap_or_default(),
    });
    AUTH_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(clean.to_string(), res.clone());
    res
}

/// Fetch assignable VNDB list labels for the user (excludes Voted / No label / Blacklisted).
pub fn fetch_ulist_labels(
    user_id: &str,
    token: &str,
    timeout_secs: u64,
    use_cache: bool,
) -> Result<Vec<Value>, String> {
    let clean = token.trim();
    let cache_key = (clean.to_string(), user_id.to_string());
    if use_cache {
        if let Some(cached) = LABELS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
            .cloned()
        {
            return Ok(cached);
        }
    }
    let client = build_client(timeout_secs);
    let mut req = client
        .get(format!("{API_BASE}/ulist_labels"))
        .headers(build_headers(Some(clean), false))
        .timeout(Duration::from_secs(timeout_secs));
    if !user_id.is_empty() {
        req = req.query(&[("user", user_id)]);
    }
    let data = req
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>())
        .map_err(|e| e.to_string())?;
    let filtered: Vec<Value> = data
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|lb| is_assignable_label(lb))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !clean.is_empty() {
        LABELS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(cache_key, filtered.clone());
    }
    Ok(filtered)
}

pub fn fmt_user_vote(vote: Option<&Value>) -> String {
    let tenths = vote.and_then(|v| {
        v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
    });
    match tenths {
        Some(n @ 10..=100) if n % 10 == 0 => (n / 10).to_string(),
        Some(n @ 10..=100) => format!("{}.{}", n / 10, n % 10),
        _ => String::new(),
    }
}

// Tauri deserializes both missing and null arguments as None. Only explicit clears
// may send null to VNDB, so unrelated edits leave the server's current vote alone.
fn patch_vote(patch: &mut Map<String, Value>, vote: Option<u8>, clear: bool) -> Result<(), String> {
    let value = match (vote, clear) {
        (None, false) => return Ok(()),
        (None, true) => Value::Null,
        (Some(n @ 10..=100), false) => json!(n),
        _ => return Err("Invalid VNDB vote (expected 10–100 tenths).".into()),
    };
    patch.insert("vote".into(), value);
    Ok(())
}

#[test]
fn vote_patch_preserves_tenths_and_distinguishes_clear_from_omission() {
    let mut patch = Map::new();
    patch_vote(&mut patch, None, false).unwrap();
    assert!(!patch.contains_key("vote"));
    for (vote, text) in [(Some(25), "2.5"), (Some(100), "10"), (Some(10), "1"), (None, "")] {
        patch_vote(&mut patch, vote, vote.is_none()).unwrap();
        assert_eq!(patch["vote"], json!(vote));
        assert_eq!(fmt_user_vote(patch.get("vote")), text);
    }
    for n in [0, 9, 101] {
        assert!(patch_vote(&mut patch, Some(n), false).is_err());
    }
    assert!(patch_vote(&mut patch, Some(25), true).is_err());
}

#[derive(Debug, Clone, Serialize)]
pub struct UserListResult {
    pub entries: Vec<Value>,
    pub auth: Value,
    pub error: String,
}

/// Fetch all visual novels on the authenticated user's VNDB list (paginated up to 50 pages).
pub fn fetch_user_list(
    token: &str,
    label_ids: Option<&[i64]>,
    timeout_secs: u64,
    cancel: Option<&AtomicBool>,
) -> UserListResult {
    let auth = verify_token(token, timeout_secs, false);
    if !auth.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let err = auth
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Invalid VNDB token.")
            .to_string();
        return UserListResult {
            entries: Vec::new(),
            auth,
            error: err,
        };
    }
    let has_listread = auth
        .get("permissions")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|p| p.as_str() == Some("listread")));
    if !has_listread {
        return UserListResult {
            entries: Vec::new(),
            auth,
            error: "This token does not have 'listread' permission.".to_string(),
        };
    }

    let wanted_labels: HashSet<i64> = label_ids
        .unwrap_or(&[])
        .iter()
        .copied()
        .filter(|&x| x >= 0)
        .collect();
    let user_id = auth.get("id").and_then(Value::as_str).unwrap_or("");
    let client = shared_http_client();
    let mut entries = Vec::new();
    let mut page: usize = 1;
    let ulist_url = format!("{API_BASE}/ulist");

    loop {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return UserListResult {
                entries,
                auth,
                error: "cancelled".to_string(),
            };
        }
        let mut payload = json!({
            "user": user_id,
            "fields": ULIST_VN_FIELDS,
            "results": 100,
            "page": page,
        });
        if wanted_labels.len() == 1 {
            if let Some(&only_id) = wanted_labels.iter().next() {
                payload["filters"] = json!(["label", "=", only_id]);
            }
        }
        let data = match send_with_backoff(
            || {
                client
                    .post(&ulist_url)
                    .headers(build_headers(Some(token), true))
                    .json(&payload)
                    .timeout(Duration::from_secs(timeout_secs))
            },
            2,
            cancel,
        )
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>())
        {
            Ok(d) => d,
            Err(e) => {
                return UserListResult {
                    entries: Vec::new(),
                    auth,
                    error: e.to_string(),
                };
            }
        };

        if let Some(rows) = data.get("results").and_then(Value::as_array) {
            for row in rows {
                let labels = row
                    .get("labels")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let l_ids: Vec<i64> = labels
                    .iter()
                    .filter(|lb| is_assignable_label(lb))
                    .filter_map(|lb| lb.get("id").and_then(Value::as_i64))
                    .collect();
                let l_names: Vec<String> = labels
                    .iter()
                    .filter(|lb| {
                        is_assignable_label(lb) && lb.get("id").and_then(Value::as_i64) != Some(7)
                    })
                    .filter_map(|lb| lb.get("label").and_then(Value::as_str).map(str::to_string))
                    .collect();
                if !wanted_labels.is_empty() && !l_ids.iter().any(|id| wanted_labels.contains(id)) {
                    continue;
                }
                let mut vn = row.get("vn").cloned().unwrap_or_else(|| json!({}));
                let row_id = row.get("id").and_then(Value::as_str);
                if let (Some(map), Some(rid)) = (vn.as_object_mut(), row_id) {
                    map.insert("id".to_string(), json!(rid));
                }
                let mut info = extract_vn_info(&vn, row_id);
                if let Some(map) = info.as_object_mut() {
                    map.insert("vndb_labels".to_string(), json!(l_names));
                    map.insert("vndb_label_ids".to_string(), json!(l_ids));
                    map.insert("vndb_vote".to_string(), json!(fmt_user_vote(row.get("vote"))));
                    map.insert(
                        "vndb_started".to_string(),
                        json!(row.get("started").and_then(Value::as_str).unwrap_or("")),
                    );
                    map.insert(
                        "vndb_finished".to_string(),
                        json!(row.get("finished").and_then(Value::as_str).unwrap_or("")),
                    );
                    map.insert(
                        "vndb_notes".to_string(),
                        json!(row.get("notes").and_then(Value::as_str).unwrap_or("")),
                    );
                }
                entries.push(info);
            }
        }
        if !data.get("more").and_then(Value::as_bool).unwrap_or(false) {
            break;
        }
        page += 1;
        if page > 50 {
            break;
        }
    }

    UserListResult {
        entries,
        auth,
        error: String::new(),
    }
}

/// Fetch all known releases for `vndb_id` from VNDB Kana API (up to 5 pages).
pub fn fetch_vn_releases(
    vndb_id: &str,
    timeout_secs: u64,
    client: Option<&Client>,
) -> Vec<Value> {
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return Vec::new();
    };
    let owned_client;
    let http = match client {
        Some(c) => c,
        None => {
            owned_client = build_client(timeout_secs);
            &owned_client
        }
    };
    let mut releases = Vec::new();
    let mut page: usize = 1;
    while page <= 5 {
        let payload = json!({
            "filters": ["vn", "=", ["id", "=", vid]],
            "fields": "id,title,alttitle,released,languages.lang,platforms,official,patch",
            "sort": "released",
            "results": 100,
            "page": page,
        });
        let data = match http
            .post(format!("{API_BASE}/release"))
            .headers(build_headers(None, true))
            .json(&payload)
            .timeout(Duration::from_secs(timeout_secs))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json::<Value>())
        {
            Ok(d) => d,
            Err(_) => break,
        };
        if let Some(arr) = data.get("results").and_then(Value::as_array) {
            releases.extend(arr.iter().cloned());
        }
        if !data.get("more").and_then(Value::as_bool).unwrap_or(false) {
            break;
        }
        page += 1;
    }
    releases
}

/// Complete-release enrichment extracted from VNDB `/kana/release` for accurate
/// Bangumi and ErogameScape edition/date/R18 matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VnReleaseEnrichment {
    pub preferred_release_date: String,
    pub release_aliases: Vec<String>,
    pub has_r18_release: bool,
}

impl Default for VnReleaseEnrichment {
    fn default() -> Self {
        Self {
            preferred_release_date: String::new(),
            release_aliases: Vec::new(),
            has_r18_release: true,
        }
    }
}

fn release_matches_vn_complete(rel: &Value, vn_id_lower: &str) -> (bool, bool) {
    let Some(vns) = rel.get("vns").and_then(Value::as_array) else {
        return (true, false);
    };
    if vns.is_empty() {
        return (true, false);
    }
    let matched = vns.iter().any(|entry| {
        let id_ok = entry
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case(vn_id_lower));
        let rtype_ok = entry
            .get("rtype")
            .and_then(Value::as_str)
            .is_none_or(|r| r.eq_ignore_ascii_case("complete"));
        id_ok && rtype_ok
    });
    let is_bundle = vns.len() > 1;
    (matched, is_bundle)
}

fn release_has_ja_lang(rel: &Value) -> bool {
    rel.get("languages")
        .and_then(Value::as_array)
        .is_some_and(|langs| {
            langs.iter().any(|l| {
                l.get("lang")
                    .and_then(Value::as_str)
                    .is_some_and(|code| code.eq_ignore_ascii_case("ja"))
            })
        })
}

fn release_platform_flags(rel: &Value) -> (bool, bool) {
    let Some(plats) = rel.get("platforms").and_then(Value::as_array) else {
        return (false, false);
    };
    let mut is_win = false;
    let mut is_pc = false;
    for p in plats {
        if let Some(code) = p.as_str() {
            let low = code.to_ascii_lowercase();
            if low == "win" {
                is_win = true;
                is_pc = true;
            } else if matches!(low.as_str(), "dos" | "lin" | "mac") {
                is_pc = true;
            }
        }
    }
    (is_win, is_pc)
}

fn release_date_sort_key(raw: &str) -> (u8, String) {
    let norm = crate::ratings::format_date_ymd(raw);
    if norm.len() == 10 {
        (0, norm)
    } else if norm.len() == 7 {
        (1, norm)
    } else if norm.len() == 4 {
        (2, norm)
    } else {
        (3, "9999-99-99".to_string())
    }
}

fn is_compilation_or_noise_release_title(raw: &str) -> bool {
    let low = crate::ratings::to_half_width(raw).to_lowercase();
    const NOISE: &[&str] = &[
        "ヌキコレ",
        "コレクション",
        "complete set",
        "プレミアムbox",
        "メモリアルbox",
        "ベスト版",
        "パック",
        "アペンドディスク",
        "アペンド",
        "追加ディスク",
        "体験版",
        "デモ版",
        "サウンドトラック",
        "ファンブック",
    ];
    NOISE.iter().any(|term| low.contains(term))
}

fn extract_ja_release_titles(rel: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let cleaned = crate::ratings::strip_edition_suffix(raw);
        let trimmed = cleaned.trim();
        if trimmed.chars().count() >= 2 && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    };
    if let Some(langs) = rel.get("languages").and_then(Value::as_array) {
        for l in langs {
            if l.get("lang")
                .and_then(Value::as_str)
                .is_some_and(|code| code.eq_ignore_ascii_case("ja"))
            {
                if let Some(t) = l.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    push(t);
                }
            }
        }
    }
    if release_has_ja_lang(rel) {
        if let Some(alt) = rel
            .get("alttitle")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            push(alt);
        }
    }
    out
}

/// Select the preferred complete Japanese PC/R18 release date, cleaned Japanese release aliases,
/// and `has_r18_release` flag for `vn_id` from VNDB `/kana/release` records.
pub fn select_release_enrichment(vn_id: &str, releases: &[Value]) -> VnReleaseEnrichment {
    let vid_lower = parse_vndb_id(vn_id).unwrap_or_else(|| vn_id.trim().to_lowercase());
    struct Candidate<'a> {
        rel: &'a Value,
        tier: u8,
        is_bundle: bool,
        non_win: bool,
        is_ja: bool,
        date_rank: u8,
        date_norm: String,
        rel_id: String,
        minage: Option<i64>,
    }

    let mut cands = Vec::new();
    for rel in releases {
        let (matched, is_bundle) = release_matches_vn_complete(rel, &vid_lower);
        if !matched {
            continue;
        }
        let is_ja = release_has_ja_lang(rel);
        let (is_win, is_pc) = release_platform_flags(rel);
        let minage = rel.get("minage").and_then(Value::as_i64);
        let is_r18 = minage.is_some_and(|age| age >= 18);
        let tier = if is_ja && is_pc && is_r18 {
            1
        } else if is_ja && is_r18 {
            2
        } else if is_ja && is_pc {
            3
        } else {
            4
        };
        let released_raw = rel.get("released").and_then(Value::as_str).unwrap_or("");
        let (date_rank, date_norm) = release_date_sort_key(released_raw);
        let rel_id = rel
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        cands.push(Candidate {
            rel,
            tier,
            is_bundle,
            non_win: !is_win,
            is_ja,
            date_rank,
            date_norm,
            rel_id,
            minage,
        });
    }

    if cands.is_empty() {
        return VnReleaseEnrichment::default();
    }

    let has_any_r18 = cands.iter().any(|c| c.minage.is_some_and(|a| a >= 18));
    let has_any_known_under18 = cands.iter().any(|c| c.minage.is_some_and(|a| a < 18));
    let has_r18_release = if has_any_r18 {
        true
    } else if has_any_known_under18 {
        false
    } else {
        true
    };

    cands.sort_by(|a, b| {
        (
            a.tier,
            a.is_bundle,
            a.non_win,
            a.date_rank,
            &a.date_norm,
            &a.rel_id,
        )
            .cmp(&(
                b.tier,
                b.is_bundle,
                b.non_win,
                b.date_rank,
                &b.date_norm,
                &b.rel_id,
            ))
    });

    let preferred = &cands[0];
    let preferred_release_date = if preferred.date_rank < 3 {
        preferred.date_norm.clone()
    } else {
        String::new()
    };

    let mut release_aliases = Vec::new();
    let mut add_alias = |alias: String| {
        if alias.chars().count() >= 2 && !release_aliases.contains(&alias) && release_aliases.len() < 4 {
            release_aliases.push(alias);
        }
    };

    // Prioritize Japanese titles from the preferred standalone release first, then other
    // non-bundle Japanese releases in the same/best tier without compilation box noise.
    if !preferred.is_bundle && preferred.is_ja {
        for t in extract_ja_release_titles(preferred.rel) {
            if !is_compilation_or_noise_release_title(&t) {
                add_alias(t);
            }
        }
    }
    for cand in cands.iter().skip(1) {
        if cand.is_bundle || !cand.is_ja {
            continue;
        }
        if cand.tier > preferred.tier.saturating_add(2) {
            continue;
        }
        for t in extract_ja_release_titles(cand.rel) {
            if !is_compilation_or_noise_release_title(&t) {
                add_alias(t);
            }
        }
    }

    VnReleaseEnrichment {
        preferred_release_date,
        release_aliases,
        has_r18_release,
    }
}

/// Build a `POST /kana/release` payload filtering `complete` releases for 1..=12 VNDB IDs.
pub fn build_vndb_release_batch_payload(chunk: &[String], page: usize) -> Value {
    let capped = &chunk[..chunk.len().min(VNDB_RELEASE_BATCH_CHUNK)];
    let vn_filter = if capped.len() == 1 {
        json!(["id", "=", capped[0]])
    } else {
        let mut arr = Vec::with_capacity(capped.len() + 1);
        arr.push(json!("or"));
        for v in capped {
            arr.push(json!(["id", "=", v]));
        }
        Value::Array(arr)
    };
    json!({
        "filters": ["and", ["rtype", "=", "complete"], ["vn", "=", vn_filter]],
        "fields": VNDB_RELEASE_FIELDS,
        "sort": "released",
        "results": 100,
        "page": page.max(1),
    })
}

/// Batched `/kana/release` enrichment for multiple VNDB IDs. Degrades gracefully on failure.
pub fn fetch_complete_release_enrichment_batch(
    vndb_ids: &[String],
    token: Option<&str>,
    timeout_secs: u64,
    client: Option<&Client>,
    cancel: Option<&AtomicBool>,
) -> HashMap<String, VnReleaseEnrichment> {
    let mut clean_ids = Vec::new();
    let mut seen = HashSet::new();
    for raw in vndb_ids {
        if let Some(vid) = parse_vndb_id(raw) {
            if seen.insert(vid.clone()) {
                clean_ids.push(vid);
            }
        }
    }
    let mut out = HashMap::new();
    if clean_ids.is_empty() {
        return out;
    }

    let http = client.unwrap_or_else(|| shared_http_client());
    let url = format!("{API_BASE}/release");

    for chunk in clean_ids.chunks(VNDB_RELEASE_BATCH_CHUNK) {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            break;
        }
        let chunk_set: HashSet<&str> = chunk.iter().map(String::as_str).collect();
        let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
        let mut page: usize = 1;
        while page <= 5 {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                break;
            }
            let payload = build_vndb_release_batch_payload(chunk, page);
            let data = match send_with_backoff(
                || {
                    http.post(&url)
                        .headers(build_headers(token, true))
                        .json(&payload)
                        .timeout(Duration::from_secs(timeout_secs))
                },
                2,
                cancel,
            )
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json::<Value>())
            {
                Ok(d) => d,
                Err(e) => {
                    debug_log(&format!("VNDB release enrichment batch error: {e}"));
                    break;
                }
            };
            if let Some(arr) = data.get("results").and_then(Value::as_array) {
                for rel in arr {
                    if let Some(vns) = rel.get("vns").and_then(Value::as_array) {
                        for entry in vns {
                            let Some(vid) = entry.get("id").and_then(Value::as_str) else {
                                continue;
                            };
                            let low = vid.to_ascii_lowercase();
                            if chunk_set.contains(low.as_str()) {
                                grouped.entry(low).or_default().push(rel.clone());
                            }
                        }
                    } else if chunk.len() == 1 {
                        grouped
                            .entry(chunk[0].clone())
                            .or_default()
                            .push(rel.clone());
                    }
                }
            }
            if !data.get("more").and_then(Value::as_bool).unwrap_or(false) {
                break;
            }
            page += 1;
        }

        for vid in chunk {
            if let Some(rels) = grouped.get(vid) {
                out.insert(vid.clone(), select_release_enrichment(vid, rels));
            }
        }
    }

    out
}

/// Fetch complete-release enrichment for a single VNDB ID. Degrades gracefully on failure.
pub fn fetch_complete_release_enrichment(
    vndb_id: &str,
    token: Option<&str>,
    timeout_secs: u64,
    client: Option<&Client>,
    cancel: Option<&AtomicBool>,
) -> VnReleaseEnrichment {
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return VnReleaseEnrichment::default();
    };
    fetch_complete_release_enrichment_batch(
        std::slice::from_ref(&vid),
        token,
        timeout_secs,
        client,
        cancel,
    )
    .remove(&vid)
    .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize)]
pub struct UserEntryResult {
    pub entry: Option<Value>,
    pub labels: Vec<Value>,
    pub releases: Vec<Value>,
    pub error: String,
}

/// Fetch one VN's list entry, user labels, and VNDB releases concurrently.
pub fn fetch_user_entry(vndb_id: &str, token: &str, timeout_secs: u64) -> UserEntryResult {
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return UserEntryResult {
            entry: None,
            labels: Vec::new(),
            releases: Vec::new(),
            error: "Invalid VNDB ID.".to_string(),
        };
    };
    let clean = token.trim().to_string();
    if clean.is_empty() {
        return UserEntryResult {
            entry: None,
            labels: Vec::new(),
            releases: Vec::new(),
            error: "No VNDB API token configured.".to_string(),
        };
    }
    let auth = verify_token(&clean, timeout_secs, true);
    if !auth.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let err = auth
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Invalid VNDB token.")
            .to_string();
        return UserEntryResult {
            entry: None,
            labels: Vec::new(),
            releases: Vec::new(),
            error: err,
        };
    }
    let has_listread = auth
        .get("permissions")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|p| p.as_str() == Some("listread")));
    if !has_listread {
        return UserEntryResult {
            entry: None,
            labels: Vec::new(),
            releases: Vec::new(),
            error: "Token missing 'listread' permission.".to_string(),
        };
    }

    let user_id = auth
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let (labels_res, entry_res, releases) = std::thread::scope(|s| {
        let uid = user_id.as_str();
        let tok = clean.as_str();
        let v = vid.as_str();

        let h_labels = s.spawn(move || fetch_ulist_labels(uid, tok, timeout_secs, true));
        let h_entry = s.spawn(move || -> Result<Option<Value>, String> {
            let client = build_client(timeout_secs);
            let payload = json!({
                "user": uid,
                "filters": ["id", "=", v],
                "fields": "id,vote,started,finished,notes,labels.id,labels.label,\
releases.id,releases.title,releases.released,releases.list_status,\
releases.languages.lang,releases.platforms",
                "results": 1,
            });
            let data = client
                .post(format!("{API_BASE}/ulist"))
                .headers(build_headers(Some(tok), true))
                .json(&payload)
                .timeout(Duration::from_secs(timeout_secs))
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json::<Value>())
                .map_err(|e| e.to_string())?;
            Ok(data
                .get("results")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first().cloned()))
        });
        let h_releases = s.spawn(move || fetch_vn_releases(v, timeout_secs, None));

        let l = h_labels
            .join()
            .unwrap_or_else(|_| Err("labels worker panicked".to_string()));
        let e = h_entry
            .join()
            .unwrap_or_else(|_| Err("entry worker panicked".to_string()));
        let r = h_releases.join().unwrap_or_default();
        (l, e, r)
    });

    match (labels_res, entry_res) {
        (Ok(labels), Ok(entry)) => UserEntryResult {
            entry,
            labels,
            releases,
            error: String::new(),
        },
        (Err(err), _) | (_, Err(err)) => UserEntryResult {
            entry: None,
            labels: Vec::new(),
            releases: Vec::new(),
            error: err,
        },
    }
}

/// Create or update a VN entry on the user's VNDB list (`PATCH /ulist/<vid>`).
#[allow(clippy::too_many_arguments)]
pub fn update_user_entry(
    vndb_id: &str,
    token: &str,
    label_ids: Option<&[i64]>,
    vote: Option<u8>,
    clear_vote: bool,
    started: Option<&str>,
    finished: Option<&str>,
    notes: Option<&str>,
    timeout_secs: u64,
) -> (bool, String) {
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return (false, "Missing VNDB ID or token.".to_string());
    };
    let clean = token.trim();
    if clean.is_empty() {
        return (false, "Missing VNDB ID or token.".to_string());
    }
    let mut patch = Map::new();
    if let Some(lids) = label_ids {
        patch.insert("labels".to_string(), json!(lids));
    }

    if let Err(error) = patch_vote(&mut patch, vote, clear_vote) {
        return (false, error);
    }

    let started_val = started
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    patch.insert("started".to_string(), started_val);

    let finished_val = finished
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    patch.insert("finished".to_string(), finished_val);

    let notes_val = match notes {
        Some(n) if !n.trim().is_empty() => {
            let truncated: String = n.chars().take(2000).collect();
            json!(truncated)
        }
        _ => Value::Null,
    };
    patch.insert("notes".to_string(), notes_val);

    let client = build_client(timeout_secs);
    match client
        .patch(format!("{API_BASE}/ulist/{vid}"))
        .headers(build_headers(Some(clean), true))
        .json(&Value::Object(patch))
        .timeout(Duration::from_secs(timeout_secs))
        .send()
    {
        Ok(resp) => {
            if !resp.status().is_success() {
                let code = resp.status().as_u16();
                let text = resp.text().unwrap_or_default();
                let snippet: String = text.chars().take(200).collect();
                (false, format!("HTTP {code}: {snippet}"))
            } else {
                (true, String::new())
            }
        }
        Err(e) => (false, e.to_string()),
    }
}

/// Remove a VN (and its releases) from the user's VNDB list.
pub fn delete_user_entry(vndb_id: &str, token: &str, timeout_secs: u64) -> (bool, String) {
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return (false, "Missing VNDB ID or token.".to_string());
    };
    let clean = token.trim();
    if clean.is_empty() {
        return (false, "Missing VNDB ID or token.".to_string());
    }
    let client = build_client(timeout_secs);
    match client
        .delete(format!("{API_BASE}/ulist/{vid}"))
        .headers(build_headers(Some(clean), false))
        .timeout(Duration::from_secs(timeout_secs))
        .send()
    {
        Ok(resp) => {
            if !resp.status().is_success() {
                let code = resp.status().as_u16();
                let text = resp.text().unwrap_or_default();
                let snippet: String = text.chars().take(200).collect();
                (false, format!("HTTP {code}: {snippet}"))
            } else {
                (true, String::new())
            }
        }
        Err(e) => (false, e.to_string()),
    }
}

/// Add or update a release's list status (`PATCH /rlist/<id>`). Negative/None deletes.
pub fn update_release_status(
    release_id: &str,
    token: &str,
    status: Option<i64>,
    timeout_secs: u64,
) -> (bool, String) {
    let rid = release_id.trim().to_lowercase();
    if !RELEASE_ID_RE.is_match(&rid) {
        return (false, "Invalid release ID.".to_string());
    }
    let clean = token.trim();
    if clean.is_empty() {
        return (false, "Missing VNDB token.".to_string());
    }
    let client = build_client(timeout_secs);
    let resp = match status {
        None => client
            .delete(format!("{API_BASE}/rlist/{rid}"))
            .headers(build_headers(Some(clean), false))
            .timeout(Duration::from_secs(timeout_secs))
            .send(),
        Some(st) if st < 0 => client
            .delete(format!("{API_BASE}/rlist/{rid}"))
            .headers(build_headers(Some(clean), false))
            .timeout(Duration::from_secs(timeout_secs))
            .send(),
        Some(st) => client
            .patch(format!("{API_BASE}/rlist/{rid}"))
            .headers(build_headers(Some(clean), true))
            .json(&json!({"status": st}))
            .timeout(Duration::from_secs(timeout_secs))
            .send(),
    };
    match resp {
        Ok(r) => {
            if !r.status().is_success() {
                let code = r.status().as_u16();
                let text = r.text().unwrap_or_default();
                let snippet: String = text.chars().take(200).collect();
                (false, format!("HTTP {code}: {snippet}"))
            } else {
                (true, String::new())
            }
        }
        Err(e) => (false, e.to_string()),
    }
}

/// Ensure `vndb_id` is marked as 'Playing' (id=1) on the user's VNDB list.
/// Leaves games already marked 'Playing' (1) or 'Finished' (2) untouched.
pub fn mark_playing(vndb_id: &str, token: &str, timeout_secs: u64) -> bool {
    let Some(vid) = parse_vndb_id(vndb_id) else {
        return false;
    };
    let clean = token.trim();
    if clean.is_empty() {
        return false;
    }
    let auth = verify_token(clean, timeout_secs, false);
    if !auth.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return false;
    }
    let has_listwrite = auth
        .get("permissions")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|p| p.as_str() == Some("listwrite")));
    if !has_listwrite {
        return false;
    }
    let user_id = auth.get("id").and_then(Value::as_str).unwrap_or("");
    let client = build_client(timeout_secs);
    let check = match client
        .post(format!("{API_BASE}/ulist"))
        .headers(build_headers(Some(clean), true))
        .json(&json!({
            "user": user_id,
            "filters": ["id", "=", vid],
            "fields": "id,started,labels.id",
            "results": 1,
        }))
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Value>())
    {
        Ok(d) => d,
        Err(_) => return false,
    };
    let existing = check
        .get("results")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());
    if let Some(ex) = existing {
        if let Some(labels) = ex.get("labels").and_then(Value::as_array) {
            for lb in labels {
                if matches!(lb.get("id").and_then(Value::as_i64), Some(1) | Some(2)) {
                    return false;
                }
            }
        }
    }
    let mut patch = json!({
        "labels_set": [1],
        "labels_unset": [3, 4, 5],
    });
    let has_started = existing
        .and_then(|ex| ex.get("started"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_started {
        patch["started"] = json!(Local::now().format("%Y-%m-%d").to_string());
    }
    client
        .patch(format!("{API_BASE}/ulist/{vid}"))
        .headers(build_headers(Some(clean), true))
        .json(&patch)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .and_then(|r| r.error_for_status())
        .is_ok()
}

// ====================== COVER DISK CACHE & 4-WORKER DOWNLOADER ======================

pub fn cover_cache_dir() -> PathBuf {
    APP_DIR.join("covers").join("cache")
}

pub fn custom_cover_dir() -> PathBuf {
    APP_DIR.join("covers").join("custom")
}

/// Validate and save a cropped custom cover image into `dir`, returning the saved file path.
/// Uses content MD5 in the filename so every new crop gets a fresh path and busts WebView caches.
pub fn save_custom_cover_in(dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    if bytes.is_empty() {
        return Err("Empty cover image data".to_string());
    }
    if bytes.len() > 25 * 1024 * 1024 {
        return Err("Cover image is too large".to_string());
    }
    // Validate image bytes can be decoded cleanly
    let _ = image::load_from_memory(bytes)
        .map_err(|e| format!("Invalid image data: {e}"))?;
    fs::create_dir_all(dir).map_err(|e| format!("Failed to create cover folder: {e}"))?;
    let digest = format!("{:x}", md5::compute(bytes));
    let ext = if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "png"
    };
    let dest = dir.join(format!("cover_{digest}.{ext}"));
    crate::store::replace_bytes(&dest, bytes).map_err(|e| format!("Failed to write cover image: {e}"))?;
    Ok(dest)
}

pub fn save_custom_cover(bytes: &[u8]) -> Result<PathBuf, String> {
    save_custom_cover_in(&custom_cover_dir(), bytes)
}

pub const COVER_UPLOAD_ENDPOINT_DEFAULT: &str = "https://files.hyther.net/api/upload";
pub const COVER_UPLOAD_MAX_BYTES: usize = 10 * 1024 * 1024;

/// Resolve the upload token without hardcoding secrets in tracked sources.
/// Only runtime inputs are allowed. Embedding a build token would distribute it in every EXE.
pub fn resolve_cover_upload_token(config_override: Option<&str>) -> Option<String> {
    if let Some(tok) = config_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(tok.to_string());
    }
    if let Ok(tok) = std::env::var("HYGGER_COVER_UPLOAD_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Resolve the upload API endpoint (config override -> runtime env -> build-time env -> default).
pub fn resolve_cover_upload_endpoint(config_override: Option<&str>) -> String {
    if let Some(url) = config_override.map(str::trim).filter(|s| !s.is_empty()) {
        return url.to_string();
    }
    if let Ok(url) = std::env::var("HYGGER_COVER_UPLOAD_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(url) = option_env!("HYGGER_COVER_UPLOAD_URL") {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    COVER_UPLOAD_ENDPOINT_DEFAULT.to_string()
}

/// Ensure `files.hyther.net/i/...` links explicitly request raw immutable image bytes so
/// Discord's media proxy never receives the HTML viewer wrapper.
pub fn ensure_raw_image_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.contains("files.hyther.net/i/") && !trimmed.contains("raw=1") {
        if trimmed.contains('?') {
            format!("{trimmed}&raw=1")
        } else {
            format!("{trimmed}?raw=1")
        }
    } else {
        trimmed.to_string()
    }
}

const KAPPALOL_UPLOAD: &str = "https://kappalol.com/api/upload";
const NUULS_UPLOAD: &str = "https://i.nuuls.com/upload";
const POMF_UPLOAD: &str = "https://pomf2.lain.la/upload.php";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CoverHost {
    Private,
    Kappalol,
    Nuuls,
    Pomf2,
}

fn cover_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!("HyggerPresence/", env!("CARGO_PKG_VERSION"), " (+https://github.com/hyther1111/HyggerPresence)"))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        // Never forward private credentials or image bytes to a redirect target.
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .build()
        .map_err(|e| e.to_string())
}

fn parse_cover_response(host: CoverHost, body: &str) -> Result<String, String> {
    let json: Value;
    let raw = match host {
        CoverHost::Nuuls => body.trim(),
        CoverHost::Kappalol | CoverHost::Pomf2 | CoverHost::Private => {
            json = serde_json::from_str(body).map_err(|_| "Invalid upload JSON")?;
            let url = match host {
                CoverHost::Kappalol => &json["link"],
                CoverHost::Pomf2 => {
                    if json["success"] != true {
                        return Err("Pomf2 rejected the upload".into());
                    }
                    &json["files"][0]["url"]
                }
                CoverHost::Private => &json["url"],
                CoverHost::Nuuls => unreachable!(),
            };
            url.as_str().ok_or("Missing image URL")?.trim()
        }
    };
    let url = reqwest::Url::parse(raw).map_err(|_| "Invalid upload URL")?;
    if !raw.starts_with("https://")
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path().ends_with('/')
        || raw.contains(['\\', '\r', '\n', '\t', ' '])
    {
        return Err("Expected a direct HTTPS image URL".into());
    }
    let (domain, require_png_ext) = match host {
        CoverHost::Private => return Ok(ensure_raw_image_url(url.as_str())),
        CoverHost::Kappalol => ("kappalol.com", false),
        CoverHost::Nuuls => ("i.nuuls.com", true),
        CoverHost::Pomf2 => ("pomf2.lain.la", true),
    };
    if url.host_str() != Some(domain)
        || url.port().is_some()
        || url.query().is_some()
        || url.path().len() <= 1
    {
        return Err(format!("Expected a direct HTTPS URL on {domain}"));
    }
    if require_png_ext
        && (!url.path().to_ascii_lowercase().ends_with(".png") || url.path().ends_with("/.png"))
    {
        return Err(format!("Expected a direct PNG URL on {domain}"));
    }
    Ok(url.into())
}

fn image_response_ok(status: u16, mime: &str, prefix: &[u8]) -> bool {
    matches!(status, 200 | 206)
        && !prefix.is_empty()
        && (mime.to_ascii_lowercase().starts_with("image/")
            || prefix.starts_with(b"\x89PNG\r\n\x1a\n")
            || prefix.starts_with(b"\xff\xd8\xff"))
}

// Verify reachability and image content with a ranged GET (avoiding HEAD quirks).
// Limit the read locally too, since a host may ignore the Range header and return 200.
fn verify_cover(client: &Client, url: &str) -> Result<u16, String> {
    use std::io::Read;
    let mut response = client
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-63")
        .timeout(Duration::from_secs(10))
        .send()
        .map_err(|e| e.without_url().to_string())?;
    let status = response.status().as_u16();
    let mut prefix = Vec::with_capacity(64);
    response.by_ref().take(64).read_to_end(&mut prefix)
        .map_err(|e| e.to_string())?;
    let mime = response.headers().get(CONTENT_TYPE)
        .and_then(|h| h.to_str().ok()).unwrap_or("");
    if !image_response_ok(status, mime, &prefix) {
        return Err(format!("Image verification failed (GET {status})"));
    }
    Ok(status)
}

fn post_public_cover(client: &Client, host: CoverHost, bytes: &[u8]) -> Result<String, String> {
    use reqwest::blocking::multipart::{Form, Part};
    let send = || -> Result<String, reqwest::Error> {
        let file = Part::bytes(bytes.to_vec()).file_name("cover.png").mime_str("image/png")?;
        let (endpoint, form) = match host {
            CoverHost::Kappalol => (KAPPALOL_UPLOAD, Form::new().part("file", file)),
            CoverHost::Nuuls => (NUULS_UPLOAD, Form::new().part("attachment", file)),
            CoverHost::Pomf2 => (POMF_UPLOAD, Form::new().part("files[]", file)),
            CoverHost::Private => unreachable!("private uploads use the raw body API"),
        };
        let response = client.post(endpoint).multipart(form).send()?;
        #[cfg(test)]
        if let Err(error) = response.error_for_status_ref() {
            eprintln!("{host:?} {error}: {:.300}", response.text()?);
            return Err(error);
        }
        response.error_for_status()?.text()
    };
    let body = match send() {
        Err(e) if transient_upload_error(&e) => {
            std::thread::sleep(Duration::from_millis(400));
            send()
        }
        result => result,
    }
    .map_err(|e| e.without_url().to_string())?;
    parse_cover_response(host, &body)
}

fn transient_upload_error(e: &reqwest::Error) -> bool {
    if let Some(status) = e.status() {
        return status.is_server_error();
    }
    e.is_timeout() || e.is_connect() || e.is_request() || e.is_body() || e.is_decode()
}

fn upload_in_order(
    private: bool,
    mut upload_and_verify: impl FnMut(CoverHost) -> Result<String, String>,
) -> Result<String, String> {
    if private {
        // Explicit configuration is an opt-out from publishing to public hosts.
        return upload_and_verify(CoverHost::Private)
            .map_err(|e| format!("Private cover upload failed: {e}"));
    }
    let mut errors = Vec::new();
    for (label, host) in [
        ("kappalol.com", CoverHost::Kappalol),
        ("i.nuuls.com", CoverHost::Nuuls),
        ("pomf2.lain.la", CoverHost::Pomf2),
    ] {
        match upload_and_verify(host) {
            Ok(url) => return Ok(url),
            Err(e) => errors.push(format!("{label}: {e}")),
        }
    }
    Err(errors.join(". "))
}

/// Only a verified URL may be stored in custom_cover_url. Call from a blocking worker.
pub fn upload_custom_cover(
    bytes: &[u8],
    filename: &str,
    token_override: Option<&str>,
    endpoint_override: Option<&str>,
) -> Result<String, String> {
    if bytes.is_empty() || bytes.len() > COVER_UPLOAD_MAX_BYTES {
        return Err("Expected a nonempty cover up to 10 MB".into());
    }
    let image = image::load_from_memory(bytes)
        .map_err(|e| format!("Invalid cover image data: {e}"))?;
    let token = resolve_cover_upload_token(token_override);
    // The cropper already supplies PNG. Normalize older file-command inputs once.
    let mut png = std::io::Cursor::new(Vec::new());
    let bytes = if token.is_none() && !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        image.write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        if png.get_ref().len() > COVER_UPLOAD_MAX_BYTES {
            return Err("Cover PNG exceeds the 10 MB upload limit".into());
        }
        png.get_ref().as_slice()
    } else {
        bytes
    };
    drop(image);
    let client = cover_client()?;
    upload_in_order(token.is_some(), |host| {
        let url = if let Some(token) = &token {
            let name = if filename.trim().is_empty() { "cover.png" } else { filename.trim() };
            let mime = image::guess_format(bytes).map_err(|e| e.to_string())?.to_mime_type();
            let body = client
                .post(resolve_cover_upload_endpoint(endpoint_override))
                .query(&[("ttl", "permanent"), ("name", name)])
                .header("X-Upload-Token", token)
                .header(CONTENT_TYPE, mime)
                .header(ACCEPT, "application/json")
                .body(bytes.to_vec())
                .send()
                .and_then(|r| r.error_for_status()?.text())
                .map_err(|e| e.without_url().to_string())?;
            parse_cover_response(host, &body)?
        } else {
            post_public_cover(&client, host, bytes)?
        };
        verify_cover(&client, &url)?;
        Ok(url)
    })
}

#[cfg(test)]
mod cover_upload_tests {
    use super::*;
    use CoverHost::*;

    #[test]
    fn kappalol_requires_valid_https_link() {
        let with_ext = "https://kappalol.com/abc123.png";
        let without_ext = "https://kappalol.com/abc123";
        let payload = |link: &str| {
            json!({"id": "abc123", "ext": ".png", "link": link}).to_string()
        };
        assert_eq!(parse_cover_response(Kappalol, &payload(with_ext)).unwrap(), with_ext);
        assert_eq!(parse_cover_response(Kappalol, &payload(without_ext)).unwrap(), without_ext);
        for invalid in [
            "bad json",
            r#"{"id":"abc123","ext":".png"}"#,
            &payload(""),
            &payload("http://kappalol.com/abc123.png"),
            &payload("https://kappalol.com/"),
            &payload("https://kappalol.com.invalid/abc123.png"),
            &payload("https://kappalol.com@invalid.test/abc123.png"),
            &payload("https://kappalol.com/abc123.png?x=1"),
            &payload("https://kappalol.com/abc123.png#frag"),
            &payload("https://kappalol.com/abc123.png\nextra"),
        ] {
            assert!(parse_cover_response(Kappalol, invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn nuuls_accepts_only_direct_png_links() {
        let url = "https://i.nuuls.com/abc123.png";
        assert_eq!(parse_cover_response(Nuuls, &format!(" {url}\r\n")).unwrap(), url);
        for invalid in [
            "",
            "upload rejected",
            "http://i.nuuls.com/a.png",
            "https://i.nuuls.com/",
            "https://i.nuuls.com/a.html",
            "https://i.nuuls.com/.png",
            "https://i.nuuls.com.invalid/a.png",
            "https://i.nuuls.com@invalid.test/a.png",
            "https://nuuls.com/a.png",
            "https://i.nuuls.com/a.png\nextra",
        ] {
            assert!(parse_cover_response(Nuuls, invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn pomf_requires_success_and_a_direct_file() {
        let url = "https://pomf2.lain.la/f/abc123.png";
        let response = |success: bool, link: &str| {
            json!({"success": success, "files": [{"url": link}]}).to_string()
        };
        assert_eq!(parse_cover_response(Pomf2, &response(true, url)).unwrap(), url);
        for invalid in [
            "bad json", r#"{"success":true,"files":[]}"#, r#"{"files":[{}]}"#,
            &response(false, url), &response(true, "http://pomf2.lain.la/f/a.png"),
            &response(true, "https://tmpfiles.org/f/a.png"),
        ] {
            assert!(parse_cover_response(Pomf2, invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn private_is_exclusive_and_public_falls_back_in_order() {
        for (private, succeeds, order) in [
            (true, None, vec![Private]),
            (true, Some(Private), vec![Private]),
            (false, Some(Kappalol), vec![Kappalol]),
            (false, Some(Nuuls), vec![Kappalol, Nuuls]),
            (false, Some(Pomf2), vec![Kappalol, Nuuls, Pomf2]),
            (false, None, vec![Kappalol, Nuuls, Pomf2]),
        ] {
            let mut attempts = vec![];
            let result = upload_in_order(private, |host| {
                attempts.push(host);
                if Some(host) == succeeds {
                    Ok("verified".into())
                } else {
                    Err("verification failed".into())
                }
            });
            assert_eq!(attempts, order);
            assert_eq!(result.is_ok(), succeeds.is_some());
            if !private && succeeds.is_none() {
                let err = result.unwrap_err();
                assert!(err.contains("kappalol.com"), "{err}");
                assert!(err.contains("i.nuuls.com"), "{err}");
                assert!(err.contains("pomf2.lain.la"), "{err}");
            }
        }
    }

    #[test]
    fn ranged_or_full_get_must_return_image_data() {
        let png = b"\x89PNG\r\n\x1a\n";
        for code in [200, 206] {
            assert!(image_response_ok(code, "application/octet-stream", png));
            assert!(image_response_ok(code, "", b"\xff\xd8\xff"));
            assert!(image_response_ok(code, "image/webp", b"RIFF"));
            assert!(!image_response_ok(code, "text/html", b"<html>"));
            assert!(!image_response_ok(code, "image/png", b""));
        }
        for code in [204, 302, 403, 404, 503] {
            assert!(!image_response_ok(code, "image/png", png));
        }
    }

    #[test]
    #[ignore = "publishes a generated PNG to all three public hosts and tests fallback"]
    fn live_public_cover_uploads() {
        let client = cover_client().unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(16, 16, |x, y| image::Rgb([x as u8 * 16, y as u8 * 16, 160]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();

        let mut failures = Vec::new();
        let mut results: HashMap<CoverHost, String> = HashMap::new();
        for host in [Kappalol, Nuuls, Pomf2] {
            match post_public_cover(&client, host, png.get_ref()).and_then(|url| {
                let status = verify_cover(&client, &url)?;
                println!("{host:?} {url} GET {status} verified");
                Ok(url)
            }) {
                Ok(url) => {
                    results.insert(host, url);
                }
                Err(e) => {
                    failures.push(format!("{host:?}: {e}"));
                }
            }
        }

        // Verify automatic fallback chain with live upload+verify for primary and simulated failures.
        let mut chain_attempts = Vec::new();
        let chain_ok = upload_in_order(false, |host| {
            chain_attempts.push(host);
            let url = post_public_cover(&client, host, png.get_ref())?;
            let status = verify_cover(&client, &url)?;
            println!("Chain({host:?}) -> {url} GET {status} verified");
            Ok(url)
        });
        println!("Automatic public chain: {chain_ok:?} (attempts: {chain_attempts:?})");
        assert!(chain_ok.is_ok(), "Automatic public chain failed: {chain_ok:?}");

        // Simulate primary failure -> should fall back to Nuuls (or Pomf2 if Nuuls failed).
        let mut fallback_attempts = Vec::new();
        let fallback_ok = upload_in_order(false, |host| {
            fallback_attempts.push(host);
            if host == Kappalol {
                return Err("simulated primary rejection".into());
            }
            let url = results
                .get(&host)
                .cloned()
                .ok_or_else(|| format!("{host:?} had no live URL"))?;
            let status = verify_cover(&client, &url)?;
            println!("Fallback({host:?}) -> {url} GET {status} verified");
            Ok(url)
        });
        println!("Simulated primary-failure fallback: {fallback_ok:?} (attempts: {fallback_attempts:?})");
        assert!(fallback_ok.is_ok(), "Fallback chain failed: {fallback_ok:?}");
        assert_eq!(fallback_attempts.first().copied(), Some(Kappalol));
        assert!(fallback_attempts.len() >= 2);

        assert!(failures.is_empty(), "{failures:?}");
    }
}

pub fn cover_cache_file_in(dir: &Path, url: &str) -> PathBuf {
    let digest = format!("{:x}", md5::compute(url.as_bytes()));
    dir.join(format!("{digest}.img"))
}

pub fn cover_cache_file(url: &str) -> PathBuf {
    cover_cache_file_in(&cover_cache_dir(), url)
}

pub fn cover_bytes_from_disk_in(dir: &Path, url: &str) -> Option<Vec<u8>> {
    let path = cover_cache_file_in(dir, url);
    if path.exists() {
        fs::read(&path).ok()
    } else {
        None
    }
}

pub fn cover_bytes_from_disk(url: &str) -> Option<Vec<u8>> {
    cover_bytes_from_disk_in(&cover_cache_dir(), url)
}

/// Write cover bytes to `<dir>/<md5>.img` and prune oldest `.img` files beyond `max_files` by mtime.
pub fn cover_bytes_to_disk_in(dir: &Path, url: &str, data: &[u8], max_files: usize) -> Option<PathBuf> {
    let path = cover_cache_file_in(dir, url);
    if let Err(err) = fs::create_dir_all(dir).and_then(|()| crate::store::replace_bytes(&path, data)) {
        debug_log(&format!("cover cache write failed: {err}"));
        return None;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        let mut files: Vec<(PathBuf, SystemTime)> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("img"))
            .map(|p| {
                let mtime = fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (p, mtime)
            })
            .collect();
        if files.len() > max_files {
            files.sort_by_key(|(_, mtime)| *mtime);
            let remove_count = files.len() - max_files;
            for (old, _) in files.into_iter().take(remove_count) {
                let _ = fs::remove_file(old);
            }
        }
    }
    Some(path)
}

pub fn cover_bytes_to_disk(url: &str, data: &[u8]) -> Option<PathBuf> {
    cover_bytes_to_disk_in(&cover_cache_dir(), url, data, COVER_CACHE_FILES)
}

/// Fetch raw image bytes using the exact HyggerPresence User-Agent + `Accept: image/*,*/*;q=0.8`.
pub fn fetch_cover_bytes(url: &str, client: Option<&Client>) -> Result<Vec<u8>, String> {
    let owned_client;
    let http = match client {
        Some(c) => c,
        None => {
            owned_client = Client::builder()
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| Client::new());
            &owned_client
        }
    };
    let mut headers = HeaderMap::new();
    if let Ok(ua) = HeaderValue::from_str(USER_AGENT) {
        headers.insert(HDR_USER_AGENT, ua);
    }
    headers.insert(ACCEPT, HeaderValue::from_static("image/*,*/*;q=0.8"));
    let resp = http
        .get(url)
        .headers(headers)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    resp.bytes().map(|b| b.to_vec()).map_err(|e| e.to_string())
}

type CoverDoneCallback = Box<dyn FnOnce(String, Option<PathBuf>) + Send + 'static>;

struct CoverQueueState {
    queue: VecDeque<String>,
    pending: HashSet<String>,
    waiters: HashMap<String, Vec<CoverDoneCallback>>,
    workers: usize,
}

/// Concurrent cover downloader with 4 bounded workers and `%APPDATA%\HyggerPresence\covers\cache`
/// disk cache (matching `hp2/ui.py:COVER_WORKERS = 4`, `COVER_CACHE_FILES = 400`).
pub struct CoverDownloader {
    cache_dir: PathBuf,
    max_files: usize,
    state: Arc<(Mutex<CoverQueueState>, Condvar)>,
}

impl CoverDownloader {
    pub fn new(cache_dir: PathBuf, max_files: usize) -> Self {
        Self {
            cache_dir,
            max_files,
            state: Arc::new((
                Mutex::new(CoverQueueState {
                    queue: VecDeque::new(),
                    pending: HashSet::new(),
                    waiters: HashMap::new(),
                    workers: 0,
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn default_instance() -> &'static CoverDownloader {
        static INSTANCE: LazyLock<CoverDownloader> =
            LazyLock::new(|| CoverDownloader::new(cover_cache_dir(), COVER_CACHE_FILES));
        &INSTANCE
    }

    /// Return cached file path immediately if present on disk; otherwise download and cache it.
    pub fn get_or_fetch_path(&self, url: &str) -> Result<PathBuf, String> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err("Empty cover URL".to_string());
        }
        let cached = cover_cache_file_in(&self.cache_dir, trimmed);
        if cached.exists() {
            return Ok(cached);
        }
        let bytes = fetch_cover_bytes(trimmed, None)?;
        cover_bytes_to_disk_in(&self.cache_dir, trimmed, &bytes, self.max_files)
            .ok_or_else(|| "Failed to write cover cache".to_string())
    }

    /// Queue a cover URL for asynchronous download on the 4-worker pool.
    pub fn enqueue<F>(&self, url: String, on_done: Option<F>)
    where
        F: FnOnce(String, Option<PathBuf>) + Send + 'static,
    {
        let trimmed = url.trim().to_string();
        if trimmed.is_empty() {
            if let Some(cb) = on_done {
                cb(trimmed, None);
            }
            return;
        }
        let cached = cover_cache_file_in(&self.cache_dir, &trimmed);
        if cached.exists() {
            if let Some(cb) = on_done {
                cb(trimmed, Some(cached));
            }
            return;
        }

        let spawn_worker = {
            let (lock, cvar) = &*self.state;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cb) = on_done {
                st.waiters
                    .entry(trimmed.clone())
                    .or_default()
                    .push(Box::new(cb));
            }
            if st.pending.insert(trimmed.clone()) {
                st.queue.push_back(trimmed);
                cvar.notify_one();
            }
            if st.workers < COVER_WORKERS {
                st.workers += 1;
                true
            } else {
                false
            }
        };

        if spawn_worker {
            let state_arc = Arc::clone(&self.state);
            let dir = self.cache_dir.clone();
            let max_files = self.max_files;
            let _ = std::thread::Builder::new()
                .name("hp-cover-worker".to_string())
                .spawn(move || {
                    let client = Client::builder()
                        .connect_timeout(Duration::from_secs(4))
                        .timeout(Duration::from_secs(15))
                        .build()
                        .unwrap_or_else(|_| Client::new());
                    loop {
                        let next_url = {
                            let (lock, cvar) = &*state_arc;
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if st.queue.is_empty() {
                                let (nw, _) = cvar
                                    .wait_timeout(st, Duration::from_millis(400))
                                    .unwrap_or_else(|e| e.into_inner());
                                st = nw;
                            }
                            match st.queue.pop_front() {
                                Some(u) => Some(u),
                                None => {
                                    st.workers = st.workers.saturating_sub(1);
                                    None
                                }
                            }
                        };
                        let Some(url) = next_url else {
                            break;
                        };
                        let cached_path = cover_cache_file_in(&dir, &url);
                        let result_path = if cached_path.exists() {
                            Some(cached_path)
                        } else {
                            match fetch_cover_bytes(&url, Some(&client)) {
                                Ok(bytes) => cover_bytes_to_disk_in(&dir, &url, &bytes, max_files),
                                Err(err) => {
                                    debug_log(&format!("cover fetch failed: {err}"));
                                    None
                                }
                            }
                        };
                        let callbacks = {
                            let (lock, _) = &*state_arc;
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            st.pending.remove(&url);
                            st.waiters.remove(&url).unwrap_or_default()
                        };
                        for cb in callbacks {
                            cb(url.clone(), result_path.clone());
                        }
                    }
                });
        }
    }
}
