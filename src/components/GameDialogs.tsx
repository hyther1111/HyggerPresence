import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import {
  applyGameCover,
  basename,
  buildViewOnSites,
  EMULATOR_CHOICES,
  emulatorKeyFromExe,
  entryEmulatorKey,
  fmtTr,
  formatTime,
  formatVoteCount,
  mergeVndb,
  parseTimeInput,
} from "../lib/format";
import { coverImgUrl } from "../lib/media";
import type { AppConfig, GameEntry } from "../types";
import { VndbListBlock, VndbSearchDialog } from "./VndbListBlock";
import { ContextMenu, type ContextMenuEntry } from "./ContextMenu";
import { ModalShell, CoverPickerDialog } from "./Dialogs";
import { RoutesEditor } from "./RoutesEditor";
import { GameWordcount } from "./Wordcount";

interface DetectedEmuGame {
  pid?: number;
  exe?: string;
  title_id?: string;
  game_title?: string;
  rom_path?: string;
}

interface DetectedEmuResult {
  games?: DetectedEmuGame[];
  exes?: string[];
}

interface VndbSearchHit {
  id?: string;
  title?: string;
  original?: string;
  romanized?: string;
  developer?: string;
  year?: string;
  image?: string;
}

// ============================================================================
// AddGameDialog (1:1 port of `hp2/ui.py:AddGameDialog`)
// ============================================================================

