import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ModalShell } from "./Dialogs";
import { ContextMenu } from "./ContextMenu";
import { useI18n } from "../i18n";
import { usePointerReorder } from "../lib/pointerReorder";
import { fmtTr, formatStartTime, formatTime } from "../lib/format";
import {
  selectItems,
  type GameStat,
  type MergedSessionsPage,
  type Range,
  type Session,
  type UiSave,
  type VisualSessionRow,
} from "../lib/statistics";
import type { AppConfig, LibraryHeaderState } from "../types";

let pageSize = 100;
type Props = Range & {
  game: GameStat | null;
  revision: number;
  busy: boolean;
  config: AppConfig;
  saveUi: UiSave;
  onDelete: (ids?: number[], mergedRowCount?: number) => void;
  onClose: () => void;
  onPick: (title: string) => void;
};

function formatMergedPartsTooltip(row: VisualSessionRow, tr: (s: string) => string): string | undefined {
  if (!row.parts || row.parts.length <= 1) return undefined;
  const spansDays = row.parts.some((p) => p.day !== row.day);
  const header = fmtTr(tr("Merged from %d raw sessions:"), row.parts.length);
  const lines = row.parts.map((p) => {
    const stamp = formatStartTime(p.start_ts) || "—";
    const prefix = spansDays ? `${p.day} ${stamp}` : stamp;
    return `${prefix} · ${formatTime(p.seconds)}`;
  });
  return [header, ...lines].join("\n");
}

