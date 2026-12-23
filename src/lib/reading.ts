import { useEffect, useState, useSyncExternalStore } from "react";
import { listen } from "@tauri-apps/api/event";
import type { CountLanguage, GameEntry, HookAnalyticsSnapshot } from "../types";

const labels: Record<CountLanguage, string> = {
  jp: "JP", cn: "CN", zh_cn: "ZH-CN", zh_tw: "ZH-TW", en: "EN", unknown: "Unknown",
};

export function languageLabel(code?: CountLanguage) {
  return labels[code ?? "unknown"] ?? "Unknown";
}

export function readingKey(game?: GameEntry | null) {
  return game?.vndb_id?.trim() || game?.exe?.trim().toLowerCase() ||
    (game?.original || game?.title || "").trim();
}

export function useWordcountRevision(enabled: boolean) {
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    let alive = true;
    const stop = listen("wordcount://updated", () => {
      if (alive) setRevision(n => n + 1);
    });
    return () => {
      alive = false;
      void stop.then(unlisten => unlisten()).catch(() => {});
    };
  }, [enabled]);
  return revision;
}

// The always-mounted Text Hook page owns the sole analytics subscription.
// Only the hero needs to render alongside it on each accepted line.
let snapshot: HookAnalyticsSnapshot | null = null;
const listeners = new Set<() => void>();
function subscribe(callback: () => void) {
  listeners.add(callback);
  return () => { listeners.delete(callback); };
}

function readingVisibleEqual(a: HookAnalyticsSnapshot | null, b: HookAnalyticsSnapshot | null) {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.game_key === b.game_key &&
    a.session_total_chars === b.session_total_chars &&
    a.session_unique_chars === b.session_unique_chars &&
    a.session_skipped_lines === b.session_skipped_lines &&
    a.session_speed_cph === b.session_speed_cph &&
    a.session_speed_with_punct_cph === b.session_speed_with_punct_cph &&
    a.total_chars_read === b.total_chars_read &&
    a.unique_chars_read === b.unique_chars_read &&
    a.skipped_lines === b.skipped_lines &&
    a.overall_speed_cph === b.overall_speed_cph &&
    a.overall_speed_with_punct_cph === b.overall_speed_with_punct_cph &&
    a.skip_active === b.skip_active &&
    a.progress_mode === b.progress_mode &&
    a.progress_mode_explicit === b.progress_mode_explicit &&
    a.progress_language === b.progress_language &&
    a.target_chars === b.target_chars &&
    a.progress_percent === b.progress_percent &&
    a.estimated_remaining_seconds === b.estimated_remaining_seconds &&
    a.is_estimated === b.is_estimated
  );
}

export function publishReading(value: HookAnalyticsSnapshot | null) {
  if (readingVisibleEqual(snapshot, value)) return;
  snapshot = value;
  listeners.forEach(notify => notify());
}

export function useReading(key: string) {
  return useSyncExternalStore(subscribe, () => snapshot?.game_key === key ? snapshot : null);
}
