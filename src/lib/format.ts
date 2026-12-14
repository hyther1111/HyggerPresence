/**
 * Exact 1:1 TypeScript ports of time formatting/parsing, game display helpers,
 * ratings formatting, and VNDB merge utilities from `hp2/core.py` & `hp2/ui.py`.
 */

import type { GameEntry, PresenceConfig, TemplateConfig } from "../types";

export const SMART_TIME_FORMAT =
  "{h?}{h}h {mm}m {ss}s{/h}{!h}{m?}{m}m {ss}s{/m}{!m}{s}s{/!m}{/!h}";
export const TIMEFORMAT = SMART_TIME_FORMAT;

export const IDLE_SECONDS_DEFAULT = 300;
export const IDLE_SECONDS_MIN = 10;
export const IDLE_SECONDS_MAX = 4 * 60 * 60; // 14400

export const DEFAULT_TEMPLATES: Record<"Reading" | "Paused" | "Idle", TemplateConfig> = {
  Reading: {
    name: "{title}",
    details: "{developer} | {year}",
    details_enabled: true,
    state_enabled: true,
    state: "{status} \u2022 Total {total_time}",
  },
  Paused: {
    name: "{title}",
    details: "{developer} | {year}",
    details_enabled: true,
    state_enabled: true,
    state: "{status} \u2022 Session {session_time} \u2022 Total {total_time}",
  },
  Idle: {
    name: "{title}",
    details: "{developer} | {year}",
    details_enabled: true,
    state_enabled: true,
    state: "{status} \u2022 Session {session_time} \u2022 Total {total_time}",
  },
};

export const DEFAULT_PRESENCE: Required<PresenceConfig> = {
  large_image_mode: "vndb",
  custom_large_image: "",
  large_text: "{title}",
  small_image_mode: "none",
  custom_small_image: "",
  small_text: "",
  show_timer: true,
  button_enabled: true,
  button_label: "View on VNDB",
  button_url: "https://vndb.org/{vndb}",
  session_time_format: TIMEFORMAT,
  total_time_format: TIMEFORMAT,
};

export const EMULATOR_LABELS: Record<string, string> = {
  vita3k: "Vita3K",
  ryujinx: "Ryujinx",
  eden: "Eden",
};

export const EMULATOR_CHOICES: ReadonlyArray<readonly [string, string]> = [
  ["", "None (PC game)"],
  ["vita3k", "Vita3K (PS Vita)"],
  ["ryujinx", "Ryujinx (Nintendo Switch)"],
  ["eden", "Eden (Nintendo Switch)"],
];

/**
 * Exact 1:1 port of `hp2/core.py:format_time()` & `src-tauri/src/core.rs:format_time()`.
 */
export function formatTime(seconds: number, fmt?: string | null): string {
  const total = Math.max(0, Math.floor(Number.isFinite(seconds) ? seconds : 0));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;

  const trimmed = (fmt ?? "").trim();
  let result = !trimmed || trimmed.toLowerCase() === "auto" ? SMART_TIME_FORMAT : trimmed;
  if (result === SMART_TIME_FORMAT) {
    if (!h && !m) return `${s}s`;
    const end = `${String(s).padStart(2, "0")}s`;
    return h ? `${h}h ${String(m).padStart(2, "0")}m ${end}` : `${m}m ${end}`;
  }

  // Inverse conditionals `{!h}...{/!h}`
  result = result.replace(/\{!h\}([\s\S]*?)\{\/!h\}/g, (_match, inner: string) => (h === 0 ? inner : ""));
  result = result.replace(/\{!m\}([\s\S]*?)\{\/!m\}/g, (_match, inner: string) => (m === 0 ? inner : ""));
  result = result.replace(/\{!s\}([\s\S]*?)\{\/!s\}/g, (_match, inner: string) => (s === 0 ? inner : ""));

  // Positive conditionals `{h?}...{/h}`
  result = result.replace(/\{h\?\}([\s\S]*?)\{\/h\}/g, (_match, inner: string) => (h > 0 ? inner : ""));
  result = result.replace(/\{m\?\}([\s\S]*?)\{\/m\}/g, (_match, inner: string) => (m > 0 ? inner : ""));
  result = result.replace(/\{s\?\}([\s\S]*?)\{\/s\}/g, (_match, inner: string) => (s > 0 ? inner : ""));

  const hh = String(h).padStart(2, "0");
  const mm = String(m).padStart(2, "0");
  const ss = String(s).padStart(2, "0");

  const tokens: Array<[string, string]> = [
    ["{hh:}", h > 0 ? `${hh}:` : ""],
    ["{h:}", h > 0 ? `${h}:` : ""],
    ["{mm:}", m > 0 ? `${mm}:` : ""],
    ["{m:}", m > 0 ? `${m}:` : ""],
    ["{ss:}", s > 0 ? `${ss}:` : ""],
    ["{s:}", s > 0 ? `${s}:` : ""],
    ["{hh}", hh],
    ["{mm}", mm],
    ["{ss}", ss],
    ["{h}", String(h)],
    ["{m}", String(m)],
    ["{s}", String(s)],
  ];

  for (const [tok, val] of tokens) {
    if (result.includes(tok)) {
      result = result.split(tok).join(val);
    }
  }
  return result;
}

