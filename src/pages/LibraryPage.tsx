import React, {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from "react";
import { usePlayback } from "../lib/playback";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ContextMenu, type ContextMenuEntry } from "../components/ContextMenu";
import {
  CoverPickerDialog,
  MessageDialog,
  type MessageDialogState,
} from "../components/Dialogs";
import { AddGameDialog, GameEditorDialog } from "../components/GameDialogs";
import { FolderImportDialog } from "../components/FolderImportDialog";
import { ReloadIcon, SlidersIcon, SortIcon, ViewModeIcon } from "../components/Icons";
import { NumberInput } from "../components/NumberInput";
import { useI18n } from "../i18n";
import {
  applyGameCover,
  basename,
  buildViewOnSites,
  displayGameTitle,
  executableCellText,
  fmtTr,
  formatRatingsSummary,
  formatTime,
  gameIdentityKey,
  mergeVndb,
  statsKey,
} from "../lib/format";
import { coverImgUrl } from "../lib/media";
import { usePointerReorder } from "../lib/pointerReorder";
import type {
  AppConfig,
  GameEntry,
  LauncherEntry,
  LibrarySortBy,
  LibrarySortDir,
} from "../types";

export interface LibraryPageHandle {
  syncVndbLibrary: (silent?: boolean) => void;
  refreshLastRead: () => void;
}

interface LibraryPageProps {
  games: GameEntry[];
  config: AppConfig;
  runningKey: string;
  onSaveGames: (nextGames: GameEntry[], editedTotalIndex?: number) => Promise<void>;
  onPersistConfig: (nextConfig: AppConfig) => Promise<void>;
  onClearPresence: () => Promise<void>;
  onGotoLaunchers: () => void;
  onRefreshEngine: () => Promise<void>;
}

const COLUMN_DEFS = [
  { id: 0, key: "title", label: "Title", defaultWidth: 400 },
  { id: 1, key: "total", label: "Total time", defaultWidth: 110 },
  { id: 2, key: "last_read", label: "Last read", defaultWidth: 105 },
  { id: 3, key: "exe", label: "Executable", defaultWidth: 170 },
] as const;

const COVER_WIDTH_DEFAULT = 168;
const COVER_WIDTH_MIN = 110;
const COVER_WIDTH_MAX = 300;

function clampCoverWidth(val: unknown): number {
  const n = typeof val === "number" ? val : typeof val === "string" ? Number(val) : NaN;
  if (!Number.isFinite(n)) return COVER_WIDTH_DEFAULT;
  return Math.max(COVER_WIDTH_MIN, Math.min(COVER_WIDTH_MAX, Math.round(n)));
}

const SORT_OPTIONS: ReadonlyArray<readonly [string, LibrarySortBy]> = [
  ["Default (Add order)", "default"],
  ["Title", "title"],
  ["Release year", "year"],
  ["Playtime", "playtime"],
  ["Last read", "last_read"],
  ["VNDB rating", "vndb_rating"],
  ["Bangumi rating", "bangumi_rating"],
  ["ErogameScape rating", "egs_rating"],
];

const VALID_SORT_BY = new Set<string>(SORT_OPTIONS.map(([, key]) => key));

function normalizeSortBy(val: unknown): LibrarySortBy {
  return typeof val === "string" && VALID_SORT_BY.has(val)
    ? (val as LibrarySortBy)
    : "default";
}

function normalizeSortDir(val: unknown): LibrarySortDir {
  return val === "desc" ? "desc" : "asc";
}

const SYNC_ONLY_FILTERS = new Set<string>([
  "manual",
  "vndb_list",
  "both",
  "vndb_only",
  "Playing",
  "Finished",
  "Stalled",
  "Dropped",
  "Wishlist",
]);

interface FilterOptionDef {
  label: string;
  key: string;
  syncOnly?: boolean;
}

const FILTER_OPTIONS: ReadonlyArray<FilterOptionDef> = [
  { label: "All", key: "all" },
  { label: "Manual", key: "manual", syncOnly: true },
  { label: "VNDB List", key: "vndb_list", syncOnly: true },
  { label: "Manual + VNDB", key: "both", syncOnly: true },
  { label: "VNDB only (synced)", key: "vndb_only", syncOnly: true },
  { label: "Linked (.exe)", key: "linked" },
  { label: "Not linked", key: "unlinked" },
  { label: "Played", key: "played" },
  { label: "Never played", key: "never_played" },
  { label: "Missing cover", key: "missing_cover" },
  { label: "Has custom cover", key: "custom_cover" },
  { label: "Missing VNDB ID", key: "missing_vndb_id" },
  { label: "Missing ratings", key: "missing_ratings" },
  { label: "Playing", key: "Playing", syncOnly: true },
  { label: "Finished", key: "Finished", syncOnly: true },
  { label: "Stalled", key: "Stalled", syncOnly: true },
  { label: "Dropped", key: "Dropped", syncOnly: true },
  { label: "Wishlist", key: "Wishlist", syncOnly: true },
];

const VALID_FILTERS = new Set<string>(FILTER_OPTIONS.map((o) => o.key));

function normalizeFilterMode(raw: string | undefined, syncOn: boolean): string {
  const val = raw || "all";
  if (!VALID_FILTERS.has(val)) return "all";
  if (!syncOn && SYNC_ONLY_FILTERS.has(val)) return "all";
  return val;
}

function isHttpUrl(val: string | undefined | null): boolean {
  return /^https?:\/\//i.test((val || "").trim());
}

function hasCustomCover(game: GameEntry): boolean {
  if ((game.custom_cover_url || "").trim()) return true;
  const img = (game.image || "").trim();
  if (!img) return false;
  return !isHttpUrl(img);
}

function parseRatingNumber(val: unknown): number | null {
  const s = String(val ?? "").trim();
  if (!s || s === "N/A" || s === "null" || s === "undefined" || s === "????") return null;
  const n = Number(s);
  return Number.isFinite(n) ? n : null;
}

function isMissingAnyRating(game: GameEntry): boolean {
  const hasVndb =
    parseRatingNumber(game.rating_weighted) !== null ||
    parseRatingNumber(game.rating_average) !== null;
  const hasBangumi = parseRatingNumber(game.bangumi_rating) !== null;
  const hasEgs =
    parseRatingNumber(game.egs_median) !== null ||
    parseRatingNumber(game.egs_average) !== null;
  return !(hasVndb && hasBangumi && hasEgs);
}

function parseDateKey(raw: unknown): number | null {
  const s = String(raw ?? "").trim();
  if (!s) return null;
  const full = /^(\d{4})[-/](\d{1,2})[-/](\d{1,2})/.exec(s);
  if (full) {
    const y = Number(full[1]);
    const m = Number(full[2]);
    const d = Number(full[3]);
    if (y >= 1900 && y <= 2200 && m >= 1 && m <= 12 && d >= 1 && d <= 31) {
      return y * 10000 + m * 100 + d;
    }
  }
  const ym = /^(\d{4})[-/](\d{1,2})$/.exec(s);
  if (ym) {
    const y = Number(ym[1]);
    const m = Number(ym[2]);
    if (y >= 1900 && y <= 2200 && m >= 1 && m <= 12) {
      return y * 10000 + m * 100;
    }
  }
  const yOnly = /^(\d{4})$/.exec(s);
  if (yOnly) {
    const y = Number(yOnly[1]);
    if (y >= 1900 && y <= 2200) {
      return y * 10000;
    }
  }
  return null;
}

function parseReleaseSortKey(game: GameEntry): number | null {
  return parseDateKey(game.released) ?? parseDateKey(game.year);
}

function parseLastReadKey(
  game: GameEntry,
  lastReadMap: Record<string, string>,
): number | null {
  const text = getLastReadText(game, lastReadMap);
  if (!text || text === "\u2014") return null;
  if (text.length > 10) {
    const ms = Date.parse(text.replace(" ", "T"));
    if (Number.isFinite(ms)) return ms;
  }
  const dateKey = parseDateKey(text);
  if (dateKey !== null) {
    const y = Math.floor(dateKey / 10000);
    const m = Math.floor((dateKey % 10000) / 100);
    const d = dateKey % 100;
    return Date.UTC(y, Math.max(0, m - 1), Math.max(1, d));
  }
  const ms = Date.parse(text);
  return Number.isFinite(ms) ? ms : null;
}

function compareNullableNumber(
  aVal: number | null,
  bVal: number | null,
  dirMul: 1 | -1,
  aOrig: number,
  bOrig: number,
): number {
  const aMissing = aVal === null || !Number.isFinite(aVal);
  const bMissing = bVal === null || !Number.isFinite(bVal);
  if (aMissing && bMissing) return aOrig - bOrig;
  if (aMissing) return 1;
  if (bMissing) return -1;
  if (aVal !== bVal) return (aVal - bVal) * dirMul;
  return aOrig - bOrig;
}

const PAGE_SIZE_OPTIONS: ReadonlyArray<readonly [string, number]> = [
  ["25", 25],
  ["50", 50],
  ["100", 100],
  ["200", 200],
  ["All", 0],
];

interface UserListResult {
  entries: Array<Record<string, unknown>>;
  auth: Record<string, unknown>;
  error: string;
}

interface BulkRatingsItem {
  index: number;
  game: GameEntry;
  info: Record<string, unknown>;
}

interface BulkRatingsResult {
  results: BulkRatingsItem[];
  failed: number;
  skipped: number;
  error: string;
  cancelled: boolean;
  elapsed_ms: number;
}

function isMissingRatingField(val: unknown): boolean {
  const s = String(val ?? "").trim();
  return !s || s === "N/A" || s === "null" || s === "undefined" || s === "????";
}

function gameNeedsRatingBackfill(game: GameEntry, cfg: AppConfig): boolean {
  const rcfg = cfg.ratings || {};
  const hasVndb = Boolean((game.vndb_id || "").trim());
  const hasTitle = Boolean((game.original || game.title || game.romanized || "").trim());
  if (
    hasVndb &&
    (isMissingRatingField(game.rating_weighted) ||
      isMissingRatingField(game.rating_average) ||
      isMissingRatingField(game.vndb_votes))
  ) {
    return true;
  }
  if (
    hasVndb &&
    rcfg.fetch_vndb_rank !== false &&
    (isMissingRatingField(game.vndb_rank) || isMissingRatingField(game.vndb_votes))
  ) {
    return true;
  }
  if (
    rcfg.fetch_bangumi !== false &&
    (hasTitle || hasVndb || !isMissingRatingField(game.bangumi_id)) &&
    (isMissingRatingField(game.bangumi_rating) ||
      isMissingRatingField(game.bangumi_votes) ||
      (isMissingRatingField(game.bangumi_rank) && game.bangumi_checked_id !== game.bangumi_id) ||
      isMissingRatingField(game.bangumi_id))
  ) {
    return true;
  }
  if (
    rcfg.fetch_erogamescape !== false &&
    (hasTitle || hasVndb || !isMissingRatingField(game.egs_id)) &&
    (isMissingRatingField(game.egs_median) ||
      isMissingRatingField(game.egs_average) ||
      isMissingRatingField(game.egs_votes))
  ) {
    return true;
  }
  return false;
}

