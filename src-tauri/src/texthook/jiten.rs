//! On-demand Jiten (`jiten.moe`) Visual Novel character-count lookup & local cache.
//!
//! Verified public API endpoints:
//! - Primary (exact VNDB link): `GET https://api.jiten.moe/api/media-deck/by-link-id/2/{vndb_id}`
//! - Detail: `GET https://api.jiten.moe/api/media-deck/{deck_id}/detail`
//! - Fallback (Japanese title): `GET https://api.jiten.moe/api/media-deck/get-media-decks?titleFilter={q}&mediaType=7`
//! - Web URL: `https://jiten.moe/decks/media/{deck_id}/detail`
//!
//! Strictly on-demand (zero unsolicited background requests). Responses are cached locally in
//! `%APPDATA%\HyggerPresence\jiten_cache.json` with a 14-day TTL and polite retry/backoff.

use crate::core::{debug_log, APP_DIR, APP_VERSION};
use crate::store::write_json_atomic;
use crate::vndb::parse_vndb_id;
use chrono::Utc;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

pub const JITEN_API_BASE: &str = "https://api.jiten.moe/api/media-deck";
pub const JITEN_VNDB_LINK_TYPE: u32 = 2;
pub const JITEN_VISUAL_NOVEL_MEDIA_TYPE: u32 = 7;
pub const JITEN_CACHE_TTL_SECONDS: i64 = 14 * 24 * 60 * 60; // 14 days
const MAX_CANDIDATE_DETAILS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JitenLookupResult {
    pub deck_id: u64,
    pub character_count: u64,
    pub url: String,
    pub title: String,
    pub fetched_at: i64,
    #[serde(default)]
    pub from_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JitenCacheEntry {
    pub deck_id: u64,
    pub character_count: u64,
    pub url: String,
    pub title: String,
    pub fetched_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JitenCacheFile {
    #[serde(default)]
    pub entries: HashMap<String, JitenCacheEntry>,
}

/// Parsed subset of a Jiten media deck object (from `/detail` `data.mainDeck` or `/get-media-decks` `data[]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitenDeckSummary {
    pub deck_id: u64,
    pub media_type: u32,
    pub original_title: String,
    pub romaji_title: String,
    pub english_title: String,
    pub aliases: Vec<String>,
    pub character_count: u64,
    pub parent_deck_id: Option<u64>,
    pub vndb_ids: Vec<String>,
}

pub fn jiten_cache_file() -> PathBuf {
    APP_DIR.join("jiten_cache.json")
}

pub fn jiten_deck_url(deck_id: u64) -> String {
    format!("https://jiten.moe/decks/media/{deck_id}/detail")
}

pub fn normalize_title_for_match(s: &str) -> String {
    s.nfkc()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn normalize_vndb_key(vndb_id: Option<&str>) -> Option<String> {
    let raw = vndb_id?.trim();
    if raw.is_empty() {
        return None;
    }
    parse_vndb_id(raw)
}

pub fn build_cache_keys(vndb_id: Option<&str>, title: Option<&str>) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(vid) = normalize_vndb_key(vndb_id) {
        keys.push(format!("vndb:{vid}"));
    }
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = normalize_title_for_match(t);
        if !norm.is_empty() {
            keys.push(format!("title:{norm}"));
        }
    }
    keys
}

