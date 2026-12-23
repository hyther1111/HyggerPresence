import { invoke } from "@tauri-apps/api/core";
import { md5Utf8 } from "./media";

export const colors = [
  "#e64980",
  "#f0a020",
  "#4d5bf0",
  "#2fa8f0",
  "#7ad1c8",
  "#c9a227",
  "#ef6b3a",
  "#e0413a",
  "#8f6fe8",
  "#3ba55d",
  "#d9d24a",
  "#4aa8d8",
  "#f06fb5",
  "#9b8cff",
];
export const presets: Record<string, string> = {
  "7d": "7 days",
  "30d": "30 days",
  "90d": "90 days",
  this_week: "This week",
  last_week: "Last week",
  this_month: "This month",
  last_month: "Last month",
  this_year: "This year",
  last_year: "Last year",
  all: "All time",
};
export type Range = { dayFrom: string; dayTo: string };
export type GameStat = {
  title: string;
  vndb_id: string;
  seconds: number;
  count: number;
  image?: string;
};
export type Session = { id: number; title: string; day: string; seconds: number; start_ts: number };
export type ConstituentSession = { id: number; day: string; start_ts: number; seconds: number };
export type VisualSessionRow = Session & {
  raw_ids: number[];
  parts: ConstituentSession[];
};
export type MergedSessionsPage = {
  rows: VisualSessionRow[];
  merged_count: number;
  raw_count: number;
};
export type Bar = { date: string; label: string; total: number; parts: [string, number][] };
export type Dashboard = Range & {
  label: string;
  days: number;
  monthly: boolean;
  seconds: number;
  sessions: number;
  mergedSessions?: number;
  rows: GameStat[];
  bars: Bar[];
  palette: Map<string, string>;
};
export type UiSave = (patch: Record<string, unknown>) => void;
export const localDay = (date = new Date()) =>
  [
    date.getFullYear(),
    String(date.getMonth() + 1).padStart(2, "0"),
    String(date.getDate()).padStart(2, "0"),
  ].join("-");
const iso = (date: Date) =>
  date.getUTCFullYear() < 1
    ? "0001-01-01"
    : date.getUTCFullYear() > 9999
      ? "9999-12-31"
      : date.toISOString().slice(0, 10);
const add = (day: string, n: number) => iso(new Date(Date.parse(day) + 86400000 * n));
export const span = (range: Range) =>
  Math.round((Date.parse(range.dayTo) - Date.parse(range.dayFrom)) / 86400000) + 1;
function months(day: string, n: number) {
  const d = new Date(day),
    value = d.getUTCDate();
  d.setUTCDate(1);
  d.setUTCMonth(d.getUTCMonth() + n + 1);
  d.setUTCDate(0);
  d.setUTCDate(Math.min(value, d.getUTCDate()));
  return iso(d);
}
export function shift(range: Range, key: string, step: number) {
  const move = (d: string) =>
    key.endsWith("_month")
      ? months(d, step)
      : key.endsWith("_year")
        ? months(d, 12 * step)
        : add(d, step * (key.endsWith("_week") ? 7 : span(range)));
  return { dayFrom: move(range.dayFrom), dayTo: move(range.dayTo) };
}
export function period(key: string, today: string, first: string, custom?: Range): Range {
  const week = add(today, -((new Date(today).getUTCDay() + 6) % 7)),
    month = today.slice(0, 7) + "-01",
    year = today.slice(0, 4) + "-01-01";
  switch (key) {
    case "custom":
      if (custom?.dayFrom && custom?.dayTo) return custom;
      break;
    case "all":
      return { dayFrom: first || "2000-01-01", dayTo: today };
    case "this_week":
      return { dayFrom: week, dayTo: today };
    case "last_week":
      return { dayFrom: add(week, -7), dayTo: add(week, -1) };
    case "this_month":
      return { dayFrom: month, dayTo: today };
    case "last_month":
      return { dayFrom: months(month, -1), dayTo: add(month, -1) };
    case "this_year":
      return { dayFrom: year, dayTo: today };
    case "last_year":
      return { dayFrom: months(year, -12), dayTo: add(year, -1) };
  }
  return { dayFrom: add(today, key === "7d" ? -6 : key === "90d" ? -89 : -29), dayTo: today };
}

