//! Invisible WebView2 ErogameScape (EGS) fetcher — single-game & reusable-session batch mode.
//!
//! Uses a hidden Tauri `WebviewWindow` (`.visible(false).skip_taskbar(true)`) with the
//! real WebView2 browser engine so Cloudflare JS challenges clear transparently without
//! flashing any window or taskbar icon. Falls back to `.show()` ONLY if Cloudflare still
//! blocks after ~8 seconds requiring a manual Turnstile interaction, then hides and
//! destroys the window immediately once scraped.
//!
//! In batch mode (`fetch_batch_via_webview`), **one** hidden WebView2 session is opened,
//! clears Cloudflare once, and fetches all needed EGS search + detail pages via
//! `fetch(..., { credentials: 'include' })` with a polite 250ms spacing before closing.

use crate::core::debug_log;
use crate::ratings::{
    build_egs_queries, egs_cache_get, egs_cache_key, egs_cache_put, egs_cached_entry_complete,
    parse_egs_id, set_egs_blocked_until, EGS_COOLDOWN,
};
use crate::winapi::monotonic_secs;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

const EGS_BASE_SEARCH: &str =
    "https://erogamescape.org/~ap2/ero/toukei_kaiseki/kensaku.php";
const EGS_BASE_GAME: &str =
    "https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php";

const READY_TITLE_MARKER: &str = "__HYGGER_EGS_READY__";
const CF_CHALLENGE_MARKER: &str = "__HYGGER_EGS_CF__";
const SERVER_ERROR_TITLE_PREFIX: &str = "__HYGGER_EGS_SERVER_ERR__:";
const DONE_TITLE_PREFIX: &str = "__HYGGER_EGS_DONE__:";
const ITEM_TITLE_PREFIX: &str = "__HYGGER_EGS_ITEM__:";
const BATCH_DONE_MARKER: &str = "__HYGGER_EGS_BATCH_DONE__";

/// Build a valid ErogameScape `kensaku.php` search URL with all required query parameters.
/// Never returns bare `kensaku.php` without a non-empty `word` parameter.
pub fn build_egs_search_url(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!(
        "{EGS_BASE_SEARCH}?category=game&word_category=name&word={}&mode=normal",
        urlencoding::encode(trimmed)
    ))
}

/// Build the initial WebView2 URL for a single-game ErogameScape lookup.
pub fn build_initial_egs_single_url(queries: &[String], explicit_egs_id: &str) -> Option<String> {
    let eid = explicit_egs_id.trim();
    if !eid.is_empty() {
        return Some(format!("{EGS_BASE_GAME}?game={eid}"));
    }
    queries.iter().find_map(|q| build_egs_search_url(q))
}

/// Pick the non-empty normalized search query used for the initial batch WebView2 load.
/// Prefers the first queued game's primary normalized query so Cloudflare clearance and
/// the first game's search results happen in one request with zero wasted round-trip.
pub fn resolve_initial_egs_batch_query(tasks: &[EgsJsTask]) -> String {
    if let Some(first_q) = tasks
        .first()
        .and_then(|t| t.queries.first())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return first_q.to_string();
    }
    for task in tasks {
        if let Some(q) = task.queries.iter().map(|s| s.trim()).find(|s| !s.is_empty()) {
            return q.to_string();
        }
    }
    for task in tasks {
        if let Some(name) = task
            .target_names
            .iter()
            .map(|s| s.trim())
            .find(|s| !s.is_empty())
        {
            return name.to_string();
        }
    }
    "a".to_string()
}

/// Build the initial WebView2 warm-up/search URL for a batch ErogameScape session.
/// Always includes non-empty `category=game`, `word_category=name`, `word=...`, and `mode=normal`.
pub fn build_initial_egs_batch_url(tasks: &[EgsJsTask]) -> String {
    let query = resolve_initial_egs_batch_query(tasks);
    build_egs_search_url(&query).unwrap_or_else(|| {
        format!("{EGS_BASE_SEARCH}?category=game&word_category=name&word=a&mode=normal")
    })
}

fn is_cf_challenge_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.contains("just a moment")
        || lower.contains("attention required")
        || title.contains("請稍候")
        || title.contains("请稍候")
}

/// Polite spacing (ms) between consecutive EGS fetches inside a single authenticated batch session.
pub const EGS_BATCH_DELAY_MS: u64 = 250;

/// Delay before showing the WebView2 window if Cloudflare still requires manual Turnstile input.
const MANUAL_FALLBACK_SHOW_SECS: u64 = 8;
/// Total timeout while hidden (extended when shown for manual Turnstile click).
const HIDDEN_TIMEOUT_SECS: u64 = 18;
const MANUAL_TIMEOUT_SECS: u64 = 65;

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static SCRAPE_LOCK: Mutex<()> = Mutex::new(());
static WINDOW_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Register the Tauri `AppHandle` during app startup so ratings fetches can use WebView2.
pub fn init(app: AppHandle) {
    let _ = APP_HANDLE.set(app);
}

pub fn is_available() -> bool {
    APP_HANDLE.get().is_some()
}

fn empty_egs_value() -> Value {
    json!({
        "egs_median": "N/A",
        "egs_average": "N/A",
        "egs_rank": "N/A",
        "egs_votes": "N/A",
    })
}

#[derive(Debug, Clone)]
pub struct EgsBatchItem {
    pub index: usize,
    pub titles: Vec<String>,
    pub release_date: String,
    pub egs_id: String,
    pub has_r18_release: bool,
}

#[derive(Debug, Deserialize)]
struct ScrapedPayload {
    matched: bool,
    #[serde(default)]
    egs_id: String,
    #[serde(default)]
    median: Option<String>,
    #[serde(default)]
    average: Option<String>,
    #[serde(default)]
    count: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BatchItemPayload {
    task_idx: usize,
    #[serde(default)]
    matched: bool,
    #[serde(default)]
    egs_id: String,
    #[serde(default)]
    median: Option<String>,
    #[serde(default)]
    average: Option<String>,
    #[serde(default)]
    count: Option<String>,
    #[serde(default)]
    cf_blocked: bool,
    #[serde(default)]
    error: Option<String>,
}

enum BridgeMsg {
    Ready,
    CfChallenge,
    ServerError(String),
    Done(String),
    Item(String),
    BatchDone,
    ClosedByUser,
}

fn format_scraped_fields(
    matched: bool,
    egs_id: &str,
    median: &Option<String>,
    average: &Option<String>,
    count: &Option<String>,
) -> Value {
    if !matched {
        return empty_egs_value();
    }
    let norm = |opt: &Option<String>| -> String {
        opt.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
            .map(str::to_string)
            .unwrap_or_else(|| "N/A".to_string())
    };
    let mut obj = json!({
        "egs_median": norm(median),
        "egs_average": norm(average),
        "egs_rank": "N/A",
        "egs_votes": norm(count),
    });
    if !egs_id.trim().is_empty() {
        obj["egs_id"] = json!(egs_id.trim());
    }
    obj
}

fn format_scraped_value(p: &ScrapedPayload) -> Value {
    format_scraped_fields(p.matched, &p.egs_id, &p.median, &p.average, &p.count)
}

/// Expose the shared ErogameScape JS helper block for Rust/Node parity tests.
pub fn egs_shared_js_helpers() -> &'static str {
    EGS_SHARED_JS_HELPERS
}