export function AddGameDialog({
  config,
  initialExe,
  initialSearchQuery,
  onAdd,
  onClose,
}: {
  config: AppConfig;
  initialExe?: string;
  initialSearchQuery?: string;
  onAdd: (game: GameEntry) => Promise<void>;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const [exe, setExe] = useState(initialExe || "");
  const [emulator, setEmulator] = useState("");
  const [emuTid, setEmuTid] = useState("");
  const [romPath, setRomPath] = useState("");
  const [searchQuery, setSearchQuery] = useState(initialSearchQuery || "");
  const [searchStatus, setSearchStatus] = useState("");
  const [searchResults, setSearchResults] = useState<VndbSearchHit[]>([]);
  const [vndbInput, setVndbInput] = useState("");
  const [prevTime, setPrevTime] = useState("");
  const [extraProcs, setExtraProcs] = useState("");
  const [choices, setChoices] = useState<DetectedEmuGame[]>([]);
  const setEmu = (c: DetectedEmuGame) => {
    setExe(c.exe || exe);
    setEmuTid(c.title_id || "");
    setRomPath(c.rom_path || "");
    if (!searchQuery) setSearchQuery(c.game_title || "");
    setChoices([]);
  };
  const [adding, setAdding] = useState(false);
  const [statusMsg, setStatusMsg] = useState("");

  const searchEnabled = config.vndb?.enable_search !== false;

  const onExeChange = (val: string) => {
    setExe(val);
    const detected = emulatorKeyFromExe(val);
    if (detected && detected !== emulator) {
      setEmulator(detected);
    }
  };

  const browseExe = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select game file"),
      initialDir: exe.trim() || null,
      filters: [{ name: tr("Game file"), pattern: "*.exe;*.lnk;*.bat" }],
    }).catch(() => null);
    if (picked) onExeChange(picked);
  };

  const detectRunning = async () => {
    if (!emulator) return;
    setStatusMsg(tr("Detecting running emulator\u2026"));
    try {
      const res = await invoke<DetectedEmuResult>("detect_running_emulator_cmd", {
        emuKey: emulator,
      });
      if (res.games && res.games.length > 1) {
        setChoices(res.games);
        setStatusMsg("");
        return;
      }
      const first = res?.games?.[0];
      if (first) {
        if (first.exe) setExe(first.exe);
        if (first.title_id) setEmuTid(first.title_id);
        if (first.rom_path) setRomPath(first.rom_path);
        if (first.game_title && !searchQuery) setSearchQuery(first.game_title);
        setStatusMsg(first.game_title || first.title_id || tr("Detected."));
      } else if (res?.exes?.[0]) {
        setExe(res.exes[0]);
        setStatusMsg(tr("Emulator process found; start a game inside it to detect Title ID."));
      } else {
        setStatusMsg(tr("No running emulator window detected."));
      }
    } catch (err) {
      setStatusMsg(String(err));
    }
  };

  const runSearch = async () => {
    const q = searchQuery.trim();
    if (!q) return;
    setSearchStatus(tr("Searching VNDB\u2026"));
    setSearchResults([]);
    try {
      const hits = await invoke<VndbSearchHit[]>("vndb_search_cmd", {
        query: q,
        token: config.vndb?.api_token || null,
        limit: 15,
      });
      setSearchResults(hits || []);
      setSearchStatus(
        hits && hits.length > 0
          ? fmtTr(tr("Found %d result(s). Click one to select."), hits.length)
          : tr("No results found."),
      );
    } catch (err) {
      setSearchStatus(String(err));
    }
  };

  const handleAdd = async () => {
    const rawExe = exe.trim();
    const rawVndb = vndbInput.trim();
    if (!rawExe && !rawVndb) {
      setStatusMsg(tr("Select an executable or enter a VNDB ID."));
      return;
    }
    setAdding(true);
    setStatusMsg(tr("Fetching VNDB info\u2026"));

    let vndbId = "";
    if (rawVndb) {
      try {
        const parsed = await invoke<string | null>("vndb_parse_id_cmd", { input: rawVndb });
        vndbId = parsed || "";
      } catch {
        const m = rawVndb.match(/\bv(\d+)\b/i);
        vndbId = m ? `v${m[1]}` : "";
      }
    }

    const fallbackTitle = basename(rawExe).replace(/\.(exe|lnk|bat|cmd)$/i, "") || vndbId || tr("Untitled");
    const game: GameEntry = {
      exe: rawExe,
      vndb_id: vndbId,
      title: fallbackTitle,
      original: fallbackTitle,
      romanized: "",
      image: "",
      developer: "Unknown",
      year: "????",
      manual: true,
      process_names: extraProcs
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean),
      total_seconds: parseTimeInput(prevTime),
    };
    if (emulator) {
      game.emulator = emulator;
      game.emulator_title_id = await invoke<string>("normalize_title_id_cmd", {
        emuKey: emulator,
        raw: emuTid,
      }).catch(() => "");
      if (!game.emulator_title_id) {
        setAdding(false);
        setStatusMsg(
          fmtTr(
            tr("Enter a valid %s Title ID (e.g. %s), or start the game and click Detect."),
            emulator,
            emulator === "vita3k" ? "PCSG00123" : "0100XXXXXXXXXXXX",
          ),
        );
        return;
      }
      if (romPath.trim()) game.emulator_rom_path = romPath.trim();
    }

    if (vndbId) {
      try {
        const token = (config.vndb?.api_token || "").trim();
        const rcfg = config.ratings || {};
        const info = await invoke<Record<string, unknown>>("ratings_fetch_all_cmd", {
          game,
          token: token || null,
          fetchVndbRank: rcfg.fetch_vndb_rank !== false,
          fetchBangumiFlag: rcfg.fetch_bangumi !== false,
          fetchEgsFlag: rcfg.fetch_erogamescape !== false,
          skipEgsIfBlocked: true,
        });
        if (info) {
          mergeVndb(game, info);
          if (typeof info.image === "string" && info.image && !game.image) {
            game.image = info.image;
          }
        }
      } catch {
        // Ignore network errors — user can still add the game locally
      }
    }

    try {
      await onAdd(game);
      onClose();
    } catch (err) {
      setStatusMsg(String(err));
      setAdding(false);
    }
  };

  return (
    <ModalShell title={tr("Add game")} width={620} onClose={() => { if (!adding) onClose(); }}>
      <div className="col" style={{ gap: 10 }}>
        <div className="form-grid">
          <label className="form-label">{tr("Game file")}</label>
          <input
            type="text"
            className="input"
            value={exe}
            placeholder={tr("Path to the game (.exe, .lnk, .bat)")}
            onChange={(e) => onExeChange(e.target.value)}
          />
          <button type="button" className="btn" onClick={() => void browseExe()}>
            {tr("Browse\u2026")}
          </button>

          <label className="form-label">{tr("Emulator")}</label>
          <select className="select" value={emulator} onChange={(e) => setEmulator(e.target.value)}>
            {EMULATOR_CHOICES.map(([k, lbl]) => (
              <option key={k} value={k}>
                {tr(lbl)}
              </option>
            ))}
          </select>
          <div />

          {emulator && (
            <>
              <label className="form-label">{tr("Title ID")}</label>
              <input
                type="text"
                className="input"
                value={emuTid}
                placeholder={emulator === "vita3k" ? "PCSG00123" : "0100XXXXXXXXXXXX"}
                onChange={(e) => setEmuTid(e.target.value)}
              />
              <button type="button" className="btn" onClick={() => void detectRunning()}>
                {tr("Detect running\u2026")}
              </button>
            </>
          )}

          {searchEnabled && (
            <>
              <label className="form-label">{tr("Search VNDB")}</label>
              <input
                type="text"
                className="input"
                value={searchQuery}
                placeholder={tr("Search by title (e.g. Steins;Gate, CLANNAD)\u2026")}
                onChange={(e) => setSearchQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void runSearch();
                  }
                }}
              />
              <button type="button" className="btn" onClick={() => void runSearch()}>
                {tr("Search")}
              </button>
            </>
          )}
        </div>

        {searchStatus && <div className="help">{searchStatus}</div>}

        {searchResults.length > 0 && (
          <div className="vndb-search-results">
            {searchResults.map((hit) => {
              const label = hit.original || hit.title || hit.id || "";
              const meta = [hit.id, hit.developer, hit.year].filter(Boolean).join(" \u00b7 ");
              return (
                <button
                  key={hit.id || label}
                  type="button"
                  className="vndb-search-item"
                  data-selected={vndbInput === hit.id ? "true" : "false"}
                  onClick={() => {
                    if (hit.id) setVndbInput(hit.id);
                  }}
                >
                  <span style={{ fontWeight: 600 }}>{label}</span>
                  <span className="help">{meta}</span>
                </button>
              );
            })}
          </div>
        )}

        <div className="form-grid">
          <label className="form-label">{tr("VNDB ID / link")}</label>
          <input
            type="text"
            className="input"
            value={vndbInput}
            placeholder={tr("v64038 or https://vndb.org/v64038")}
            onChange={(e) => setVndbInput(e.target.value)}
          />
          <div />

          <label className="form-label">{tr("Previous play time")}</label>
          <input
            type="text"
            className="input"
            value={prevTime}
            placeholder="0h"
            onChange={(e) => setPrevTime(e.target.value)}
          />
          <div />

          <label className="form-label">{tr("Extra process names")}</label>
          <input
            type="text"
            className="input"
            value={extraProcs}
            placeholder="game_engine.exe, loader.exe"
            onChange={(e) => setExtraProcs(e.target.value)}
          />
          <div />
        </div>

        <div className="row" style={{ marginTop: 6 }}>
          <span className="sub" style={{ flex: 1 }}>
            {choices.length > 0 && (
              <ModalShell title={tr("Detect running emulator")} onClose={() => setChoices([])}>
                <div className="col">
                  {choices.map((c) => (
                    <button className="btn" key={c.pid} onClick={() => setEmu(c)}>
                      {c.game_title} · {c.title_id}
                    </button>
                  ))}
                </div>
              </ModalShell>
            )}
            {statusMsg}
          </span>
          <button type="button" className="btn" disabled={adding} onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button
            type="button"
            className="btn-primary"
            disabled={adding}
            onClick={() => void handleAdd()}
          >
            {adding ? tr("Adding\u2026") : tr("Add")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// GameEditorDialog (1:1 port of `hp2/ui.py:GameEditorDialog`)
// ============================================================================

export function GameEditorDialog({
  game,
  config,
  onSave,
  onRoutesChanged,
  buildStartSubmenu,
  onGamePatch,
  onClose,
}: {
  game: GameEntry;
  config: AppConfig;
  onSave: (updated: GameEntry) => void;
  buildStartSubmenu: (game: GameEntry) => ContextMenuEntry[];
  onGamePatch: (patch: GameEntry) => void;
  onRoutesChanged?: () => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const [draft, setDraft] = useState<GameEntry>({ ...game });
  const [timeText, setTimeText] = useState(formatTime(Number(game.total_seconds) || 0));
  const [procsText, setProcsText] = useState(
    Array.isArray(game.process_names) ? game.process_names.join(", ") : "",
  );
  const [fetching, setFetching] = useState(false);
  const [fetchMsg, setFetchMsg] = useState("");

  const [advanced, toggle] = useState(false);
  const [search, showSearch] = useState(false);
  const [coverPickerOpen, setCoverPickerOpen] = useState(false);
  const [coverVndbId, setCoverVndbId] = useState("");
  type MenuKind = "start" | "fetch" | "view";
  const [menu, setMenu] = useState<{ kind: MenuKind; x: number; y: number } | null>(null);
  const menuTrigger = (kind: MenuKind) => ({
    "aria-haspopup": "menu" as const,
    "aria-expanded": menu?.kind === kind,
    onClick: (e: React.MouseEvent<HTMLButtonElement>) => {
      e.stopPropagation();
      const r = e.currentTarget.getBoundingClientRect();
      setMenu({ kind, x: r.left, y: r.bottom + 4 });
    },
  });
  const [choices, setChoices] = useState<DetectedEmuGame[]>([]);
  const setEmu = (c: DetectedEmuGame) => {
    setDraft((g) => ({
      ...g,
      exe: c.exe || g.exe,
      emulator_title_id: c.title_id,
      emulator_rom_path: c.rom_path,
    }));
    setChoices([]);
  };
  const detect = async () => {
    try {
      const res = await invoke<DetectedEmuResult>("detect_running_emulator_cmd", { emuKey });
      if (res.games?.length === 1) setEmu(res.games[0]);
      else if (res.games?.length) setChoices(res.games);
      else if (res.exes?.length) {
        setDraft({ ...draft, exe: res.exes[0] });
        setFetchMsg(tr("Emulator process found; start a game inside it to detect Title ID."));
      } else setFetchMsg(tr("No running emulator window detected."));
    } catch (e) {
      setFetchMsg(String(e));
    }
  };
  const isManual = draft.manual !== false;
  const isSynced = Boolean(draft.vndb_synced);
  const sourceTag =
    isManual && isSynced
      ? tr("Manual + VNDB List")
      : isManual
        ? tr("Manual")
        : isSynced
          ? tr("Synced from VNDB")
          : tr("Hidden");

  const coverSrc = draft.image ? coverImgUrl(draft.image) : "";
  const emuKey = entryEmulatorKey(draft);

  const browseExe = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select game file"),
      initialDir: (draft.exe || "").trim() || null,
      filters: [{ name: tr("Game file"), pattern: "*.exe;*.lnk;*.bat" }],
    }).catch(() => null);
    if (picked) {
      const detected = emulatorKeyFromExe(picked);
      setDraft((prev) => ({
        ...prev,
        exe: picked,
        emulator: detected || prev.emulator,
      }));
    }
  };

  const looksLikeFolderOnly =
    !emuKey &&
    Boolean((draft.exe || "").trim()) &&
    !/\.(exe|bat|cmd|lnk|com)$/i.test((draft.exe || "").trim());

  const refreshMetadata = async (site: "all" | "vndb" | "bangumi" | "egs" = "all") => {
    setFetching(true);
    const siteLabel =
      site === "vndb"
        ? "VNDB"
        : site === "bangumi"
          ? "Bangumi"
          : site === "egs"
            ? "ErogameScape"
            : "";
    setFetchMsg(
      site === "all"
        ? tr("Fetching metadata & ratings\u2026")
        : fmtTr(tr("Fetching %s\u2026"), siteLabel),
    );
    try {
      let vid = (draft.vndb_id || "").trim();
      if (vid) {
        const parsed = await invoke<string | null>("vndb_parse_id_cmd", { input: vid }).catch(
          () => null,
        );
        if (parsed) vid = parsed;
      }
      const probe: GameEntry = { ...draft, vndb_id: vid };
      const rcfg = config.ratings || {};
      const info = await invoke<Record<string, unknown>>("ratings_fetch_all_cmd", {
        game: probe,
        token: (config.vndb?.api_token || "").trim() || null,
        site,
        fetchVndbRank: site === "vndb" ? true : rcfg.fetch_vndb_rank !== false,
        fetchBangumiFlag: site === "bangumi" ? true : rcfg.fetch_bangumi !== false,
        fetchEgsFlag: site === "egs" ? true : rcfg.fetch_erogamescape !== false,
        skipEgsIfBlocked: true,
        forceRefresh: true,
      });
      if (info && Object.values(info).some((v) => v != null && v !== "" && v !== "N/A")) {
        mergeVndb(probe, info);
        if (typeof info.image === "string" && info.image && !probe.image) {
          probe.image = info.image;
        }
        // Keep edits made during the fetch, including independently saved VNDB list fields.
        setDraft((current) => {
          const next = { ...current };
          for (const key of Object.keys(probe) as (keyof GameEntry)[]) {
            if (current[key] === draft[key]) Object.assign(next, { [key]: probe[key] });
          }
          return next;
        });
        // Cache a confirmed refresh immediately, without committing unrelated form edits.
        if (info.bangumi_id && draft.vndb_id === game.vndb_id &&
            draft.bangumi_id === game.bangumi_id && draft.original === game.original &&
            draft.title === game.title && draft.year === game.year && draft.romanized === game.romanized) {
          const { bangumi_id, bangumi_checked_id, bangumi_url, bangumi_rating, bangumi_rank, bangumi_votes } = probe;
          onGamePatch({ bangumi_id, bangumi_checked_id, bangumi_url, bangumi_rating, bangumi_rank, bangumi_votes });
        }
        setFetchMsg(
          site === "all"
            ? tr("Updated metadata & ratings.")
            : fmtTr(tr("Updated from %s."), siteLabel),
        );
      } else {
        setFetchMsg(tr("Nothing returned."));
      }
    } catch (err) {
      setFetchMsg(String(err));
    } finally {
      setFetching(false);
    }
  };

  const handleSave = async () => {
    let vid = (draft.vndb_id || "").trim();
    if (vid) {
      const parsed = await invoke<string | null>("vndb_parse_id_cmd", { input: vid }).catch(() => null);
      if (parsed) vid = parsed;
    }
    const orig = (draft.original || draft.title || "").trim() || tr("Untitled");
    const updated: GameEntry = {
      ...draft,
      original: orig,
      title: orig,
      romanized: (draft.romanized || "").trim(),
      exe: (draft.exe || "").trim(),
      vndb_id: vid,
      developer: (draft.developer || "").trim() || "Unknown",
      year: (draft.year || "").trim() || "????",
      total_seconds:
        timeText.trim() === formatTime(Number(game.total_seconds) || 0)
          ? game.total_seconds
          : parseTimeInput(timeText),
      process_names: procsText
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean),
    };
    if (emuKey) {
      const tid = await invoke<string>("normalize_title_id_cmd", {
        emuKey,
        raw: draft.emulator_title_id || "",
      });
      if (!tid) {
        setFetchMsg(
          fmtTr(
            tr("Enter a valid %s Title ID (e.g. %s), or start the game and click Detect."),
            emuKey,
            emuKey === "vita3k" ? "PCSG00123" : "0100XXXXXXXXXXXX",
          ),
        );
        return;
      }
      updated.emulator = emuKey;
      updated.emulator_title_id = tid;
      if (emuKey === "vita3k") delete updated.emulator_rom_path;
    } else {
      delete updated.emulator;
      delete updated.emulator_title_id;
      delete updated.emulator_rom_path;
    }
    onSave(updated);
    onClose();
  };

  return (
    <ModalShell title={tr("Game Details")} width={960} onClose={onClose}>
      <div className="col game-editor-scroll" style={{ gap: 12 }}>
        {/* Header + 3-Platform Rating Strip */}
        <div className="card row" style={{ alignItems: "flex-start", gap: 16, flexWrap: "nowrap" }}>
          <div className="game-editor-cover">
            {coverSrc ? <img src={coverSrc} alt="" /> : <span>VN</span>}
          </div>
          <div className="col" style={{ flex: 1, minWidth: 0, gap: 8 }}>
            <div className="row" style={{ justifyContent: "space-between", gap: 8 }}>
              <span className="h2" style={{ wordBreak: "break-word" }}>
                {draft.original || draft.title || tr("Untitled")}
              </span>
              <span className="pill">{sourceTag}</span>
              <button type="button" className="btn" {...menuTrigger("view")}>
                {tr("View on…")} ▾
              </button>
              <button type="button" className="btn-primary" {...menuTrigger("start")}>
                {tr("Start")} ▾
              </button>
            </div>
            <div className="sub">
              {draft.developer || tr("Unknown")} &middot; {draft.year || "????"}
              {draft.vndb_id ? ` \u00b7 ${draft.vndb_id}` : ""}
            </div>
            <div className="rating-tiles-grid">
              <div className="rating-tile">
                <div className="rating-tile-head">
                  <span className="caps">VNDB</span>
                  <span className="caps rating-tile-sub">{tr("(Weighted / Average)")}</span>
                </div>
                <span className="h2">
                  {String(draft.rating_weighted || draft.rating_average || "N/A")} /{" "}
                  {draft.rating_average || "N/A"}
                </span>
                <span className="help">
                  {(() => {
                    const rank = draft.vndb_rank && draft.vndb_rank !== "N/A" ? draft.vndb_rank : "";
                    const votes = formatVoteCount(draft.vndb_votes);
                    if (rank && votes) return `${rank} \u00b7 ${fmtTr(tr("%s votes"), votes)}`;
                    if (rank) return rank;
                    if (votes) return fmtTr(tr("%s votes"), votes);
                    return "\u00a0";
                  })()}
                </span>
              </div>
              <div className="rating-tile">
                <div className="rating-tile-head">
                  <span className="caps">Bangumi</span>
                  <span className="caps rating-tile-sub">&nbsp;</span>
                </div>
                <span className="h2">{String(draft.bangumi_rating || "N/A")}</span>
                <span className="help">
                  {(() => {
                    const rank = draft.bangumi_rank && draft.bangumi_rank !== "N/A" ? draft.bangumi_rank : "";
                    const votes = formatVoteCount(draft.bangumi_votes);
                    if (rank && votes) return `${rank} \u00b7 ${fmtTr(tr("%s votes"), votes)}`;
                    if (rank) return rank;
                    if (votes) return fmtTr(tr("%s votes"), votes);
                    return "\u00a0";
                  })()}
                </span>
              </div>
              <div
                className="rating-tile"
                title={tr(
                  "ErogameScape is open to overseas users globally, though it is behind Cloudflare protection. If Cloudflare blocks automated requests or the site is unreachable, it displays N/A automatically.",
                )}
              >
                <div className="rating-tile-head">
                  <span className="caps">ErogameScape</span>
                  <span className="caps rating-tile-sub">{tr("(Median / Average)")}</span>
                </div>
                <span className="h2">
                  {String(draft.egs_median || "N/A")} / {draft.egs_average || "N/A"}
                </span>
                <span className="help">
                  {(() => {
                    const votes = formatVoteCount(draft.egs_votes);
                    if (votes) return fmtTr(tr("%s votes"), votes);
                    if (draft.egs_rank && draft.egs_rank !== "N/A") return draft.egs_rank;
                    if (draft.egs_median && draft.egs_median !== "N/A") return "\u00a0";
                    return tr("Protected by Cloudflare");
                  })()}
                </span>
              </div>
            </div>
          </div>
        </div>

        {!emuKey && draft.exe?.trim() && (
          <GameWordcount
            key={draft.exe}
            exe={draft.exe.trim()}
            vndbId={draft.vndb_id?.trim() || undefined}
          />
        )}

        {/* Game Details Form */}
        <div className="card col" style={{ gap: 10 }}>
          <span className="caps">{tr("GAME DETAILS")}</span>
          <div className="form-grid">
            <label className="form-label">{tr("Title (original)")}</label>
            <input
              type="text"
              className="input"
              value={draft.original || draft.title || ""}
              onChange={(e) =>
                setDraft((prev) => ({ ...prev, original: e.target.value, title: e.target.value }))
              }
            />
            <div />

            <label className="form-label">{tr("Romanised title")}</label>
            <input
              type="text"
              className="input"
              value={draft.romanized || ""}
              onChange={(e) => setDraft((prev) => ({ ...prev, romanized: e.target.value }))}
            />
            <div />

            <label className="form-label">{tr("Game file")}</label>
            <input
              type="text"
              className="input"
              value={draft.exe || ""}
              placeholder={tr("Path to the game (.exe, .lnk, .bat)")}
              onChange={(e) => setDraft((prev) => ({ ...prev, exe: e.target.value }))}
            />
            <button type="button" className="btn" onClick={() => void browseExe()}>
              {tr("Browse\u2026")}
            </button>

            {looksLikeFolderOnly && (
              <>
                <div />
                <div className="help" style={{ gridColumn: "2 / -1", display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <span>
                    {tr("Folder only \u2014 click Browse\u2026 to choose a game file (.exe, .lnk, .bat).")}
                  </span>
                  <button
                    type="button"
                    className="btn"
                    style={{ padding: "2px 8px", minHeight: 22, fontSize: "8pt" }}
                    onClick={() =>
                      void invoke("open_in_folder_cmd", { path: (draft.exe || "").trim() }).catch((e) =>
                        setFetchMsg(String(e)),
                      )
                    }
                  >
                    {tr("Open in folder")}
                  </button>
                </div>
              </>
            )}

            <label className="form-label">{tr("Emulator")}</label>
            <select
              className="select"
              value={emuKey}
              onChange={(e) => setDraft((prev) => ({ ...prev, emulator: e.target.value }))}
            >
              {EMULATOR_CHOICES.map(([k, lbl]) => (
                <option key={k} value={k}>
                  {tr(lbl)}
                </option>
              ))}
            </select>
            <div />

            {emuKey && (
              <>
                <label className="form-label">{tr("Title ID")}</label>
                <input
                  type="text"
                  className="input"
                  value={draft.emulator_title_id || ""}
                  onChange={(e) => setDraft((prev) => ({ ...prev, emulator_title_id: e.target.value }))}
                />
                <button className="btn" onClick={() => void detect()}>
                  {tr("Detect running…")}
                </button>
              </>
            )}

            <label className="form-label">{tr("VNDB ID / link")}</label>
            <input
              type="text"
              className="input"
              value={draft.vndb_id || ""}
              onChange={(e) => setDraft((prev) => ({ ...prev, vndb_id: e.target.value }))}
            />
            <button
              type="button"
              className="btn"
              disabled={fetching}
              {...menuTrigger("fetch")}
            >
              <span>{fetching ? tr("Fetching\u2026") : tr("Fetch info")}</span>
              {!fetching && (
                <span style={{ fontSize: "7.5pt", opacity: 0.85, marginLeft: 4 }}>&#9662;</span>
              )}
            </button>

            <label className="form-label">{tr("Developer")}</label>
            <input
              type="text"
              className="input"
              value={draft.developer || ""}
              onChange={(e) => setDraft((prev) => ({ ...prev, developer: e.target.value }))}
            />
            <div />

            <label className="form-label">{tr("Release year")}</label>
            <input
              type="text"
              className="input"
              value={draft.year || ""}
              onChange={(e) => setDraft((prev) => ({ ...prev, year: e.target.value }))}
            />
            <div />

            <label className="form-label">{tr("Total time")}</label>
            <input
              type="text"
              className="input"
              value={timeText}
              onChange={(e) => setTimeText(e.target.value)}
            />
            <div />

            <div className="row" style={{ gridColumn: "1/-1" }}>
              {config.vndb?.enable_search !== false && (
                <button className="btn" onClick={() => showSearch(true)}>
                  {tr("Search…")}
                </button>
              )}
              <button
                className="btn"
                onClick={async () => {
                  const id = draft.vndb_id
                    ? await invoke<string | null>("vndb_parse_id_cmd", {
                        input: draft.vndb_id,
                      }).catch(() => null)
                    : null;
                  setCoverVndbId(id || "");
                  setCoverPickerOpen(true);
                }}
              >
                {tr("Change cover…")}
              </button>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  className="checkbox"
                  checked={isManual}
                  onChange={(e) => setDraft({ ...draft, manual: e.target.checked })}
                />
                <span>{tr("Manual (show when VNDB sync is off)")}</span>
              </label>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  className="checkbox"
                  checked={isSynced}
                  onChange={(e) => setDraft({ ...draft, vndb_synced: e.target.checked })}
                />
                <span>{tr("On VNDB List (synced)")}</span>
              </label>
            </div>
            <label className="checkbox-label" style={{ gridColumn: "1/-1" }}>
              <input
                type="checkbox"
                className="checkbox"
                checked={advanced}
                onChange={(e) => toggle(e.target.checked)}
              />
              <span>{tr("Show advanced fields (extra processes, Bangumi / EGS IDs)")}</span>
            </label>
            {advanced && (
              <>
                <label className="form-label">{tr("Extra process names")}</label>
                <input
                  type="text"
                  className="input"
                  value={procsText}
                  onChange={(e) => setProcsText(e.target.value)}
                />
                <div />
                <label>{tr("Bangumi ID")}</label>
                <input
                  className="input"
                  value={draft.bangumi_id || ""}
                  onChange={(e) => setDraft({ ...draft, bangumi_id: e.target.value })}
                />
                <div />
                <label>{tr("ErogameScape ID")}</label>
                <input
                  className="input"
                  value={draft.egs_id || ""}
                  onChange={(e) => setDraft({ ...draft, egs_id: e.target.value })}
                />
                <div />
              </>
            )}
          </div>
          {fetchMsg && <div className="help">{fetchMsg}</div>}
        </div>

        <VndbListBlock
          key={draft.vndb_id}
          game={draft}
          token={config.vndb?.api_token?.trim() || ""}
          onUpdate={(patch) => {
            setDraft((g) => ({ ...g, ...patch }));
            onGamePatch({ ...patch, vndb_id: draft.vndb_id });
          }}
        />
        {choices.length > 0 && (
          <ModalShell title={tr("Detect running emulator")} onClose={() => setChoices([])}>
            <div className="col">
              {choices.map((c) => (
                <button className="btn" key={c.pid} onClick={() => setEmu(c)}>
                  {c.game_title} · {c.title_id}
                </button>
              ))}
            </div>
          </ModalShell>
        )}
        {search && (
          <VndbSearchDialog
            initial={draft.original || draft.title || ""}
            token={config.vndb?.api_token || ""}
            close={() => showSearch(false)}
            choose={(g) => {
              setDraft({ ...draft, ...g, vndb_id: String(g.id || g.vndb_id || "") });
              showSearch(false);
            }}
          />
        )}
        {coverPickerOpen && (
          <CoverPickerDialog
            vndbId={coverVndbId}
            currentImage={draft.image}
            gameTitle={draft.original || draft.title}
            gameDeveloper={draft.developer}
            onSelect={(urlOrPath, remoteUrl) => {
              setDraft((prev) => applyGameCover(prev, urlOrPath, remoteUrl));
            }}
            onClose={() => setCoverPickerOpen(false)}
          />
        )}
        {menu?.kind === "start" && (
          <ContextMenu {...menu} items={buildStartSubmenu(draft)} onClose={() => setMenu(null)} />
        )}
        {menu?.kind === "view" && (
          <ContextMenu
            {...menu}
            items={buildViewOnSites(draft, tr).map(({ site, label, tooltip, url }) => ({
              type: "item",
              id: site,
              label,
              tooltip,
              disabled: !url,
              onClick: () => void invoke("open_url_cmd", { url }).catch((e) => setFetchMsg(String(e))),
            }))}
            onClose={() => setMenu(null)}
          />
        )}
        {menu?.kind === "fetch" && (
          <ContextMenu
            {...menu}
            items={[
              {
                type: "item",
                id: "editor-fetch-all",
                label: tr("All sites"),
                tooltip: tr("VNDB + Bangumi + ErogameScape"),
                onClick: () => void refreshMetadata("all"),
              },
              {
                type: "item",
                id: "editor-fetch-vndb",
                label: tr("VNDB only"),
                onClick: () => void refreshMetadata("vndb"),
              },
              {
                type: "item",
                id: "editor-fetch-bangumi",
                label: tr("Bangumi only"),
                onClick: () => void refreshMetadata("bangumi"),
              },
              {
                type: "item",
                id: "editor-fetch-egs",
                label: tr("ErogameScape only"),
                onClick: () => void refreshMetadata("egs"),
              },
            ]}
            onClose={() => setMenu(null)}
          />
        )}
        {/* Embedded Routes Editor */}
        <div className="card">
          <RoutesEditor
            game={game}
            totalSeconds={parseTimeInput(timeText)}
            onChanged={onRoutesChanged}
          />
        </div>

        <div className="row" style={{ justifyContent: "flex-end", gap: 8 }}>
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button type="button" className="btn-primary" disabled={fetching} onClick={() => void handleSave()}>
            {tr("Save")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}