/**
 * Exact 1:1 port of `hp2/core.py:parse_time_input()`.
 */
export function parseTimeInput(text: string): number {
  const cleaned = (text || "").trim().toLowerCase().replace(/\s+/g, "");
  if (!cleaned) return 0;
  if (/^\d+:\d{1,2}(:\d{1,2})?$/.test(cleaned)) {
    const parts = cleaned.split(":").map((p) => parseInt(p, 10));
    if (parts.length === 3) return parts[0] * 3600 + parts[1] * 60 + parts[2];
    if (parts.length === 2) return parts[0] * 60 + parts[1];
  }
  let total = 0;
  const re = /(\d+)([hms]?)/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(cleaned)) !== null) {
    if (!m[1]) continue;
    const num = parseInt(m[1], 10);
    const unit = m[2];
    if (unit === "h") total += num * 3600;
    else if (unit === "m") total += num * 60;
    else total += num;
  }
  return total;
}

/**
 * Exact 1:1 port of `hp2/ui.py:parse_route_time(text)`.
 * Returns null for empty or unreadable text (when non-empty text yields 0 without any digits).
 */
export function parseRouteTime(text: string): number | null {
  const trimmed = (text || "").trim();
  if (!trimmed) return null;
  if (!/\d/.test(trimmed)) return null;
  return parseTimeInput(trimmed);
}

/**
 * Exact 1:1 port of `hp2/ui.py:elapsed_stamp(seconds)`.
 * Discord's elapsed time: `2:58:34` once there is an hour, `12:34` below it.
 */
export function elapsedStamp(seconds: number): string {
  const secs = Math.max(0, Math.floor(Number.isFinite(seconds) ? seconds : 0));
  const hours = Math.floor(secs / 3600);
  const rest = secs % 3600;
  const mins = Math.floor(rest / 60);
  const rem = rest % 60;
  if (hours > 0) {
    return `${hours}:${String(mins).padStart(2, "0")}:${String(rem).padStart(2, "0")}`;
  }
  return `${mins}:${String(rem).padStart(2, "0")}`;
}

