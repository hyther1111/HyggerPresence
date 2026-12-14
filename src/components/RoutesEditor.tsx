import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import { fmtTr, formatTime, gameIdentityKey, parseRouteTime } from "../lib/format";
import type { GameEntry, RouteInput, RouteRow } from "../types";
import { MessageDialog, TextPromptDialog, type MessageDialogState } from "./Dialogs";
import { RouteGripIcon, TrashIcon } from "./Icons";

const NEW_CATEGORY = "\u0000new-category";
const DRAG_THRESHOLD = 4;

interface EditableRow extends RouteRow {
  uid: string;
  original: string;
  draftName: string;
  draftOrder: string;
  draftRoute: string;
  draftAcc: string;
  lastEdited: "route" | "acc";
  timeError?: boolean;
}

interface RoutesEditorProps {
  game: GameEntry | null;
  totalSeconds?: number;
  onChanged?: () => void;
}

function sequenceIndices(entries: Array<{ order: number }>): number[] {
  return entries
    .map((_, idx) => idx)
    .sort((a, b) => {
      const oa = entries[a].order > 0 ? entries[a].order : 1_000_000_000;
      const ob = entries[b].order > 0 ? entries[b].order : 1_000_000_000;
      if (oa !== ob) return oa - ob;
      return a - b;
    });
}

function recomputeAcc<T extends { order: number; seconds: number; count: boolean; acc: number }>(
  entries: T[],
): T[] {
  const next = entries.map((e) => ({ ...e }));
  let acc = 0;
  for (const idx of sequenceIndices(next)) {
    if (next[idx].count) {
      acc += next[idx].seconds;
    }
    next[idx].acc = acc;
  }
  return next;
}

function groupRows(rows: EditableRow[]): Array<[string, EditableRow[]]> {
  const groups: Array<[string, EditableRow[]]> = [];
  const seen = new Map<string, number>();
  for (const row of rows) {
    const cat = row.category || "";
    const idx = seen.get(cat);
    if (idx === undefined) {
      seen.set(cat, groups.length);
      groups.push([cat, [row]]);
    } else {
      groups[idx][1].push(row);
    }
  }
  return groups;
}

function flattenByGroups(rows: EditableRow[]): EditableRow[] {
  const groups = groupRows(rows);
  const out: EditableRow[] = [];
  for (const [, members] of groups) {
    out.push(...members);
  }
  return out;
}

let uidSeq = 1;
function makeUid(): string {
  uidSeq += 1;
  return `rt-${uidSeq}`;
}

function toEditable(rows: RouteRow[], prevByOrig?: Map<string, EditableRow>): EditableRow[] {
  return rows.map((r) => {
    const existing = prevByOrig?.get(r.name);
    return {
      ...r,
      uid: existing?.uid || makeUid(),
      original: r.name,
      draftName: r.name,
      draftOrder: String(r.order),
      draftRoute: r.seconds > 0 ? formatTime(r.seconds) : "",
      draftAcc: r.acc > 0 ? formatTime(r.acc) : "",
      lastEdited: "route",
      timeError: false,
    };
  });
}