/// Shared JS helpers for Cloudflare challenge detection, title normalization, Dice bigram
/// candidate matching, edition/R18 penalties, and `#median` / `#average` / `#count` extraction.
const EGS_SHARED_JS_HELPERS: &str = r#"
  function isCloudflareChallenge(html) {
    if (typeof html !== 'string' || !html) return false;
    return (
      /<title>\s*(Just a moment\.\.\.|Attention Required!|请稍候|請稍候)/i.test(html) ||
      html.includes('cf-browser-verification') ||
      html.includes('id="challenge-running"') ||
      html.includes('id="challenge-form"') ||
      (html.includes('_cf_chl_opt') && html.includes('challenge-platform'))
    );
  }

  function isEgsServerErrorPage(html, bodyText) {
    if (typeof html !== 'string' || !html) return false;
    if (isCloudflareChallenge(html)) return false;
    const text = String(bodyText || html);
    return (
      /(?:^|\b)(?:Warning|Fatal error|Parse error|Notice|Deprecated):\s+[^\n]*\bon line\s+\d+/i.test(text) ||
      /Undefined array key|Call to undefined|SQLSTATE\[|pg_connect\(|PostgreSQL query failed/i.test(text) ||
      /\b(?:500 Internal Server Error|502 Bad Gateway|503 Service Unavailable|504 Gateway Timeout|404 Not Found)\b/i.test(text)
    );
  }

  function toHalfWidth(str) {
    return String(str || '')
      .replace(/[Ａ-Ｚａ-ｚ０-９]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0))
      .replace(/　/g, ' ')
      .replace(/Ⅰ/g, 'I').replace(/Ⅱ/g, 'II').replace(/Ⅲ/g, 'III')
      .replace(/Ⅳ/g, 'IV').replace(/Ⅴ/g, 'V').replace(/Ⅵ/g, 'VI')
      .replace(/Ⅶ/g, 'VII').replace(/Ⅷ/g, 'VIII').replace(/Ⅸ/g, 'IX')
      .replace(/Ⅹ/g, 'X');
  }

  function stripEditionSuffix(str) {
    return String(str || '')
      .replace(/\s+[^ ]*?(スペシャルプライス版|体験版|ダウンロード版|パッケージ版|限定版|通常版|廉価版|復刻版|初回.*?版|描き下ろし|DVDPG.*|DVD.*?版|Windows版|リニューアル|完全版|リメイク版).*$/g, '')
      .replace(/\s+(Memorial Edition|WORLD'S END COMPLETE)$/i, '')
      .trim();
  }

  function normalizeEgsQuery(raw) {
    return toHalfWidth(raw)
      .replace(/^(.*?～)(.*)(～[^～]*)$/, (_, p1, p2, p3) => p1.replace(/～/g, ' ') + p2 + p3.replace(/～/g, ' '))
      .replace(/\(.*?\)/g, ' ')
      .replace(/（.*?）/g, ' ')
      .replace(/＜.+?＞/g, ' ')
      .replace(/<.+?>/g, ' ')
      .replace(/[-－―～〜━\[\]『』「」~'…！？!？。♥❤☆/♡★‥○,，、【】◆●∽＋‼＿◯※♠×▼％#∞’&:：＇"＊*＆`_¨◇♪･@＠─|+．・]/g, ' ')
      .replace(/°C/g, '℃')
      .replace(/ x /gi, ' ')
      .replace(/\s{2,}/g, ' ')
      .trim();
  }

  function splitTitleAndSubtitle(raw) {
    const str = String(raw || '').trim();
    const pairs = [['～','～'],['~','~'],['－','－'],['─','─'],['-','-'],['＜','＞'],['<','>']];
    for (const [open, close] of pairs) {
      if (str.endsWith(close)) {
        const start = str.lastIndexOf(open, str.length - 2);
        if (start > 0) {
          const main = str.slice(0, start).trim();
          const sub = str.slice(start + 1, str.length - 1).trim();
          if (main && sub) return [main, sub];
        }
      }
    }
    return [];
  }

  function parseDateParts(str) {
    if (!str) return null;
    const m = String(str).match(/(\d{4})[-/年.](\d{1,2})(?:[-/月.](\d{1,2}))?/);
    if (!m) {
      const y = String(str).match(/\b(19\d{2}|20\d{2})\b/);
      return y ? { y: Number(y[1]), m: 0, d: 0 } : null;
    }
    return { y: Number(m[1]), m: Number(m[2]) || 0, d: Number(m[3]) || 0 };
  }

  function formatDateYMD(str) {
    const p = parseDateParts(str);
    if (!p || !p.y) return '';
    if (!p.m) return String(p.y);
    const mm = String(p.m).padStart(2, '0');
    if (!p.d) return p.y + '-' + mm;
    const dd = String(p.d).padStart(2, '0');
    return p.y + '-' + mm + '-' + dd;
  }

  function dateMatchScore(d1, d2) {
    const a = parseDateParts(d1);
    const b = parseDateParts(d2);
    if (!a || !b) return 0;
    if (a.y === b.y && a.m && b.m && a.m === b.m && a.d && b.d && a.d === b.d) return 3;
    if (a.y === b.y && a.m && b.m && a.m === b.m) return 2;
    if (a.y === b.y) return 1;
    return -1;
  }

  function normalizeForCompare(raw) {
    return toHalfWidth(raw)
      .toLowerCase()
      .replace(/[\s\-－―～〜~━_・．.,，、!！?？:：;；'"’`()（）\[\]【】「」『』＜＞<>☆★♥♡♪/\\|+=]+/g, '');
  }

  function diceSimilarity(a, b) {
    const s1 = normalizeForCompare(a);
    const s2 = normalizeForCompare(b);
    if (!s1 || !s2) return 0;
    if (s1 === s2) return 1;
    if (s1.length < 2 || s2.length < 2) {
      return s1.includes(s2) || s2.includes(s1) ? 0.75 : 0;
    }
    const bigrams = new Map();
    for (let i = 0; i < s1.length - 1; i++) {
      const bg = s1.slice(i, i + 2);
      bigrams.set(bg, (bigrams.get(bg) || 0) + 1);
    }
    let overlap = 0;
    for (let i = 0; i < s2.length - 1; i++) {
      const bg = s2.slice(i, i + 2);
      const cnt = bigrams.get(bg) || 0;
      if (cnt > 0) {
        overlap++;
        bigrams.set(bg, cnt - 1);
      }
    }
    let score = (2 * overlap) / (s1.length - 1 + s2.length - 1);
    if (s1.includes(s2) || s2.includes(s1)) {
      score = Math.max(score, 0.72);
    }
    return score;
  }

  function egsAppendPenalty(candName, targetNames) {
    const TERMS = [
      'アペンドディスク',
      'アペンド',
      '追加ディスク',
      '体験版',
      'デモ版',
      '特典ディスク',
      'サウンドトラック',
      'ファンブック',
    ];
    const candLow = toHalfWidth(candName).toLowerCase();
    const targetLows = (targetNames || []).map((t) => toHalfWidth(t).toLowerCase());
    for (const term of TERMS) {
      if (candLow.includes(term) && !targetLows.some((t) => t.includes(term))) {
        return -55;
      }
    }
    return 0;
  }

  function egsNonR18Penalty(candName, targetNames, hasR18Release) {
    if (hasR18Release === false) return 0;
    const CJK_TAGS = ['(非18禁)', '非18禁', '全年齢', 'コンシューマ', 'steam版'];
    const candLow = toHalfWidth(candName).toLowerCase();
    const targetLows = (targetNames || []).map((t) => toHalfWidth(t).toLowerCase());
    for (const tag of CJK_TAGS) {
      if (candLow.includes(tag) && !targetLows.some((t) => t.includes(tag))) {
        return -35;
      }
    }
    const consoleRe = /(?:^|[^a-z0-9])(ps4|ps3|ps2|vita|switch)(?=$|[^a-z0-9])/gi;
    let m;
    while ((m = consoleRe.exec(candLow)) !== null) {
      const tag = m[1].toLowerCase();
      const targetHas = targetLows.some((t) => {
        const re = new RegExp('(?:^|[^a-z0-9])' + tag + '(?=$|[^a-z0-9])', 'i');
        return re.test(t);
      });
      if (!targetHas) return -35;
    }
    return 0;
  }

  function parseEgsNumber(str) {
    const m = String(str || '').replace(/,/g, '').trim().match(/(\d+(?:\.\d+)?)/);
    return m ? m[1] : null;
  }

  function parseEgsDetailDoc(doc) {
    const average = parseEgsNumber(doc.querySelector('#average > td')?.textContent);
    const median = parseEgsNumber(doc.querySelector('#median > td')?.textContent);
    const count = parseEgsNumber(doc.querySelector('#count > td')?.textContent);
    return { median, average, count };
  }

  function parseSearchItems(doc, baseSearch) {
    let rows = [...doc.querySelectorAll('#result table tr:not(:first-child)')];
    if (!rows.length) {
      rows = [...doc.querySelectorAll('table tr')].filter((tr) =>
        tr.querySelector('td:nth-child(1) > a[href*="game.php?game="]')
      );
    }
    return rows.map((tr) => {
      const link = tr.querySelector('td:nth-child(1) > a');
      if (!link) return null;
      const td1 = tr.querySelector('td:nth-child(1)').cloneNode(true);
      td1.querySelectorAll('div.tooltip').forEach((el) => el.remove());
      const href = link.getAttribute('href') || '';
      const absUrl = new URL(href, baseSearch).href.split('#')[0];
      const idMatch = absUrl.match(/game=(\d+)/i);
      const median = parseEgsNumber(tr.querySelector('td:nth-child(4)')?.textContent);
      const count = parseEgsNumber(tr.querySelector('td:nth-child(6)')?.textContent) || '0';
      const releaseDate = formatDateYMD(tr.querySelector('td:nth-child(3)')?.textContent || '');
      return {
        name: td1.textContent.trim(),
        url: absUrl,
        egs_id: idMatch ? idMatch[1] : '',
        releaseDate,
        median,
        count,
      };
    }).filter(Boolean);
  }

  function pickBestCandidate(items, rawTargets, releaseDate, hasR18Release = true) {
    if (!Array.isArray(items) || !items.length) return null;
    const targetNames = [...(rawTargets || [])]
      .map((s) => (typeof s === 'string' ? s.trim() : ''))
      .filter((s) => s.length >= 2);
    for (const t of [...targetNames]) {
      const stripped = stripEditionSuffix(t);
      if (stripped.length >= 2 && !targetNames.includes(stripped)) targetNames.push(stripped);
      const main = splitTitleAndSubtitle(t)[0];
      if (main && main.length >= 2 && !targetNames.includes(main)) targetNames.push(main);
    }
    const preliminary = items.map((item) => {
      let bestSim = 0;
      for (const target of targetNames) {
        const sim = diceSimilarity(target, item.name);
        if (sim > bestSim) bestSim = sim;
      }
      const dScore = releaseDate && item.releaseDate
        ? dateMatchScore(item.releaseDate, releaseDate)
        : 0;
      const appendPen = egsAppendPenalty(item.name, targetNames);
      const nonR18Pen = egsNonR18Penalty(item.name, targetNames, hasR18Release);
      return { item, bestSim, dScore, appendPen, nonR18Pen };
    });
    const hasCleanR18Peer = hasR18Release !== false && preliminary.some(
      (c) => c.appendPen === 0 && c.nonR18Pen === 0 && c.bestSim >= 0.72
    );
    const scored = preliminary.map((c) => {
      let total = c.bestSim * 100;
      const suppressPosDate = c.nonR18Pen < 0 && hasCleanR18Peer;
      if (c.dScore === 3 && !suppressPosDate) total += 45;
      else if (c.dScore === 2 && !suppressPosDate) total += 25;
      else if (c.dScore === 1 && !suppressPosDate) total += 8;
      else if (c.dScore === -1) total -= 18;
      total += c.appendPen + c.nonR18Pen;
      const votes = Number(c.item.count) || 0;
      if (votes > 0) total += Math.min(8, Math.log10(votes + 1) * 2.5);
      return { item: c.item, bestSim: c.bestSim, dScore: c.dScore, appendPen: c.appendPen, total };
    });
    scored.sort((a, b) => b.total - a.total);
    const top = scored[0];
    if (!top) return null;
    if (top.appendPen < 0) return null;
    if (top.dScore === 3 && (top.bestSim >= 0.15 || items.length <= 5)) return top.item;
    if (top.dScore === 2 && top.bestSim >= 0.35) return top.item;
    if (top.bestSim >= 0.45) return top.item;
    return null;
  }
"#;

/// Build the self-contained JavaScript injected into the hidden ErogameScape WebView2 window
/// for a single-game lookup.
pub fn build_egs_scraper_script(
    target_names: &[String],
    release_date: &str,
    queries: &[String],
    explicit_egs_id: &str,
) -> String {
    build_egs_scraper_script_with_r18(target_names, release_date, queries, explicit_egs_id, true)
}

pub fn build_egs_scraper_script_with_r18(
    target_names: &[String],
    release_date: &str,
    queries: &[String],
    explicit_egs_id: &str,
    has_r18_release: bool,
) -> String {
    let cfg_json = json!({
        "targetNames": target_names,
        "releaseDate": release_date,
        "queries": queries,
        "explicitEgsId": explicit_egs_id,
        "hasR18Release": has_r18_release,
        "baseSearch": EGS_BASE_SEARCH,
        "readyMarker": READY_TITLE_MARKER,
        "cfMarker": CF_CHALLENGE_MARKER,
        "serverErrPrefix": SERVER_ERROR_TITLE_PREFIX,
        "donePrefix": DONE_TITLE_PREFIX,
    })
    .to_string();

    format!(
        r#"(function() {{
  if (window.__hyggerEgsStarted) return;
  window.__hyggerEgsStarted = true;
  const CFG = {cfg_json};

  function emitReady() {{
    try {{ document.title = CFG.readyMarker; }} catch (_) {{}}
  }}

  let emittedCf = false;
  function emitCfChallenge() {{
    if (emittedCf) return;
    emittedCf = true;
    try {{ document.title = CFG.cfMarker; }} catch (_) {{}}
  }}

  let emittedDone = false;
  function emitServerError(msg) {{
    if (emittedDone) return;
    emittedDone = true;
    try {{ document.title = CFG.serverErrPrefix + String(msg || 'server error').slice(0, 180); }} catch (_) {{}}
  }}

  function emitDone(payload) {{
    if (emittedDone) return;
    emittedDone = true;
    try {{ document.title = CFG.donePrefix + JSON.stringify(payload); }} catch (_) {{}}
  }}

  {EGS_SHARED_JS_HELPERS}

  async function runScrape() {{
    try {{
      if (CFG.explicitEgsId) {{
        const detail = parseEgsDetailDoc(document);
        emitDone({{
          matched: Boolean(detail.median || detail.average || detail.count),
          egs_id: CFG.explicitEgsId,
          median: detail.median,
          average: detail.average,
          count: detail.count,
        }});
        return;
      }}

      let matched = pickBestCandidate(parseSearchItems(document, CFG.baseSearch), CFG.targetNames, CFG.releaseDate, CFG.hasR18Release);
      const queries = Array.isArray(CFG.queries) ? CFG.queries : [];
      for (let i = 1; !matched && i < Math.min(queries.length, 3); i++) {{
        const q = String(queries[i] || '').trim();
        if (!q) continue;
        const nextUrl = CFG.baseSearch + '?category=game&word_category=name&word=' + encodeURIComponent(q) + '&mode=normal';
        const resp = await fetch(nextUrl, {{ credentials: 'include' }});
        if (!resp.ok) continue;
        const html = await resp.text();
        if (isCloudflareChallenge(html) || isEgsServerErrorPage(html, html)) continue;
        const doc = new DOMParser().parseFromString(html, 'text/html');
        matched = pickBestCandidate(parseSearchItems(doc, CFG.baseSearch), CFG.targetNames, CFG.releaseDate, CFG.hasR18Release);
      }}

      if (!matched) {{
        emitDone({{ matched: false }});
        return;
      }}

      let median = matched.median;
      let average = null;
      let count = matched.count;
      try {{
        const detailResp = await fetch(matched.url, {{ credentials: 'include' }});
        if (detailResp.ok) {{
          const detailHtml = await detailResp.text();
          if (!isCloudflareChallenge(detailHtml) && !isEgsServerErrorPage(detailHtml, detailHtml)) {{
            const detailDoc = new DOMParser().parseFromString(detailHtml, 'text/html');
            const detail = parseEgsDetailDoc(detailDoc);
            if (detail.median !== null) median = detail.median;
            if (detail.average !== null) average = detail.average;
            if (detail.count !== null) count = detail.count;
          }}
        }}
      }} catch (_) {{}}

      emitDone({{
        matched: true,
        egs_id: matched.egs_id || '',
        median,
        average,
        count,
      }});
    }} catch (err) {{
      emitDone({{ matched: false, error: String(err && err.message ? err.message : err) }});
    }}
  }}

  let running = false;
  function checkReady() {{
    if (running || emittedDone) return true;
    const html = document.documentElement ? document.documentElement.outerHTML : '';
    if (!html) return false;
    if (isCloudflareChallenge(html)) {{
      emitCfChallenge();
      return false;
    }}
    const ready = CFG.explicitEgsId
      ? Boolean(document.querySelector('#median, #average, #count, #soft-title'))
      : Boolean(document.querySelector('#result, input[name="word"], form[action*="kensaku"]'));
    if (ready) {{
      running = true;
      emitReady();
      void runScrape();
      return true;
    }}
    const bodyText = document.body ? (document.body.innerText || document.body.textContent || '') : '';
    if (isEgsServerErrorPage(html, bodyText)) {{
      running = true;
      emitServerError(bodyText.trim().replace(/\s+/g, ' '));
      return true;
    }}
    return false;
  }}

  function startWatcher() {{
    if (checkReady()) return;
    const iv = setInterval(() => {{
      if (checkReady()) clearInterval(iv);
    }}, 250);
  }}

  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', startWatcher, {{ once: true }});
  }} else {{
    startWatcher();
  }}
}})();"#
    )
}

#[derive(Debug, Clone)]
pub struct EgsJsTask {
    pub task_idx: usize,
    pub target_names: Vec<String>,
    pub release_date: String,
    pub queries: Vec<String>,
    pub explicit_egs_id: String,
    pub has_r18_release: bool,
}

/// Build the reusable single-session batch scraper JavaScript injected into ONE hidden WebView2.
/// Clears Cloudflare once on `kensaku.php` using the first queued game's normalized query (reusing
/// `document` directly for task 0's first search with zero wasted request), then fetches remaining
/// tasks via `fetch(..., { credentials: 'include' })` with polite `delay_ms` spacing (~250ms).
pub fn build_egs_batch_scraper_script(tasks: &[EgsJsTask], delay_ms: u64) -> String {
    let initial_query = resolve_initial_egs_batch_query(tasks);
    let tasks_json: Vec<Value> = tasks
        .iter()
        .map(|t| {
            json!({
                "task_idx": t.task_idx,
                "targetNames": t.target_names,
                "releaseDate": t.release_date,
                "queries": t.queries,
                "explicitEgsId": t.explicit_egs_id,
                "hasR18Release": t.has_r18_release,
            })
        })
        .collect();
    let cfg_json = json!({
        "tasks": tasks_json,
        "initialQuery": initial_query,
        "delayMs": delay_ms,
        "baseSearch": EGS_BASE_SEARCH,
        "baseGame": EGS_BASE_GAME,
        "readyMarker": READY_TITLE_MARKER,
        "cfMarker": CF_CHALLENGE_MARKER,
        "serverErrPrefix": SERVER_ERROR_TITLE_PREFIX,
        "itemPrefix": ITEM_TITLE_PREFIX,
        "batchDoneMarker": BATCH_DONE_MARKER,
    })
    .to_string();

    format!(
        r#"(function() {{
  if (window.__hyggerEgsBatchStarted) return;
  window.__hyggerEgsBatchStarted = true;
  const CFG = {cfg_json};

  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  let seq = 0;

  function emitReady() {{
    try {{ document.title = CFG.readyMarker; }} catch (_) {{}}
  }}

  let emittedCf = false;
  function emitCfChallenge() {{
    if (emittedCf) return;
    emittedCf = true;
    try {{ document.title = CFG.cfMarker; }} catch (_) {{}}
  }}

  function emitServerError(msg) {{
    try {{ document.title = CFG.serverErrPrefix + String(msg || 'server error').slice(0, 180); }} catch (_) {{}}
  }}

  function emitItem(payload) {{
    seq += 1;
    // Append monotonic seq inside JSON so two identical payloads still trigger title-changed events
    try {{ document.title = CFG.itemPrefix + JSON.stringify({{ ...payload, _s: seq }}); }} catch (_) {{}}
  }}

  function emitBatchDone() {{
    try {{ document.title = CFG.batchDoneMarker; }} catch (_) {{}}
  }}

  {EGS_SHARED_JS_HELPERS}

  async function processTask(task, useInitialDoc) {{
    try {{
      if (task.explicitEgsId) {{
        const detailUrl = CFG.baseGame + '?game=' + encodeURIComponent(task.explicitEgsId);
        const resp = await fetch(detailUrl, {{ credentials: 'include' }});
        const html = resp.ok ? await resp.text() : '';
        if (resp.status === 403 || resp.status === 429 || resp.status === 503 || isCloudflareChallenge(html)) {{
          return {{ task_idx: task.task_idx, matched: false, cf_blocked: true }};
        }}
        if (!resp.ok || !html || isEgsServerErrorPage(html, html)) {{
          return {{ task_idx: task.task_idx, matched: false }};
        }}
        const doc = new DOMParser().parseFromString(html, 'text/html');
        const detail = parseEgsDetailDoc(doc);
        return {{
          task_idx: task.task_idx,
          matched: Boolean(detail.median || detail.average || detail.count),
          egs_id: task.explicitEgsId,
          median: detail.median,
          average: detail.average,
          count: detail.count,
        }};
      }}

      const queries = Array.isArray(task.queries) ? task.queries : [];
      let matched = null;
      let startIdx = 0;
      if (useInitialDoc && queries.length > 0 && String(queries[0] || '').trim() === CFG.initialQuery) {{
        matched = pickBestCandidate(parseSearchItems(document, CFG.baseSearch), task.targetNames, task.releaseDate, task.hasR18Release);
        startIdx = 1;
      }}
      for (let i = startIdx; !matched && i < Math.min(queries.length, 3); i++) {{
        const q = String(queries[i] || '').trim();
        if (!q) continue;
        const searchUrl = CFG.baseSearch + '?category=game&word_category=name&word=' + encodeURIComponent(q) + '&mode=normal';
        const resp = await fetch(searchUrl, {{ credentials: 'include' }});
        const html = resp.ok ? await resp.text() : '';
        if (resp.status === 403 || resp.status === 429 || resp.status === 503 || isCloudflareChallenge(html)) {{
          return {{ task_idx: task.task_idx, matched: false, cf_blocked: true }};
        }}
        if (!resp.ok || !html || isEgsServerErrorPage(html, html)) continue;
        const doc = new DOMParser().parseFromString(html, 'text/html');
        matched = pickBestCandidate(parseSearchItems(doc, CFG.baseSearch), task.targetNames, task.releaseDate, task.hasR18Release);
      }}

      if (!matched) {{
        return {{ task_idx: task.task_idx, matched: false }};
      }}

      let median = matched.median;
      let average = null;
      let count = matched.count;
      try {{
        const detailResp = await fetch(matched.url, {{ credentials: 'include' }});
        const detailHtml = detailResp.ok ? await detailResp.text() : '';
        if (detailResp.status === 403 || detailResp.status === 429 || detailResp.status === 503 || isCloudflareChallenge(detailHtml)) {{
          return {{ task_idx: task.task_idx, matched: false, cf_blocked: true }};
        }}
        if (detailResp.ok && detailHtml && !isEgsServerErrorPage(detailHtml, detailHtml)) {{
          const detailDoc = new DOMParser().parseFromString(detailHtml, 'text/html');
          const detail = parseEgsDetailDoc(detailDoc);
          if (detail.median !== null) median = detail.median;
          if (detail.average !== null) average = detail.average;
          if (detail.count !== null) count = detail.count;
        }}
      }} catch (_) {{}}

      return {{
        task_idx: task.task_idx,
        matched: true,
        egs_id: matched.egs_id || '',
        median,
        average,
        count,
      }};
    }} catch (err) {{
      return {{
        task_idx: task.task_idx,
        matched: false,
        error: String(err && err.message ? err.message : err),
      }};
    }}
  }}

  async function runBatch() {{
    const tasks = Array.isArray(CFG.tasks) ? CFG.tasks : [];
    const delay = Number(CFG.delayMs) || 250;
    for (let i = 0; i < tasks.length; i++) {{
      const res = await processTask(tasks[i], i === 0);
      emitItem(res);
      if (res.cf_blocked) {{
        break;
      }}
      if (i + 1 < tasks.length && delay > 0) {{
        await sleep(delay);
      }}
    }}
    emitBatchDone();
  }}

  let running = false;
  function checkReady() {{
    if (running) return true;
    const html = document.documentElement ? document.documentElement.outerHTML : '';
    if (!html) return false;
    if (isCloudflareChallenge(html)) {{
      emitCfChallenge();
      return false;
    }}
    const ready = Boolean(document.querySelector('#result, input[name="word"], form[action*="kensaku"]'));
    if (ready) {{
      running = true;
      emitReady();
      void runBatch();
      return true;
    }}
    const bodyText = document.body ? (document.body.innerText || document.body.textContent || '') : '';
    if (isEgsServerErrorPage(html, bodyText)) {{
      running = true;
      emitServerError(bodyText.trim().replace(/\s+/g, ' '));
      return true;
    }}
    return false;
  }}

  function startWatcher() {{
    if (checkReady()) return;
    const iv = setInterval(() => {{
      if (checkReady()) clearInterval(iv);
    }}, 200);
  }}

  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', startWatcher, {{ once: true }});
  }} else {{
    startWatcher();
  }}
}})();"#
    )
}

