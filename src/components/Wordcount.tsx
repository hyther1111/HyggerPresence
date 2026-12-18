import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import { ToolBadge, useToolUpdates } from "./ToolUpdates";
import { languageLabel, useWordcountRevision } from "../lib/reading";
import type { CountLanguage } from "../types";
import { fmtTr } from "../lib/format";

interface EngineStatus {
  installed: boolean;
  version: string | null;
  supported_engines_count: number;
  exe_path: string;
}

interface Scan {
  chars_no_punct: number;
  engine: string;
  language_counts: { code: CountLanguage; chars_no_punct: number; unique_chars: number }[];
  status: string;
  has_runtime_cn_patch: boolean;
  notes: string[];
}

interface GameContext {
  game_dir: string;
  auto_language: CountLanguage | null;
  wordcount_lang: CountLanguage | null;
  result: Scan | null;
  needs_vfs: boolean;
  pid: number | null;
}

const status = () => invoke<EngineStatus>("wordcount_get_status");
const install = () => invoke<EngineStatus>("wordcount_install_or_update");

export function WordcountSettings({ active, onOpenHook }: { active: boolean; onOpenHook: () => void }) {
  const { notices, check, clear } = useToolUpdates();
  const { tr } = useI18n();
  const [engine, setEngine] = useState<EngineStatus>();
  const [busy, setBusy] = useState("");
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    if (!active) return;
    let current = true;
    void status().then(
      (value) => { if (current) setEngine(value); },
      (e) => { if (current) setError(String(e)); },
    );
    return () => { current = false; };
  }, [active]);

  const update = async () => {
    setError("");
    setMessage("");
    try {
      if (engine?.installed) {
        setBusy("Checking…");
        if (!await check("wordcount")) {
          setMessage("Up to date");
          return;
        }
      }
      setBusy("Installing…");
      setEngine(await install());
      clear("wordcount");
      setMessage("Installation complete");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy("");
    }
  };

  return (
    <div id="tool-settings">
      {notices.lunahook && (
        <div className="card settings-field-group" style={{ marginTop: 14 }}>
          <div className="row">
            <span className="settings-label">LunaHook</span>
            <ToolBadge tool="lunahook" />
            <button type="button" className="btn" style={{ marginLeft: "auto" }} onClick={onOpenHook}>
              {tr("Text Hook")} →
            </button>
          </div>
        </div>
      )}
      <div className="card settings-field-group" style={{ marginTop: 14 }}>
        <div className="row">
          <span className="settings-label">{tr("VN Wordcount Engine")}</span>
          {notices.wordcount ? <ToolBadge tool="wordcount" /> :
            <span className="pill" title={engine?.exe_path}>
              {engine?.installed ? [tr("Installed"), "v" + engine.version?.replace(/^v/i, "")].join(" · ")
                : engine ? tr("Not installed") : tr(error ? "Error" : "Loading…")}
            </span>}
          {engine?.installed && <span className="sub">
            {fmtTr(tr("%d supported engines"), engine.supported_engines_count)}
          </span>}
          <button type="button" className="btn" style={{ marginLeft: "auto" }}
            disabled={!!busy || (!engine && !error)} onClick={() => void update()}>
            {tr(busy || (engine?.installed ? "Check & Update" : "Install"))}
          </button>
        </div>
        <div className="help">{tr("Once installed, scans each PC game on first launch. Rescan or select a language in Game Details.")}</div>
        {message && <div role="status" className="sub">{tr(message)}</div>}
        {error && <div role="alert" className="help selectable-text">{tr("Error")} · {tr(error)}</div>}
      </div>
    </div>
  );
}