function getLastReadText(
  game: GameEntry,
  lastReadMap: Record<string, string>,
): string {
  const keys: string[] = [];
  if (game.vndb_id) keys.push(`vn:${game.vndb_id}`);
  keys.push((game.original || game.title || "").trim());
  keys.push(basename(game.exe));
  for (const k of keys) {
    if (k && lastReadMap[k]) return lastReadMap[k];
  }
  return "\u2014";
}

function buildTitleTooltip(
  game: GameEntry,
  displayName: string,
  tr: (s: string) => string,
): string {
  const isManual = game.manual !== false;
  const isSynced = Boolean(game.vndb_synced);
  const sourceTag =
    isManual && isSynced
      ? tr("Manual + VNDB List")
      : isManual
        ? tr("Manual")
        : tr("Synced from VNDB");
  const rawExe = (game.exe || "").trim();
  const ratings = formatRatingsSummary(game);
  let tip = `${displayName}\n${game.developer || "?"} | ${game.year || "?"}  \u00b7  ${sourceTag}\n${
    rawExe || tr("Synced from VNDB \u2014 edit to link an .exe")
  }`;
  if (ratings) tip += `\n${ratings}`;
  return tip;
}

// ============================================================================
// Memoized CoverCard (1:1 port of `hp2/ui.py:CoverCard` 168x262)
// ============================================================================

function LiveTotal() {
  const { total } = usePlayback();
  const text = formatTime(total);
  return <span title={text}>{text}</span>;
}

interface CoverCardProps {
  game: GameEntry;
  reorderIdx: number;
  title: string;
  cardTooltip: string;
  totalSeconds: number | null;
  lastRead: string;
  exeText: string;
  selected: boolean;
  dragging: boolean;
  settled: boolean;
  reorderDisabled: boolean;
  shiftStyle?: React.CSSProperties;
  tr: (s: string) => string;
  onSelect: (game: GameEntry) => void;
  onEdit: (game: GameEntry) => void;
  onContextMenu: (game: GameEntry, x: number, y: number) => void;
  onPointerDragStart: (idx: number, e: React.PointerEvent<HTMLElement>) => void;
}

const CoverCard = memo(function CoverCard({
  game,
  reorderIdx,
  title,
  cardTooltip,
  totalSeconds,
  lastRead,
  exeText,
  selected,
  dragging,
  settled,
  reorderDisabled,
  shiftStyle,
  tr,
  onSelect,
  onEdit,
  onContextMenu,
  onPointerDragStart,
}: CoverCardProps) {
  const [imgFailed, setImgFailed] = useState(false);
  const coverUrl = (game.image || "").trim();
  const src = coverUrl ? coverImgUrl(coverUrl) : "";

  useEffect(() => {
    setImgFailed(false);
  }, [coverUrl]);

  return (
    <div
      className="cover-card"
      data-reorder-idx={reorderIdx}
      data-reorder-disabled={reorderDisabled ? "true" : "false"}
      data-selected={selected ? "true" : "false"}
      data-dragging={dragging ? "true" : "false"}
      data-settled={settled ? "true" : undefined}
      style={shiftStyle}
      title={cardTooltip}
      onClick={() => onSelect(game)}
      onDoubleClick={() => onEdit(game)}
      onContextMenu={(e) => {
        e.preventDefault();
        onSelect(game);
        onContextMenu(game, e.clientX, e.clientY);
      }}
      onPointerDown={(e) => {
        if (!reorderDisabled) onPointerDragStart(reorderIdx, e);
      }}
    >
      {src && !imgFailed ? (
        <img
          src={src}
          alt={title}
          loading="lazy"
          draggable={false}
          onError={() => setImgFailed(true)}
        />
      ) : (
        <div className="cover-card-fallback">VN</div>
      )}

      <div className="cover-card-overlay">
        <div className="cover-card-title">{title}</div>
        <div className="cover-card-meta-row">
          <span className="cover-card-meta-label">{tr("Total time")}</span>
          <span className="cover-card-meta-val">{totalSeconds === null ? <LiveTotal /> : formatTime(totalSeconds)}</span>
        </div>
        <div className="cover-card-meta-row">
          <span className="cover-card-meta-label">{tr("Last read")}</span>
          <span className="cover-card-meta-val">{lastRead}</span>
        </div>
        <div className="cover-card-meta-row">
          <span className="cover-card-meta-label">{tr("Executable")}</span>
          <span className="cover-card-meta-val">{exeText}</span>
        </div>
      </div>
    </div>
  );
});

// ============================================================================
// Memoized List Row (only running game re-renders on 1-second playtime ticks)
// ============================================================================

interface LibraryRowProps {
  game: GameEntry;
  reorderIdx: number;
  title: string;
  titleTip: string;
  totalSeconds: number | null;
  lastRead: string;
  exeText: string;
  visibleColumns: number[];
  selected: boolean;
  dragging: boolean;
  settled: boolean;
  reorderDisabled: boolean;
  reorderDisabledTip?: string;
  shiftStyle?: React.CSSProperties;
  onSelect: (game: GameEntry) => void;
  onEdit: (game: GameEntry) => void;
  onContextMenu: (game: GameEntry, x: number, y: number) => void;
  onPointerDragStart: (idx: number, e: React.PointerEvent<HTMLElement>) => void;
}

const LibraryRow = memo(function LibraryRow({
  game,
  reorderIdx,
  title,
  titleTip,
  totalSeconds,
  lastRead,
  exeText,
  visibleColumns,
  selected,
  dragging,
  settled,
  reorderDisabled,
  reorderDisabledTip,
  shiftStyle,
  onSelect,
  onEdit,
  onContextMenu,
  onPointerDragStart,
}: LibraryRowProps) {
  const cellValue = (colId: number): React.ReactNode => {
    switch (colId) {
      case 0:
        return title;
      case 1:
        return totalSeconds === null ? <LiveTotal /> : formatTime(totalSeconds);
      case 2:
        return lastRead;
      case 3:
      default:
        return exeText;
    }
  };

  return (
    <tr
      className="draggable-row"
      data-reorder-idx={reorderIdx}
      data-reorder-disabled={reorderDisabled ? "true" : "false"}
      data-selected={selected ? "true" : "false"}
      data-dragging={dragging ? "true" : "false"}
      data-settled={settled ? "true" : undefined}
      style={shiftStyle}
      title={reorderDisabledTip}
      onClick={() => onSelect(game)}
      onDoubleClick={() => onEdit(game)}
      onContextMenu={(e) => {
        e.preventDefault();
        onSelect(game);
        onContextMenu(game, e.clientX, e.clientY);
      }}
      onPointerDown={(e) => {
        if (!reorderDisabled) onPointerDragStart(reorderIdx, e);
      }}
    >
      {visibleColumns.map((colId) => (
        <td
          key={colId}
          className="library-td"
          title={colId === 0 ? titleTip : colId === 1 ? undefined : String(cellValue(colId))}
        >
          {cellValue(colId)}
        </td>
      ))}
    </tr>
  );
});

// ============================================================================
// Main LibraryPage
// ============================================================================

