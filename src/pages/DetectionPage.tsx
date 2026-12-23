import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { languageLabel, readingKey, useReading } from "../lib/reading";
import { usePlayback } from "../lib/playback";
import { invoke } from "@tauri-apps/api/core";
import { ContextMenu, type ContextMenuEntry } from "../components/ContextMenu";
import {
  CoverPickerDialog,
  MessageDialog,
  type MessageDialogState,
} from "../components/Dialogs";
import { GamepadIcon } from "../components/Icons";
import { ReadingRates, readingRates } from "../components/Wordcount";
import { RoutesEditor } from "../components/RoutesEditor";
import { useI18n } from "../i18n";
import {
  applyGameCover,
  basename,
  buildDetectionRatingLines,
  buildViewOnSites,
  elapsedStamp,
  fmtTr,
  formatTime,
  gameIdentityKey,
} from "../lib/format";
import { coverImgUrl } from "../lib/media";
import type {
  AppConfig,
  EngineStateSnapshot,
  GameEntry,
  RunningGameEntry,
} from "../types";

const STATUS_COLOURS: Record<string, string> = {
  Reading: "#3ba55d",
  Paused: "#e05a4a",
  Idle: "#f5c451",
};

function ReadingProgress({ gameKey }: { gameKey: string }) {
  const { tr } = useI18n();
  const data = useReading(gameKey);
  if (!data) return null;
  const pct = data.progress_percent;
  const target = data.target_chars;
  const source = data.progress_mode === "local_scan" ? "Local Scan"
    : data.progress_mode === "custom_target" ? "Custom" : "Jiten";
  return (
    <div className="detection-reading">
      <div className="reading-meta">
        {target != null && pct != null ? <>
          <strong>{pct.toFixed(1)}%</strong>
          <span>{data.unique_chars_read.toLocaleString()} / {target.toLocaleString()} {tr("chars")}</span>
          <span className="reading-language">{tr(languageLabel(data.progress_language))}</span>
          {data.is_estimated && <span className="th-est-badge">{tr("~Est.")}</span>}
          <span>{tr(source)}</span>
        </> : <span>{tr("Unique Chars")} · {data.unique_chars_read.toLocaleString()}</span>}
        <ReadingRates {...readingRates(data)} />
      </div>
      {target != null && pct != null && (
        <div className="th-analytics-bar" role="progressbar" aria-label={tr("Reading progress")}
          aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100}>
          <div className="th-analytics-fill" style={{ width: Math.min(100, Math.max(0, pct)) + "%" }} />
        </div>
      )}
    </div>
  );
}

interface DetectionPageProps {
  active: boolean;
  darkSurface: boolean;
  debugEnvEnabled: boolean;
  config: AppConfig;
  games: GameEntry[];
  engineState: EngineStateSnapshot | null;
  onTogglePresence: () => Promise<void>;
  onToggleRecordTime: () => Promise<void>;
  onSetPin: (exePath: string) => Promise<void>;
  onSaveGames: (nextGames: GameEntry[]) => Promise<void>;
  onRefreshEngine: () => Promise<void>;
}

/**
 * Discord-style instant hover tooltip with viewport clamping & dynamic caret alignment.
 * Renders above the hovered element by default (flips below only if near the top edge)
 * and clamps strictly within the window viewport so long titles never clip off-screen.
 */