export function GameWordcount({ exe }: { exe: string }) {
  const { clear } = useToolUpdates();
  const { tr } = useI18n();
  const revision = useWordcountRevision(true);
  const [saving, setSaving] = useState(false);
  const [game, setGame] = useState<GameContext>();
  const [busy, setBusy] = useState("");
  const [prompt, setPrompt] = useState<"scan" | "live" | null>(null);
  const [error, setError] = useState("");

  // The parent keys this component by executable so an old scan can finish
  // without placing its result on a newly selected path.
  useEffect(() => {
    if (busy) return;
    let current = true;
    let timer: number;
    const refresh = async () => {
      try {
        const context = await invoke<GameContext>("wordcount_game_context", { exe });
        if (!current) return;
        setGame(context);
        if (context.needs_vfs) timer = window.setTimeout(refresh, 2500);
      } catch (e) {
        if (current) setError(String(e));
      }
    };
    void refresh();
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [exe, busy, revision]);

  const selectLanguage = async (code: CountLanguage | null) => {
    if (!game) return;
    setSaving(true);
    setError("");
    setGame({ ...game, wordcount_lang: code });
    try {
      await invoke("wordcount_set_language", { exe, code });
    } catch (e) {
      setGame(game);
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  const scan = async (pid?: number) => {
    if (!game) return;
    setError("");
    setBusy("Checking…");
    try {
      if (!(await status()).installed) {
        if (!prompt) {
          setPrompt(pid ? "live" : "scan");
          return;
        }
        setBusy("Installing…");
        await install();
        clear("wordcount");
      }
      setPrompt(null);
      setBusy("Scanning…");
      const gameDir = game.game_dir;
      const result = pid
        ? await invoke<Scan>("wordcount_vfs_scan_game", { gameDir, pid })
        : await invoke<Scan>("wordcount_scan_game", { gameDir });
      setGame({ ...game, result, pid: null, needs_vfs: false });
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy("");
    }
  };

  const result = game?.result;
  const counts = result?.language_counts ?? [];
  const selected = counts.find(c => c.code === game?.wordcount_lang);
  const displayed = selected ?? counts.find(c => c.code === game?.auto_language) ?? counts[0];
  const encrypted = result?.status === "EncryptedUnsupported";
  const livePrompt = prompt === "live" && game?.pid;
  return (
    <div className="card col" style={{ gap: 7 }}>
      <div className="row wordcount-row">
        <span className="caps">{tr("Word count")}</span>
        {result && <>
          <strong title={result.notes.join("\n")}>
            {encrypted ? tr("Encrypted scripts") : result.status === "Unknown" ? tr("Unknown") :
              <>{fmtTr(tr("%s characters"), (displayed?.chars_no_punct ?? result.chars_no_punct).toLocaleString())} ({tr(languageLabel(displayed?.code))})</>}
          </strong>
          {result.status === "Supported" && counts.length > 1 && (
            <select className="select wordcount-language" aria-label={tr("Word count language")}
              disabled={saving || !!busy} value={selected?.code ?? ""}
              onChange={e => void selectLanguage((e.currentTarget.value || null) as CountLanguage | null)}>
              <option value="">{tr("Auto")}</option>
              {counts.map(c => <option value={c.code} key={c.code}>{tr(languageLabel(c.code))}</option>)}
            </select>
          )}
          <span className="sub">{tr(result.engine || "Unknown")}</span>
          {result.has_runtime_cn_patch && displayed?.code === "jp" && (
            <span className="pill" title={tr("Runtime Chinese translation patch detected. This count uses the Japanese script.")}>
              {tr("Japanese baseline")}
            </span>
          )}
        </>}
        <button className="btn" type="button" style={{ marginLeft: "auto" }}
          title={game?.game_dir} disabled={saving || !!busy || !game} onClick={() => void scan(livePrompt || undefined)}>
          {tr(busy || (prompt ? "Install & scan" : result ? "Rescan" : "Scan word count"))}
        </button>
        {game?.needs_vfs && game.pid && !prompt && (
          <button className="btn-primary" type="button" disabled={!!busy}
            onClick={() => void scan(game.pid ?? undefined)}>
            {tr("Scan running game")}
          </button>
        )}
      </div>
      {prompt && <div className="help" role="status">{tr("Install VN Wordcount Engine to scan this game.")}</div>}
      {game?.needs_vfs && !game.pid && <div className="help">{tr("Start this Kirikiri game to scan encrypted scripts.")}</div>}
      {error && <div className="help selectable-text" role="alert">{tr("Error")} · {tr(error)}</div>}
    </div>
  );
}