pub fn load_jiten_cache(path: &Path) -> JitenCacheFile {
    if !path.is_file() {
        return JitenCacheFile::default();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return JitenCacheFile::default();
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str::<JitenCacheFile>(trimmed).unwrap_or_default()
}

pub fn save_jiten_cache(path: &Path, cache: &JitenCacheFile) -> Result<(), String> {
    let val = serde_json::to_value(cache).map_err(|e| e.to_string())?;
    write_json_atomic(path, &val)
}

pub fn lookup_cache_entry(
    cache: &JitenCacheFile,
    vndb_id: Option<&str>,
    title: Option<&str>,
    now_ts: i64,
) -> Option<JitenLookupResult> {
    for key in build_cache_keys(vndb_id, title) {
        if let Some(entry) = cache.entries.get(&key) {
            if entry.character_count > 0
                && entry.fetched_at > 0
                && now_ts.saturating_sub(entry.fetched_at) < JITEN_CACHE_TTL_SECONDS
            {
                return Some(JitenLookupResult {
                    deck_id: entry.deck_id,
                    character_count: entry.character_count,
                    url: entry.url.clone(),
                    title: entry.title.clone(),
                    fetched_at: entry.fetched_at,
                    from_cache: true,
                });
            }
        }
    }
    None
}

pub fn store_cache_entry(
    cache: &mut JitenCacheFile,
    vndb_id: Option<&str>,
    title: Option<&str>,
    res: &JitenLookupResult,
) {
    let entry = JitenCacheEntry {
        deck_id: res.deck_id,
        character_count: res.character_count,
        url: res.url.clone(),
        title: res.title.clone(),
        fetched_at: res.fetched_at,
    };
    for key in build_cache_keys(vndb_id, title) {
        cache.entries.insert(key, entry.clone());
    }
}

// ====================== RESPONSE PARSERS ======================

fn extract_vndb_ids_from_links(deck: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(links) = deck.get("links").and_then(Value::as_array) else {
        return out;
    };
    for link in links {
        let ltype = link.get("linkType").and_then(Value::as_u64).unwrap_or(0) as u32;
        if ltype == JITEN_VNDB_LINK_TYPE {
            if let Some(url) = link.get("url").and_then(Value::as_str) {
                if let Some(vid) = parse_vndb_id(url) {
                    if !out.contains(&vid) {
                        out.push(vid);
                    }
                }
            }
        }
    }
    out
}

pub fn parse_deck_object(deck: &Value) -> Option<JitenDeckSummary> {
    let deck_id = deck.get("deckId").and_then(Value::as_u64)?;
    let media_type = deck.get("mediaType").and_then(Value::as_u64).unwrap_or(0) as u32;
    let character_count = deck
        .get("characterCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let original_title = deck
        .get("originalTitle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let romaji_title = deck
        .get("romajiTitle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let english_title = deck
        .get("englishTitle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let aliases = deck
        .get("aliases")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let parent_deck_id = deck.get("parentDeckId").and_then(Value::as_u64);
    let vndb_ids = extract_vndb_ids_from_links(deck);

    Some(JitenDeckSummary {
        deck_id,
        media_type,
        original_title,
        romaji_title,
        english_title,
        aliases,
        character_count,
        parent_deck_id,
        vndb_ids,
    })
}

/// Parse `GET /api/media-deck/by-link-id/2/{vndb_id}` response (`[283, 162400]`).
pub fn parse_by_link_id_response(raw: &str) -> Result<Vec<u64>, String> {
    let val: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("Invalid Jiten link-id JSON: {e}"))?;
    let mut ids = Vec::new();
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(id) = item.as_u64() {
                    if id > 0 && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        Value::Number(n) => {
            if let Some(id) = n.as_u64() {
                if id > 0 {
                    ids.push(id);
                }
            }
        }
        _ => {}
    }
    Ok(ids)
}

/// Parse `GET /api/media-deck/{deck_id}/detail` response (`{ "data": { "mainDeck": { ... } } }`).
pub fn parse_deck_detail_response(raw: &str) -> Result<Option<JitenDeckSummary>, String> {
    let val: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("Invalid Jiten detail JSON: {e}"))?;
    let main_deck = val
        .get("data")
        .and_then(|d| d.get("mainDeck"))
        .or_else(|| val.get("mainDeck"));
    Ok(main_deck.and_then(parse_deck_object))
}

/// Parse `GET /api/media-deck/get-media-decks?titleFilter=...&mediaType=7` response.
pub fn parse_search_decks_response(raw: &str) -> Result<Vec<JitenDeckSummary>, String> {
    let val: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("Invalid Jiten search JSON: {e}"))?;
    let Some(arr) = val.get("data").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    Ok(arr.iter().filter_map(parse_deck_object).collect())
}

/// Choose the highest-confidence Visual Novel deck from a set of Jiten candidates.
pub fn select_best_deck<'a>(
    candidates: &'a [JitenDeckSummary],
    vndb_id: Option<&str>,
    query_title: Option<&str>,
) -> Option<&'a JitenDeckSummary> {
    let norm_vid = normalize_vndb_key(vndb_id);
    let norm_query = query_title
        .map(normalize_title_for_match)
        .filter(|s| !s.is_empty());

    candidates
        .iter()
        .filter(|d| d.character_count > 0)
        .enumerate()
        .max_by_key(|(idx, d)| {
            let mut score: i64 = 0;
            if d.media_type == JITEN_VISUAL_NOVEL_MEDIA_TYPE {
                score += 1000;
            }
            if d.parent_deck_id.is_none() {
                score += 200;
            }
            if let Some(ref vid) = norm_vid {
                if d.vndb_ids.iter().any(|x| x == vid) {
                    score += 500;
                }
            }
            if let Some(ref q) = norm_query {
                let titles = [
                    normalize_title_for_match(&d.original_title),
                    normalize_title_for_match(&d.romaji_title),
                    normalize_title_for_match(&d.english_title),
                ];
                let exact_primary = titles.iter().any(|t| !t.is_empty() && t == q);
                let exact_alias = d
                    .aliases
                    .iter()
                    .map(|a| normalize_title_for_match(a))
                    .any(|a| !a.is_empty() && &a == q);
                if exact_primary {
                    score += 400;
                } else if exact_alias {
                    score += 250;
                } else if titles
                    .iter()
                    .any(|t| !t.is_empty() && (t.contains(q.as_str()) || q.contains(t.as_str())))
                {
                    score += 100;
                }
            }
            // Prefer earlier candidate / lower deck_id on ties (original release over later spinoff/reboot).
            let tie_break = -(d.deck_id as i64) - (*idx as i64);
            (score, tie_break)
        })
        .map(|(_, d)| d)
}