function HoverLabel({
  tooltip,
  className,
  style,
  children,
}: {
  tooltip: string;
  className?: string;
  style?: React.CSSProperties;
  children?: React.ReactNode;
}) {
  const [hovered, setHovered] = useState(false);
  const hostRef = useRef<HTMLDivElement | null>(null);
  const tipRef = useRef<HTMLDivElement | null>(null);
  const [tipPos, setTipPos] = useState<{
    left: number;
    top: number;
    placement: "top" | "bottom";
    arrowX: number;
    ready: boolean;
  }>({ left: -9999, top: -9999, placement: "top", arrowX: 16, ready: false });

  useLayoutEffect(() => {
    if (!hovered || !tooltip) {
      setTipPos((prev) => (prev.ready ? { ...prev, ready: false } : prev));
      return;
    }
    const updatePosition = () => {
      const host = hostRef.current;
      const tip = tipRef.current;
      if (!host || !tip) return;
      const hr = host.getBoundingClientRect();
      const tr = tip.getBoundingClientRect();
      const margin = 8;
      const gap = 10;
      const hostCenterX = hr.left + hr.width / 2;

      let placement: "top" | "bottom" = "top";
      let top = hr.top - tr.height - gap;
      if (top < margin) {
        placement = "bottom";
        top = Math.min(window.innerHeight - tr.height - margin, hr.bottom + gap);
      }

      const rawLeft = hostCenterX - tr.width / 2;
      const maxLeft = Math.max(margin, window.innerWidth - tr.width - margin);
      const left = Math.max(margin, Math.min(maxLeft, rawLeft));
      const arrowX = Math.max(12, Math.min(tr.width - 12, hostCenterX - left));

      setTipPos({ left, top, placement, arrowX, ready: true });
    };

    updatePosition();
    window.addEventListener("resize", updatePosition);
    window.addEventListener("scroll", updatePosition, true);
    return () => {
      window.removeEventListener("resize", updatePosition);
      window.removeEventListener("scroll", updatePosition, true);
    };
  }, [hovered, tooltip]);

  return (
    <div
      ref={hostRef}
      className={`hover-label-host ${className || ""}`}
      style={style}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      {children}
      {hovered &&
        tooltip &&
        createPortal(
          <div
            ref={tipRef}
            className="hover-instant-tip"
            role="tooltip"
            data-placement={tipPos.placement}
            data-ready={tipPos.ready ? "true" : "false"}
            style={
              {
                left: `${tipPos.left}px`,
                top: `${tipPos.top}px`,
                "--tip-arrow-x": `${tipPos.arrowX}px`,
              } as React.CSSProperties
            }
          >
            {tooltip}
          </div>,
          document.body,
        )}
    </div>
  );
}

