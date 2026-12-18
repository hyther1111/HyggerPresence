import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";

const tools = ["lunahook", "wordcount"] as const;
type Tool = typeof tools[number];
const names = { lunahook: "LunaHook", wordcount: "vn-wordcount" };
interface Notice { current: string; latest: string; dismissed: boolean }
type Notices = Partial<Record<Tool, Notice | null>>;

export function useToolChecks(enabled: boolean) {
  const [notices, setNotices] = useState<Notices>({});
  // A delayed startup reply must never restore an already updated badge.
  const sequence = useRef({ lunahook: 0, wordcount: 0 });
  const check = useCallback(async (tool: Tool, manual = true) => {
    const id = ++sequence.current[tool];
    const result = await invoke<Notice | null>("check_tool_update", { tool, manual });
    if (id === sequence.current[tool]) {
      setNotices(old => ({ ...old, [tool]: result }));
    }
    return result;
  }, []);
  const clear = useCallback((tool: Tool) => {
    sequence.current[tool]++;
    setNotices(old => ({ ...old, [tool]: null }));
  }, []);
  const dismiss = useCallback(async (tool: Tool, version: string) => {
    await invoke("dismiss_tool_update", { tool, version });
    setNotices(old => old[tool]?.latest === version
      ? { ...old, [tool]: { ...old[tool]!, dismissed: true } } : old);
  }, []);

  useEffect(() => {
    if (!enabled) return;
    const timer = window.setTimeout(() => {
      for (const tool of tools) void check(tool, false).catch(() => {});
    }, 4000);
    return () => window.clearTimeout(timer);
  }, [enabled, check]);

  return useMemo(() => ({
    notices, check, clear, dismiss,
    pending: tools.filter(tool => notices[tool] && !notices[tool]?.dismissed),
  }), [notices, check, clear, dismiss]);
}

export const ToolUpdates = createContext<ReturnType<typeof useToolChecks> | null>(null);
export function useToolUpdates() {
  const value = useContext(ToolUpdates);
  if (!value) throw new Error("Missing tool updates provider");
  return value;
}

export function ToolBadge({ tool }: { tool: Tool }) {
  const { notices } = useToolUpdates();
  const item = notices[tool];
  if (!item) return null;
  return <span className="tool-badge">{item.current} → {item.latest}</span>;
}

export function ToolBanner({ open, onError }: { open: () => void; onError: (error: string) => void }) {
  const { tr } = useI18n();
  const { notices, pending, dismiss } = useToolUpdates();
  if (!pending.length) return null;
  return (
    <div className="row tool-banner" role="status">
      <strong>{tr("Tool updates")}</strong>
      {pending.map(tool => {
        const version = notices[tool]!.latest;
        return <span className="row" key={tool}>
          {names[tool]} {version}
          <button type="button" className="tool-dismiss" title={tr("Dismiss")}
            aria-label={tr("Dismiss") + " " + names[tool] + " " + version}
            onClick={() => void dismiss(tool, version).catch(e => onError(String(e)))}>
            {tr("Dismiss")}
          </button>
        </span>;
      })}
      <button type="button" className="btn" onClick={open}>{tr("Open Settings")}</button>
    </div>
  );
}