export function AllSessionsDialog({
  game,
  dayFrom,
  dayTo,
  revision,
  busy,
  config,
  saveUi,
  onDelete,
  onClose,
  onPick,
}: Props) {
  const { tr } = useI18n();
  const mergeEnabled = Boolean(config.merge_sessions_enabled);
  const mergeGapMinutes = Math.max(
    1,
    Math.min(60, Math.round(Number(config.merge_sessions_gap_minutes) || 3)),
  );
  const [page, setPage] = useState(0),
    [size, setSize] = useState(pageSize);
  const [query, search] = useState(""),
    [rows, setRows] = useState<VisualSessionRow[]>([]),
    [count, setCount] = useState(0),
    [rawCount, setRawCount] = useState(0);
  const [ids, choose] = useState<number[]>([]),
    anchor = useRef<number>(undefined);
  const [menu, show] = useState<{ x: number; y: number } | null>(null);
  const [error, setError] = useState("");
  const title = game?.title,
    vndbId = game?.vndb_id;
  const pages = Math.max(1, Math.ceil(count / size));
  const header = (config.ui?.sessions_header || {}) as LibraryHeaderState;
  const cols = ["Date", "Visual novel", "Length", "Started"];
  const order = header.order || [0, 1, 2, 3],
    hidden = header.hidden || [],
    widths = header.widths || [100, 300, 126, 110];
  const visible = order.filter((i) => !hidden.includes(i));
  const colReorder = usePointerReorder({
    axis: "x",
    threshold: 6,
    ignoreSelector: "span",
    onCommit: (fromVisIdx, toVisIdx) => {
      const from = visible[fromVisIdx];
      const to = visible[toVisIdx];
      if (from === undefined || to === undefined || from === to) return;
      const next = order.filter((n) => n !== from);
      next.splice(order.indexOf(to), 0, from);
      save({ order: next });
    },
  });
  const save = (patch: LibraryHeaderState) => saveUi({ sessions_header: { ...header, ...patch } });
  const deleteSelectedRows = () => {
    if (!ids.length || busy) return;
    const selectedSet = new Set(ids);
    const rawIds: number[] = [];
    const seen = new Set<number>();
    let visualCount = 0;
    for (const row of rows) {
      if (!selectedSet.has(row.id)) continue;
      visualCount++;
      const underlying = row.raw_ids?.length ? row.raw_ids : [row.id];
      for (const rid of underlying) {
        if (!seen.has(rid)) {
          seen.add(rid);
          rawIds.push(rid);
        }
      }
    }
    if (rawIds.length) onDelete(rawIds, mergeEnabled ? visualCount : undefined);
  };
  useEffect(() => {
    let valid = true;
    choose([]);
    anchor.current = undefined;
    const args = { dayFrom, dayTo, title, vndbId };
    const q = query.trim().toLowerCase();
    const timer = setTimeout(
      async () => {
        try {
          if (mergeEnabled) {
            const res = await invoke<MergedSessionsPage>("stats_merged_sessions_cmd", {
              ...args,
              gapMinutes: mergeGapMinutes,
              query: q || null,
              limit: size,
              offset: page * size,
            });
            if (!valid) return;
            const n = res.merged_count;
            setCount(n);
            setRawCount(res.raw_count);
            const clampedPage = Math.min(page, Math.max(0, Math.ceil(n / size) - 1));
            if (clampedPage !== page) {
              setPage(clampedPage);
              return;
            }
            setRows(res.rows || []);
            setError("");
            return;
          }
          const [total, items] = await Promise.all([
            invoke<number>("stats_count_sessions_cmd", args),
            invoke<Session[]>("stats_sessions_cmd", {
              ...args,
              limit: q ? null : size,
              offset: q ? 0 : page * size,
            }),
          ]);
          if (!valid) return;
          const matches = q
            ? items.filter((s) => (s.title + " " + s.day).toLowerCase().includes(q))
            : items;
          const n = q ? matches.length : total;
          setCount(n);
          setRawCount(n);
          setPage(Math.min(page, Math.max(0, Math.ceil(n / size) - 1)));
          const sliced = q ? matches.slice(page * size, (page + 1) * size) : matches;
          setRows(
            sliced.map((s) => ({
              ...s,
              raw_ids: [s.id],
              parts: [{ id: s.id, day: s.day, start_ts: s.start_ts, seconds: s.seconds }],
            })),
          );
          setError("");
        } catch (e) {
          if (valid) setError(String(e));
        }
      },
      q ? 150 : 0,
    );
    return () => {
      valid = false;
      clearTimeout(timer);
    };
  }, [dayFrom, dayTo, title, vndbId, page, size, revision, query, mergeEnabled, mergeGapMinutes]);
  return (
    <ModalShell
      width={720}
      title={title ? fmtTr(tr("Sessions – %s"), title) : tr("All sessions")}
      onClose={onClose}
    >
      <div className="col history">
        <div className="row sub">
          {title
            ? fmtTr(tr("Sessions of %s between %s and %s"), title, dayFrom, dayTo)
            : fmtTr(tr("Every reading session between %s and %s"), dayFrom, dayTo)}
          {title && (
            <button className="btn" onClick={() => onPick(title)}>
              {tr("Chart color")}
            </button>
          )}
        </div>
        <div className="row">
          <input
            className="input"
            placeholder={tr("Search title…")}
            value={query}
            onChange={(e) => {
              search(e.target.value);
              setPage(0);
            }}
          />
          <span className="sub sessions-count-summary">
            {error ||
              (mergeEnabled
                ? fmtTr(tr("%d sessions (%d raw)"), count, rawCount)
                : fmtTr(tr("%d sessions"), count))}
          </span>
        </div>
        <div className="row">
          {tr("Rows per page")}
          <select
            className="select"
            style={{ marginRight: "auto" }}
            value={size}
            onChange={(e) => {
              pageSize = Number(e.target.value);
              setSize(pageSize);
              setPage(0);
            }}
          >
            {[50, 100, 250, 500, 1000].map((n) => (
              <option key={n}>{n}</option>
            ))}
          </select>
          <button className="btn" disabled={!page} onClick={() => setPage(page - 1)}>
            {tr("‹ Previous")}
          </button>
          {fmtTr(tr("Page %d of %d"), page + 1, pages)}
          <button className="btn" disabled={page >= pages - 1} onClick={() => setPage(page + 1)}>
            {tr("Next ›")}
          </button>
        </div>
        <div
          className="history-table"
          tabIndex={0}
          onKeyDown={(e) => {
            if (e.ctrlKey && e.key === "a") {
              e.preventDefault();
              choose(rows.map((r) => r.id));
            }
            if (e.key === "Delete" && ids.length && !busy) deleteSelectedRows();
          }}
        >
          <table className="table" style={{ minWidth: visible.reduce((n, i) => n + widths[i], 0) }}>
            <thead>
              <tr
                ref={colReorder.containerRef as React.RefObject<HTMLTableRowElement>}
                onContextMenu={(e) => {
                  e.preventDefault();
                  show({ x: e.clientX, y: e.clientY });
                }}
              >
                {visible.map((i, visIdx) => (
                  <th
                    key={i}
                    data-reorder-idx={visIdx}
                    data-dragging={colReorder.dragState?.fromIndex === visIdx ? "true" : "false"}
                    style={{ width: widths[i], ...colReorder.getItemStyle(visIdx) }}
                    onPointerDown={(e) => colReorder.startDrag(visIdx, e)}
                  >
                    {tr(cols[i])}
                    <span
                      onPointerDown={(e) => {
                        e.stopPropagation();
                        e.preventDefault();
                        const start = e.clientX,
                          th = e.currentTarget.parentElement!;
                        const move = (ev: PointerEvent) =>
                          (th.style.width = Math.max(55, widths[i] + ev.clientX - start) + "px");
                        window.addEventListener("pointermove", move);
                        window.addEventListener(
                          "pointerup",
                          () => {
                            window.removeEventListener("pointermove", move);
                            const next = [...widths];
                            next[i] = parseFloat(th.style.width);
                            save({ widths: next });
                          },
                          { once: true },
                        );
                      }}
                    />
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => {
                const mergeCount = r.raw_ids?.length ?? 1;
                const partsTip = formatMergedPartsTooltip(r, tr);
                return (
                  <tr
                    key={r.id}
                    data-selected={ids.includes(r.id)}
                    onClick={(e) => {
                      choose(
                        selectItems(
                          rows.map((x) => x.id),
                          ids,
                          r.id,
                          anchor.current,
                          e,
                        ),
                      );
                      if (!e.shiftKey) anchor.current = r.id;
                    }}
                  >
                    {visible.map((i) => (
                      <td
                        key={i}
                        title={i === 1 ? r.title : i === 2 ? partsTip : undefined}
                      >
                        {i === 2 && mergeCount > 1 ? (
                          <span className="session-length-cell">
                            <span>{formatTime(r.seconds)}</span>
                            <span className="session-merge-badge" title={partsTip}>
                              ×{mergeCount}
                            </span>
                          </span>
                        ) : (
                          [
                            r.day,
                            r.title,
                            formatTime(r.seconds),
                            formatStartTime(r.start_ts),
                          ][i]
                        )}
                      </td>
                    ))}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        <div className="row">
          <button className="btn-primary" disabled={busy || !ids.length} onClick={deleteSelectedRows}>
            {tr("Delete selected")}
          </button>
          <button
            className="btn"
            disabled={busy || !!query.trim() || !count}
            onClick={() => onDelete()}
          >
            {tr("Delete whole range")}
          </button>
          <button className="btn" style={{ marginLeft: "auto" }} onClick={onClose}>
            {tr("Close")}
          </button>
        </div>
        {menu && (
          <ContextMenu
            {...menu}
            onClose={() => show(null)}
            items={[
              ...cols.map((c, i) => ({
                type: "item" as const,
                id: c,
                label: tr(c),
                checked: !hidden.includes(i),
                checkable: true,
                disabled: visible.length === 1 && visible.includes(i),
                onClick: () =>
                  save({ hidden: hidden.includes(i) ? hidden.filter((n) => n !== i) : [...hidden, i] }),
              })),
              {
                type: "item",
                id: "all",
                label: tr("Show all columns"),
                onClick: () => save({ hidden: [] }),
              },
            ]}
          />
        )}
      </div>
    </ModalShell>
  );
}