export const LibraryPage = forwardRef<LibraryPageHandle, LibraryPageProps>(function LibraryPage(
  {
    games,
    config,
    runningKey,
    onSaveGames,
    onPersistConfig,
    onClearPresence,
    onGotoLaunchers,
    onRefreshEngine,
  },
  ref,
) {
  const { tr } = useI18n();
  const syncOn = Boolean(config.vndb?.enable_list_sync);
  const titleMode = config.library_title_mode || "original";

  // View mode, filter, sort, cover width, pagination, search
  const storedView = (config.ui?.library_view ||
    (config.library_view as string | undefined)) === "grid"
    ? "grid"
    : "list";
  const [viewMode, setViewMode] = useState<"list" | "grid">(storedView);
  const [filterMode, setFilterMode] = useState<string>(() =>
    normalizeFilterMode(config.ui?.library_filter, syncOn),
  );
  const [sortBy, setSortBy] = useState<LibrarySortBy>(() =>
    normalizeSortBy(config.ui?.sort_by),
  );
  const [sortDir, setSortDir] = useState<LibrarySortDir>(() =>
    normalizeSortDir(config.ui?.sort_dir),
  );
  const [coverWidth, setCoverWidth] = useState<number>(() =>
    clampCoverWidth(config.ui?.cover_width),
  );
  const [coverPopoverOpen, setCoverPopoverOpen] = useState(false);
  const [pageSize, setPageSize] = useState<number>(() => {
    const raw = config.ui?.library_page_size;
    return typeof raw === "number" && Number.isFinite(raw) ? raw : 50;
  });
  const [page, setPage] = useState<number>(1);
  const [search, setSearch] = useState<string>("");
  const [selectedKey, setSelectedKey] = useState<string>("");
  const [lastReadMap, setLastReadMap] = useState<Record<string, string>>({});

  // Column order, visibility, widths (`attach_column_tools` parity)
  const [colOrder, setColOrder] = useState<number[]>(() => {
    const saved = config.ui?.library_header?.order;
    if (Array.isArray(saved) && saved.length === 4) return saved;
    return [0, 1, 2, 3];
  });
  const [hiddenCols, setHiddenCols] = useState<number[]>(() => {
    const saved = config.ui?.library_header?.hidden;
    return Array.isArray(saved) ? saved : [];
  });
  const [colWidths, setColWidths] = useState<number[]>(() => {
    const saved = config.ui?.library_columns;
    if (Array.isArray(saved) && saved.length === 4) {
      return saved.map((w, i) => Math.max(60, Number(w) || COLUMN_DEFS[i].defaultWidth));
    }
    return COLUMN_DEFS.map((c) => c.defaultWidth);
  });
  const tableScrollRef = useRef<HTMLDivElement | null>(null);
  const gridScrollRef = useRef<HTMLDivElement | null>(null);
  const pageGamesRef = useRef<GameEntry[]>([]);

  // Sync config-backed UI preferences when config first loads or changes in Settings
  const uiInitRef = useRef(false);
  useEffect(() => {
    if (!uiInitRef.current && config && Object.keys(config).length > 0) {
      uiInitRef.current = true;
      const v =
        (config.ui?.library_view || (config.library_view as string | undefined)) === "grid"
          ? "grid"
          : "list";
      setViewMode(v);
      const savedSize = config.ui?.library_page_size;
      if (typeof savedSize === "number" && Number.isFinite(savedSize)) {
        setPageSize(savedSize);
      }
      if (Array.isArray(config.ui?.library_columns) && config.ui!.library_columns!.length === 4) {
        setColWidths(
          config.ui!.library_columns!.map((w, i) =>
            Math.max(60, Number(w) || COLUMN_DEFS[i].defaultWidth),
          ),
        );
      }
      if (Array.isArray(config.ui?.library_header?.order) && config.ui!.library_header!.order!.length === 4) {
        setColOrder(config.ui!.library_header!.order!);
      }
      if (Array.isArray(config.ui?.library_header?.hidden)) {
        setHiddenCols(config.ui!.library_header!.hidden!);
      }
      setSortBy(normalizeSortBy(config.ui?.sort_by));
      setSortDir(normalizeSortDir(config.ui?.sort_dir));
      setFilterMode(normalizeFilterMode(config.ui?.library_filter, syncOn));
      const savedCoverWidth = clampCoverWidth(config.ui?.cover_width);
      setCoverWidth(savedCoverWidth);
      lastPersistedCoverWidthRef.current = savedCoverWidth;
    }
  }, [config, syncOn]);

  useEffect(() => {
    const saved = clampCoverWidth(config.ui?.cover_width);
    lastPersistedCoverWidthRef.current = saved;
    if (!coverDragActiveRef.current && coverPendingTypedRef.current === null) {
      setCoverWidth(saved);
    }
  }, [config.ui?.cover_width]);

  useEffect(() => {
    if (config.ui?.library_filter !== undefined) {
      setFilterMode(normalizeFilterMode(config.ui.library_filter, syncOn));
    } else if (!syncOn) {
      setFilterMode((prev) => (SYNC_ONLY_FILTERS.has(prev) ? "all" : prev));
    }
  }, [syncOn, config.ui?.library_filter]);

  // Background job state (VNDB Sync & Bulk Ratings Fetch)
  const [syncRunning, setSyncRunning] = useState(false);
  const [bulkRunning, setBulkRunning] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [progressValue, setProgressValue] = useState(0);
  const [progressMax, setProgressMax] = useState(0); // 0 => indeterminate
  const [notesText, setNotesText] = useState("");
  const [notesTooltip, setNotesTooltip] = useState("");
  const notesTimerRef = useRef<number | null>(null);

  // Context menu & modals
  const [menuState, setMenuState] = useState<{
    x: number;
    y: number;
    items: ContextMenuEntry[];
  } | null>(null);
  const [dialog, setDialog] = useState<MessageDialogState | null>(null);
  const [showAddDialog, setShowAddDialog] = useState(false);
  const [addPrefill, setAddPrefill] = useState<{ exe: string; searchQuery: string } | null>(null);
  const [showFolderImport, setShowFolderImport] = useState(false);
  const [editingGame, setEditingGame] = useState<GameEntry | null>(null);
  const [coverPickerGame, setCoverPickerGame] = useState<GameEntry | null>(null);

  const startBtnRef = useRef<HTMLButtonElement | null>(null);
  const fetchBtnRef = useRef<HTMLButtonElement | null>(null);
  const sortBtnRef = useRef<HTMLButtonElement | null>(null);
  const viewOnBtnRef = useRef<HTMLButtonElement | null>(null);
  const coverAnchorRef = useRef<HTMLDivElement | null>(null);
  const coverWidthRef = useRef(coverWidth);
  coverWidthRef.current = coverWidth;
  const lastPersistedCoverWidthRef = useRef(clampCoverWidth(config.ui?.cover_width));
  const coverDragActiveRef = useRef(false);
  const coverPendingTypedRef = useRef<number | null>(null);
  const coverSaveTimerRef = useRef<number | null>(null);
  const configRef = useRef(config);
  configRef.current = config;
  const gamesRef = useRef(games);
  gamesRef.current = games;
  const filterModeRef = useRef(filterMode);
  filterModeRef.current = filterMode;
  const syncOnRef = useRef(syncOn);
  syncOnRef.current = syncOn;


  // Fetch stats last_read map
  const refreshLastRead = useCallback(() => {
    void invoke<Record<string, string>>("stats_last_read_cmd")
      .then((m) => setLastReadMap(m || {}))
      .catch(() => {});
  }, []);

  useEffect(() => {
    refreshLastRead();
  }, [games.length, refreshLastRead]);

  // Listen to bulk ratings progress events
  useEffect(() => {
    let alive = true;
    const unlistenP = listen<{ done: number; total: number }>(
      "ratings://bulk-progress",
      (ev) => {
        if (!alive) return;
        const done = ev.payload?.done ?? 0;
        const total = ev.payload?.total ?? 0;
        setProgressMax(total);
        setProgressValue(done);
        setNotesText(fmtTr(tr("Refreshing %d of %d game(s)\u2026"), done, total));
      },
    );
    return () => {
      alive = false;
      void unlistenP.then((u) => u()).catch(() => {});
    };
  }, [tr]);

  const scheduleHideNotes = useCallback((ms = 6000) => {
    if (notesTimerRef.current !== null) window.clearTimeout(notesTimerRef.current);
    notesTimerRef.current = window.setTimeout(() => {
      setNotesText("");
      setNotesTooltip("");
      notesTimerRef.current = null;
    }, ms);
  }, []);

  const clearHideNotes = useCallback(() => {
    if (notesTimerRef.current !== null) {
      window.clearTimeout(notesTimerRef.current);
      notesTimerRef.current = null;
    }
  }, []);

  useEffect(() => clearHideNotes, [clearHideNotes]);

  const persistUiPatch = useCallback(
    (patch: Record<string, unknown>) => {
      const cur = configRef.current;
      const next: AppConfig = {
        ...cur,
        ui: {
          ...(cur.ui || {}),
          ...patch,
        },
      };
      void onPersistConfig(next);
    },
    [onPersistConfig],
  );

  const clearCoverSaveTimer = useCallback(() => {
    if (coverSaveTimerRef.current !== null) {
      window.clearTimeout(coverSaveTimerRef.current);
      coverSaveTimerRef.current = null;
    }
  }, []);

  useEffect(() => clearCoverSaveTimer, [clearCoverSaveTimer]);

  const commitCoverWidth = useCallback(
    (rawVal?: number) => {
      clearCoverSaveTimer();
      const target = clampCoverWidth(
        rawVal !== undefined
          ? rawVal
          : coverPendingTypedRef.current !== null
            ? coverPendingTypedRef.current
            : coverWidthRef.current,
      );
      coverPendingTypedRef.current = null;
      coverWidthRef.current = target;
      setCoverWidth(target);
      if (target !== lastPersistedCoverWidthRef.current) {
        lastPersistedCoverWidthRef.current = target;
        persistUiPatch({ cover_width: target });
      }
    },
    [clearCoverSaveTimer, persistUiPatch],
  );

  const scheduleCoverWidthCommit = useCallback(
    (target: number) => {
      clearCoverSaveTimer();
      coverSaveTimerRef.current = window.setTimeout(() => {
        coverSaveTimerRef.current = null;
        commitCoverWidth(target);
      }, 180);
    },
    [clearCoverSaveTimer, commitCoverWidth],
  );

  const closeCoverPopover = useCallback(() => {
    coverDragActiveRef.current = false;
    if (coverPendingTypedRef.current !== null || coverSaveTimerRef.current !== null) {
      commitCoverWidth();
    }
    setCoverPopoverOpen(false);
  }, [commitCoverWidth]);

  useEffect(() => {
    if (viewMode !== "grid" && coverPopoverOpen) {
      closeCoverPopover();
    }
  }, [viewMode, coverPopoverOpen, closeCoverPopover]);

  useEffect(() => {
    if (!coverPopoverOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (coverAnchorRef.current && !coverAnchorRef.current.contains(e.target as Node)) {
        closeCoverPopover();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeCoverPopover();
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [coverPopoverOpen, closeCoverPopover]);

  const handleCoverSliderPointerDown = () => {
    coverDragActiveRef.current = true;
    coverPendingTypedRef.current = null;
    clearCoverSaveTimer();
    const onWinEnd = () => {
      window.removeEventListener("pointerup", onWinEnd);
      window.removeEventListener("pointercancel", onWinEnd);
      if (coverDragActiveRef.current) {
        coverDragActiveRef.current = false;
        commitCoverWidth(coverWidthRef.current);
      }
    };
    window.addEventListener("pointerup", onWinEnd);
    window.addEventListener("pointercancel", onWinEnd);
  };

  const handleCoverSliderChange = (rawVal: number) => {
    const next = clampCoverWidth(rawVal);
    coverPendingTypedRef.current = null;
    coverWidthRef.current = next;
    setCoverWidth(next);
    if (!coverDragActiveRef.current) {
      scheduleCoverWidthCommit(next);
    }
  };

  const handleCoverSliderKeyUp = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (
      e.key === "ArrowLeft" ||
      e.key === "ArrowRight" ||
      e.key === "ArrowUp" ||
      e.key === "ArrowDown" ||
      e.key === "Home" ||
      e.key === "End" ||
      e.key === "PageUp" ||
      e.key === "PageDown"
    ) {
      commitCoverWidth(coverWidthRef.current);
    }
  };

  const handleCoverNumberChange = (val: number) => {
    if (!Number.isFinite(val)) return;
    coverPendingTypedRef.current = val;
    if (val >= COVER_WIDTH_MIN && val <= COVER_WIDTH_MAX) {
      const rounded = Math.round(val);
      coverWidthRef.current = rounded;
      setCoverWidth(rounded);
      scheduleCoverWidthCommit(rounded);
    }
  };

  const handleCoverNumberCommit = () => {
    commitCoverWidth(
      coverPendingTypedRef.current !== null
        ? coverPendingTypedRef.current
        : coverWidthRef.current,
    );
  };

  const handleResetCoverWidth = () => {
    coverDragActiveRef.current = false;
    coverPendingTypedRef.current = null;
    commitCoverWidth(COVER_WIDTH_DEFAULT);
  };

  // ---- Filtered + Visually Sorted + Paginated games (NEVER mutates `games` / `games.json`) ----
  const filteredGames = useMemo(() => {
    const needle = search.trim().toLowerCase();
    const out: Array<{ game: GameEntry; origIndex: number }> = [];
    for (let origIndex = 0; origIndex < games.length; origIndex++) {
      const game = games[origIndex];
      const isManual = game.manual !== false;
      const isSynced = Boolean(game.vndb_synced);
      if (!syncOn && !isManual) continue;

      const hasExe = Boolean((game.exe || "").trim());
      const totalSec = Number(game.total_seconds) || 0;
      if (filterMode === "manual" && !isManual) continue;
      if (filterMode === "vndb_list" && !isSynced) continue;
      if (filterMode === "both" && !(isManual && isSynced)) continue;
      if (filterMode === "vndb_only" && !(isSynced && !isManual)) continue;
      if (filterMode === "linked" && !hasExe) continue;
      if (filterMode === "unlinked" && hasExe) continue;
      if (filterMode === "played" && totalSec <= 0) continue;
      if (filterMode === "never_played" && totalSec > 0) continue;
      if (filterMode === "missing_cover" && Boolean((game.image || "").trim())) continue;
      if (filterMode === "custom_cover" && !hasCustomCover(game)) continue;
      if (filterMode === "missing_vndb_id" && Boolean((game.vndb_id || "").trim())) continue;
      if (filterMode === "missing_ratings" && !isMissingAnyRating(game)) continue;
      if (
        filterMode === "Playing" ||
        filterMode === "Finished" ||
        filterMode === "Stalled" ||
        filterMode === "Dropped" ||
        filterMode === "Wishlist"
      ) {
        const labels = Array.isArray(game.vndb_labels) ? game.vndb_labels.map(String) : [];
        if (!labels.includes(filterMode)) continue;
      }

      if (needle) {
        const blob = [
          game.original,
          game.title,
          game.romanized,
          game.developer,
          game.year,
          game.vndb_id,
          game.exe,
          game.emulator,
          game.emulator_title_id,
        ]
          .map((v) => String(v ?? ""))
          .join(" ")
          .toLowerCase();
        if (!blob.includes(needle)) continue;
      }
      out.push({ game, origIndex });
    }
    return out;
  }, [games, syncOn, filterMode, search]);

  const sortedGames = useMemo(() => {
    const copy = filteredGames.slice();
    const dirMul: 1 | -1 = sortDir === "asc" ? 1 : -1;
    if (sortBy === "default") {
      if (sortDir === "desc") {
        copy.reverse();
      }
      return copy.map((item) => item.game);
    }
    copy.sort((a, b) => {
      switch (sortBy) {
        case "title": {
          const ta = displayGameTitle(a.game, titleMode);
          const tb = displayGameTitle(b.game, titleMode);
          const cmp = ta.localeCompare(tb, undefined, { sensitivity: "base" });
          if (cmp !== 0) return cmp * dirMul;
          return a.origIndex - b.origIndex;
        }
        case "year": {
          return compareNullableNumber(
            parseReleaseSortKey(a.game),
            parseReleaseSortKey(b.game),
            dirMul,
            a.origIndex,
            b.origIndex,
          );
        }
        case "playtime": {
          const pa = Math.max(0, Number(a.game.total_seconds) || 0);
          const pb = Math.max(0, Number(b.game.total_seconds) || 0);
          if (pa !== pb) return (pa - pb) * dirMul;
          return a.origIndex - b.origIndex;
        }
        case "last_read": {
          return compareNullableNumber(
            parseLastReadKey(a.game, lastReadMap),
            parseLastReadKey(b.game, lastReadMap),
            dirMul,
            a.origIndex,
            b.origIndex,
          );
        }
        case "vndb_rating": {
          const va =
            parseRatingNumber(a.game.rating_weighted) ??
            parseRatingNumber(a.game.rating_average);
          const vb =
            parseRatingNumber(b.game.rating_weighted) ??
            parseRatingNumber(b.game.rating_average);
          return compareNullableNumber(va, vb, dirMul, a.origIndex, b.origIndex);
        }
        case "bangumi_rating": {
          return compareNullableNumber(
            parseRatingNumber(a.game.bangumi_rating),
            parseRatingNumber(b.game.bangumi_rating),
            dirMul,
            a.origIndex,
            b.origIndex,
          );
        }
        case "egs_rating": {
          return compareNullableNumber(
            parseRatingNumber(a.game.egs_median),
            parseRatingNumber(b.game.egs_median),
            dirMul,
            a.origIndex,
            b.origIndex,
          );
        }
        default:
          return a.origIndex - b.origIndex;
      }
    });
    return copy.map((item) => item.game);
  }, [filteredGames, sortBy, sortDir, titleMode, lastReadMap]);

  const isDefaultSortOrder = sortBy === "default" && sortDir === "asc";
  const isReorderableFilter = filterMode === "all" || filterMode === "manual";
  const canManualReorder =
    isDefaultSortOrder && isReorderableFilter && search.trim().length === 0;
  const canManualReorderRef = useRef(canManualReorder);
  canManualReorderRef.current = canManualReorder;

  const totalGames = sortedGames.length;
  const totalPages = pageSize > 0 && totalGames > 0 ? Math.max(1, Math.ceil(totalGames / pageSize)) : 1;
  const safePage = Math.max(1, Math.min(page, totalPages));

  const pageGames = useMemo(() => {
    if (pageSize > 0 && totalGames > 0) {
      const start = (safePage - 1) * pageSize;
      return sortedGames.slice(start, start + pageSize);
    }
    return sortedGames;
  }, [sortedGames, pageSize, safePage, totalGames]);
  pageGamesRef.current = pageGames;

  const selectedGame = useMemo(() => {
    if (!selectedKey) return null;
    return pageGames.find((g) => gameIdentityKey(g) === selectedKey) || null;
  }, [pageGames, selectedKey]);

  const visibleColumns = useMemo(() => {
    const hiddenSet = new Set(hiddenCols);
    const vis = colOrder.filter((id) => !hiddenSet.has(id));
    return vis.length > 0 ? vis : [0];
  }, [colOrder, hiddenCols]);

  // ---- VNDB Sync & Bulk Ratings Jobs ----
  const syncVndbLibrary = useCallback(
    async (silent = false) => {
      if (syncRunning) return;
      const vcfg = configRef.current.vndb || {};
      if (!vcfg.enable_list_sync) {
        if (!silent) {
          setDialog({
            title: tr("VNDB Sync"),
            message: tr(
              "VNDB library sync is disabled. Turn it on in Settings \u2192 VNDB & Ratings.",
            ),
          });
        }
        return;
      }
      const token = (vcfg.api_token || "").trim();
      if (!token) {
        if (!silent) {
          setDialog({
            title: tr("VNDB Sync"),
            message: tr("Add your VNDB API token in Settings \u2192 VNDB & Ratings first."),
            kind: "warning",
          });
        }
        return;
      }

      clearHideNotes();
      setSyncRunning(true);
      setStopping(false);
      setProgressMax(0);
      setProgressValue(0);
      setNotesText(tr("Syncing your VNDB list\u2026"));
      setNotesTooltip("");

      try {
        const labelIds = Array.isArray(vcfg.sync_labels) ? vcfg.sync_labels : [];
        const res = await invoke<UserListResult>("vndb_fetch_user_list_cmd", {
          token,
          labelIds: labelIds.length > 0 ? labelIds : null,
        });
        if (res.error === "cancelled") {
          setNotesText(tr("VNDB sync stopped."));
          scheduleHideNotes(5000);
          return;
        }
        if (res.error) {
          setNotesText(fmtTr(tr("VNDB sync failed: %s"), res.error));
          scheduleHideNotes(6000);
          if (!silent) {
            setDialog({ title: tr("VNDB Sync"), message: res.error, kind: "warning" });
          }
          return;
        }

        const nextGames = gamesRef.current.map((g) => ({ ...g }));
        const byId = new Map<string, GameEntry>();
        for (const g of nextGames) {
          const vid = (g.vndb_id || "").trim().toLowerCase();
          if (vid && !byId.has(vid)) byId.set(vid, g);
        }
        let added = 0;
        let updated = 0;
        for (const info of res.entries || []) {
          const vid = String(info.id || "")
            .trim()
            .toLowerCase();
          if (!vid) continue;
          const existing = byId.get(vid);
          if (existing) {
            let changed = mergeVndb(existing, info);
            if (!existing.image && typeof info.image === "string" && info.image) {
              existing.image = info.image;
              changed = true;
            }
            if (existing.manual === undefined) {
              existing.manual = true;
              changed = true;
            }
            if (!existing.vndb_synced) {
              existing.vndb_synced = true;
              changed = true;
            }
            if (changed) updated += 1;
          } else {
            const newGame: GameEntry = {
              exe: "",
              vndb_id: vid,
              title: String(info.title || vid),
              original: String(info.original || info.title || vid),
              romanized: String(info.romanized || ""),
              image: String(info.image || ""),
              developer: String(info.developer || "Unknown"),
              year: String(info.year || "????"),
              rating_average: String(info.rating_average || "N/A"),
              rating_weighted: String(info.rating_weighted || "N/A"),
              vndb_votes: String(info.vndb_votes || "N/A"),
              vndb_labels: Array.isArray(info.vndb_labels) ? info.vndb_labels.map(String) : [],
              vndb_vote: String(info.vndb_vote || ""),
              vndb_started: String(info.vndb_started || ""),
              vndb_finished: String(info.vndb_finished || ""),
              vndb_notes: String(info.vndb_notes || ""),
              vndb_synced: true,
              manual: false,
              process_names: [],
              total_seconds: 0,
            };
            nextGames.push(newGame);
            byId.set(vid, newGame);
            added += 1;
          }
        }
        if (added > 0 || updated > 0) {
          await onSaveGames(nextGames);
          await onRefreshEngine();
        }
        setNotesText(
          fmtTr(
            tr("Synced %d game(s) from VNDB (%d added, %d updated)."),
            (res.entries || []).length,
            added,
            updated,
          ),
        );
        scheduleHideNotes(6000);
      } catch (err) {
        const msg = String(err);
        setNotesText(fmtTr(tr("VNDB sync failed: %s"), msg));
        scheduleHideNotes(6000);
      } finally {
        setSyncRunning(false);
        setStopping(false);
      }
    },
    [clearHideNotes, onRefreshEngine, onSaveGames, scheduleHideNotes, syncRunning, tr],
  );

  useImperativeHandle(
    ref,
    () => ({
      syncVndbLibrary: (silent = false) => {
        void syncVndbLibrary(silent);
      },
      refreshLastRead,
    }),
    [syncVndbLibrary, refreshLastRead],
  );

  const fetchAllVndb = useCallback(
    async (
      forceRefresh?: boolean,
      silent = false,
      site: "all" | "vndb" | "bangumi" | "egs" = "all",
    ) => {
      if (bulkRunning) return;
      const cfg = configRef.current;
      const isSyncOn = Boolean(cfg.vndb?.enable_list_sync);
      const targets: Array<{ origIndex: number; game: GameEntry }> = [];
      gamesRef.current.forEach((g, idx) => {
        if (
          (isSyncOn || g.manual !== false) &&
          ((g.vndb_id || "").trim() ||
            (g.original || g.title || "").trim() ||
            (g.bangumi_id || "").trim() ||
            (g.egs_id || "").trim())
        ) {
          targets.push({ origIndex: idx, game: g });
        }
      });
      if (targets.length === 0) {
        if (!silent) {
          setDialog({ title: "VNDB", message: tr("No games in the library yet.") });
        }
        return;
      }

      const siteLabel =
        site === "vndb"
          ? "VNDB"
          : site === "bangumi"
            ? "Bangumi"
            : site === "egs"
              ? "ErogameScape"
              : "";
      const missingCount =
        site === "all" ? targets.filter((t) => gameNeedsRatingBackfill(t.game, cfg)).length : targets.length;
      // Single-site fetch always force-refreshes that site; All sites smart-backfills unless all complete or forced
      const effectiveForce =
        forceRefresh ?? (site !== "all" ? true : missingCount === 0);
      if (silent && site === "all" && !effectiveForce && missingCount === 0) {
        return;
      }

      clearHideNotes();
      setBulkRunning(true);
      setStopping(false);
      setProgressMax(targets.length);
      setProgressValue(0);
      setNotesText(
        site !== "all"
          ? fmtTr(tr("Refreshing %s for %d game(s)\u2026"), siteLabel, targets.length)
          : effectiveForce
            ? fmtTr(tr("Force-refreshing %d game(s) from VNDB & rating sites\u2026"), targets.length)
            : fmtTr(tr("Backfilling missing ratings for %d game(s)\u2026"), missingCount || targets.length),
      );
      setNotesTooltip("");

      try {
        const rcfg = cfg.ratings || {};
        const token = (cfg.vndb?.api_token || "").trim();
        const res = await invoke<BulkRatingsResult>("ratings_fetch_bulk_cmd", {
          games: targets.map((t) => t.game),
          token: token || null,
          site,
          fetchVndbRank: site === "vndb" ? true : rcfg.fetch_vndb_rank !== false,
          fetchBangumiFlag: site === "bangumi" ? true : rcfg.fetch_bangumi !== false,
          fetchEgsFlag: site === "egs" ? true : rcfg.fetch_erogamescape !== false,
          forceRefresh: effectiveForce,
          maxWorkers: 6,
        });

        const nextGames = gamesRef.current.map((g) => ({ ...g }));
        let updated = 0;
        for (const item of res.results || []) {
          const mapped = targets[item.index];
          if (!mapped) continue;
          const original = nextGames[mapped.origIndex];
          const key = gameIdentityKey(mapped.game);
          const target = gameIdentityKey(original) === key
            ? original
            : nextGames.find((g) => gameIdentityKey(g) === key);
          if (target && mergeVndb(target, item.info)) {
            if (!target.image && typeof item.info.image === "string" && item.info.image) {
              target.image = item.info.image;
            }
            updated += 1;
          }
        }
        if (updated > 0) {
          await onSaveGames(nextGames);
          await onRefreshEngine();
        }
        if (res.cancelled) {
          setNotesText(fmtTr(tr("Stopped (%d game(s) updated)."), updated));
        } else if (updated > 0) {
          setNotesText(
            site !== "all"
              ? fmtTr(tr("Updated %d game(s) from %s."), updated, siteLabel)
              : fmtTr(tr("Updated %d game(s) from VNDB & rating sites."), updated),
          );
        } else if (res.failed > 0) {
          setNotesText(fmtTr(tr("Could not refresh %d game(s)."), res.failed));
        } else {
          setNotesText(tr("Nothing needed updating."));
        }
        if (res.error && !res.cancelled) {
          setNotesTooltip(res.error);
        }
        scheduleHideNotes(6000);
      } catch (err) {
        if (!silent) {
          setNotesText(String(err));
          scheduleHideNotes(6000);
        }
      } finally {
        setBulkRunning(false);
        setStopping(false);
      }
    },
    [bulkRunning, clearHideNotes, onRefreshEngine, onSaveGames, scheduleHideNotes, tr],
  );

  // Automatic quiet smart-backfill once after startup if cached library games are missing newly added fields
  const autoBackfillDoneRef = useRef(false);
  useEffect(() => {
    if (autoBackfillDoneRef.current || games.length === 0) return;
    if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return;
    const cfg = configRef.current;
    const isSyncOn = Boolean(cfg.vndb?.enable_list_sync);
    const anyMissing = games.some(
      (g) => (isSyncOn || g.manual !== false) && gameNeedsRatingBackfill(g, cfg),
    );
    autoBackfillDoneRef.current = true;
    if (!anyMissing) return;
    const timer = window.setTimeout(() => {
      void fetchAllVndb(false, true);
    }, 4200);
    return () => window.clearTimeout(timer);
  }, [games, fetchAllVndb]);

  const stopActiveJob = () => {
    setStopping(true);
    setNotesText(tr("Stopping\u2026"));
    if (syncRunning) void invoke("vndb_cancel_user_list_cmd").catch(() => {});
    if (bulkRunning) void invoke("ratings_cancel_bulk_cmd").catch(() => {});
  };

  // ---- Game Actions ----
  const handleSelectGame = useCallback((game: GameEntry) => {
    setSelectedKey(gameIdentityKey(game));
  }, []);

  const handleEditGame = useCallback((game: GameEntry | null) => {
    if (!game) return;
    setSelectedKey(gameIdentityKey(game));
    setEditingGame(game);
  }, []);

  const startGame = useCallback(
    async (game: GameEntry | null, launcher?: LauncherEntry | null) => {
      if (!game) return;
      const rawExe = (game.exe || "").trim();
      if (!rawExe) {
        setDialog({
          title: tr("Start"),
          message: tr(
            "This game does not have an executable linked yet.\n\nOpen the editor to pick its .exe now?",
          ),
          kind: "confirm",
          onConfirm: () => setEditingGame(game),
        });
        return;
      }
      try {
        await invoke("launch_game_cmd", { game, launcher: launcher || null });
      } catch (err) {
        const msg = String(err);
        if (msg.includes("NO_EXE")) {
          setEditingGame(game);
        } else if (msg.includes("DIR_ONLY")) {
          setDialog({
            title: tr("Start"),
            message: tr(
              "This game is linked to a folder only \u2014 no executable (.exe) is selected yet.\n\nOpen Game Details to pick its .exe now?",
            ),
            kind: "confirm",
            onConfirm: () => setEditingGame(game),
          });
        } else {
          setDialog({ title: tr("Start"), message: msg, kind: "warning" });
        }
      }
    },
    [tr],
  );

  const removeGame = useCallback(
    (game: GameEntry | null) => {
      if (!game) return;
      setDialog({
        title: tr("Remove"),
        message: tr("Remove this game and its saved time?"),
        kind: "confirm",
        danger: true,
        onConfirm: () => {
          const targetKey = gameIdentityKey(game);
          const next = gamesRef.current.filter((g) => gameIdentityKey(g) !== targetKey);
          void onSaveGames(next);
          if (selectedKey === targetKey) setSelectedKey("");
        },
      });
    },
    [onSaveGames, selectedKey, tr],
  );

  const openSiteUrl = useCallback((url: string | null | undefined) => {
    if (!url) return;
    void invoke("open_url_cmd", { url }).catch(() => {});
  }, []);

  const buildViewOnSubmenu = useCallback(
    (game: GameEntry | null): ContextMenuEntry[] => {
      if (!game) {
        return buildViewOnSites(null, tr).map((entry) => ({
          type: "item",
          id: `view-${entry.site}`,
          label: entry.label,
          tooltip: tr("Select a game first."),
          disabled: true,
        }));
      }
      return buildViewOnSites(game, tr).map((entry) => ({
        type: "item",
        id: `view-${entry.site}`,
        label: entry.label,
        tooltip: entry.tooltip,
        disabled: !entry.url,
        onClick: () => openSiteUrl(entry.url),
      }));
    },
    [openSiteUrl, tr],
  );

  const buildFetchSubmenu = useCallback((): ContextMenuEntry[] => {
    return [
      {
        type: "item",
        id: "fetch-all",
        label: tr("All sites"),
        tooltip: tr("VNDB + Bangumi + ErogameScape"),
        onClick: () => void fetchAllVndb(undefined, false, "all"),
      },
      {
        type: "item",
        id: "fetch-vndb",
        label: tr("VNDB only"),
        onClick: () => void fetchAllVndb(true, false, "vndb"),
      },
      {
        type: "item",
        id: "fetch-bangumi",
        label: tr("Bangumi only"),
        onClick: () => void fetchAllVndb(true, false, "bangumi"),
      },
      {
        type: "item",
        id: "fetch-egs",
        label: tr("ErogameScape only"),
        onClick: () => void fetchAllVndb(true, false, "egs"),
      },
      { type: "separator", id: "sep-fetch-force" },
      {
        type: "item",
        id: "fetch-all-force",
        label: tr("Force refresh all sites"),
        onClick: () => void fetchAllVndb(true, false, "all"),
      },
    ];
  }, [fetchAllVndb, tr]);

  const changeCoverOf = useCallback(
    (game: GameEntry | null) => {
      if (!game) {
        setDialog({ title: tr("Cover"), message: tr("Select a game first.") });
        return;
      }
      setCoverPickerGame(game);
    },
    [tr],
  );

  const openInFolderOf = useCallback(
    async (game: GameEntry | null) => {
      if (!game) return;
      const raw = (game.exe || "").trim();
      if (!raw) {
        setDialog({ title: tr("Open in folder"), message: tr("No executable linked yet.") });
        return;
      }
      try {
        await invoke("open_in_folder_cmd", { path: raw });
      } catch (err) {
        const msg = String(err);
        if (msg.startsWith("MISSING:")) {
          setDialog({
            title: tr("Open in folder"),
            message: fmtTr(tr("That file is gone:\n%s"), msg.slice("MISSING:".length)),
          });
        } else {
          setDialog({ title: tr("Open in folder"), message: msg, kind: "warning" });
        }
      }
    },
    [tr],
  );

  const syncSelectedTotals = async () => {
    const game = selectedGame;
    if (!game) {
      setDialog({ title: tr("Sync totals"), message: tr("Select a game first.") });
      return;
    }
    try {
      const map = await invoke<Record<string, number>>("stats_seconds_by_game_cmd");
      const key = statsKey(game);
      const recorded = map[key];
      const stored = Number(game.total_seconds) || 0;
      if (recorded === undefined) {
        setDialog({
          title: tr("Sync totals"),
          message: tr("stats.db has no session for this game yet."),
        });
        return;
      }
      if (recorded <= stored + 0.5) {
        setDialog({
          title: tr("Sync totals"),
          message: fmtTr(tr("Already in sync: %s."), formatTime(stored)),
        });
        return;
      }
      setDialog({
        title: tr("Sync totals"),
        message: fmtTr(
          tr("stats.db recorded %s, this game shows %s.\n\nRaise the total to %s?"),
          formatTime(recorded),
          formatTime(stored),
          formatTime(recorded),
        ),
        kind: "confirm",
        onConfirm: () => {
          const targetKey = gameIdentityKey(game);
          const next = gamesRef.current.map((g) =>
            gameIdentityKey(g) === targetKey ? { ...g, total_seconds: recorded } : g,
          );
          const index = next.findIndex((g) => gameIdentityKey(g) === targetKey);
          if (index >= 0) void onSaveGames(next, index).then(onRefreshEngine);
        },
      });
    } catch (err) {
      setDialog({ title: tr("Sync totals"), message: String(err), kind: "warning" });
    }
  };

  // ---- Start Menu & Game Context Menu ----
  const buildStartSubmenu = useCallback(
    (game: GameEntry | null): ContextMenuEntry[] => {
      const launchers = configRef.current.launchers || [];
      const items: ContextMenuEntry[] = [
        {
          type: "item",
          id: "start-normal",
          label: tr("Start (normal)"),
          onClick: () => void startGame(game, null),
        },
      ];
      if (launchers.length > 0) {
        items.push({ type: "separator", id: "sep-launchers" });
        launchers.forEach((launcher, idx) => {
          items.push({
            type: "item",
            id: `launcher-${idx}`,
            label: launcher.name || tr("launcher"),
            onClick: () => void startGame(game, launcher),
          });
        });
      }
      items.push({ type: "separator", id: "sep-manage" });
      items.push({
        type: "item",
        id: "manage-launchers",
        label: tr("Manage launchers\u2026"),
        onClick: onGotoLaunchers,
      });
      return items;
    },
    [onGotoLaunchers, startGame, tr],
  );

  const openGameContextMenu = useCallback(
    (game: GameEntry, x: number, y: number) => {
      const items: ContextMenuEntry[] = [
        {
          type: "item",
          id: "start-sub",
          label: tr("Start"),
          submenu: buildStartSubmenu(game),
        },
        { type: "separator", id: "sep-1" },
        {
          type: "item",
          id: "edit",
          label: tr("Edit\u2026"),
          onClick: () => handleEditGame(game),
        },
        {
          type: "item",
          id: "remove",
          label: tr("Remove"),
          onClick: () => removeGame(game),
        },
        {
          type: "item",
          id: "view-on-sub",
          label: tr("View on\u2026"),
          submenu: buildViewOnSubmenu(game),
        },
        {
          type: "item",
          id: "cover",
          label: tr("Change cover\u2026"),
          onClick: () => changeCoverOf(game),
        },
        {
          type: "item",
          id: "folder",
          label: tr("Open in folder"),
          onClick: () => void openInFolderOf(game),
        },
      ];
      setMenuState({ x, y, items });
    },
    [
      buildStartSubmenu,
      buildViewOnSubmenu,
      changeCoverOf,
      handleEditGame,
      openInFolderOf,
      removeGame,
      tr,
    ],
  );

  const openStartButtonMenu = () => {
    const el = startBtnRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setMenuState({
      x: rect.left,
      y: rect.top - 4,
      items: buildStartSubmenu(selectedGame),
    });
  };

  const openFetchButtonMenu = () => {
    const el = fetchBtnRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setMenuState({
      x: rect.left,
      y: rect.bottom + 4,
      items: buildFetchSubmenu(),
    });
  };

  const openViewOnButtonMenu = () => {
    if (!selectedGame) {
      setDialog({ title: tr("View on\u2026"), message: tr("Select a game first.") });
      return;
    }
    const el = viewOnBtnRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setMenuState({
      x: rect.left,
      y: rect.top - 4,
      items: buildViewOnSubmenu(selectedGame),
    });
  };

  // ---- Header Column Context Menu, Reordering, Resizing ----
  const openHeaderContextMenu = (e: React.MouseEvent) => {
    e.preventDefault();
    const hiddenSet = new Set(hiddenCols);
    const items: ContextMenuEntry[] = COLUMN_DEFS.map((col) => {
      const visible = !hiddenSet.has(col.id);
      return {
        type: "item",
        id: `col-${col.id}`,
        label: tr(col.label),
        checkable: true,
        checked: visible,
        onClick: () => {
          const nextHidden = new Set(hiddenCols);
          if (visible) {
            // Never hide the last visible column
            const shownCount = COLUMN_DEFS.length - nextHidden.size;
            if (shownCount <= 1) return;
            nextHidden.add(col.id);
          } else {
            nextHidden.delete(col.id);
          }
          const arr = Array.from(nextHidden);
          setHiddenCols(arr);
          persistUiPatch({ library_header: { order: colOrder, hidden: arr } });
        },
      };
    });
    items.push({ type: "separator", id: "sep-show-all" });
    items.push({
      type: "item",
      id: "show-all",
      label: tr("Show all columns"),
      onClick: () => {
        setHiddenCols([]);
        persistUiPatch({ library_header: { order: colOrder, hidden: [] } });
      },
    });
    setMenuState({ x: e.clientX, y: e.clientY, items });
  };

  const startResizeColumn = (colId: number, e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startW = colWidths[colId] ?? COLUMN_DEFS[colId].defaultWidth;
    let latestWidths = [...colWidths];

    const onMove = (me: MouseEvent) => {
      const nextW = Math.max(60, Math.round(startW + (me.clientX - startX)));
      latestWidths = latestWidths.map((w, idx) => (idx === colId ? nextW : w));
      setColWidths(latestWidths);
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      persistUiPatch({ library_columns: latestWidths });
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const commitGameReorder = useCallback(
    (fromPageIdx: number, toPageIdx: number) => {
      if (!canManualReorderRef.current) return;
      if (fromPageIdx === toPageIdx) return;
      const visible = pageGamesRef.current;
      const srcGame = visible[fromPageIdx];
      const dstGame = visible[toPageIdx];
      if (!srcGame || !dstGame) return;
      const srcKey = gameIdentityKey(srcGame);
      const dstKey = gameIdentityKey(dstGame);
      const current = gamesRef.current;

      if (filterModeRef.current === "manual" || !syncOnRef.current) {
        const manualSlots: number[] = [];
        const manualEntries: GameEntry[] = [];
        for (let i = 0; i < current.length; i++) {
          if (current[i].manual !== false) {
            manualSlots.push(i);
            manualEntries.push(current[i]);
          }
        }
        const fromSlotPos = manualEntries.findIndex((g) => gameIdentityKey(g) === srcKey);
        const toSlotPos = manualEntries.findIndex((g) => gameIdentityKey(g) === dstKey);
        if (fromSlotPos < 0 || toSlotPos < 0 || fromSlotPos === toSlotPos) return;
        const [moved] = manualEntries.splice(fromSlotPos, 1);
        manualEntries.splice(toSlotPos, 0, moved);
        const next = [...current];
        for (let i = 0; i < manualSlots.length; i++) {
          next[manualSlots[i]] = manualEntries[i];
        }
        void onSaveGames(next);
        return;
      }

      const srcIdx = current.findIndex((g) => gameIdentityKey(g) === srcKey);
      if (srcIdx < 0) return;
      const next = [...current];
      const [moved] = next.splice(srcIdx, 1);
      const dstIdx = next.findIndex((g) => gameIdentityKey(g) === dstKey);
      if (dstIdx < 0) return;
      const insertAt = fromPageIdx < toPageIdx ? dstIdx + 1 : dstIdx;
      next.splice(insertAt, 0, moved);
      void onSaveGames(next);
    },
    [onSaveGames],
  );

  const rowReorder = usePointerReorder({
    axis: "y",
    threshold: 5,
    scrollContainerRef: tableScrollRef,
    onCommit: commitGameReorder,
  });

  const gridReorder = usePointerReorder({
    axis: "grid",
    threshold: 6,
    scrollContainerRef: gridScrollRef,
    onCommit: commitGameReorder,
  });

  const handleRowDragStart = useCallback(
    (idx: number, e: React.PointerEvent<HTMLElement>) => {
      if (!canManualReorderRef.current) return;
      rowReorder.startDrag(idx, e);
    },
    [rowReorder.startDrag],
  );

  const handleGridDragStart = useCallback(
    (idx: number, e: React.PointerEvent<HTMLElement>) => {
      if (!canManualReorderRef.current) return;
      gridReorder.startDrag(idx, e);
    },
    [gridReorder.startDrag],
  );

  const colOrderRef = useRef(colOrder);
  colOrderRef.current = colOrder;
  const visibleColumnsRef = useRef(visibleColumns);
  visibleColumnsRef.current = visibleColumns;

  const colReorder = usePointerReorder({
    axis: "x",
    threshold: 6,
    ignoreSelector: ".library-col-resizer",
    onCommit: (fromVisIdx, toVisIdx) => {
      const vis = visibleColumnsRef.current;
      const fromColId = vis[fromVisIdx];
      const toColId = vis[toVisIdx];
      if (fromColId === undefined || toColId === undefined || fromColId === toColId) return;
      const next = colOrderRef.current.filter((id) => id !== fromColId);
      const targetIdx = next.indexOf(toColId);
      if (targetIdx >= 0) {
        next.splice(fromVisIdx < toVisIdx ? targetIdx + 1 : targetIdx, 0, fromColId);
      } else {
        next.push(fromColId);
      }
      setColOrder(next);
      persistUiPatch({ library_header: { order: next, hidden: hiddenCols } });
    },
  });

  const toggleViewMode = () => {
    const next = viewMode === "list" ? "grid" : "list";
    if (next === "list" && coverPopoverOpen) {
      closeCoverPopover();
    }
    setViewMode(next);
    persistUiPatch({ library_view: next });
  };

  const handleFilterChange = (val: string) => {
    const next = normalizeFilterMode(val, syncOn);
    setFilterMode(next);
    setPage(1);
    persistUiPatch({ library_filter: next });
  };

  const handleSortBySelect = useCallback(
    (next: LibrarySortBy) => {
      const normalized = normalizeSortBy(next);
      setSortBy(normalized);
      setPage(1);
      persistUiPatch({ sort_by: normalized });
    },
    [persistUiPatch],
  );

  const handleSortDirSelect = useCallback(
    (next: LibrarySortDir) => {
      const normalized = normalizeSortDir(next);
      setSortDir(normalized);
      setPage(1);
      persistUiPatch({ sort_dir: normalized });
    },
    [persistUiPatch],
  );

  const buildSortMenu = useCallback((): ContextMenuEntry[] => {
    return [
      ...SORT_OPTIONS.map(([lbl, key]) => ({
        type: "item" as const,
        id: `sort-by-${key}`,
        label: tr(lbl),
        checkable: true,
        checked: sortBy === key,
        onClick: () => handleSortBySelect(key),
      })),
      { type: "separator", id: "sep-sort-dir" },
      {
        type: "item",
        id: "sort-dir-asc",
        label: tr("Ascending (\u2191)"),
        checkable: true,
        checked: sortDir === "asc",
        onClick: () => handleSortDirSelect("asc"),
      },
      {
        type: "item",
        id: "sort-dir-desc",
        label: tr("Descending (\u2193)"),
        checkable: true,
        checked: sortDir === "desc",
        onClick: () => handleSortDirSelect("desc"),
      },
    ];
  }, [handleSortBySelect, handleSortDirSelect, sortBy, sortDir, tr]);

  const openSortButtonMenu = () => {
    const el = sortBtnRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setMenuState({
      x: rect.left,
      y: rect.bottom + 4,
      items: buildSortMenu(),
    });
  };

  const handlePageSizeChange = (val: number) => {
    setPageSize(val);
    setPage(1);
    persistUiPatch({ library_page_size: val });
  };

  const visibleFilterOptions = useMemo(
    () => FILTER_OPTIONS.filter((opt) => !opt.syncOnly || syncOn),
    [syncOn],
  );

  const activeSortLabel = tr(
    SORT_OPTIONS.find(([, key]) => key === sortBy)?.[0] || "Default (Add order)",
  );
  const activeSortDirLabel = tr(sortDir === "asc" ? "Ascending" : "Descending");
  const sortButtonTooltip = fmtTr(tr("Sort: %s (%s)"), activeSortLabel, activeSortDirLabel);
  const coverWidthTooltip = fmtTr(tr("Cover width: %dpx"), coverWidth);
  const isCoverWidthHighlighted = coverPopoverOpen || coverWidth !== COVER_WIDTH_DEFAULT;

  const reorderLockedTooltip = !canManualReorder
    ? tr("Manual drag-to-reorder is available in Default (Add order) view")
    : undefined;

  const jobBusy = syncRunning || bulkRunning;
  const targetIconMode = viewMode === "list" ? "grid" : "list";

  return (
    <div className="library-page">
      {/* Top Single-Row Header */}
      <div className="library-header">
        <h1 className="h1">{tr("Library")}</h1>
        {syncOn && (
          <button
            type="button"
            className="btn library-head-btn"
            disabled={syncRunning}
            title={tr("Import and update games from your VNDB list")}
            onClick={() => void syncVndbLibrary(false)}
          >
            {tr("Sync VNDB")}
          </button>
        )}
        <button
          ref={fetchBtnRef}
          type="button"
          className="btn library-head-btn"
          disabled={bulkRunning}
          title={tr("Fetch metadata & ratings from all sites or a single site")}
          onClick={openFetchButtonMenu}
          onContextMenu={(e) => {
            e.preventDefault();
            setMenuState({
              x: e.clientX,
              y: e.clientY,
              items: buildFetchSubmenu(),
            });
          }}
        >
          <span>{tr("Fetch info & ratings")}</span>
          <span style={{ fontSize: "7.5pt", opacity: 0.85, marginLeft: 4 }}>&#9662;</span>
        </button>

        <select
          className="select library-filter-select"
          value={filterMode}
          onChange={(e) => handleFilterChange(e.target.value)}
          aria-label={tr("Filter")}
          title={tr("Filter")}
        >
          {visibleFilterOptions.map((opt) => (
            <option key={opt.key} value={opt.key}>
              {tr(opt.label)}
            </option>
          ))}
        </select>

        <input
          type="text"
          className="input library-search-input"
          value={search}
          placeholder={tr("Search title, developer, exe\u2026")}
          onChange={(e) => {
            setSearch(e.target.value);
            setPage(1);
          }}
        />

        <button
          ref={sortBtnRef}
          type="button"
          className="btn-flat library-icon-btn library-sort-btn"
          data-sort-active={!isDefaultSortOrder ? "true" : "false"}
          data-sort-by={sortBy}
          data-sort-dir={sortDir}
          aria-label={sortButtonTooltip}
          title={sortButtonTooltip}
          onClick={openSortButtonMenu}
        >
          <SortIcon size={17} color={!isDefaultSortOrder ? "var(--accent)" : "var(--subtext)"} />
        </button>

        <button
          type="button"
          className="btn-flat library-icon-btn library-view-btn"
          title={
            targetIconMode === "grid"
              ? tr("Show the covers as a grid")
              : tr("Show the list")
          }
          onClick={toggleViewMode}
        >
          <ViewModeIcon mode={targetIconMode} size={18} color="var(--subtext)" />
        </button>

        <button
          type="button"
          className="btn-flat library-icon-btn library-refresh-btn"
          title={tr("Refresh list")}
          onClick={() => {
            refreshLastRead();
            void onRefreshEngine();
          }}
        >
          <ReloadIcon size={17} color="var(--subtext)" />
        </button>
      </div>

      {/* Progress Bar + Notes */}
      {jobBusy && (
        <div className="library-progress-row">
          <div className="progress" style={{ flex: 1, height: 16 }}>
            {progressMax > 0 ? (
              <div
                className="progress-chunk"
                style={{
                  width: `${Math.min(100, Math.round((progressValue / progressMax) * 100))}%`,
                }}
              />
            ) : (
              <div className="progress-chunk progress-indeterminate" />
            )}
          </div>
          <button
            type="button"
            className="btn"
            disabled={stopping}
            onClick={stopActiveJob}
          >
            {tr("Stop")}
          </button>
        </div>
      )}

      {notesText && (
        <div className="sub" title={notesTooltip || undefined} style={{ fontSize: "8.5pt" }}>
          {notesText}
        </div>
      )}

      {/* Main Content Area: Empty State OR Table OR Cover Grid */}
      <div className="library-content">
        {pageGames.length === 0 ? (
          <div className="library-empty sub">
            {tr(
              "No games in your library yet.\n\nClick \u201cAdd game\u201d below to link a visual novel, enable VNDB sync in Settings \u2192 VNDB & Ratings,\nor import an existing 1.x library in Settings \u2192 General.",
            )}
          </div>
        ) : viewMode === "list" ? (
          <div className="library-table-wrap" ref={tableScrollRef}>
            <table className="table library-table">
              <colgroup>
                {visibleColumns.map((colId, idx) => (
                  <col
                    key={colId}
                    style={{
                      width:
                        idx === visibleColumns.length - 1
                          ? undefined
                          : `${colWidths[colId] ?? COLUMN_DEFS[colId].defaultWidth}px`,
                    }}
                  />
                ))}
              </colgroup>
              <thead>
                <tr
                  ref={colReorder.containerRef as React.RefObject<HTMLTableRowElement>}
                  onContextMenu={openHeaderContextMenu}
                >
                  {visibleColumns.map((colId, idx) => {
                    const def = COLUMN_DEFS[colId];
                    const isLast = idx === visibleColumns.length - 1;
                    return (
                      <th
                        key={colId}
                        className="library-th"
                        data-reorder-idx={idx}
                        data-dragging={colReorder.dragState?.fromIndex === idx ? "true" : "false"}
                        data-drop={
                          colReorder.dragState &&
                          colReorder.dragState.overIndex === idx &&
                          colReorder.dragState.fromIndex !== idx
                            ? "true"
                            : "false"
                        }
                        style={colReorder.getItemStyle(idx)}
                        onPointerDown={(e) => colReorder.startDrag(idx, e)}
                      >
                        <span className="library-th-label">{tr(def.label)}</span>
                        {!isLast && (
                          <div
                            className="library-col-resizer"
                            onMouseDown={(e) => startResizeColumn(colId, e)}
                          />
                        )}
                      </th>
                    );
                  })}
                </tr>
              </thead>
              <tbody ref={rowReorder.containerRef as React.RefObject<HTMLTableSectionElement>}>
                {pageGames.map((game, idx) => {
                  const key = gameIdentityKey(game);
                  const isRunning = key === runningKey;
                  const displayName = displayGameTitle(game, titleMode);
                  const total = isRunning ? null : Number(game.total_seconds) || 0;
                  const lastRead = getLastReadText(game, lastReadMap);
                  const exeText = executableCellText(game, tr);
                  const tipBase = buildTitleTooltip(game, displayName, tr);
                  const tip = reorderLockedTooltip ? `${tipBase}\n${reorderLockedTooltip}` : tipBase;
                  return (
                    <LibraryRow
                      key={key}
                      game={game}
                      reorderIdx={idx}
                      title={displayName}
                      titleTip={tip}
                      totalSeconds={total}
                      lastRead={lastRead}
                      exeText={exeText}
                      visibleColumns={visibleColumns}
                      selected={selectedKey === key}
                      dragging={rowReorder.dragState?.fromIndex === idx}
                      settled={rowReorder.settledIdx === idx}
                      reorderDisabled={!canManualReorder}
                      reorderDisabledTip={reorderLockedTooltip}
                      shiftStyle={rowReorder.getItemStyle(idx)}
                      onSelect={handleSelectGame}
                      onEdit={handleEditGame}
                      onContextMenu={openGameContextMenu}
                      onPointerDragStart={handleRowDragStart}
                    />
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : (
          <div className="library-grid-scroll" ref={gridScrollRef}>
            <div
              className="library-cover-grid"
              data-compact={coverWidth <= 130 ? "true" : undefined}
              style={{ "--library-cover-w": `${coverWidth}px` } as React.CSSProperties}
              ref={gridReorder.containerRef as React.RefObject<HTMLDivElement>}
            >
              {pageGames.map((game, idx) => {
                const key = gameIdentityKey(game);
                const isRunning = key === runningKey;
                const displayName = displayGameTitle(game, titleMode);
                const total = isRunning ? null : Number(game.total_seconds) || 0;
                const lastRead = getLastReadText(game, lastReadMap);
                const exeText = (game.exe || "").trim()
                  ? basename(game.exe)
                  : tr("Not linked");
                const cardTooltip = reorderLockedTooltip
                  ? `${displayName}\n${reorderLockedTooltip}`
                  : displayName;
                return (
                  <CoverCard
                    key={key}
                    game={game}
                    reorderIdx={idx}
                    title={displayName}
                    cardTooltip={cardTooltip}
                    totalSeconds={total}
                    lastRead={lastRead}
                    exeText={exeText}
                    selected={selectedKey === key}
                    dragging={gridReorder.dragState?.fromIndex === idx}
                    settled={gridReorder.settledIdx === idx}
                    reorderDisabled={!canManualReorder}
                    shiftStyle={gridReorder.getItemStyle(idx)}
                    tr={tr}
                    onSelect={handleSelectGame}
                    onEdit={handleEditGame}
                    onContextMenu={openGameContextMenu}
                    onPointerDragStart={handleGridDragStart}
                  />
                );
              })}
            </div>
          </div>
        )}
      </div>

      {/* Pagination Bar */}
      {totalGames > 0 && (
        <div className="library-pager">
          <button
            type="button"
            className="btn library-pager-btn"
            disabled={safePage <= 1}
            onClick={() => setPage((p) => Math.max(1, p - 1))}
          >
            {"\u2039  " + tr("Prev")}
          </button>
          <span className="sub">
            {fmtTr(tr("Page %d / %d  \u00b7  %d game(s)"), safePage, totalPages, totalGames)}
          </span>
          <button
            type="button"
            className="btn library-pager-btn"
            disabled={safePage >= totalPages}
            onClick={() => setPage((p) => Math.min(totalPages, p + 1))}
          >
            {tr("Next") + "  \u203a"}
          </button>
          <div style={{ flex: 1 }} />
          {viewMode === "grid" && (
            <div className="library-cover-popover-anchor" ref={coverAnchorRef}>
              <button
                type="button"
                className="btn-flat library-icon-btn library-cover-btn"
                data-active={isCoverWidthHighlighted ? "true" : "false"}
                data-open={coverPopoverOpen ? "true" : "false"}
                data-cover-width={coverWidth}
                aria-label={coverWidthTooltip}
                aria-expanded={coverPopoverOpen}
                aria-haspopup="dialog"
                title={coverWidthTooltip}
                onClick={() => {
                  if (coverPopoverOpen) {
                    closeCoverPopover();
                  } else {
                    setMenuState(null);
                    setCoverPopoverOpen(true);
                  }
                }}
              >
                <SlidersIcon
                  size={16}
                  color={isCoverWidthHighlighted ? "var(--accent)" : "var(--subtext)"}
                />
              </button>
              {coverPopoverOpen && (
                <div
                  className="library-cover-popover"
                  role="dialog"
                  aria-label={tr("Cover width")}
                >
                  <div className="library-cover-popover-head">
                    <span className="library-cover-popover-title">{tr("Cover width")}</span>
                    <button
                      type="button"
                      className="btn library-cover-reset-btn"
                      disabled={coverWidth === COVER_WIDTH_DEFAULT}
                      title={tr("Reset cover width (168px)")}
                      onClick={handleResetCoverWidth}
                    >
                      {`${tr("Reset")} (${COVER_WIDTH_DEFAULT}px)`}
                    </button>
                  </div>
                  <div className="library-cover-popover-controls">
                    <input
                      type="range"
                      className="library-cover-slider"
                      min={COVER_WIDTH_MIN}
                      max={COVER_WIDTH_MAX}
                      step={1}
                      value={coverWidth}
                      aria-label={tr("Cover width")}
                      onPointerDown={handleCoverSliderPointerDown}
                      onKeyUp={handleCoverSliderKeyUp}
                      onBlur={() => commitCoverWidth(coverWidthRef.current)}
                      onChange={(e) => handleCoverSliderChange(Number(e.target.value))}
                    />
                    <NumberInput
                      value={coverWidth}
                      min={COVER_WIDTH_MIN}
                      max={COVER_WIDTH_MAX}
                      step={1}
                      suffix="px"
                      width={106}
                      ariaLabel={tr("Cover width")}
                      onChange={handleCoverNumberChange}
                      onBlur={handleCoverNumberCommit}
                      onCommit={handleCoverNumberCommit}
                    />
                  </div>
                </div>
              )}
            </div>
          )}
          <span className="sub">{tr("Per page:")}</span>
          <select
            className="select library-pagesize-select"
            value={pageSize}
            onChange={(e) => handlePageSizeChange(parseInt(e.target.value, 10) || 0)}
          >
            {PAGE_SIZE_OPTIONS.map(([lbl, val]) => (
              <option key={val} value={val}>
                {val === 0 ? tr(lbl) : lbl}
              </option>
            ))}
          </select>
        </div>
      )}

      {/* Bottom Toolbar */}
      <div className="library-toolbar">
        <button
          ref={startBtnRef}
          type="button"
          className="btn-primary library-tb-btn"
          onClick={openStartButtonMenu}
        >
          <span>{tr("Start")}</span>
          <span style={{ fontSize: "7.5pt", opacity: 0.9 }}>&#9662;</span>
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          onClick={() => {
            setAddPrefill(null);
            setShowAddDialog(true);
          }}
        >
          {tr("Add game")}
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          title={tr("Import visual novels by scanning subfolder titles against VNDB")}
          onClick={() => setShowFolderImport(true)}
        >
          {tr("Import folder\u2026")}
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          onClick={() => handleEditGame(selectedGame)}
        >
          {tr("Edit")}
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          onClick={() => removeGame(selectedGame)}
        >
          {tr("Remove")}
        </button>
        <button
          ref={viewOnBtnRef}
          type="button"
          className="btn library-tb-btn"
          onClick={openViewOnButtonMenu}
        >
          <span>{tr("View on\u2026")}</span>
          <span style={{ fontSize: "7.5pt", opacity: 0.85, marginLeft: 4 }}>&#9662;</span>
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          onClick={() => changeCoverOf(selectedGame)}
        >
          {tr("Change cover")}
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          title={tr("Show the game's .exe in Explorer")}
          onClick={() => void openInFolderOf(selectedGame)}
        >
          {tr("Open in folder")}
        </button>
        <button
          type="button"
          className="btn library-tb-btn"
          title={tr("Raise this game's total to the play time stats.db recorded")}
          onClick={() => void syncSelectedTotals()}
        >
          {tr("Sync totals")}
        </button>
        <div className="library-tb-spacer" />
        <button
          type="button"
          className="btn-danger library-tb-btn"
          title={tr("Clear the Discord card now (it comes back on the next tick)")}
          onClick={() => void onClearPresence()}
        >
          {tr("Clear presence")}
        </button>
      </div>

      {/* Floating Context Menu */}
      {menuState && (
        <ContextMenu
          x={menuState.x}
          y={menuState.y}
          items={menuState.items}
          onClose={() => setMenuState(null)}
        />
      )}

      {/* Modals */}
      {dialog && <MessageDialog dialog={dialog} onClose={() => setDialog(null)} />}

      {showAddDialog && (
        <AddGameDialog
          config={config}
          initialExe={addPrefill?.exe}
          initialSearchQuery={addPrefill?.searchQuery}
          onAdd={(newGame) => {
            const next = [...gamesRef.current, newGame];
            void onSaveGames(next).then(() => onRefreshEngine());
          }}
          onClose={() => {
            setShowAddDialog(false);
            setAddPrefill(null);
          }}
        />
      )}

      {showFolderImport && (
        <FolderImportDialog
          onImported={async () => {
            await onRefreshEngine();
          }}
          onAddManually={(folderPath, cleanedTitle) => {
            setShowFolderImport(false);
            setAddPrefill({ exe: folderPath, searchQuery: cleanedTitle });
            setShowAddDialog(true);
          }}
          onClose={() => setShowFolderImport(false)}
        />
      )}

      {editingGame && (
        <GameEditorDialog
          game={editingGame}
          config={config}
          buildStartSubmenu={buildStartSubmenu}
          onGamePatch={(patch) => {
            const key = gameIdentityKey(editingGame);
            const next = gamesRef.current.map((g) => gameIdentityKey(g) === key ? { ...g, ...patch } : g);
            setEditingGame((g) => g && gameIdentityKey(g) === key ? { ...g, ...patch } : g);
            void onSaveGames(next).then(onRefreshEngine);
          }}
          onSave={(updated) => {
            const origKey = gameIdentityKey(editingGame);
            const next = gamesRef.current.map((g) =>
              gameIdentityKey(g) === origKey ? {...updated,routes:g.routes,
                total_seconds:updated.total_seconds===editingGame.total_seconds?g.total_seconds:updated.total_seconds} : g,
            );
            setSelectedKey(gameIdentityKey(updated));
            const editedTotalIndex = updated.total_seconds === editingGame.total_seconds
              ? undefined
              : gamesRef.current.findIndex((g) => gameIdentityKey(g) === origKey);
            if (editedTotalIndex !== -1) void onSaveGames(next, editedTotalIndex).then(onRefreshEngine);
          }}
          onRoutesChanged={() => {
            void onRefreshEngine();
          }}
          onClose={() => setEditingGame(null)}
        />
      )}

      {coverPickerGame && (
        <CoverPickerDialog
          vndbId={coverPickerGame.vndb_id}
          currentImage={coverPickerGame.image}
          gameTitle={displayGameTitle(coverPickerGame, titleMode)}
          gameDeveloper={coverPickerGame.developer}
          onSelect={(urlOrPath, remoteUrl) => {
            const origKey = gameIdentityKey(coverPickerGame);
            const next = gamesRef.current.map((g) =>
              gameIdentityKey(g) === origKey ? applyGameCover(g, urlOrPath, remoteUrl) : g,
            );
            void onSaveGames(next).then(() => onRefreshEngine());
          }}
          onClose={() => setCoverPickerGame(null)}
        />
      )}
    </div>
  );
});