export async function readStats(range: Range, mergeGapMinutes?: number) {
  const monthly = span(range) > 60;
  const totalArgs = mergeGapMinutes && mergeGapMinutes > 0
    ? { ...range, mergeGapMinutes }
    : range;
  const [total, rows, parts, buckets] = await Promise.all([
    invoke<{ seconds: number; sessions: number; merged_sessions?: number }>("stats_total_cmd", totalArgs),
    invoke<GameStat[]>("stats_by_game_cmd", { ...range, limit: -1 }),
    invoke<{ day: string; vn: string; seconds: number }[]>("stats_by_day_game_cmd", range),
    invoke<{ day?: string; month?: string; seconds: number }[]>(
      monthly ? "stats_by_month_cmd" : "stats_by_day_cmd",
      range,
    ),
  ]);
  const totals = new Map(buckets.map((b) => [b.month || b.day, b.seconds]));
  const key = (s: string) => (monthly ? s.slice(0, 7) : s);
  const groups = new Map<string, Map<string, number>>();
  for (const { day, vn, seconds } of parts) {
    const k = key(day),
      g = groups.get(k) || new Map<string, number>();
    g.set(vn, (g.get(vn) || 0) + seconds);
    groups.set(k, g);
  }
  const bars: Bar[] = [];
  // Include recorded months for very long ranges without allocating a bar for every empty month.
  const sparse = monthly && span(range) > 366 * 20;
  const dates: string[] = [];
  if (sparse) {
    for (const k of totals.keys()) if (k && (totals.get(k) || 0) > 0) dates.push(k + "-01");
    dates.sort();
  } else
    for (let d = monthly ? range.dayFrom.slice(0, 7) + "-01" : range.dayFrom; d <= range.dayTo; ) {
      dates.push(d);
      if (d === "9999-12-31" || (monthly && d.startsWith("9999-12"))) break;
      const next = monthly ? months(d, 1) : add(d, 1);
      if (next <= d) break;
      d = next;
    }
  for (const d of dates) {
    const k = key(d);
    bars.push({
      date: k,
      label: monthly ? k : d.slice(5),
      total: totals.get(k) || 0,
      parts: [...(groups.get(k) || [])].sort((a, b) => b[1] - a[1]),
    });
  }
  return {
    ...range,
    monthly,
    days: span(range),
    seconds: total.seconds,
    sessions: total.sessions,
    mergedSessions: total.merged_sessions,
    rows: rows.sort((a, b) => b.seconds - a.seconds),
    bars,
  };
}
// Overlay just the current title and bucket. Never mutate the cached SQLite result.
export function withPending(base: Awaited<ReturnType<typeof readStats>>, day: string,
  title: string, vndb_id: string, seconds: number) {
  if (!title || seconds <= 0 || day < base.dayFrom || day > base.dayTo) return base;
  const rows = base.rows.slice();
  const i = rows.findIndex(r => r.vndb_id ? r.vndb_id === vndb_id : r.title === title);
  if (i >= 0) rows[i] = { ...rows[i], seconds: rows[i].seconds + seconds };
  else rows.push({ title, vndb_id, seconds, count: 0 });
  rows.sort((a, b) => b.seconds - a.seconds);
  const date = base.monthly ? day.slice(0, 7) : day;
  const bars = base.bars.slice();
  const index = bars.findIndex(b => b.date === date);
  const bar = bars[index] ?? { date, label: base.monthly ? date : date.slice(5), total: 0, parts: [] };
  const parts = new Map(bar.parts);
  parts.set(title, (parts.get(title) || 0) + seconds);
  const changed = { ...bar, total: bar.total + seconds, parts: [...parts].sort((a,b) => b[1] - a[1]) };
  if (index >= 0) bars[index] = changed;
  else bars.push(changed);
  return { ...base, rows, bars, seconds: base.seconds + seconds };
}

export function chartColors(bars: Bar[], mode: string, custom: Record<string, string>, accent: string) {
  const result = new Map<string, string>();
  for (const bar of bars)
    for (const [key] of bar.parts) {
      if (result.has(key)) continue;
      const index = mode === "order" ? result.size : parseInt(md5Utf8(key).slice(0, 8), 16);
      result.set(
        key,
        mode === "accent"
          ? accent
          : (Object.hasOwn(custom, key) && custom[key]) || colors[index % colors.length],
      );
    }
  return result;
}
export function selectItems<T>(
  list: T[],
  current: T[],
  target: T,
  anchor: T | undefined,
  event: { ctrlKey: boolean; shiftKey: boolean },
) {
  const index = anchor == null ? -1 : list.indexOf(anchor),
    end = list.indexOf(target);
  if (event.shiftKey && index >= 0) return list.slice(Math.min(index, end), Math.max(index, end) + 1);
  return event.ctrlKey
    ? current.includes(target)
      ? current.filter((x) => x !== target)
      : [...current, target]
    : [target];
}

// ====================== ANNUAL READING HEATMAP & STREAKS ======================

export type HeatmapDay = { day: string; seconds: number };

export type HeatmapStats = {
  days: HeatmapDay[];
  current_streak: number;
  longest_streak: number;
  active_days: number;
  total_seconds: number;
  years: number[];
};

export type HeatmapCell = {
  date: string;
  seconds: number;
  level: 0 | 1 | 2 | 3 | 4;
  inRange: boolean;
};

export type HeatmapMonthLabel = {
  col: number;
  label: string;
};

export type HeatmapGrid = {
  weeks: HeatmapCell[][]; // columns of 7 rows (Sun=0..Sat=6)
  months: HeatmapMonthLabel[];
  dayFrom: string;
  dayTo: string;
};

const MONTH_SHORT = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** Compute `[dayFrom, dayTo]` for `"rolling"` (past 52 weeks ending `today`) or a calendar year (`"2026"`). */
export function heatmapRangeFor(selection: string, today: string): Range {
  if (/^\d{4}$/.test(selection)) {
    return { dayFrom: `${selection}-01-01`, dayTo: `${selection}-12-31` };
  }
  return { dayFrom: add(today, -364), dayTo: today };
}

