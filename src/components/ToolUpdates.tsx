import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import { fmtTr } from "../lib/format";
import { components, pendingUpdates, preferences, startup } from "../lib/updates";
import type { Component, Notice, Preferences, Tool } from "../lib/updates";
import type { AppConfig, RuntimeInstallStatus, TextHookSnapshot, UpdateReleaseInfo } from "../types";

const names = { app: "Hygger Presence", lunahook: "LunaHook", wordcount: "VN Wordcount Engine (vn-wordcount)" };
const footers = {
  app: "Updating replaces this .exe in place; games.json, config.json and stats.db are kept.",
  lunahook: "Updates the LunaHook runtime in AppData without restarting. Updates wait while Text Hook is attached.",
  wordcount: "Updates the scanner in AppData without restarting. Cached word counts are kept.",
};
const outcomes = {
  game: "Update deferred while a game is being tracked.",
  hook: "Update deferred while Text Hook is attached or busy.",
  scan: "Update deferred while a word count scan is running.",
  blocked: "Automatic installation unavailable. Update manually.",
  scheduled: "The update will be installed when you close Hygger Presence.",
  installed: "Installation complete",
};
type Status = { installed: boolean; version?: string | null; supported_engines_count?: number };
const hookStatus = (s: RuntimeInstallStatus): Status =>
  s.status === "installed" ? { installed: true, version: s.version } : { installed: false };

export function useToolChecks(
  current: string | undefined, config: AppConfig,
  save: (key: Component, patch: Partial<Preferences>) => void,
) {
  const [info, setInfo] = useState<UpdateReleaseInfo | null>(null);
  const [offers, setOffers] = useState<Partial<Record<Component, Notice | null>>>({});
  const [busy, setBusy] = useState<Partial<Record<Component, string>>>({});
  const [messages, setMessages] = useState<Partial<Record<Component, string>>>({});
  const [local, setLocal] = useState<Partial<Record<Tool, Status>>>({});
  const sequence = useRef({ app: 0, lunahook: 0, wordcount: 0 });
  // Checking release metadata must not invalidate a simultaneous local status read.
  const statusSequence = useRef({ lunahook: 0, wordcount: 0 });
  const latest = useRef(config);
  latest.current = config;

  const refresh = useCallback(async (tool: Tool) => {
    const id = ++statusSequence.current[tool];
    try {
      const status = tool === "lunahook"
        ? hookStatus(await invoke<RuntimeInstallStatus>("texthook_refresh_status_cmd"))
        : await invoke<Status>("wordcount_get_status");
      if (!status) throw Error();
      if (id === statusSequence.current[tool]) {
        setLocal(old => ({ ...old, [tool]: status }));
        setMessages(old => old[tool] === "Could not read installation status." ? { ...old, [tool]: "" } : old);
      }
    } catch {
      if (id === statusSequence.current[tool]) setMessages(old => ({ ...old, [tool]: "Could not read installation status." }));
    }
  }, []);

  const clear = useCallback((key: Component) => {
    sequence.current[key]++;
    setOffers(old => ({ ...old, [key]: null }));
    setMessages(old => ({ ...old, [key]: "" }));
    setBusy(old => ({ ...old, [key]: "" }));
    if (key === "app") setInfo(null);
    else void refresh(key);
  }, [refresh]);

  const check = useCallback(async (key: Component, manual = true) => {
    const id = ++sequence.current[key];
    setBusy(old => ({ ...old, [key]: "Checking…" }));
    setMessages(old => ({ ...old, [key]: "" }));
    try {
      let offer: Notice | null = null;
      let release: UpdateReleaseInfo | undefined;
      if (key === "app") {
        release = await invoke<UpdateReleaseInfo>("updater_check_cmd", { automatic: !manual });
        if (id !== sequence.current[key]) return;
        if (release.status !== "ok" && release.status !== "no-release") throw Error();
        setInfo(release);
        if (release.is_newer && release.version) {
          offer = { current: current!, latest: release.version, outcome: release.outcome };
        }
      } else {
        offer = await invoke<Notice | null>("check_tool_update", { tool: key, manual });
        if (id !== sequence.current[key]) return;
        if (offer?.outcome === "installed" || manual) void refresh(key);
      }
      setOffers(old => ({ ...old, [key]: offer }));
      const message = offer?.outcome ? outcomes[offer.outcome] :
        !manual ? "" : release?.status === "no-release" ? "No releases found yet." :
        offer ? "Version %s is available." : "Up to date";
      setMessages(old => ({ ...old, [key]: message }));
      return release;
    } catch {
      if (manual && id === sequence.current[key]) {
        setMessages(old => ({ ...old, [key]: "Could not check for updates." }));
      }
    } finally {
      if (id === sequence.current[key]) setBusy(old => ({ ...old, [key]: "" }));
    }
  }, [current, refresh]);

  useEffect(() => {
    if (!current) return;
    const timers = components.map(key => window.setTimeout(() => {
      if (!sequence.current[key] && startup(preferences(latest.current, key))) void check(key, false);
    }, key === "app" ? 2500 : 4000));
    return () => timers.forEach(window.clearTimeout);
  }, [check, current]);

  const install = useCallback(async (key: Tool) => {
    sequence.current[key]++;
    setBusy(old => ({ ...old, [key]: "Installing…" }));
    setMessages(old => ({ ...old, [key]: "" }));
    try {
      const result = key === "lunahook"
        ? hookStatus((await invoke<TextHookSnapshot>("texthook_install_runtime_cmd")).install_status)
        : await invoke<Status>("wordcount_install_or_update");
      if (!result.installed) throw Error();
      statusSequence.current[key]++;
      setLocal(old => ({ ...old, [key]: result }));
      setOffers(old => ({ ...old, [key]: null }));
      setMessages(old => ({ ...old, [key]: "Installation complete" }));
    } catch (e) {
      const message = e === "hook" || e === "scan" ? outcomes[e] : "Could not install the update.";
      setMessages(old => ({ ...old, [key]: message }));
    } finally {
      setBusy(old => ({ ...old, [key]: "" }));
    }
  }, []);

  const pending = useMemo(() => pendingUpdates(config, offers), [config, offers]);

  return useMemo(() => ({
    offers, pending, config, save, info, busy,
    messages, local, current, check, clear, refresh, install,
  }), [offers, pending, config, save, info, busy, messages, local, current, check, clear, refresh, install]);
}

