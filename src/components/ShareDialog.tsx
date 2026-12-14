import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ModalShell } from "./Dialogs";
import { useI18n } from "../i18n";
import { fmtTr } from "../lib/format";
import { coverImgUrl } from "../lib/media";
import { localDay, type Dashboard, type Session, type UiSave } from "../lib/statistics";
import {
  blocks,
  keys,
  normalize,
  preset,
  drawShare,
  clamp,
  type Key,
  type Block,
  type Options,
  type ShareHeatmapInput,
} from "../lib/canva";
import type { ThemePalette } from "../theme";

type Props = {
  data: Dashboard;
  heatmap?: ShareHeatmapInput;
  palette: ThemePalette;
  options: unknown;
  saveUi: UiSave;
  onClose: () => void;
};

type PresetId = "stacked" | "two_col" | "banner";

const SIZES = [
  "Auto (880)",
  "1040 × 620",
  "1120 × 520",
  "1200 × 675 (16:9)",
  "960 × 960 (Square)",
];

const BG_SWATCHES: ReadonlyArray<{ label: string; color: string }> = [
  { label: "Auto", color: "" },
  { label: "Obsidian", color: "#0f1117" },
  { label: "Midnight", color: "#131726" },
  { label: "Charcoal", color: "#18191e" },
  { label: "Snow", color: "#f6f8fb" },
  { label: "Paper", color: "#f5f1e8" },
];

async function buildCsvBytes(data: Dashboard) {
  const rows = await invoke<Session[]>("stats_sessions_cmd", {
    dayFrom: data.dayFrom,
    dayTo: data.dayTo,
    limit: 100000,
  });
  if (!rows.length) return null;
  const lines = rows.map((r) => {
    const date = new Date(r.start_ts * 1000);
    const time = r.start_ts ? localDay(date) + " " + date.toTimeString().slice(0, 8) : "";
    return [r.day, '"' + r.title.replaceAll('"', '""') + '"', Math.round(r.seconds), time].join(",");
  });
  return new TextEncoder().encode(
    "\ufeffdate,visual_novel,seconds,started_at\r\n" + lines.join("\r\n") + "\r\n",
  );
}

function PresetGlyph({ kind }: { kind: PresetId }) {
  if (kind === "stacked") {
    return (
      <svg width="26" height="20" viewBox="0 0 26 20" fill="none" aria-hidden="true">
        <rect x="2" y="2" width="22" height="3.5" rx="1.2" fill="currentColor" opacity="0.85" />
        <rect x="2" y="7.2" width="22" height="4.2" rx="1.2" fill="currentColor" opacity="0.55" />
        <rect x="2" y="13" width="22" height="5" rx="1.2" fill="currentColor" opacity="0.38" />
      </svg>
    );
  }
  if (kind === "two_col") {
    return (
      <svg width="26" height="20" viewBox="0 0 26 20" fill="none" aria-hidden="true">
        <rect x="2" y="2" width="22" height="3" rx="1.2" fill="currentColor" opacity="0.85" />
        <rect x="2" y="6.8" width="9.5" height="4.2" rx="1.2" fill="currentColor" opacity="0.55" />
        <rect x="2" y="12.5" width="9.5" height="5.5" rx="1.2" fill="currentColor" opacity="0.4" />
        <rect x="13.2" y="6.8" width="10.8" height="11.2" rx="1.2" fill="currentColor" opacity="0.6" />
      </svg>
    );
  }
  return (
    <svg width="26" height="20" viewBox="0 0 26 20" fill="none" aria-hidden="true">
      <rect x="2" y="2" width="10.5" height="4" rx="1.2" fill="currentColor" opacity="0.85" />
      <rect x="14" y="2" width="10" height="4" rx="1.2" fill="currentColor" opacity="0.6" />
      <rect x="2" y="7.8" width="10.5" height="10.2" rx="1.2" fill="currentColor" opacity="0.45" />
      <rect x="14" y="7.8" width="10" height="10.2" rx="1.2" fill="currentColor" opacity="0.55" />
    </svg>
  );
}