export function RoutesEditor({ game, totalSeconds = 0, onChanged }: RoutesEditorProps) {
  const { tr } = useI18n();
  const [rows, setRows] = useState<EditableRow[]>([]);
  const [message, setMessage] = useState("");
  const [dialog, setDialog] = useState<MessageDialogState | null>(null);
  const [newCatRowUid, setNewCatRowUid] = useState<string | null>(null);

  const [draggingRowUid, setDraggingRowUid] = useState<string | null>(null);
  const [draggingGroup, setDraggingGroup] = useState<string | null>(null);
  const [dropBeforeGroup, setDropBeforeGroup] = useState<string | null>(null);

  const bodyRef = useRef<HTMLDivElement | null>(null);
  const rowElRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const headElRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const nameInputRefs = useRef<Map<string, HTMLInputElement>>(new Map());
  const rowsRef = useRef<EditableRow[]>(rows);
  rowsRef.current = rows;

  const gameKey = gameIdentityKey(game);
  const lastGameKeyRef = useRef<string>("");
  const focusedUidRef = useRef<string | null>(null);

  const rowDragRef = useRef<{
    uid: string;
    startX: number;
    startY: number;
    active: boolean;
  } | null>(null);

  const groupDragRef = useRef<{
    category: string;
    startX: number;
    startY: number;
    active: boolean;
    target: string | null;
  } | null>(null);

  const loadRoutes = useCallback(
    async (force = false) => {
      if (!game) {
        setRows([]);
        setMessage("");
        return;
      }
      if (!force && focusedUidRef.current) return;
      try {
        const fetched = await invoke<RouteRow[]>("engine_routes_for_game_cmd", { game });
        const prevMap = new Map<string, EditableRow>();
        for (const r of rowsRef.current) {
          if (r.original) prevMap.set(r.original, r);
        }
        setRows(flattenByGroups(toEditable(fetched || [], prevMap)));
      } catch {
        // Fallback to local game.routes when running outside Tauri
        const raw = Array.isArray(game.routes) ? game.routes : [];
        const converted: RouteRow[] = raw.map((r, idx) => ({
          name: r.name || "",
          seconds: Number(r.seconds) || 0,
          acc: Number(r.acc) || 0,
          order: Number(r.order) || idx + 1,
          count: r.count !== false,
          category: r.category || "",
        }));
        setRows(flattenByGroups(toEditable(recomputeAcc(converted))));
      }
    },
    [game],
  );

  useEffect(() => {
    const changedGame = gameKey !== lastGameKeyRef.current;
    lastGameKeyRef.current = gameKey;
    if (changedGame) {
      setMessage("");
    }
    void loadRoutes(changedGame);
  }, [gameKey, game?.routes, loadRoutes]);

  const persistRoutes = useCallback(
    async (candidateRows: EditableRow[]): Promise<boolean> => {
      if (!game) return false;
      const savedOnly = candidateRows.filter((r) => r.name.trim().length > 0);
      const recomputed = recomputeAcc(
        savedOnly.map((r) => ({
          name: r.name.trim(),
          seconds: Math.max(0, Number(r.seconds) || 0),
          acc: Math.max(0, Number(r.acc) || 0),
          order: r.order > 0 ? r.order : 1,
          count: Boolean(r.count),
          category: r.category || "",
        })),
      );
      const payload: RouteInput[] = recomputed.map((e) => ({
        name: e.name,
        seconds: e.seconds,
        acc: e.acc,
        count: e.count,
        category: e.category,
        order: e.order,
      }));
      try {
        const updated = await invoke<RouteRow[] | null>("engine_set_all_routes_for_game_cmd", {
          game,
          rows: payload,
        });
        if (!updated) return false;
        const prevMap = new Map<string, EditableRow>();
        for (const r of candidateRows) {
          if (r.name) prevMap.set(r.name, r);
        }
        setRows(flattenByGroups(toEditable(updated, prevMap)));
        setMessage("");
        onChanged?.();
        return true;
      } catch {
        const prevMap = new Map<string, EditableRow>();
        for (const r of candidateRows) {
          if (r.name) prevMap.set(r.name, r);
        }
        setRows(flattenByGroups(toEditable(recomputed, prevMap)));
        setMessage("");
        onChanged?.();
        return true;
      }
    },
    [game, onChanged],
  );

  const groups = useMemo(() => groupRows(rows), [rows]);
  const showGroupHeaders = useMemo(
    () => groups.length > 1 || groups.some(([cat]) => Boolean(cat)),
    [groups],
  );

  const categories = useMemo(() => {
    const set = new Set<string>();
    for (const r of rows) {
      if (r.category) set.add(r.category);
    }
    return Array.from(set).sort((a, b) => a.toLowerCase().localeCompare(b.toLowerCase()));
  }, [rows]);

  const orderCounts = useMemo(() => {
    const map = new Map<number, number>();
    for (const r of rows) {
      if (!r.original) continue;
      map.set(r.order, (map.get(r.order) || 0) + 1);
    }
    return map;
  }, [rows]);

  const categorySums = useMemo(() => {
    const map = new Map<string, number>();
    for (const r of rows) {
      const cat = r.category || "";
      const prev = map.get(cat) || 0;
      map.set(cat, r.count ? prev + r.seconds : prev);
    }
    return map;
  }, [rows]);

  const savedRows = useMemo(() => rows.filter((r) => Boolean(r.original)), [rows]);
  const hasSavedRows = savedRows.length > 0;
  const countedTotal = useMemo(
    () => savedRows.reduce((acc, r) => acc + (r.count ? r.seconds : 0), 0),
    [savedRows],
  );
  const skippedTotal = useMemo(
    () => savedRows.reduce((acc, r) => acc + (!r.count ? r.seconds : 0), 0),
    [savedRows],
  );

  // ---- Actions ----
  const handleAddRow = () => {
    if (!game) return;
    const blank = rows.find((r) => !r.original);
    if (blank) {
      nameInputRefs.current.get(blank.uid)?.focus();
      return;
    }
    const category = rows.length > 0 ? rows[rows.length - 1].category : "";
    const maxOrder = rows.reduce((m, r) => Math.max(m, r.order || 0), 0);
    const nextOrder = maxOrder + 1;
    const uid = makeUid();
    const newRow: EditableRow = {
      uid,
      original: "",
      name: "",
      seconds: 0,
      acc: 0,
      order: nextOrder,
      count: true,
      category,
      draftName: "",
      draftOrder: String(nextOrder),
      draftRoute: "",
      draftAcc: "",
      lastEdited: "route",
      timeError: false,
    };
    setRows((prev) => flattenByGroups([...prev, newRow]));
    setMessage("");
    requestAnimationFrame(() => {
      nameInputRefs.current.get(uid)?.focus();
    });
  };

  const commitRow = async (uid: string) => {
    if (!game) return;
    const current = rowsRef.current;
    const idx = current.findIndex((r) => r.uid === uid);
    if (idx < 0) return;
    const row = current[idx];
    const name = row.draftName.trim();
    if (!name) return;

    if (
      name !== row.original &&
      current.some((other) => other.uid !== uid && other.name === name)
    ) {
      setMessage(fmtTr(tr("There is already a route called \u201c%s\u201d."), name));
      return;
    }

    const routeRaw = row.draftRoute.trim();
    const accRaw = row.draftAcc.trim();
    const routeTyped = routeRaw ? parseRouteTime(routeRaw) : 0;
    const accTyped = accRaw ? parseRouteTime(accRaw) : 0;
    if (routeTyped === null || accTyped === null) {
      setRows((prev) =>
        prev.map((r) => (r.uid === uid ? { ...r, timeError: true } : r)),
      );
      setMessage(tr("That time cannot be read. Try 1h 30m, 1:30 or 90."));
      return;
    }

    const parsedOrder = parseInt(row.draftOrder.trim(), 10);
    const orderVal =
      Number.isFinite(parsedOrder) && parsedOrder > 0 ? parsedOrder : row.order || 1;

    const working = current.map((r) =>
      r.uid === uid
        ? {
            ...r,
            name,
            order: orderVal,
            timeError: false,
          }
        : { ...r },
    );

    const savedOnly = working.filter((r) => r.name.trim().length > 0);
    const recomputedBefore = recomputeAcc(savedOnly);
    const targetIdx = recomputedBefore.findIndex((r) => r.uid === uid);
    const seq = sequenceIndices(recomputedBefore);
    const pos = seq.indexOf(targetIdx);
    const previous = pos > 0 ? recomputedBefore[seq[pos - 1]].acc : 0;

    let finalSeconds = Math.max(0, routeTyped);
    if (row.lastEdited === "acc" && accRaw) {
      const targetAcc = Math.max(previous, accTyped);
      finalSeconds = targetAcc - previous;
    }

    const nextAll = working.map((r) =>
      r.uid === uid
        ? {
            ...r,
            name,
            original: name,
            seconds: finalSeconds,
            order: orderVal,
            timeError: false,
          }
        : r,
    );

    const ok = await persistRoutes(nextAll);
    if (!ok) {
      setMessage(tr("Could not save the route."));
    }
  };

  const commitOrder = async (uid: string) => {
    if (!game) return;
    const current = rowsRef.current;
    const row = current.find((r) => r.uid === uid);
    if (!row || !row.original) return;
    const wanted = parseInt(row.draftOrder.trim(), 10);
    if (!Number.isFinite(wanted) || wanted < 1) {
      setMessage(tr("The read order is a number from 1."));
      setRows((prev) =>
        prev.map((r) => (r.uid === uid ? { ...r, draftOrder: String(r.order) } : r)),
      );
      return;
    }
    if (wanted === row.order) return;
    const nextAll = current.map((r) =>
      r.uid === uid ? { ...r, order: wanted, draftOrder: String(wanted) } : r,
    );
    const ok = await persistRoutes(nextAll);
    if (!ok) {
      setMessage(tr("Could not save the new order."));
      return;
    }
    const shared = nextAll.some(
      (other) => other.uid !== uid && other.original && other.order === wanted,
    );
    if (shared) {
      setMessage(
        fmtTr(
          tr(
            "Another route already uses the read order %d. Both are kept; the accumulative column follows the position in the list until the numbers differ.",
          ),
          wanted,
        ),
      );
    }
  };

  const handleCategoryChange = async (uid: string, value: string) => {
    if (!game) return;
    if (value === NEW_CATEGORY) {
      setNewCatRowUid(uid);
      return;
    }
    const current = rowsRef.current;
    const row = current.find((r) => r.uid === uid);
    if (!row || row.category === value) return;
    const nextAll = flattenByGroups(
      current.map((r) => (r.uid === uid ? { ...r, category: value } : r)),
    );
    if (!row.original) {
      setRows(nextAll);
      return;
    }
    await persistRoutes(nextAll);
  };

  const handleCreateCategory = async (name: string) => {
    const uid = newCatRowUid;
    setNewCatRowUid(null);
    if (!uid || !name.trim()) return;
    const clean = name.trim();
    const current = rowsRef.current;
    const row = current.find((r) => r.uid === uid);
    if (!row) return;
    const nextAll = flattenByGroups(
      current.map((r) => (r.uid === uid ? { ...r, category: clean } : r)),
    );
    if (!row.original) {
      setRows(nextAll);
      return;
    }
    await persistRoutes(nextAll);
  };

  const handleCountToggle = async (uid: string, checked: boolean) => {
    if (!game) return;
    const current = rowsRef.current;
    const row = current.find((r) => r.uid === uid);
    if (!row) return;
    const nextAll = current.map((r) => (r.uid === uid ? { ...r, count: checked } : r));
    if (!row.original) {
      setRows(nextAll);
      return;
    }
    await persistRoutes(nextAll);
  };

  const handleRemoveRow = (uid: string) => {
    const current = rowsRef.current;
    const row = current.find((r) => r.uid === uid);
    if (!row) return;
    if (!row.original) {
      setRows((prev) => prev.filter((r) => r.uid !== uid));
      return;
    }
    setDialog({
      title: tr("Remove route"),
      message: fmtTr(tr("Remove the route \u201c%s\u201d and its time?"), row.original),
      kind: "confirm",
      danger: true,
      onConfirm: () => {
        const nextAll = rowsRef.current.filter((r) => r.uid !== uid);
        void persistRoutes(nextAll);
      },
    });
  };

  const handleSetCurrent = () => {
    if (!game) return;
    const saved = rowsRef.current.filter((r) => Boolean(r.original));
    if (saved.length === 0) {
      setMessage(tr("Add a route first."));
      return;
    }
    const recorded = Number(totalSeconds || game.total_seconds || 0);
    const recomputed = recomputeAcc(saved);
    const seq = sequenceIndices(recomputed);
    const lastIdx = seq[seq.length - 1];
    const previous = seq.length > 1 ? recomputed[seq[seq.length - 2]].acc : 0;
    if (recorded <= previous) {
      setMessage(
        fmtTr(
          tr("The recorded total (%s) is not larger than the route above."),
          formatTime(recorded),
        ),
      );
      return;
    }
    const target = recomputed[lastIdx];
    setDialog({
      title: tr("Set current time"),
      message: fmtTr(
        tr("Set the accumulative time of \u201c%s\u201d to the current total playtime (%s)?"),
        target.name,
        formatTime(recorded),
      ),
      kind: "confirm",
      onConfirm: () => {
        const nextAll = rowsRef.current.map((r) =>
          r.uid === target.uid ? { ...r, count: true, seconds: recorded - previous } : r,
        );
        void persistRoutes(nextAll);
      },
    });
  };

  // ---- Pointer Drag: Row Reorder & Cross-Category Refiling ----
  const reorderRowAtPointer = (dragUid: string, clientY: number) => {
    const current = rowsRef.current;
    const draggedRow = current.find((r) => r.uid === dragUid);
    if (!draggedRow) return;

    const currentGroups = groupRows(current);
    const bands = currentGroups.map(([category, members]) => ({
      category,
      rows: members.filter((r) => r.uid !== dragUid),
    }));
    if (bands.length === 0) return;

    let chosenIdx = 0;
    if (showGroupHeaders) {
      for (let i = 0; i < bands.length; i++) {
        const headEl = headElRefs.current.get(bands[i].category);
        if (headEl) {
          const rect = headEl.getBoundingClientRect();
          if (rect.top <= clientY) chosenIdx = i;
        }
      }
    }
    const band = bands[chosenIdx];
    let beforeRow: EditableRow | null = null;
    let afterRow: EditableRow | null = null;
    for (const other of band.rows) {
      const el = rowElRefs.current.get(other.uid);
      if (!el) continue;
      const rect = el.getBoundingClientRect();
      const mid = rect.top + rect.height / 2;
      if (clientY < mid) {
        beforeRow = other;
        break;
      }
      afterRow = other;
    }

    const updatedDragged: EditableRow = { ...draggedRow, category: band.category };
    const others = current.filter((r) => r.uid !== dragUid);
    let insertIdx = others.length;
    if (beforeRow) {
      insertIdx = others.findIndex((r) => r.uid === beforeRow!.uid);
    } else if (afterRow) {
      insertIdx = others.findIndex((r) => r.uid === afterRow!.uid) + 1;
    } else {
      insertIdx = bands.slice(0, chosenIdx).reduce((sum, b) => sum + b.rows.length, 0);
    }
    const nextRows = flattenByGroups([
      ...others.slice(0, insertIdx),
      updatedDragged,
      ...others.slice(insertIdx),
    ]);

    const sameOrder =
      nextRows.length === current.length &&
      nextRows.every((r, i) => r.uid === current[i].uid && r.category === current[i].category);
    if (!sameOrder) {
      setRows(nextRows);
    }
  };

  const onGripPointerDown = (uid: string, e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    rowDragRef.current = { uid, startX: e.clientX, startY: e.clientY, active: false };
  };

  const onGripPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const drag = rowDragRef.current;
    if (!drag) return;
    if (!drag.active) {
      const dist = Math.abs(e.clientX - drag.startX) + Math.abs(e.clientY - drag.startY);
      if (dist < DRAG_THRESHOLD) return;
      drag.active = true;
      setDraggingRowUid(drag.uid);
    }
    reorderRowAtPointer(drag.uid, e.clientY);
  };

  const onGripPointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const drag = rowDragRef.current;
    rowDragRef.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    setDraggingRowUid(null);
    if (!drag || !drag.active) return;
    const row = rowsRef.current.find((r) => r.uid === drag.uid);
    if (!row || !row.original) return;
    void persistRoutes(rowsRef.current).then((ok) => {
      if (!ok) setMessage(tr("Could not save the new order."));
    });
  };

  // ---- Pointer Drag: Group Heading Reorder ----
  const computeGroupTarget = (category: string, clientY: number): string => {
    const currentGroups = groupRows(rowsRef.current);
    for (const [cat, members] of currentGroups) {
      if (cat === category) continue;
      const firstRow = members[0];
      const firstEl = firstRow ? rowElRefs.current.get(firstRow.uid) : undefined;
      const headEl = headElRefs.current.get(cat);
      const refEl = firstEl || headEl;
      if (!refEl) continue;
      const rect = refEl.getBoundingClientRect();
      if (clientY < rect.top + rect.height / 2) {
        return cat;
      }
    }
    return "__END__";
  };

  const onGroupPointerDown = (category: string, e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    groupDragRef.current = {
      category,
      startX: e.clientX,
      startY: e.clientY,
      active: false,
      target: null,
    };
  };

  const onGroupPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const drag = groupDragRef.current;
    if (!drag) return;
    if (!drag.active) {
      const dist = Math.abs(e.clientX - drag.startX) + Math.abs(e.clientY - drag.startY);
      if (dist < DRAG_THRESHOLD) return;
      drag.active = true;
      setDraggingGroup(drag.category);
    }
    const target = computeGroupTarget(drag.category, e.clientY);
    if (target !== drag.target) {
      drag.target = target;
      setDropBeforeGroup(target === "__END__" ? null : target);
    }
  };

  const onGroupPointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const drag = groupDragRef.current;
    groupDragRef.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    setDraggingGroup(null);
    setDropBeforeGroup(null);
    if (!drag || !drag.active || drag.target === null || drag.target === drag.category || !game) {
      return;
    }
    const current = rowsRef.current;
    const block = current.filter((r) => (r.category || "") === drag.category);
    const rest = current.filter((r) => (r.category || "") !== drag.category);
    if (block.length === 0) return;
    let pos = rest.length;
    if (drag.target !== "__END__") {
      const found = rest.findIndex((r) => (r.category || "") === drag.target);
      if (found >= 0) pos = found;
    }
    const reordered = [...rest.slice(0, pos), ...block, ...rest.slice(pos)];
    const same =
      reordered.length === current.length &&
      reordered.every((r, i) => r.uid === current[i].uid);
    if (same) return;
    setRows(reordered);
    void persistRoutes(reordered).then((ok) => {
      if (!ok) setMessage(tr("Could not save the new category order."));
    });
  };

  const hintText =
    message ||
    (rows.length === 0
      ? tr(
          "Click + to track routes and playtime. Drag the left grip to reorder; cumulative totals follow the Order numbers.",
        )
      : "");

  return (
    <div className="routes-editor">
      {/* Header Row */}
      <div className="routes-head">
        {hasSavedRows && <div className="routes-grip-spacer" />}
        {hasSavedRows && (
          <div
            className="caps routes-col-order"
            title={tr(
              "Read order \u2013 the accumulative time follows this number, not the position in the list.",
            )}
          >
            {tr("ORDER")}
          </div>
        )}
        <div className="caps routes-col-name">{tr("ROUTES")}</div>
        {hasSavedRows && <div className="caps routes-col-cat">{tr("CATEGORY")}</div>}
        {hasSavedRows && <div className="caps routes-col-time">{tr("ROUTE TIME")}</div>}
        {hasSavedRows && <div className="caps routes-col-time">{tr("ACCUMULATIVE")}</div>}
        {hasSavedRows && <div className="routes-tail-spacer" />}
      </div>

      {/* Body Rows + Group Headings */}
      <div ref={bodyRef} className="routes-body">
        {groups.map(([category, members]) => (
          <React.Fragment key={category || "__nocat__"}>
            {showGroupHeaders && (
              <div
                ref={(el) => {
                  if (el) headElRefs.current.set(category, el);
                  else headElRefs.current.delete(category);
                }}
                className="route-group"
                data-dragging={draggingGroup === category ? "true" : "false"}
                data-dropbefore={dropBeforeGroup === category ? "true" : "false"}
                title={tr("Drag this heading to move the whole category.")}
                onPointerDown={(e) => onGroupPointerDown(category, e)}
                onPointerMove={onGroupPointerMove}
                onPointerUp={onGroupPointerUp}
                onPointerCancel={onGroupPointerUp}
              >
                <div className="route-group-indent" />
                <span className="caps">{category || tr("No category")}</span>
                <span
                  className="sub"
                  title={tr("The routes of this category added up")}
                >
                  {formatTime(categorySums.get(category) || 0)}
                </span>
                <div style={{ flex: 1 }} />
                <div className="routes-tail-spacer" />
              </div>
            )}

            {members.map((row) => {
              const isDuplicate =
                Boolean(row.original) && (orderCounts.get(row.order) || 0) > 1;
              return (
                <div
                  key={row.uid}
                  ref={(el) => {
                    if (el) rowElRefs.current.set(row.uid, el);
                    else rowElRefs.current.delete(row.uid);
                  }}
                  className="route-row routes-row-line"
                  data-dragging={draggingRowUid === row.uid ? "true" : "false"}
                >
                  {/* Grip */}
                  <div
                    className="route-grip"
                    title={tr(
                      "Drag this route to move it. Dropping it on another category files it under that category.",
                    )}
                    onPointerDown={(e) => onGripPointerDown(row.uid, e)}
                    onPointerMove={onGripPointerMove}
                    onPointerUp={onGripPointerUp}
                    onPointerCancel={onGripPointerUp}
                  >
                    <RouteGripIcon />
                  </div>

                  {/* Order */}
                  <input
                    type="text"
                    className="input route-order routes-col-order"
                    data-duplicate={isDuplicate ? "true" : "false"}
                    maxLength={4}
                    value={row.draftOrder}
                    title={
                      isDuplicate
                        ? tr(
                            "Another route uses this read order. Nothing is renumbered: the one higher in the list is counted first.",
                          )
                        : tr(
                            "Read order, for your own notes. Type any number: the row does not move and no other route is renumbered.",
                          )
                    }
                    onFocus={() => {
                      focusedUidRef.current = row.uid;
                    }}
                    onChange={(e) => {
                      const digits = e.target.value.replace(/[^\d]/g, "");
                      setRows((prev) =>
                        prev.map((r) =>
                          r.uid === row.uid ? { ...r, draftOrder: digits } : r,
                        ),
                      );
                    }}
                    onBlur={() => {
                      focusedUidRef.current = null;
                      void commitOrder(row.uid);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.currentTarget.blur();
                      }
                    }}
                  />

                  {/* Route Name */}
                  <input
                    ref={(el) => {
                      if (el) nameInputRefs.current.set(row.uid, el);
                      else nameInputRefs.current.delete(row.uid);
                    }}
                    type="text"
                    className="input routes-col-name"
                    placeholder={tr("Route name")}
                    value={row.draftName}
                    onFocus={() => {
                      focusedUidRef.current = row.uid;
                    }}
                    onChange={(e) => {
                      const val = e.target.value;
                      setRows((prev) =>
                        prev.map((r) => (r.uid === row.uid ? { ...r, draftName: val } : r)),
                      );
                    }}
                    onBlur={() => {
                      focusedUidRef.current = null;
                      void commitRow(row.uid);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.currentTarget.blur();
                      }
                    }}
                  />

                  {/* Category */}
                  <select
                    className="select route-cat routes-col-cat"
                    value={row.category || ""}
                    title={fmtTr(
                      tr("The category this route is filed under. Pick \u201c%s\u201d to make a new one."),
                      tr("New category\u2026"),
                    )}
                    onWheel={(e) => {
                      e.currentTarget.blur();
                    }}
                    onChange={(e) => void handleCategoryChange(row.uid, e.target.value)}
                  >
                    <option value="">{tr("No category")}</option>
                    {categories.map((c) => (
                      <option key={c} value={c}>
                        {c}
                      </option>
                    ))}
                    <option value={NEW_CATEGORY}>{tr("New category\u2026")}</option>
                  </select>

                  {/* Route Time */}
                  <input
                    type="text"
                    className="input routes-col-time routes-time-input"
                    data-error={row.timeError ? "true" : "false"}
                    placeholder={tr("0s")}
                    title={tr("Time spent in this route. Type 1h 20m, 80:30 or 4830")}
                    value={row.draftRoute}
                    onFocus={() => {
                      focusedUidRef.current = row.uid;
                    }}
                    onChange={(e) => {
                      const val = e.target.value;
                      setRows((prev) =>
                        prev.map((r) =>
                          r.uid === row.uid
                            ? { ...r, draftRoute: val, lastEdited: "route", timeError: false }
                            : r,
                        ),
                      );
                    }}
                    onBlur={() => {
                      focusedUidRef.current = null;
                      void commitRow(row.uid);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.currentTarget.blur();
                      }
                    }}
                  />

                  {/* Accumulative Time */}
                  <input
                    type="text"
                    className="input routes-col-time routes-time-input"
                    data-error={row.timeError ? "true" : "false"}
                    placeholder={tr("0s")}
                    title={tr(
                      "Playtime reached when this route ends. It is rebuilt from the routes that count.",
                    )}
                    value={row.draftAcc}
                    onFocus={() => {
                      focusedUidRef.current = row.uid;
                    }}
                    onChange={(e) => {
                      const val = e.target.value;
                      setRows((prev) =>
                        prev.map((r) =>
                          r.uid === row.uid
                            ? { ...r, draftAcc: val, lastEdited: "acc", timeError: false }
                            : r,
                        ),
                      );
                    }}
                    onBlur={() => {
                      focusedUidRef.current = null;
                      void commitRow(row.uid);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.currentTarget.blur();
                      }
                    }}
                  />

                  {/* Count Checkbox */}
                  <div className="routes-col-count">
                    <input
                      type="checkbox"
                      className="checkbox"
                      checked={row.count}
                      title={tr(
                        "Count this route's time in the accumulative column and in the total",
                      )}
                      onChange={(e) => void handleCountToggle(row.uid, e.target.checked)}
                    />
                  </div>

                  {/* Bin Button */}
                  <button
                    type="button"
                    className="btn-bin routes-col-bin"
                    title={tr("Remove this route")}
                    onClick={() => handleRemoveRow(row.uid)}
                  >
                    <TrashIcon size={16} />
                  </button>
                </div>
              );
            })}
          </React.Fragment>
        ))}
      </div>

      {/* Total Row (+ button on left, TOTAL on right) */}
      <div className="routes-total-row">
        <button
          type="button"
          className="btn-add routes-add-btn"
          disabled={!game}
          title={tr("Add a route")}
          onClick={handleAddRow}
        >
          +
        </button>
        <div style={{ flex: 1 }} />
        {hasSavedRows && (
          <>
            <span className="caps">
              {skippedTotal > 0 ? tr("TOTAL COUNTED") : tr("TOTAL")}
            </span>
            <span
              className="total-value routes-col-time"
              title={
                skippedTotal > 0
                  ? fmtTr(
                      tr("%s with every route counted"),
                      formatTime(countedTotal + skippedTotal),
                    )
                  : undefined
              }
            >
              {formatTime(countedTotal)}
            </span>
          </>
        )}
        <div className="routes-tail-spacer" />
      </div>

      {/* Action / Hint Row */}
      <div className="routes-actions-row">
        <span className="help" style={{ flex: 1 }}>
          {hintText}
        </span>
        {hasSavedRows && (
          <button
            type="button"
            className="btn-primary"
            disabled={!game}
            title={tr("Use the playtime the app has recorded so far")}
            onClick={handleSetCurrent}
          >
            {tr("Set current time")}
          </button>
        )}
      </div>

      {dialog && <MessageDialog dialog={dialog} onClose={() => setDialog(null)} />}

      {newCatRowUid && (
        <TextPromptDialog
          title={tr("New category")}
          label={tr("Name of the new category:")}
          onSubmit={(name) => void handleCreateCategory(name)}
          onClose={() => setNewCatRowUid(null)}
        />
      )}
    </div>
  );
}
