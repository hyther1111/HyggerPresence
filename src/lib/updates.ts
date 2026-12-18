import type { AppConfig } from "../types";

export const components = ["app", "lunahook", "wordcount"] as const;
export type Component = typeof components[number];
export type Tool = Exclude<Component, "app">;
export type Outcome = "installed" | "scheduled" | "hook" | "game" | "scan" | "blocked";
export interface Notice { current: string; latest: string; outcome?: Outcome }
export interface Preferences {
  check_on_startup: boolean;
  auto_update: boolean;
  skipped_version: string;
}

export function preferences(config: AppConfig, key: Component): Preferences {
  const raw = config.updates?.[key];
  return {
    check_on_startup: raw?.check_on_startup ?? (key !== "app" || config.auto_check !== false),
    auto_update: raw?.auto_update === true,
    skipped_version: raw?.skipped_version ?? (key === "app" ? config.skip_version ?? "" : ""),
  };
}

export function startup(p: Preferences) {
  return p.check_on_startup || p.auto_update;
}

function version(s: string) {
  return (s.match(/\d+/g) ?? []).map(Number).join(".").replace(/(\.0)+$/, "");
}

export function pendingUpdates(config: AppConfig, offers: Partial<Record<Component, Notice | null>>) {
  return components.filter(key => {
    const item = offers[key];
    return item?.current && item.outcome !== "installed" && item.outcome !== "scheduled" &&
      version(item.latest) !== version(preferences(config, key).skipped_version);
  });
}