function detectActivePreset(opt: Options): PresetId | null {
  if (opt.canvas_w === 1120) return "banner";
  if (opt.canvas_w === 1040) return "two_col";
  if (opt.canvas_w === 880) return "stacked";
  return null;
}

export function ShareDialog({ data, heatmap, palette, options, saveUi, onClose }: Props) {
  const { tr } = useI18n();
  const [opt, set] = useState(() => normalize(options));
  const { canvas_w: w, canvas_h: h } = opt;

  // Clean preview by default; users opt into manual drag/resize when they want fine tweaks
  const [editLayout, setEditLayout] = useState(false);
  const [selected, select] = useState<Key | null>(null);
  const [message, setMessage] = useState("");
  const [messageKind, setMessageKind] = useState<"info" | "ok" | "err">("info");
  const [copiedFlash, setCopiedFlash] = useState(false);
  const [busy, setBusy] = useState(false);
  const [historyLen, setHistoryLen] = useState(0);

  const history = useRef<Options[]>([]);
  const canvas = useRef<HTMLCanvasElement>(null);
  const workspace = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(0.6);
  const images = useRef(new Map<string, HTMLImageElement>());
  const [, refresh] = useState(0);
  const drag = useRef<{ key: Key; mode: string; x: number; y: number; b: Block } | null>(null);
  const [guides, setGuides] = useState<{ x?: number; y?: number }>({});
  const copiedTimerRef = useRef<number | null>(null);
  const msgTimerRef = useRef<number | null>(null);

  const activePreset = useMemo(() => detectActivePreset(opt), [opt]);

  const remember = () => {
    history.current.push(opt);
    if (history.current.length > 30) history.current.shift();
    setHistoryLen(history.current.length);
  };

  const apply = (patch: Partial<Options>) => {
    remember();
    set(normalize({ ...opt, ...patch }));
  };

  const undo = () => {
    const prev = history.current.pop();
    setHistoryLen(history.current.length);
    if (prev) set(prev);
  };

  const patchBlock = (k: Key, b: Partial<Block>) => ({
    ...opt.blocks,
    [k]: { ...opt.blocks[k], ...b },
  });

  const latest = useRef({ opt, saveUi });
  latest.current = { opt, saveUi };
  useEffect(() => {
    return () => {
      if (copiedTimerRef.current !== null) window.clearTimeout(copiedTimerRef.current);
      if (msgTimerRef.current !== null) window.clearTimeout(msgTimerRef.current);
      for (const image of images.current.values()) image.onload = null;
      images.current.clear();
      latest.current.saveUi({ share_options: latest.current.opt });
    };
  }, []);

  useLayoutEffect(() => {
    const host = workspace.current;
    if (!host) return;
    const recalc = () => {
      const availW = Math.max(180, host.clientWidth - 44);
      const availH = Math.max(180, host.clientHeight - 54);
      setScale(Math.max(0.2, Math.min(availW / w, availH / h, 1)));
    };
    recalc();
    const observer = new ResizeObserver(recalc);
    observer.observe(host);
    return () => observer.disconnect();
  }, [w, h]);

  useLayoutEffect(() => {
    if (opt.show_covers) {
      for (const row of data.rows.slice(0, opt.top_n)) {
        const url = row.image;
        if (!url || images.current.has(url)) continue;
        const img = new Image();
        img.crossOrigin = "anonymous";
        img.onload = () => refresh((n) => n + 1);
        images.current.set(url, img);
        img.src = coverImgUrl(url);
      }
    }
    if (canvas.current) {
      drawShare(canvas.current, opt, data, palette, tr, images.current, heatmap);
    }
  });

  function showToast(text: string, kind: "info" | "ok" | "err" = "info") {
    setMessage(text);
    setMessageKind(kind);
    if (msgTimerRef.current !== null) window.clearTimeout(msgTimerRef.current);
    if (text && kind !== "err") {
      msgTimerRef.current = window.setTimeout(() => {
        setMessage("");
        msgTimerRef.current = null;
      }, 3600);
    }
  }

  function move(e: React.PointerEvent) {
    const d = drag.current;
    if (!d) return;
    const { key, mode, b } = d;
    const dx = (e.clientX - d.x) / scale;
    const dy = (e.clientY - d.y) / scale;
    const grid = (v: number) => (opt.snap ? Math.round(v / 8) * 8 : Math.round(v));
    const next = { ...b };
    if (mode === "move") {
      const targets = { x: [w / 2, 28, w - 28], y: [h / 2, 24, h - 24] };
      for (const k of keys) {
        const o = opt.blocks[k];
        if (k === key || !o.visible) continue;
        targets.x.push(o.x, o.x + o.w, o.x + o.w / 2);
        targets.y.push(o.y, o.y + o.h, o.y + o.h / 2);
      }
      const marks: { x?: number; y?: number } = {};
      const align = (axis: "x" | "y", pos: number, len: number) => {
        const v = grid(pos);
        if (opt.snap) {
          for (const diff of [0, len / 2, len]) {
            const target = targets[axis].find((t) => Math.abs(v + diff - t) <= 6);
            if (target != null) {
              marks[axis] = target;
              return target - diff;
            }
          }
        }
        return v;
      };
      next.x = clamp(align("x", b.x + dx, b.w), 8, w - b.w - 8);
      next.y = clamp(align("y", b.y + dy, b.h), 8, h - b.h - 8);
      setGuides(marks);
    } else {
      if (mode.includes("r")) {
        next.w = clamp(grid(b.w + dx), key === "list" ? 240 : 180, w - b.x - 8);
      }
      if (mode.includes("b")) {
        next.h = clamp(
          grid(b.h + dy),
          key === "header" ? 52 : key === "metrics" ? 72 : 110,
          h - b.y - 8,
        );
      }
    }
    set({ ...opt, blocks: patchBlock(key, next) });
  }

  const endDrag = () => {
    drag.current = null;
    setGuides({});
  };

  async function output(action: "png" | "csv" | "copy") {
    setBusy(true);
    try {
      let bytes: Uint8Array | null;
      if (action === "csv") {
        bytes = await buildCsvBytes(data);
      } else {
        const loaded = images.current;
        await Promise.all([...loaded.values()].map((img) => img.decode().catch(() => undefined)));
        const clean = document.createElement("canvas");
        clean.width = w;
        clean.height = h;
        drawShare(clean, opt, data, palette, tr, loaded, heatmap);
        const blob = await new Promise<Blob>((resolve, reject) =>
          clean.toBlob(
            (b) => (b ? resolve(b) : reject(Error(tr("Could not save the image.")))),
            "image/png",
          ),
        );
        bytes = new Uint8Array(await blob.arrayBuffer());
      }
      if (!bytes) {
        showToast(tr("Nothing recorded in this range."), "info");
        return;
      }
      const path = await invoke<string | null>("share_export_cmd", bytes, {
        headers: { "x-export": action, "x-date": data.dayTo },
      });
      if (action === "copy") {
        setCopiedFlash(true);
        if (copiedTimerRef.current !== null) window.clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = window.setTimeout(() => {
          setCopiedFlash(false);
          copiedTimerRef.current = null;
        }, 2200);
        showToast(tr("Copied image to clipboard."), "ok");
      } else if (path) {
        showToast(action === "png" ? fmtTr(tr("Saved image to %s"), path) : path, "ok");
      }
    } catch (e) {
      showToast(String(e), "err");
    } finally {
      setBusy(false);
    }
  }

  const applyPreset = (id: PresetId, forceHeatmap?: boolean) => {
    const useHm = forceHeatmap ?? opt.blocks.heatmap.visible;
    const next = preset(id, opt.top_n, useHm);
    // Preserve each block's current visibility toggle when switching layout presets
    const mergedBlocks = { ...next.blocks };
    for (const k of keys) {
      mergedBlocks[k] = {
        ...mergedBlocks[k],
        visible: k === "heatmap" ? useHm : opt.blocks[k].visible,
      };
    }
    apply({ ...next, blocks: mergedBlocks });
  };

  const toggleBlock = (k: Key, visible: boolean) => {
    if (k === "heatmap" && activePreset) {
      applyPreset(activePreset, visible);
      return;
    }
    apply({ blocks: patchBlock(k, { visible }) });
  };

  return (
    <ModalShell width={1080} title={tr("Share Statistics")} onClose={onClose}>
      <div
        className="col share share-studio"
        onKeyDown={(e) => {
          if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
          if (e.ctrlKey && e.key.toLowerCase() === "z") {
            e.preventDefault();
            undo();
            return;
          }
          if (!e.key.startsWith("Arrow") || e.target instanceof HTMLSelectElement) return;
          const targetKey = selected || "metrics";
          if (!opt.blocks[targetKey]?.visible) return;
          e.preventDefault();
          const step = e.shiftKey ? 8 : 2;
          const b = opt.blocks[targetKey];
          apply({
            blocks: patchBlock(targetKey, {
              x: b.x + (e.key === "ArrowLeft" ? -step : e.key === "ArrowRight" ? step : 0),
              y: b.y + (e.key === "ArrowUp" ? -step : e.key === "ArrowDown" ? step : 0),
            }),
          });
        }}
      >
        <div className="share-main">
          {/* Left Stage: Clean Live Preview + Subtle Top Utility Strip */}
          <div className="share-stage-col">
            <div className="share-stage-bar">
              <div className="share-meta-pill">
                <span>
                  {w} × {h}
                </span>
                <span className="share-meta-dot" aria-hidden="true">
                  ·
                </span>
                <span>{Math.round(scale * 100)}%</span>
              </div>

              <div style={{ flex: 1 }} />

              {editLayout && (
                <div className="share-edit-tools">
                  <label className="checkbox-label share-compact-check">
                    <input
                      type="checkbox"
                      className="checkbox"
                      checked={opt.snap}
                      onChange={(e) => apply({ snap: e.target.checked })}
                    />
                    <span>{tr("Snap")}</span>
                  </label>
                  <button
                    type="button"
                    className="btn share-mini-btn"
                    disabled={historyLen === 0}
                    title="Ctrl+Z"
                    onClick={undo}
                  >
                    {tr("Undo")}
                  </button>
                  <button
                    type="button"
                    className="btn share-mini-btn"
                    onClick={() => {
                      const visible = Object.values(opt.blocks).filter((b) => b.visible);
                      if (visible.length) {
                        apply({ canvas_h: Math.max(...visible.map((b) => b.y + b.h)) + 24 });
                      }
                    }}
                  >
                    {tr("Auto-fit height")}
                  </button>
                </div>
              )}

              <button
                type="button"
                className="btn share-mode-toggle"
                data-active={editLayout ? "true" : "false"}
                onClick={() => {
                  setEditLayout((prev) => {
                    const next = !prev;
                    if (!next) select(null);
                    return next;
                  });
                }}
              >
                <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                  <path
                    d="M2.5 5.5V2.5h3M13.5 5.5V2.5h-3M2.5 10.5v3h3M13.5 10.5v3h-3"
                    stroke="currentColor"
                    strokeWidth="1.5"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
                <span>{editLayout ? tr("Done editing") : tr("Customize layout")}</span>
              </button>
            </div>

            <div
              ref={workspace}
              tabIndex={0}
              autoFocus
              className="share-work"
              data-editing={editLayout ? "true" : "false"}
              onPointerDown={() => select(null)}
              onPointerMove={move}
              onPointerUp={endDrag}
              onPointerCancel={endDrag}
            >
              <div
                className="share-board"
                style={{ width: Math.round(w * scale), height: Math.round(h * scale) }}
              >
                <canvas ref={canvas} width={w} height={h} />
                {editLayout &&
                  keys.map((k) => {
                    const b = opt.blocks[k];
                    const isSel = selected === k;
                    const badgeInside = b.y * scale < 24;
                    return (
                      b.visible && (
                        <div
                          key={k}
                          className="share-block"
                          data-selected={isSel ? "true" : "false"}
                          style={{
                            left: b.x * scale,
                            top: b.y * scale,
                            width: b.w * scale,
                            height: b.h * scale,
                          }}
                          onPointerDown={(e) => {
                            if (e.button !== 0) return;
                            e.stopPropagation();
                            e.preventDefault();
                            workspace.current?.focus();
                            select(k);
                            remember();
                            e.currentTarget.setPointerCapture(e.pointerId);
                            drag.current = {
                              key: k,
                              x: e.clientX,
                              y: e.clientY,
                              mode: (e.target as HTMLElement).dataset.mode || "move",
                              b,
                            };
                          }}
                        >
                          {isSel && (
                            <>
                              <span className="share-block-tag" data-inside={badgeInside ? "true" : "false"}>
                                {tr(blocks[k])} · {b.w}×{b.h}
                              </span>
                              <i data-mode="r" />
                              <i data-mode="b" />
                              <i data-mode="br" />
                            </>
                          )}
                        </div>
                      )
                    );
                  })}
                {guides.x != null && <div className="snap-v" style={{ left: guides.x * scale }} />}
                {guides.y != null && <div className="snap-h" style={{ top: guides.y * scale }} />}
              </div>

              {editLayout && (
                <div className="share-stage-hint help">
                  {tr("Drag blocks to move · Drag handles to resize · Arrow keys nudge · Ctrl+Z undo")}
                </div>
              )}
            </div>
          </div>

          {/* Right Inspector: Clean Grouped Controls (Layout / Content / Appearance) */}
          <aside className="share-inspector">
            {/* 1. Layout */}
            <section className="share-section">
              <div className="caps">{tr("LAYOUT")}</div>
              <div className="share-preset-grid">
                {(
                  [
                    ["stacked", "Stacked"],
                    ["two_col", "2-Column"],
                    ["banner", "Wide Banner"],
                  ] as const
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    className="share-preset-card"
                    data-active={activePreset === id ? "true" : "false"}
                    onClick={() => applyPreset(id)}
                  >
                    <PresetGlyph kind={id} />
                    <span>{tr(label)}</span>
                  </button>
                ))}
              </div>

              <div className="share-field-row">
                <span className="sub">{tr("Canvas")}</span>
                <select
                  className="select share-select-flex"
                  value=""
                  onChange={(e) => {
                    const [cw, ch] = e.target.value.split(" × ").map((s) => parseInt(s, 10));
                    apply(ch ? { canvas_w: cw, canvas_h: ch } : preset("stacked", opt.top_n));
                  }}
                >
                  <option value="" disabled>
                    {w} × {h}
                  </option>
                  {SIZES.map((s) => (
                    <option key={s} value={s}>
                      {tr(s)}
                    </option>
                  ))}
                </select>
              </div>
            </section>

            {/* 2. Content & Blocks */}
            <section className="share-section">
              <div className="caps">{tr("CONTENT")}</div>
              <div className="share-toggle-list">
                {keys.map((k) => (
                  <label key={k} className="checkbox-label share-toggle-item">
                    <input
                      type="checkbox"
                      className="checkbox"
                      checked={opt.blocks[k].visible}
                      onChange={(e) => toggleBlock(k, e.target.checked)}
                    />
                    <span>{tr(blocks[k])}</span>
                  </label>
                ))}
              </div>

              <div className="share-divider" />

              <label
                className="checkbox-label share-toggle-item"
                data-disabled={!opt.blocks.list.visible ? "true" : "false"}
              >
                <input
                  type="checkbox"
                  className="checkbox"
                  disabled={!opt.blocks.list.visible}
                  checked={opt.show_covers}
                  onChange={(e) => apply({ show_covers: e.target.checked })}
                />
                <span>{tr("Show covers")}</span>
              </label>

              <div className="share-field-row">
                <span className="sub">{tr("Top VNs")}</span>
                <div className="share-seg" data-disabled={!opt.blocks.list.visible ? "true" : "false"}>
                  {[3, 5, 8, 10, 12].map((n) => (
                    <button
                      key={n}
                      type="button"
                      className="share-seg-btn"
                      disabled={!opt.blocks.list.visible}
                      data-active={opt.top_n === n ? "true" : "false"}
                      onClick={() => apply({ top_n: n })}
                    >
                      {n}
                    </button>
                  ))}
                </div>
              </div>

              <div className="share-input-stack">
                <input
                  className="input"
                  placeholder={tr("Reading Statistics")}
                  value={opt.title}
                  onChange={(e) => apply({ title: e.target.value })}
                />
                <input
                  className="input"
                  placeholder={tr("Date range")}
                  value={opt.subtitle}
                  onChange={(e) => apply({ subtitle: e.target.value })}
                />
              </div>
            </section>

            {/* 3. Appearance */}
            <section className="share-section">
              <div className="caps">{tr("APPEARANCE")}</div>
              <div className="share-seg">
                {(
                  [
                    ["auto", "Match app"],
                    ["dark", "Dark"],
                    ["light", "Light"],
                  ] as const
                ).map(([val, label]) => (
                  <button
                    key={val}
                    type="button"
                    className="share-seg-btn"
                    data-active={opt.theme === val ? "true" : "false"}
                    onClick={() => apply({ theme: val })}
                  >
                    {tr(label)}
                  </button>
                ))}
              </div>

              <div className="share-bg-block">
                <div className="share-field-row">
                  <span className="sub">{tr("Background")}</span>
                  {opt.background && (
                    <button
                      type="button"
                      className="share-link-reset"
                      onClick={() => apply({ background: "" })}
                    >
                      {tr("Reset")}
                    </button>
                  )}
                </div>
                <div className="share-swatches">
                  {BG_SWATCHES.map((sw) => {
                    const isActive =
                      (sw.color === "" && !opt.background) ||
                      (sw.color !== "" && opt.background.toLowerCase() === sw.color.toLowerCase());
                    return (
                      <button
                        key={sw.label}
                        type="button"
                        className="share-swatch"
                        data-active={isActive ? "true" : "false"}
                        data-auto={sw.color === "" ? "true" : "false"}
                        title={tr(sw.label)}
                        style={sw.color ? { background: sw.color } : undefined}
                        onClick={() => apply({ background: sw.color })}
                      />
                    );
                  })}
                  <label
                    className="share-swatch share-swatch-picker"
                    title={tr("Custom color")}
                    style={{ background: opt.background || palette.bg }}
                  >
                    <input
                      type="color"
                      value={opt.background || palette.bg}
                      onChange={(e) => apply({ background: e.target.value })}
                    />
                  </label>
                </div>
              </div>
            </section>
          </aside>
        </div>

        {/* Footer Action Bar */}
        <div className="share-footer">
          <div className="share-footer-left">
            <button
              type="button"
              className="btn share-action-btn"
              disabled={busy}
              onClick={() => void output("csv")}
            >
              {tr("Export CSV…")}
            </button>
            <button
              type="button"
              className="btn share-action-btn"
              disabled={busy}
              onClick={() => void output("png")}
            >
              {tr("Save PNG…")}
            </button>
          </div>

          <div className="share-footer-status">
            {message && (
              <div className="share-toast" data-kind={messageKind} role="status">
                {messageKind === "ok" && (
                  <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                    <path
                      d="M3.2 8.4l3.1 3.1 6.5-6.8"
                      stroke="currentColor"
                      strokeWidth="2"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                )}
                <span>{message}</span>
              </div>
            )}
          </div>

          <div className="share-footer-right">
            <button
              type="button"
              className="btn-primary share-copy-btn"
              data-copied={copiedFlash ? "true" : "false"}
              disabled={busy}
              onClick={() => void output("copy")}
            >
              {copiedFlash ? (
                <>
                  <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                    <path
                      d="M3 8.5l3.2 3.2L13 4.8"
                      stroke="currentColor"
                      strokeWidth="2.1"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                  <span>{tr("Copied!")}</span>
                </>
              ) : (
                <span>{tr("Copy image")}</span>
              )}
            </button>
            <button type="button" className="btn" onClick={onClose}>
              {tr("Close")}
            </button>
          </div>
        </div>
      </div>
    </ModalShell>
  );
}