impl JitenDeckSummary {
    pub fn display_title(&self) -> String {
        if !self.original_title.is_empty() {
            self.original_title.clone()
        } else if !self.english_title.is_empty() {
            self.english_title.clone()
        } else if !self.romaji_title.is_empty() {
            self.romaji_title.clone()
        } else {
            format!("Jiten #{}", self.deck_id)
        }
    }

    pub fn to_lookup_result(&self, fetched_at: i64) -> JitenLookupResult {
        JitenLookupResult {
            deck_id: self.deck_id,
            character_count: self.character_count,
            url: jiten_deck_url(self.deck_id),
            title: self.display_title(),
            fetched_at,
            from_cache: false,
        }
    }
}

// ====================== NETWORK CLIENT WITH POLITE RETRY/BACKOFF ======================

fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(format!("HyggerPresence/{APP_VERSION}"))
        .build()
        .map_err(|e| format!("Failed initializing HTTP client: {e}"))
}

fn get_with_retry(client: &Client, url: &str) -> Result<Option<String>, String> {
    let backoffs_ms = [600u64, 1500u64];
    let mut last_err = String::new();

    for attempt in 0..=backoffs_ms.len() {
        match client.get(url).send() {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return resp
                        .text()
                        .map(Some)
                        .map_err(|e| format!("Failed reading Jiten response: {e}"));
                }
                if status.as_u16() == 404 {
                    return Ok(None);
                }
                let retryable = status.as_u16() == 429 || status.is_server_error();
                last_err = format!("Jiten API returned HTTP {}", status.as_u16());
                if retryable && attempt < backoffs_ms.len() {
                    let wait_ms = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                        .map(|secs| (secs.min(5)) * 1000)
                        .unwrap_or(backoffs_ms[attempt]);
                    std::thread::sleep(Duration::from_millis(wait_ms));
                    continue;
                }
                return Err(last_err);
            }
            Err(err) => {
                last_err = format!("Jiten request failed: {err}");
                if attempt < backoffs_ms.len() {
                    std::thread::sleep(Duration::from_millis(backoffs_ms[attempt]));
                    continue;
                }
                return Err(last_err);
            }
        }
    }

    Err(last_err)
}