/** Format a Unix timestamp (seconds) as local `HH:MM:SS` with second precision. */
export function formatStartTime(unixSeconds: number | null | undefined): string {
  if (!unixSeconds || !Number.isFinite(unixSeconds) || unixSeconds <= 0) return "";
  const d = new Date(unixSeconds * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  return `${hh}:${mm}:${ss}`;
}

export function basename(filePath: string | undefined | null): string {
  const raw = (filePath || "").trim();
  if (!raw) return "";
  const parts = raw.split(/[\\/]/);
  return parts[parts.length - 1] || raw;
}

export function emulatorKeyFromExe(exePath: string | undefined | null): string {
  const base = basename(exePath).toLowerCase();
  if (!base) return "";
  if (base === "vita3k.exe") return "vita3k";
  if ((base.startsWith("ryujinx") || base.startsWith("ryubing")) && base.endsWith(".exe")) {
    if (!base.includes("updater") && !base.includes("room")) return "ryujinx";
  }
  if (base.startsWith("eden") && base.endsWith(".exe")) {
    if (!base.includes("updater") && !base.includes("room")) return "eden";
  }
  return "";
}

export function entryEmulatorKey(game: GameEntry | null | undefined): string {
  if (!game) return "";
  const explicit = (game.emulator || "").trim().toLowerCase();
  if (explicit) return explicit;
  return emulatorKeyFromExe(game.exe);
}

export function isEmulatorEntry(game: GameEntry | null | undefined): boolean {
  return Boolean(entryEmulatorKey(game));
}

export function executableCellText(game: GameEntry, tr: (s: string) => string): string {
  if (isEmulatorEntry(game)) {
    const key = entryEmulatorKey(game);
    const label = EMULATOR_LABELS[key] || tr("Emulator");
    const tid = (game.emulator_title_id || "").trim();
    return tid ? `${label} \u00b7 ${tid}` : label;
  }
  const rawExe = (game.exe || "").trim();
  return rawExe ? basename(rawExe) : tr("Not linked");
}

export function displayGameTitle(
  game: GameEntry,
  titleMode?: string | null,
): string {
  if (titleMode === "romanized") {
    const rom = (game.romanized || "").trim();
    if (rom) return rom;
  }
  return (game.original || game.title || "").trim();
}

export function statsKey(game: GameEntry): string {
  return (
    (game.vndb_id || "").trim() ||
    (game.original || game.title || "").trim()
  );
}

export interface DetectionRatingLine {
  site: "vndb" | "bangumi" | "egs";
  label: string;
  score: string;
  meta: string;
  text: string;
  url: string | null;
  tooltip: string;
}

function cleanRatingVal(val: unknown): string {
  const s = String(val ?? "").trim();
  if (!s || s === "N/A" || s === "null" || s === "undefined") return "";
  return s;
}

/** Format vote count with thousand separators (e.g. `1234` -> `"1,234"`). */
export function formatVoteCount(val: unknown): string {
  const raw = cleanRatingVal(val);
  if (!raw) return "";
  const digits = raw.replace(/,/g, "");
  if (/^\d+$/.test(digits)) {
    const n = Number(digits);
    if (Number.isFinite(n) && n > 0) {
      return n.toLocaleString("en-US");
    }
    return "";
  }
  return raw;
}

function joinRatingMeta(rank: string, votes: string, tr: (s: string) => string): string {
  const parts: string[] = [];
  if (rank) parts.push(rank);
  if (votes) parts.push(fmtTr(tr("%s votes"), votes));
  return parts.length > 0 ? `(${parts.join(" \u00b7 ")})` : "";
}

/**
 * Multi-line structured rating rows for `DetectionPage` with columnar alignment,
 * rank before votes, and clickable site links:
 * - VNDB: `VNDB (Weighted / Average)` | `7.50 / 7.50` | `(#1370 · 1,234 votes)`
 * - Bangumi: `Bangumi` | `6.8` | `(#4436 · 512 votes)`
 * - ErogameScape: `ErogameScape (Median / Average)` | `70 / 67` | `(73 votes)` (or `N/A`)
 */
export function buildDetectionRatingLines(
  game: GameEntry | null | undefined,
  tr: (s: string) => string = (s) => s,
): DetectionRatingLine[] {
  if (!game) return [];
  const lines: DetectionRatingLine[] = [];

  // Line 1: VNDB
  const vnW = cleanRatingVal(game.rating_weighted);
  const vnA = cleanRatingVal(game.rating_average);
  const vnRank = cleanRatingVal(game.vndb_rank);
  const vnVotes = formatVoteCount(game.vndb_votes);
  const vnId = (game.vndb_id || "").trim();
  if (vnW || vnA || vnRank || vnVotes) {
    const score = vnW && vnA ? `${vnW} / ${vnA}` : vnW || vnA || "N/A";
    const label = vnW && vnA ? tr("VNDB (Weighted / Average)") : "VNDB";
    const meta = joinRatingMeta(vnRank, vnVotes, tr);
    lines.push({
      site: "vndb",
      label,
      score,
      meta,
      text: [label, score, meta].filter(Boolean).join(" "),
      url: vnId ? `https://vndb.org/${vnId}` : null,
      tooltip: vnId ? `https://vndb.org/${vnId}` : "VNDB",
    });
  }

  // Line 2: Bangumi
  const bgmScore = cleanRatingVal(game.bangumi_rating);
  const bgmRank = cleanRatingVal(game.bangumi_rank);
  const bgmVotes = formatVoteCount(game.bangumi_votes);
  const bgmId = (game.bangumi_id || "").trim();
  const bgmUrl =
    (game.bangumi_url || "").trim() || (bgmId ? `https://bgm.tv/subject/${bgmId}` : "");
  if (bgmScore || bgmRank || bgmVotes) {
    const label = "Bangumi";
    const score = bgmScore || "N/A";
    const meta = joinRatingMeta(bgmRank, bgmVotes, tr);
    lines.push({
      site: "bangumi",
      label,
      score,
      meta,
      text: [label, score, meta].filter(Boolean).join(" "),
      url: bgmUrl || null,
      tooltip: bgmUrl || "Bangumi",
    });
  }

  // Line 3: ErogameScape
  const egsMed = cleanRatingVal(game.egs_median);
  const egsAvg = cleanRatingVal(game.egs_average);
  const egsVotes = formatVoteCount(game.egs_votes);
  const egsId = (game.egs_id || "").trim();
  const egsUrl = egsId
    ? `https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=${egsId}`
    : null;
  if (egsMed || egsAvg) {
    const label = tr("ErogameScape (Median / Average)");
    const score = `${egsMed || "N/A"} / ${egsAvg || "N/A"}`;
    const meta = egsVotes ? `(${fmtTr(tr("%s votes"), egsVotes)})` : "";
    lines.push({
      site: "egs",
      label,
      score,
      meta,
      text: [label, score, meta].filter(Boolean).join(" "),
      url: egsUrl,
      tooltip: egsUrl || "ErogameScape",
    });
  } else if (lines.length > 0 || egsId) {
    const label = "ErogameScape";
    const score = "N/A";
    lines.push({
      site: "egs",
      label,
      score,
      meta: "",
      text: `${label} ${score}`,
      url: egsUrl,
      tooltip: egsUrl || "ErogameScape",
    });
  }

  return lines;
}

export function formatRatingsSummary(game: GameEntry | null | undefined): string {
  if (!game) return "";
  const parts: string[] = [];
  const vnScore = String(game.rating_weighted || game.rating_average || "N/A");
  const vnRank = String(game.vndb_rank || "N/A");
  if (vnScore !== "N/A" || vnRank !== "N/A") {
    parts.push(vnRank !== "N/A" ? `VNDB ${vnScore} (${vnRank})` : `VNDB ${vnScore}`);
  }
  const bgmScore = String(game.bangumi_rating || "N/A");
  const bgmRank = String(game.bangumi_rank || "N/A");
  if (bgmScore !== "N/A" || bgmRank !== "N/A") {
    parts.push(bgmRank !== "N/A" ? `Bangumi ${bgmScore} (${bgmRank})` : `Bangumi ${bgmScore}`);
  }
  const egsMed = String(game.egs_median || "N/A");
  const egsRank = String(game.egs_rank || "N/A");
  if (egsMed !== "N/A" || egsRank !== "N/A") {
    parts.push(egsRank !== "N/A" ? `EGS ${egsMed} (${egsRank})` : `EGS ${egsMed}`);
  } else if (game.bangumi_rating || game.rating_average) {
    parts.push("EGS N/A");
  }
  return parts.join("  \u00b7  ");
}

export interface SiteLinkEntry {
  site: "vndb" | "bangumi" | "egs";
  label: string;
  url: string | null;
  matched: boolean;
  tooltip: string;
}

/** Build direct or search URLs for VNDB, Bangumi, and ErogameScape for a game. */
export function buildViewOnSites(
  game: GameEntry | null | undefined,
  tr: (s: string) => string = (s) => s,
): SiteLinkEntry[] {
  const title = (game?.original || game?.title || game?.romanized || "").trim();
  const encoded = title ? encodeURIComponent(title) : "";

  const vnId = (game?.vndb_id || "").trim();
  const vnDirect = vnId ? `https://vndb.org/${vnId}` : null;
  const vnSearch = !vnDirect && encoded ? `https://vndb.org/v?sq=${encoded}` : null;

  const bgmId = (game?.bangumi_id || "").trim();
  const bgmUrlRaw = (game?.bangumi_url || "").trim();
  const bgmDirect = bgmUrlRaw || (bgmId ? `https://bgm.tv/subject/${bgmId}` : null);
  const bgmSearch =
    !bgmDirect && encoded ? `https://bgm.tv/subject_search/${encoded}?cat=4` : null;

  const egsId = (game?.egs_id || "").trim();
  const egsDirect = egsId
    ? `https://erogamescape.org/~ap2/ero/toukei_kaiseki/game.php?game=${egsId}`
    : null;
  const egsSearch =
    !egsDirect && encoded
      ? `https://erogamescape.org/~ap2/ero/toukei_kaiseki/kensaku.php?category=game&word_category=name&word=${encoded}&mode=normal`
      : null;

  return [
    {
      site: "vndb",
      label: vnDirect ? "VNDB" : vnSearch ? tr("VNDB (Search)") : "VNDB",
      url: vnDirect || vnSearch,
      matched: Boolean(vnDirect),
      tooltip: vnDirect || vnSearch || tr("No VNDB ID or title available"),
    },
    {
      site: "bangumi",
      label: bgmDirect ? "Bangumi" : bgmSearch ? tr("Bangumi (Search)") : "Bangumi",
      url: bgmDirect || bgmSearch,
      matched: Boolean(bgmDirect),
      tooltip: bgmDirect || bgmSearch || tr("No Bangumi ID or title available"),
    },
    {
      site: "egs",
      label: egsDirect ? "ErogameScape" : egsSearch ? tr("ErogameScape (Search)") : "ErogameScape",
      url: egsDirect || egsSearch,
      matched: Boolean(egsDirect),
      tooltip: egsDirect || egsSearch || tr("No ErogameScape ID or title available"),
    },
  ];
}

const VNDB_FIELDS = [
  "title",
  "original",
  "romanized",
  "developer",
  "year",
  "rating_average",
  "rating_weighted",
] as const;

const RATING_FIELDS = [
  "vndb_rank",
  "vndb_popularity",
  "vndb_votes",
  "bangumi_id",
  "bangumi_checked_id",
  "bangumi_url",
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
] as const;

/** Exact 1:1 port of `hp2/ui.py:merge_vndb(game, info)`. */
export function mergeVndb(game: GameEntry, info: Record<string, unknown> | null | undefined): boolean {
  if (!info) return false;
  let changed = false;
  for (const key of VNDB_FIELDS) {
    const val = info[key];
    if (val === undefined || val === null || val === "") continue;
    if (val === "N/A" && game[key] !== undefined && game[key] !== null && game[key] !== "" && game[key] !== "N/A") {
      continue;
    }
    if (String(game[key] ?? "") !== String(val)) {
      game[key] = val as string;
      changed = true;
    }
  }
  const hasFreshBgmSubject = Boolean(String(info.bangumi_id ?? "").trim());
  for (const key of RATING_FIELDS) {
    const val = info[key];
    // A list sync returns "" for a removed vote. Metadata-only responses omit the field.
    if (val == null || (val === "" && key !== "vndb_vote")) continue;
    const authoritativeBgmStat =
      hasFreshBgmSubject &&
      (key === "bangumi_rating" || key === "bangumi_rank" || key === "bangumi_votes");
    if (
      val === "N/A" &&
      !authoritativeBgmStat &&
      game[key] !== undefined &&
      game[key] !== null &&
      game[key] !== "" &&
      game[key] !== "N/A"
    ) {
      continue;
    }
    if (
      (key === "length_minutes" || key === "length_votes") &&
      String(val) === "0" &&
      Number(game[key]) > 0
    ) {
      continue;
    }
    if (String(game[key] ?? "") !== String(val)) {
      game[key] = String(val);
      changed = true;
    }
  }
  const labels = info.vndb_labels;
  if (Array.isArray(labels)) {
    const next = labels.map(String);
    const prev = Array.isArray(game.vndb_labels) ? game.vndb_labels.map(String) : [];
    if (JSON.stringify(prev) !== JSON.stringify(next)) {
      game.vndb_labels = next;
      changed = true;
    }
  }
  return changed;
}

/** Stable identity key for matching a game across engine snapshots and library rows. */
export function gameIdentityKey(game: GameEntry | null | undefined): string {
  if (!game) return "";
  const exe = (game.exe || "").trim().toLowerCase();
  const vid = (game.vndb_id || "").trim().toLowerCase();
  const tid = (game.emulator_title_id || "").trim().toLowerCase();
  const title = (game.original || game.title || "").trim().toLowerCase();
  return `${exe}||${vid}||${tid}||${title}`;
}

export function isSameGame(a: GameEntry | null | undefined, b: GameEntry | null | undefined): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const ea = (a.exe || "").trim().toLowerCase();
  const eb = (b.exe || "").trim().toLowerCase();
  const ta = (a.emulator_title_id || "").trim().toLowerCase();
  const tb = (b.emulator_title_id || "").trim().toLowerCase();
  if (ea && eb && ea === eb) {
    if (ta || tb) return ta === tb;
    return true;
  }
  const va = (a.vndb_id || "").trim().toLowerCase();
  const vb = (b.vndb_id || "").trim().toLowerCase();
  if (va && vb && va === vb) return true;
  const na = (a.original || a.title || "").trim().toLowerCase();
  const nb = (b.original || b.title || "").trim().toLowerCase();
  return Boolean(na && nb && na === nb && !ea && !eb);
}