fn destroy_webview(app: &AppHandle, label: &str) {
    let a = app.clone();
    let l = label.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = a.get_webview_window(&l) {
            let _ = w.hide();
            let _ = w.destroy();
        }
    });
}

/// Perform an invisible WebView2 ErogameScape lookup (with local disk cache).
/// Returns `None` if no Tauri `AppHandle` is initialized (e.g., headless unit tests).
pub fn fetch_via_webview(
    titles: &[String],
    release_date: &str,
    egs_id: &str,
    skip_if_blocked: bool,
) -> Option<Value> {
    fetch_via_webview_with_opts(titles, release_date, egs_id, skip_if_blocked, false)
}

pub fn fetch_via_webview_with_opts(
    titles: &[String],
    release_date: &str,
    egs_id: &str,
    skip_if_blocked: bool,
    force_refresh: bool,
) -> Option<Value> {
    fetch_via_webview_with_r18(titles, release_date, egs_id, true, skip_if_blocked, force_refresh)
}

pub fn fetch_via_webview_with_r18(
    titles: &[String],
    release_date: &str,
    egs_id: &str,
    has_r18_release: bool,
    skip_if_blocked: bool,
    force_refresh: bool,
) -> Option<Value> {
    let app = APP_HANDLE.get()?.clone();
    let eid = parse_egs_id(egs_id);
    let queries = build_egs_queries(titles);
    if eid.is_empty() && queries.is_empty() {
        return Some(empty_egs_value());
    }

    let cache_k = egs_cache_key(titles, release_date, &eid);
    if !force_refresh {
        if let Some(cached) = egs_cache_get(&cache_k) {
            if egs_cached_entry_complete(&cached) {
                return Some(cached);
            }
        }
    }

    if skip_if_blocked && monotonic_secs() < crate::ratings::egs_blocked_until() {
        return Some(empty_egs_value());
    }

    let _serial = SCRAPE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !force_refresh {
        if let Some(cached) = egs_cache_get(&cache_k) {
            if egs_cached_entry_complete(&cached) {
                return Some(cached);
            }
        }
    }

    let Some(initial_url_str) = build_initial_egs_single_url(&queries, &eid) else {
        return Some(empty_egs_value());
    };
    let Ok(initial_url) = tauri::Url::parse(&initial_url_str) else {
        return Some(empty_egs_value());
    };

    let init_js =
        build_egs_scraper_script_with_r18(titles, release_date, &queries, &eid, has_r18_release);
    let seq = WINDOW_COUNTER.fetch_add(1, Ordering::Relaxed);
    let label = format!("egs_scraper_{seq}");

    let (tx, rx) = mpsc::channel::<BridgeMsg>();
    let tx_title = tx.clone();
    let tx_close = tx.clone();
    let done_flag = Arc::new(AtomicBool::new(false));
    let done_for_close = Arc::clone(&done_flag);

    let app_for_build = app.clone();
    let label_for_build = label.clone();
    let (build_tx, build_rx) = mpsc::channel::<Result<(), String>>();
    let _ = app.run_on_main_thread(move || {
        let mut builder = WebviewWindowBuilder::new(
            &app_for_build,
            &label_for_build,
            WebviewUrl::External(initial_url),
        )
        .title("ErogameScape")
        .inner_size(920.0, 680.0)
        .visible(false)
        .skip_taskbar(true)
        .focused(false)
        .initialization_script(&init_js)
        .on_document_title_changed(move |win, title| {
            if title == READY_TITLE_MARKER {
                let _ = win.hide();
                let _ = tx_title.send(BridgeMsg::Ready);
            } else if title == CF_CHALLENGE_MARKER || is_cf_challenge_title(&title) {
                let _ = tx_title.send(BridgeMsg::CfChallenge);
            } else if let Some(err_msg) = title.strip_prefix(SERVER_ERROR_TITLE_PREFIX) {
                let _ = win.hide();
                let _ = tx_title.send(BridgeMsg::ServerError(err_msg.to_string()));
            } else if let Some(json_str) = title.strip_prefix(DONE_TITLE_PREFIX) {
                let _ = win.hide();
                let _ = tx_title.send(BridgeMsg::Done(json_str.to_string()));
            }
        });
        if std::env::var("HYGGER_DATA_DIR")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            let wv_dir = crate::core::APP_DIR.join("webview");
            let _ = std::fs::create_dir_all(&wv_dir);
            builder = builder.data_directory(wv_dir);
        }
        match builder.build() {
            Ok(win) => {
                win.on_window_event(move |ev| {
                    if matches!(ev, WindowEvent::Destroyed | WindowEvent::CloseRequested { .. })
                        && !done_for_close.load(Ordering::Acquire)
                    {
                        let _ = tx_close.send(BridgeMsg::ClosedByUser);
                    }
                });
                let _ = build_tx.send(Ok(()));
            }
            Err(e) => {
                let _ = build_tx.send(Err(e.to_string()));
            }
        }
    });

    if !matches!(build_rx.recv_timeout(Duration::from_secs(5)), Ok(Ok(()))) {
        // Queue cleanup behind a slow main-thread build, even if it finishes after timeout.
        done_flag.store(true, Ordering::Release);
        destroy_webview(&app, &label);
        debug_log("EGS WebView2 window failed to create");
        return Some(empty_egs_value());
    }

    let started = Instant::now();
    let mut ready_seen = false;
    let mut cf_challenge_seen = false;
    let mut shown_for_manual = false;
    let mut scraped: Option<ScrapedPayload> = None;

    loop {
        let max_secs = if shown_for_manual {
            MANUAL_TIMEOUT_SECS
        } else {
            HIDDEN_TIMEOUT_SECS
        };
        if started.elapsed() >= Duration::from_secs(max_secs) {
            debug_log(&format!("EGS WebView2 lookup timed out after {max_secs}s"));
            if cf_challenge_seen {
                set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
            }
            break;
        }

        if !ready_seen
            && cf_challenge_seen
            && !shown_for_manual
            && started.elapsed() >= Duration::from_secs(MANUAL_FALLBACK_SHOW_SECS)
        {
            shown_for_manual = true;
            debug_log("EGS Cloudflare challenge still active after 8s; showing WebView2 for manual verification");
            let a = app.clone();
            let l = label.clone();
            let _ = app.run_on_main_thread(move || {
                if let Some(w) = a.get_webview_window(&l) {
                    let _ = w.set_skip_taskbar(false);
                    let _ = w.center();
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            });
        }

        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(BridgeMsg::Ready) => {
                ready_seen = true;
                if shown_for_manual {
                    let a = app.clone();
                    let l = label.clone();
                    let _ = app.run_on_main_thread(move || {
                        if let Some(w) = a.get_webview_window(&l) {
                            let _ = w.hide();
                        }
                    });
                }
            }
            Ok(BridgeMsg::CfChallenge) => {
                cf_challenge_seen = true;
            }
            Ok(BridgeMsg::ServerError(err_msg)) => {
                debug_log(&format!(
                    "EGS WebView2 received non-Cloudflare server error page (keeping window hidden): {err_msg}"
                ));
                break;
            }
            Ok(BridgeMsg::Done(payload_json)) => {
                done_flag.store(true, Ordering::Release);
                if let Ok(parsed) = serde_json::from_str::<ScrapedPayload>(&payload_json) {
                    if let Some(ref err) = parsed.error {
                        debug_log(&format!("EGS WebView2 scrape error: {err}"));
                    }
                    scraped = Some(parsed);
                }
                set_egs_blocked_until(0.0);
                break;
            }
            Ok(BridgeMsg::ClosedByUser) => {
                debug_log("EGS verification window closed by user");
                set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
                break;
            }
            Ok(BridgeMsg::Item(_)) | Ok(BridgeMsg::BatchDone) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    done_flag.store(true, Ordering::Release);
    destroy_webview(&app, &label);

    match scraped {
        Some(p) => {
            let val = format_scraped_value(&p);
            egs_cache_put(&cache_k, &val, p.matched);
            Some(val)
        }
        None => Some(empty_egs_value()),
    }
}

/// Reusable single hidden WebView2 session for batch EGS lookups.
/// Returns `None` if no Tauri `AppHandle` is initialized (headless unit tests).
pub fn fetch_batch_via_webview(
    items: &[EgsBatchItem],
    skip_if_blocked: bool,
    force_refresh: bool,
    cancel: Option<&AtomicBool>,
    on_item: Option<&(dyn Fn(usize, &Value) + Send + Sync)>,
) -> Option<HashMap<usize, Value>> {
    let app = APP_HANDLE.get()?.clone();
    let mut results: HashMap<usize, Value> = HashMap::with_capacity(items.len());
    if items.is_empty() {
        return Some(results);
    }

    struct PendingEntry {
        orig_index: usize,
        cache_key: String,
        js_task: EgsJsTask,
    }
    let mut pending: Vec<PendingEntry> = Vec::new();

    for item in items {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Some(results);
        }
        let eid = parse_egs_id(&item.egs_id);
        let queries = build_egs_queries(&item.titles);
        if eid.is_empty() && queries.is_empty() {
            let v = empty_egs_value();
            if let Some(cb) = on_item {
                cb(item.index, &v);
            }
            results.insert(item.index, v);
            continue;
        }
        let cache_k = egs_cache_key(&item.titles, &item.release_date, &eid);
        if !force_refresh {
            if let Some(cached) = egs_cache_get(&cache_k) {
                if egs_cached_entry_complete(&cached) {
                    if let Some(cb) = on_item {
                        cb(item.index, &cached);
                    }
                    results.insert(item.index, cached);
                    continue;
                }
            }
        }
        let task_idx = pending.len();
        pending.push(PendingEntry {
            orig_index: item.index,
            cache_key: cache_k,
            js_task: EgsJsTask {
                task_idx,
                target_names: item.titles.clone(),
                release_date: item.release_date.clone(),
                queries,
                explicit_egs_id: eid,
                has_r18_release: item.has_r18_release,
            },
        });
    }

    if pending.is_empty() {
        return Some(results);
    }

    if skip_if_blocked && monotonic_secs() < crate::ratings::egs_blocked_until() {
        for p in &pending {
            let v = empty_egs_value();
            if let Some(cb) = on_item {
                cb(p.orig_index, &v);
            }
            results.insert(p.orig_index, v);
        }
        return Some(results);
    }

    let _serial = SCRAPE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let js_tasks: Vec<EgsJsTask> = pending.iter().map(|p| p.js_task.clone()).collect();
    // Open ONE hidden WebView2 window on a valid kensaku.php search URL using the first queued
    // game's normalized query so Cloudflare clears AND task 0's search loads in one request.
    let initial_url_str = build_initial_egs_batch_url(&js_tasks);
    let Ok(initial_url) = tauri::Url::parse(&initial_url_str) else {
        for p in &pending {
            let v = empty_egs_value();
            if let Some(cb) = on_item {
                cb(p.orig_index, &v);
            }
            results.insert(p.orig_index, v);
        }
        return Some(results);
    };

    let init_js = build_egs_batch_scraper_script(&js_tasks, EGS_BATCH_DELAY_MS);
    let seq = WINDOW_COUNTER.fetch_add(1, Ordering::Relaxed);
    let label = format!("egs_batch_{seq}");

    let (tx, rx) = mpsc::channel::<BridgeMsg>();
    let tx_title = tx.clone();
    let tx_close = tx.clone();
    let done_flag = Arc::new(AtomicBool::new(false));
    let done_for_close = Arc::clone(&done_flag);

    let app_for_build = app.clone();
    let label_for_build = label.clone();
    let (build_tx, build_rx) = mpsc::channel::<Result<(), String>>();
    let _ = app.run_on_main_thread(move || {
        let mut builder = WebviewWindowBuilder::new(
            &app_for_build,
            &label_for_build,
            WebviewUrl::External(initial_url),
        )
        .title("ErogameScape")
        .inner_size(920.0, 680.0)
        .visible(false)
        .skip_taskbar(true)
        .focused(false)
        .initialization_script(&init_js)
        .on_document_title_changed(move |win, title| {
            if title == READY_TITLE_MARKER {
                let _ = win.hide();
                let _ = tx_title.send(BridgeMsg::Ready);
            } else if title == CF_CHALLENGE_MARKER || is_cf_challenge_title(&title) {
                let _ = tx_title.send(BridgeMsg::CfChallenge);
            } else if let Some(err_msg) = title.strip_prefix(SERVER_ERROR_TITLE_PREFIX) {
                let _ = win.hide();
                let _ = tx_title.send(BridgeMsg::ServerError(err_msg.to_string()));
            } else if title == BATCH_DONE_MARKER {
                let _ = win.hide();
                let _ = tx_title.send(BridgeMsg::BatchDone);
            } else if let Some(json_str) = title.strip_prefix(ITEM_TITLE_PREFIX) {
                let _ = tx_title.send(BridgeMsg::Item(json_str.to_string()));
            }
        });
        if std::env::var("HYGGER_DATA_DIR")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            let wv_dir = crate::core::APP_DIR.join("webview");
            let _ = std::fs::create_dir_all(&wv_dir);
            builder = builder.data_directory(wv_dir);
        }
        match builder.build() {
            Ok(win) => {
                win.on_window_event(move |ev| {
                    if matches!(ev, WindowEvent::Destroyed | WindowEvent::CloseRequested { .. })
                        && !done_for_close.load(Ordering::Acquire)
                    {
                        let _ = tx_close.send(BridgeMsg::ClosedByUser);
                    }
                });
                let _ = build_tx.send(Ok(()));
            }
            Err(e) => {
                let _ = build_tx.send(Err(e.to_string()));
            }
        }
    });

    if !matches!(build_rx.recv_timeout(Duration::from_secs(5)), Ok(Ok(()))) {
        // Queue cleanup behind a slow main-thread build, even if it finishes after timeout.
        done_flag.store(true, Ordering::Release);
        destroy_webview(&app, &label);
        debug_log("EGS batch WebView2 window failed to create");
        for p in &pending {
            let v = empty_egs_value();
            if let Some(cb) = on_item {
                cb(p.orig_index, &v);
            }
            results.insert(p.orig_index, v);
        }
        return Some(results);
    }

    let started = Instant::now();
    let mut last_activity = Instant::now();
    let mut ready_seen = false;
    let mut cf_challenge_seen = false;
    let mut shown_for_manual = false;

    loop {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            debug_log("EGS batch WebView2 cancelled");
            break;
        }

        if !ready_seen {
            let max_secs = if shown_for_manual {
                MANUAL_TIMEOUT_SECS
            } else {
                HIDDEN_TIMEOUT_SECS
            };
            if started.elapsed() >= Duration::from_secs(max_secs) {
                debug_log(&format!("EGS batch WebView2 clearance timed out after {max_secs}s"));
                if cf_challenge_seen {
                    set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
                }
                break;
            }
            if cf_challenge_seen
                && !shown_for_manual
                && started.elapsed() >= Duration::from_secs(MANUAL_FALLBACK_SHOW_SECS)
            {
                shown_for_manual = true;
                debug_log("EGS batch Cloudflare challenge still active after 8s; showing WebView2 for manual verification");
                let a = app.clone();
                let l = label.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Some(w) = a.get_webview_window(&l) {
                        let _ = w.set_skip_taskbar(false);
                        let _ = w.center();
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                });
            }
        } else if last_activity.elapsed() >= Duration::from_secs(25) {
            debug_log("EGS batch WebView2 stalled for 25s; aborting remaining items");
            break;
        }

        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(BridgeMsg::Ready) => {
                ready_seen = true;
                last_activity = Instant::now();
                set_egs_blocked_until(0.0);
                if shown_for_manual {
                    let a = app.clone();
                    let l = label.clone();
                    let _ = app.run_on_main_thread(move || {
                        if let Some(w) = a.get_webview_window(&l) {
                            let _ = w.hide();
                        }
                    });
                }
            }
            Ok(BridgeMsg::CfChallenge) => {
                cf_challenge_seen = true;
            }
            Ok(BridgeMsg::ServerError(err_msg)) => {
                debug_log(&format!(
                    "EGS batch WebView2 received non-Cloudflare server error page (keeping window hidden): {err_msg}"
                ));
                break;
            }
            Ok(BridgeMsg::Item(payload_json)) => {
                last_activity = Instant::now();
                if let Ok(item_res) = serde_json::from_str::<BatchItemPayload>(&payload_json) {
                    if item_res.cf_blocked {
                        debug_log("EGS batch hit Cloudflare mid-batch; pausing EGS with cooldown");
                        set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
                        break;
                    }
                    if let Some(ref err) = item_res.error {
                        debug_log(&format!("EGS batch item {} error: {err}", item_res.task_idx));
                    }
                    if let Some(entry) = pending.get(item_res.task_idx) {
                        let val = format_scraped_fields(
                            item_res.matched,
                            &item_res.egs_id,
                            &item_res.median,
                            &item_res.average,
                            &item_res.count,
                        );
                        egs_cache_put(&entry.cache_key, &val, item_res.matched);
                        if let Some(cb) = on_item {
                            cb(entry.orig_index, &val);
                        }
                        results.insert(entry.orig_index, val);
                    }
                }
            }
            Ok(BridgeMsg::BatchDone) => {
                done_flag.store(true, Ordering::Release);
                break;
            }
            Ok(BridgeMsg::ClosedByUser) => {
                debug_log("EGS batch verification window closed by user");
                set_egs_blocked_until(monotonic_secs() + EGS_COOLDOWN);
                break;
            }
            Ok(BridgeMsg::Done(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    done_flag.store(true, Ordering::Release);
    destroy_webview(&app, &label);

    // Fill any unprocessed pending items with empty so callers don't wait indefinitely
    for p in &pending {
        if !results.contains_key(&p.orig_index) {
            let v = empty_egs_value();
            if let Some(cb) = on_item {
                cb(p.orig_index, &v);
            }
            results.insert(p.orig_index, v);
        }
    }

    Some(results)
}