/** Overlay uncommitted pending seconds for today onto cached `HeatmapStats` without mutating or querying SQLite. */
export function overlayHeatmapPending(
  base: HeatmapStats,
  today: string,
  dayFrom: string,
  dayTo: string,
  pendingSeconds: number,
): HeatmapStats {
  if (pendingSeconds <= 0) return base;
  const inWindow = today >= dayFrom && today <= dayTo;
  const days = base.days.slice();
  const idx = days.findIndex((d) => d.day === today);
  let activeDays = base.active_days;
  let currentStreak = base.current_streak;
  let longestStreak = base.longest_streak;
  const hadToday = idx >= 0 && days[idx].seconds > 0;

  if (inWindow) {
    if (idx >= 0) {
      days[idx] = { ...days[idx], seconds: days[idx].seconds + pendingSeconds };
    } else {
      days.push({ day: today, seconds: pendingSeconds });
      activeDays += 1;
    }
  }
  if (!hadToday) {
    const yesterday = add(today, -1);
    const hadYesterday = base.days.some((d) => d.day === yesterday && d.seconds > 0);
    currentStreak = hadYesterday ? Math.max(1, base.current_streak + 1) : Math.max(1, base.current_streak);
    longestStreak = Math.max(longestStreak, currentStreak);
  }
  return {
    ...base,
    days,
    active_days: activeDays,
    total_seconds: base.total_seconds + (inWindow ? pendingSeconds : 0),
    current_streak: currentStreak,
    longest_streak: longestStreak,
  };
}

/** Compute 3 quartile-inspired thresholds `[t1, t2, t3]` for 4 non-zero intensity buckets. */
export function computeHeatmapThresholds(days: HeatmapDay[]): [number, number, number] {
  const vals = days
    .map((d) => d.seconds)
    .filter((s) => Number.isFinite(s) && s > 0)
    .sort((a, b) => a - b);
  if (vals.length < 4) {
    return [1800, 5400, 10800]; // 30m, 1.5h, 3h
  }
  const q = (p: number) => vals[Math.min(vals.length - 1, Math.floor(p * (vals.length - 1)))];
  const t1 = Math.max(600, q(0.25));
  const t2 = Math.max(t1 + 600, q(0.5));
  const t3 = Math.max(t2 + 600, q(0.75));
  return [t1, t2, t3];
}

export function heatmapLevel(
  seconds: number,
  [t1, t2, t3]: [number, number, number],
): 0 | 1 | 2 | 3 | 4 {
  if (!Number.isFinite(seconds) || seconds <= 0) return 0;
  if (seconds < t1) return 1;
  if (seconds < t2) return 2;
  if (seconds < t3) return 3;
  return 4;
}

/** Build a GitHub-style Sunday-to-Saturday weekly grid spanning `[dayFrom, dayTo]`. */
export function buildHeatmapGrid(days: HeatmapDay[], dayFrom: string, dayTo: string): HeatmapGrid {
  const map = new Map<string, number>();
  for (const d of days) {
    if (d.seconds > 0) map.set(d.day, (map.get(d.day) || 0) + d.seconds);
  }
  const thresholds = computeHeatmapThresholds(days);

  // Align grid start to Sunday on or before dayFrom, end to Saturday on or after dayTo
  const startDow = new Date(dayFrom + "T00:00:00Z").getUTCDay();
  const endDow = new Date(dayTo + "T00:00:00Z").getUTCDay();
  const gridStart = add(dayFrom, -startDow);
  const gridEnd = add(dayTo, 6 - endDow);

  const weeks: HeatmapCell[][] = [];
  const months: HeatmapMonthLabel[] = [];
  let lastMonthKey = "";
  let cursor = gridStart;

  while (cursor <= gridEnd) {
    const col: HeatmapCell[] = [];
    const colIdx = weeks.length;
    for (let row = 0; row < 7; row++) {
      const inRange = cursor >= dayFrom && cursor <= dayTo;
      const secs = inRange ? map.get(cursor) || 0 : 0;
      if (inRange) {
        const mKey = cursor.slice(0, 7);
        const dayNum = parseInt(cursor.slice(8, 10), 10);
        if (mKey !== lastMonthKey && (dayNum <= 7 || colIdx === 0)) {
          const monthIdx = parseInt(cursor.slice(5, 7), 10) - 1;
          const prev = months[months.length - 1];
          if (!prev || colIdx - prev.col >= 3) {
            months.push({ col: colIdx, label: MONTH_SHORT[monthIdx] || "" });
          }
          lastMonthKey = mKey;
        }
      }
      col.push({
        date: cursor,
        seconds: secs,
        level: inRange ? heatmapLevel(secs, thresholds) : 0,
        inRange,
      });
      cursor = add(cursor, 1);
    }
    weeks.push(col);
    if (weeks.length > 56) break;
  }

  return { weeks, months, dayFrom, dayTo };
}