export const ToolUpdates = createContext<ReturnType<typeof useToolChecks> | null>(null);
export function useToolUpdates() {
  const value = useContext(ToolUpdates);
  if (!value) throw new Error("Missing tool updates provider");
  return value;
}

export function ToolBadge({ tool }: { tool: Component }) {
  const { offers, pending } = useToolUpdates();
  const item = offers[tool];
  if (!item || !pending.includes(tool)) return null;
  return <span className="tool-badge">{item.current} → {item.latest}</span>;
}

export function ToolBanner({ open }: { open: () => void }) {
  const { tr } = useI18n();
  const { offers, pending, save } = useToolUpdates();
  if (!pending.length) return null;
  return (
    <div className="row tool-banner" role="status">
      <strong>{tr("Tool updates")}</strong>
      {pending.map(tool => {
        const version = offers[tool]!.latest;
        const name = tr(tool === "wordcount" ? "vn-wordcount" : names[tool]);
        return <span className="row" key={tool}>
          {name} {version}
          <button type="button" className="tool-dismiss" title={tr("Dismiss")}
            aria-label={tr("Dismiss") + " " + name + " " + version}
            onClick={() => save(tool, { skipped_version: version })}>
            {tr("Dismiss")}
          </button>
        </span>;
      })}
      <button type="button" className="btn" onClick={open}>{tr("Open Settings")}</button>
    </div>
  );
}

export function UpdateCards({ checkApp, installApp, downloading, children }: {
  checkApp: () => void; installApp: () => void; downloading: boolean; children: React.ReactNode;
}) {
  const { tr } = useI18n();
  const { config, offers, pending, current, local, busy, messages, save, refresh, check, install } = useToolUpdates();
  useEffect(() => {
    void refresh("lunahook");
    void refresh("wordcount");
  }, [refresh]);

  return <div className="settings-scroll-body" id="tool-settings">
    {components.map(key => {
      const prefs = preferences(config, key);
      const status: Status | undefined = key === "app" ? { installed: true, version: current } : local[key];
      const offer = offers[key];
      const disabled = !!busy[key] || (key === "app" && (downloading || offer?.outcome === "scheduled"));
      const message = messages[key];
      return <section key={key} className="card settings-field-group update-card" data-component={key}>
        <div className="row">
          <strong>{tr(names[key])}</strong>
          {pending.includes(key) ? <ToolBadge tool={key} /> :
            <span className="pill">{!status ? tr(message ? "Error" : "Loading…") :
              status.installed ? status.version || tr("Installed") : tr("Not installed")}</span>}
          {status?.installed && status.supported_engines_count != null &&
            <span className="sub">{fmtTr(tr("%d supported engines"), status.supported_engines_count)}</span>}
        </div>
        <div className="row">
          {(["check_on_startup", "auto_update"] as const).map(field =>
            <label className="checkbox-label" key={field}>
              <input type="checkbox" className="checkbox" checked={prefs[field]}
                title={field === "auto_update" ? tr("Auto-update") : undefined}
                onChange={e => save(key, { [field]: e.target.checked })} />
              <span>{tr(field === "auto_update" ? "Automatically install updates" : "Check for updates when the app starts")}</span>
            </label>)}
        </div>
        <div className="help">{fmtTr(tr("Skipped version: %s"), prefs.skipped_version || tr("none"))}</div>
        <div className="row">
          <button type="button" className="btn" disabled={disabled}
            onClick={() => key === "app" ? checkApp() : void check(key)}>{tr(busy[key] === "Checking…" ? "Checking…" : "Check now")}</button>
          <button type="button" className="btn" disabled={disabled || !status || (status.installed && (!offer?.current || offer.outcome === "installed"))}
            onClick={() => key === "app" ? installApp() : void install(key)}>
            {tr(busy[key] === "Installing…" ? "Installing…" : status?.installed === false ? "Install now" : "Update now")}
          </button>
          <button type="button" className="btn" disabled={!prefs.skipped_version}
            onClick={() => save(key, { skipped_version: "" })}>{tr("Clear skipped version")}</button>
        </div>
        {message && !(message === "Version %s is available." && offer?.current && !pending.includes(key)) &&
          <div role="status" className="sub">{fmtTr(tr(message), offer?.latest ?? "")}</div>}
        {key === "app" && children}
        <div className="help">{tr(footers[key])}</div>
      </section>;
    })}
  </div>;
}