/**
 * Apply a chosen cover URL or local uncropped image path onto a game while preserving any
 * remote `vndb_image` URL as fallback. When `customCoverUrl` is supplied (1:1 square artwork
 * verified by the uploader), it is stored on `custom_cover_url` strictly for Discord RPC
 * while `game.image` keeps the full uncropped cover for the app UI.
 * Passing an empty `nextCover` resets to `vndb_image` (if known) and clears `custom_cover_url`.
 */
export function applyGameCover(
  game: GameEntry,
  nextCover: string,
  customCoverUrl?: string,
): GameEntry {
  const trimmed = (nextCover || "").trim();
  const isHttp = (s: string | undefined) => /^https?:\/\//i.test((s || "").trim());
  const remoteCustom = isHttp(customCoverUrl) ? customCoverUrl!.trim() : "";
  if (!trimmed) {
    const fallback = isHttp(game.vndb_image) ? game.vndb_image!.trim() : "";
    return { ...game, image: fallback || game.image, custom_cover_url: "" };
  }
  if (isHttp(trimmed)) {
    return {
      ...game,
      image: trimmed,
      vndb_image: trimmed,
      custom_cover_url: remoteCustom,
    };
  }
  // Local uncropped app cover: preserve existing remote VNDB URL as fallback and store 1:1 Discord URL if uploaded
  const preservedVndb = isHttp(game.vndb_image)
    ? game.vndb_image!.trim()
    : isHttp(game.image)
      ? game.image!.trim()
      : "";
  return {
    ...game,
    image: trimmed,
    ...(preservedVndb ? { vndb_image: preservedVndb } : {}),
    custom_cover_url: remoteCustom,
  };
}

/** Python-style `%s` / `%d` / `%.1f` replacement helper for locale strings. */
export function fmtTr(template: string, ...args: Array<string | number>): string {
  let idx = 0;
  return template.replace(/%(?:\.(\d+))?[sdf]/g, (match, prec?: string) => {
    if (idx >= args.length) return match;
    const val = args[idx++];
    if (match.endsWith("f") && typeof val === "number") {
      return val.toFixed(prec ? parseInt(prec, 10) : 1);
    }
    return String(val);
  });
}