export function DetectionPage({
  active,
  darkSurface,
  debugEnvEnabled,
  config,
  games,
  engineState,
  onTogglePresence,
  onToggleRecordTime,
  onSetPin,
  onSaveGames,
  onRefreshEngine,
}: DetectionPageProps) {
  const { tr } = useI18n();
  const [runningGames, setRunningGames] = useState<RunningGameEntry[]>([]);
  const [diagText, setDiagText] = useState("");
  const [dialog, setDialog] = useState<MessageDialogState | null>(null);
  const [showCoverPicker, setShowCoverPicker] = useState(false);
  const [heroImgBroken, setHeroImgBroken] = useState(false);
  const [previewImgBroken, setPreviewImgBroken] = useState(false);
  const [smallImgBroken, setSmallImgBroken] = useState(false);
  const infoColRef = useRef<HTMLDivElement | null>(null);
  const viewOnBtnRef = useRef<HTMLButtonElement | null>(null);
  const [heroCoverWidth, setHeroCoverWidth] = useState<number>(150);
  const [viewMenu, setViewMenu] = useState<{ x: number; y: number; items: ContextMenuEntry[] } | null>(null);

  const { session: liveSession, total: liveTotal, preview: elapsed } = usePlayback(active);
  const previewElapsedText = elapsed === null ? "" : elapsedStamp(elapsed);

  const game = engineState?.game || null;
  const preview = engineState?.preview || null;
  const status = preview?.status || engineState?.status || "";
  const presenceEnabled = engineState?.presence_enabled !== false;
  const recordTime = engineState?.record_time !== false;

  const coverUrl = (preview?.image || game?.image || "").trim();
  const largeCoverUrl = (preview?.large_image || coverUrl).trim();
  const smallImage = (preview?.small_image || "").trim();
  const smallIsHttp = /^https?:\/\//i.test(smallImage);

  useEffect(() => {
    setHeroImgBroken(false);
  }, [coverUrl]);

  useEffect(() => {
    setPreviewImgBroken(false);
  }, [largeCoverUrl]);

  useEffect(() => {
    setSmallImgBroken(false);
  }, [smallImage]);

  // Scale hero cover width proportionally with the full right-column height (5:7 VN cover ratio, clamped 150..228px)
  useLayoutEffect(() => {
    const col = infoColRef.current;
    if (!col) return;
    const syncWidth = () => {
      const h = Math.max(210, Math.round(col.getBoundingClientRect().height));
      const nextW = Math.max(150, Math.min(228, Math.round((h * 5) / 7)));
      setHeroCoverWidth((prev) => (Math.abs(prev - nextW) >= 2 ? nextW : prev));
    };
    syncWidth();
    if (typeof ResizeObserver === "undefined") return;
    let rafId = 0;
    const obs = new ResizeObserver(() => {
      if (rafId) cancelAnimationFrame(rafId);
      rafId = requestAnimationFrame(syncWidth);
    });
    obs.observe(col);
    return () => {
      if (rafId) cancelAnimationFrame(rafId);
      obs.disconnect();
    };
  }, []);

  // Poll running games for Detect Pin dropdown every 6s (matching `_pin_stamp > 6`)
  const fetchPinAndDiag = useCallback(() => {
    void invoke<RunningGameEntry[]>("engine_running_games_cmd")
      .then((list) => setRunningGames(list || []))
      .catch(() => {});
    if (debugEnvEnabled) {
      void invoke<string>("engine_debug_state_cmd")
        .then((txt) => setDiagText(txt || ""))
        .catch(() => {});
    } else {
      setDiagText("");
    }
  }, [debugEnvEnabled]);

  useEffect(() => {
    if (!active) return;
    fetchPinAndDiag();
    const id = window.setInterval(fetchPinAndDiag, 6000);
    return () => window.clearInterval(id);
  }, [active, game?.exe, status, fetchPinAndDiag]);

  const ratingLines = useMemo(() => buildDetectionRatingLines(game, tr), [game, tr]);
  const discordGreen = darkSurface ? "#57f287" : "#345e2e";
  const hasVndb = Boolean(game?.vndb_id);
  const buttonLabel = (config.presence?.button_label || "").trim() || tr("View on VNDB");
  const lastError = (engineState?.last_error || "").trim();

  const openExternalUrl = (url: string | null | undefined) => {
    if (!url) return;
    void invoke("open_url_cmd", { url }).catch(() => {});
  };

  const openVndb = () => {
    if (!game?.vndb_id) return;
    openExternalUrl(`https://vndb.org/${game.vndb_id}`);
  };

  const openViewOnMenu = () => {
    if (!game) return;
    const el = viewOnBtnRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const items: ContextMenuEntry[] = buildViewOnSites(game, tr).map((entry) => ({
      type: "item",
      id: `detect-view-${entry.site}`,
      label: entry.label,
      tooltip: entry.tooltip,
      disabled: !entry.url,
      onClick: () => openExternalUrl(entry.url),
    }));
    setViewMenu({ x: rect.left, y: rect.bottom + 4, items });
  };

  const handleChangeCover = () => {
    if (!game) {
      setDialog({ title: tr("Cover"), message: tr("No game is being detected.") });
      return;
    }
    setShowCoverPicker(true);
  };

  const pinOptions = useMemo(() => {
    const rows: Array<{ label: string; value: string }> = [{ label: tr("Auto"), value: "" }];
    for (const entry of runningGames) {
      const g = entry.game;
      const title = (g.original || g.title || g.exe || "").slice(0, 40);
      const exeLabel = entry.exe_name || basename(g.exe);
      rows.push({ label: `${title} (${exeLabel})`, value: g.exe || "" });
    }
    return rows;
  }, [runningGames, tr]);

  const pinnedExe = engineState?.pinned_exe || "";
  const effectivePinValue = pinOptions.some((o) => o.value === pinnedExe) ? pinnedExe : "";

  return (
    <div className="detection-page">
      {/* Header */}
      <div className="detection-header">
        <h1 className="h1">{tr("Detection")}</h1>
        <div style={{ flex: 1 }} />
        <button
          type="button"
          className="detection-toggle-btn"
          data-on={recordTime ? "true" : "false"}
          title={tr("Record Time: count the session, the total and the statistics")}
          onClick={() => void onToggleRecordTime()}
        >
          {tr(recordTime ? "Record Time: ON" : "Record Time: OFF")}
        </button>
        <button
          type="button"
          className="detection-toggle-btn"
          data-on={presenceEnabled ? "true" : "false"}
          onClick={() => void onTogglePresence()}
        >
          {tr(presenceEnabled ? "Presence: ON" : "Presence: OFF")}
        </button>
      </div>

      {/* Scrollable Body */}
      <div className="detection-scroll">
        {/* Info Card */}
        <div className="card detection-info-card">
          <div
            className="detection-cover-box"
            style={{ width: `${heroCoverWidth}px`, flexBasis: `${heroCoverWidth}px` }}
          >
            {coverUrl && !heroImgBroken ? (
              <img
                src={coverImgUrl(coverUrl)}
                alt=""
                onError={() => setHeroImgBroken(true)}
              />
            ) : (
              <span>VN</span>
            )}
          </div>

          <div ref={infoColRef} className="detection-info-col">
            <div className="caps">{tr("NOW READING")}</div>
            <div className="h2" style={{ wordBreak: "break-word" }}>
              {preview?.title || tr("No game yet")}
            </div>
            <div className="sub">
              {preview && game
                ? `${game.developer || tr("Unknown")}  \u00b7  ${
                    game.exe ? basename(game.exe) : tr("Not linked")
                  }`
                : tr("Start any game in your library and it will appear here automatically.")}
            </div>

            {preview && ratingLines.length > 0 && (
              <div className="detection-ratings-list">
                {ratingLines.map((line) =>
                  line.url ? (
                    <button
                      key={line.site}
                      type="button"
                      className="detection-rating-link"
                      title={line.tooltip}
                      aria-label={line.text}
                      onClick={() => openExternalUrl(line.url)}
                    >
                      <span className="detection-rating-site">{line.label}</span>
                      <span className="detection-rating-score">{line.score}</span>
                      <span className="detection-rating-meta">{line.meta}</span>
                    </button>
                  ) : (
                    <div key={line.site} className="detection-rating-row" aria-label={line.text}>
                      <span className="detection-rating-site">{line.label}</span>
                      <span className="detection-rating-score">{line.score}</span>
                      <span className="detection-rating-meta">{line.meta}</span>
                    </div>
                  ),
                )}
              </div>
            )}

            {preview && (
              <>
                <div className="detection-status-row">
                  <span
                    className="chip-label"
                    style={{
                      background: STATUS_COLOURS[status] || "var(--subtext)",
                      color: "#ffffff",
                    }}
                  >
                    {status ? tr(status) : "\u2014"}
                  </span>
                  {engineState?.time_suppressed_finished && (
                    <span className="detection-suppressed-hint">
                      {tr("Finished — time not recorded")}
                    </span>
                  )}
                </div>
                <div className="sub">
                  {fmtTr(tr("Total read  %s"), formatTime(liveTotal))}
                </div>
                <div className="sub">
                  {fmtTr(tr("Session  %s"), formatTime(liveSession))}
                </div>
              </>
            )}

            {game && config.texthook?.enabled && <ReadingProgress gameKey={readingKey(game)} />}
            <div style={{ flex: 1, minHeight: 8 }} />

            <div className="row" style={{ gap: 8 }}>
              <button type="button" className="btn" onClick={handleChangeCover}>
                {tr("Change cover")}
              </button>
              <button
                ref={viewOnBtnRef}
                type="button"
                className="btn"
                disabled={!game}
                onClick={openViewOnMenu}
              >
                <span>{tr("View on\u2026")}</span>
                <span style={{ fontSize: "7.5pt", opacity: 0.85, marginLeft: 4 }}>&#9662;</span>
              </button>
            </div>
          </div>
        </div>

        {/* Discord Preview Card */}
        <div className="card detection-preview-card">
          <div className="caps">{tr("DISCORD PREVIEW")}</div>

          <div className="detection-preview-body">
            {/* 90x90 host: 84x84 cover + 34x34 circular small badge */}
            <div className="pv-thumb">
              <HoverLabel
                tooltip={preview?.large_text || ""}
                className="pv-cover"
              >
                {largeCoverUrl && !previewImgBroken ? (
                  <img
                    src={coverImgUrl(largeCoverUrl)}
                    alt=""
                    onError={() => setPreviewImgBroken(true)}
                  />
                ) : (
                  <span>VN</span>
                )}
              </HoverLabel>

              {preview && smallImage && (
                <HoverLabel
                  tooltip={preview.small_text || smallImage}
                  className="pv-small"
                >
                  {smallIsHttp && !smallImgBroken ? (
                    <img
                      src={coverImgUrl(smallImage)}
                      alt=""
                      onError={() => setSmallImgBroken(true)}
                    />
                  ) : (
                    <span className="pv-small-marker">&#9679;</span>
                  )}
                </HoverLabel>
              )}
            </div>

            <div className="pv-text-col">
              <div className="h3 pv-line">{preview?.title || ""}</div>
              <div className="sub pv-line">{preview?.details || ""}</div>
              <div className="sub pv-line">{preview?.state || ""}</div>

              {(!preview || previewElapsedText) && (
                <div className="pv-timer-row">
                  <GamepadIcon size={14} color={discordGreen} />
                  <span style={{ color: discordGreen, fontSize: "8pt" }}>
                    {previewElapsedText}
                  </span>
                </div>
              )}

              {(!preview || hasVndb) && (
                <button
                  type="button"
                  className="btn-fake pv-button"
                  onClick={openVndb}
                >
                  {buttonLabel}
                </button>
              )}
            </div>
          </div>
        </div>

        {/* Detect Pin Row */}
        <div className="detection-pin-row">
          <label className="help" htmlFor="hp-detect-pin">
            {tr("Detect")}
          </label>
          <select
            id="hp-detect-pin"
            className="select"
            style={{ width: 260 }}
            title={tr("Force detection to one running game")}
            value={effectivePinValue}
            onChange={(e) => void onSetPin(e.target.value)}
          >
            {pinOptions.map((opt) => (
              <option key={opt.value || "__auto__"} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>

        {/* Routes Card */}
        <div className="card">
          <RoutesEditor
            game={game}
            totalSeconds={liveTotal}
            onChanged={() => {
              void onRefreshEngine();
            }}
          />
        </div>

        {/* Diagnostics & Engine Error */}
        {debugEnvEnabled && diagText && <div className="help selectable-text">{diagText}</div>}
        {engineState?.rpc_error && engineState.presence_enabled && (
          <div className="help selectable-text" role="status">
            Discord · {engineState.rpc_error.replace(/^rpc: /, "")}
          </div>
        )}
        {lastError && (
          <div className="help selectable-text" style={{ color: "#e05a4a" }}>
            {"\u26a0  " + lastError.slice(0, 200)}
          </div>
        )}
      </div>

      {viewMenu && (
        <ContextMenu
          x={viewMenu.x}
          y={viewMenu.y}
          items={viewMenu.items}
          onClose={() => setViewMenu(null)}
        />
      )}

      {dialog && <MessageDialog dialog={dialog} onClose={() => setDialog(null)} />}

      {showCoverPicker && game && (
        <CoverPickerDialog
          vndbId={game.vndb_id}
          currentImage={game.image}
          gameTitle={game.original || game.title}
          gameDeveloper={game.developer}
          onSelect={(urlOrPath, remoteUrl) => {
            const targetKey = gameIdentityKey(game);
            const next = games.map((g) =>
              gameIdentityKey(g) === targetKey ? applyGameCover(g, urlOrPath, remoteUrl) : g,
            );
            void onSaveGames(next).then(() => onRefreshEngine());
          }}
          onClose={() => setShowCoverPicker(false)}
        />
      )}
    </div>
  );
}
