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
    const stop = listen("wordcount://updated", () => setRevision(n => n + 1));
    return () => { void stop.then(unlisten => unlisten()).catch(() => {}); };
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

export function publishReading(value: HookAnalyticsSnapshot | null) {
  if (value === snapshot) return;
  snapshot = value;
  listeners.forEach(notify => notify());
}

export function useReading(key: string) {
  return useSyncExternalStore(subscribe, () => snapshot?.game_key === key ? snapshot : null);
}