/// On-demand lookup of a visual novel's Japanese character count from Jiten.
/// Checks local cache first (14-day TTL) unless `force_refresh` is `true`.
/// Queries by `vndb_id` first for exact matching, then falls back to Japanese `original_title` search.
pub fn fetch_jiten_for_game_in(
    cache_path: &Path,
    vndb_id: Option<&str>,
    original_title: Option<&str>,
    fallback_title: Option<&str>,
    force_refresh: bool,
) -> Result<JitenLookupResult, String> {
    let norm_vid = normalize_vndb_key(vndb_id);
    let primary_title = original_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_title.map(str::trim).filter(|s| !s.is_empty()));

    if norm_vid.is_none() && primary_title.is_none() {
        return Err("No VNDB ID or title available for Jiten lookup.".to_string());
    }

    let now_ts = Utc::now().timestamp();
    let mut cache = load_jiten_cache(cache_path);
    if !force_refresh {
        if let Some(hit) = lookup_cache_entry(&cache, norm_vid.as_deref(), primary_title, now_ts) {
            return Ok(hit);
        }
    }

    let client = build_http_client()?;
    let mut chosen: Option<JitenDeckSummary> = None;

    // 1. Primary lookup: exact VNDB ID match (`linkType = 2`)
    if let Some(ref vid) = norm_vid {
        let link_url = format!("{JITEN_API_BASE}/by-link-id/{JITEN_VNDB_LINK_TYPE}/{vid}");
        debug_log(&format!("jiten: querying by VNDB ID {vid}"));
        if let Some(body) = get_with_retry(&client, &link_url)? {
            let deck_ids = parse_by_link_id_response(&body)?;
            let mut details = Vec::new();
            for deck_id in deck_ids.into_iter().take(MAX_CANDIDATE_DETAILS) {
                let detail_url = format!("{JITEN_API_BASE}/{deck_id}/detail");
                if let Some(detail_body) = get_with_retry(&client, &detail_url)? {
                    if let Some(summary) = parse_deck_detail_response(&detail_body)? {
                        details.push(summary);
                    }
                }
            }
            if let Some(best) = select_best_deck(&details, Some(vid), primary_title) {
                chosen = Some(best.clone());
            }
        }
    }

    // 2. Fallback lookup: search Visual Novels (`mediaType = 7`) by Japanese `original` title
    if chosen.is_none() {
        let mut queries: Vec<&str> = Vec::new();
        if let Some(orig) = original_title.map(str::trim).filter(|s| !s.is_empty()) {
            queries.push(orig);
        }
        if let Some(fb) = fallback_title.map(str::trim).filter(|s| !s.is_empty()) {
            if !queries.contains(&fb) {
                queries.push(fb);
            }
        }
        for q in queries {
            let encoded = urlencoding::encode(q);
            let search_url = format!(
                "{JITEN_API_BASE}/get-media-decks?titleFilter={encoded}&mediaType={JITEN_VISUAL_NOVEL_MEDIA_TYPE}"
            );
            debug_log(&format!("jiten: fallback title search for '{q}'"));
            if let Some(body) = get_with_retry(&client, &search_url)? {
                let candidates = parse_search_decks_response(&body)?;
                if let Some(best) = select_best_deck(&candidates, norm_vid.as_deref(), Some(q)) {
                    chosen = Some(best.clone());
                    break;
                }
            }
        }
    }

    let Some(best) = chosen else {
        return Err("No matching visual novel found on Jiten.".to_string());
    };

    let result = best.to_lookup_result(now_ts);
    store_cache_entry(&mut cache, norm_vid.as_deref(), primary_title, &result);
    if let Err(err) = save_jiten_cache(cache_path, &cache) {
        debug_log(&format!("jiten cache save failed: {err}"));
    }
    Ok(result)
}

pub fn fetch_jiten_for_game(
    vndb_id: Option<&str>,
    original_title: Option<&str>,
    fallback_title: Option<&str>,
    force_refresh: bool,
) -> Result<JitenLookupResult, String> {
    fetch_jiten_for_game_in(
        &jiten_cache_file(),
        vndb_id,
        original_title,
        fallback_title,
        force_refresh,
    )
}
