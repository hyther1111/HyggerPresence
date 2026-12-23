import { Fragment, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useI18n } from "../i18n";
import { ToolBadge, useToolUpdates } from "../components/ToolUpdates";
import { ReadingRates } from "../components/Wordcount";
import { languageLabel, publishReading, readingKey, useWordcountRevision } from "../lib/reading";
import { dialogueFonts } from "../lib/fonts";
import { fmtTr } from "../lib/format";
import { MessageDialog } from "../components/Dialogs";
import type {
  FilterKind,
  GameEntry,
  HookAnalyticsSnapshot,
  HookHostSettings,
  HookLogEntry,
  HookThreadInfo,
  ProgressMode,
  ReplaceRule,
  TextFilterRule,
  TextHookConfig,
  TextHookHistoryAppendEvent,
  TextHookHistoryEntry,
  TextHookHistoryPage,
  TextHookInstallProgress,
  TextHookSnapshot,
} from "../types";

interface TextHookPageProps {
  openUpdates: () => void;
  autoFont: boolean;
  configuredEnabled: boolean;
  onSettings: (settings: TextHookConfig) => void;
  active: boolean;
  activeGame: GameEntry | null;
  flash: (message: string, seconds?: number) => void;
}

const CODEPAGE_PRESETS: ReadonlyArray<{ value: number; key: string }> = [
  { value: 932, key: "Japanese (Shift-JIS, 932)" },
  { value: 936, key: "Simplified Chinese (GBK, 936)" },
  { value: 950, key: "Traditional Chinese (Big5, 950)" },
  { value: 65001, key: "UTF-8 (65001)" },
  { value: 1252, key: "Western / Latin-1 (1252)" },
];

const AUTO_COPY_LINE_CHOICES: ReadonlyArray<number> = [1, 3, 5, 10];
const INITIAL_PAGE_LIMIT = 150;
const OLDER_PAGE_LIMIT = 100;
const MAX_LIVE_HISTORY_ENTRIES = 200;

const DEFAULT_HOST_SETTINGS: HookHostSettings = {
  codepage: 932,
  flush_delay_ms: 200,
  max_buffer_size: 3000,
  max_cache_len: 1000,
  max_output_len: 1000,
  inject_delay_ms: 0,
  win32_generic_hooks: false,
};

const ALL_FILTER_KINDS: ReadonlyArray<FilterKind> = [
  "dedup_char_repeat",
  "dedup_line_repeat",
  "dedup_sentence_repeat",
  "dedup_suffix_shrink",
  "dedup_prefix_grow",
  "filter_line_breaks",
  "remove_spaces",
  "filter_control_chars",
  "filter_non_shift_jis",
  "strip_ruby_braces",
  "strip_html_tags",
  "unicode_normalize",
  "extract_brackets_only",
  "filter_ascii_punct",
  "filter_digits",
  "filter_latin_letters",
  "truncate_lines",
  "string_replace",
];

const FILTER_LABELS: Record<FilterKind, string> = {
  dedup_char_repeat: "HOOK: Dedup repeated characters (AAAABBBB -> AB)",
  dedup_line_repeat: "HOOK: Dedup repeated lines (ABCDABCD -> ABCD)",
  dedup_sentence_repeat: "HOOK: Dedup repeated sentences (S1S1S2S2 -> S1S2)",
  dedup_suffix_shrink: "HOOK: Dedup shrinking suffixes (ABCDBCDCDD -> ABCD)",
  dedup_prefix_grow: "HOOK: Dedup growing prefixes (AABABCABCD -> ABCD)",
  filter_line_breaks: "Remove line breaks",
  remove_spaces: "Remove whitespace & full-width spaces",
  filter_control_chars: "Strip ASCII control characters",
  filter_non_shift_jis: "Filter non-Shift-JIS characters",
  strip_ruby_braces: "Strip ruby / furigana braces ({漢字/よみ})",
  strip_html_tags: "Strip HTML tags (<...>)",
  unicode_normalize: "Unicode NFKC normalization",
  extract_brackets_only: "Extract dialogue inside 「」 brackets only",
  filter_ascii_punct: "Strip ASCII punctuation",
  filter_digits: "Strip ASCII digits (0-9)",
  filter_latin_letters: "Strip ASCII letters (A-Za-z)",
  truncate_lines: "Truncate line count",
  string_replace: "String replacement rules",
};

const REPEAT_COUNT_CHOICES: ReadonlyArray<number> = [0, 2, 3, 4, 5, 6, 7, 8, 9, 10];

function defaultFilterRule(kind: FilterKind): TextFilterRule {
  return {
    kind,
    enabled: kind === "dedup_char_repeat",
    repeat_count: 0,
    replace_with_space_for_non_cjk: false,
    line_count: 1,
    from_end: false,
    replace_rules: [],
  };
}

function normalizeFilterChainClient(
  rules: TextFilterRule[] | undefined,
  fallbackFlags: { dedup_repeated_chars: boolean; merge_line_breaks: boolean; remove_spaces: boolean },
): TextFilterRule[] {
  const seen = new Set<FilterKind>();
  const out: TextFilterRule[] = [];
  if (Array.isArray(rules) && rules.length > 0) {
    for (const r of rules) {
      if (!r || !ALL_FILTER_KINDS.includes(r.kind) || seen.has(r.kind)) continue;
      seen.add(r.kind);
      out.push({
        ...defaultFilterRule(r.kind),
        ...r,
        repeat_count: r.repeat_count && r.repeat_count >= 2 ? Math.min(10, Math.round(r.repeat_count)) : 0,
        line_count: Math.max(1, Math.min(100, Math.round(r.line_count || 1))),
        replace_rules: Array.isArray(r.replace_rules) ? r.replace_rules : [],
      });
    }
  }
  const hadExplicit = out.length > 0;
  for (const kind of ALL_FILTER_KINDS) {
    if (!seen.has(kind)) {
      const def = defaultFilterRule(kind);
      if (!hadExplicit) {
        if (kind === "dedup_char_repeat") def.enabled = fallbackFlags.dedup_repeated_chars;
        if (kind === "filter_line_breaks") def.enabled = fallbackFlags.merge_line_breaks;
        if (kind === "remove_spaces") def.enabled = fallbackFlags.remove_spaces;
      }
      out.push(def);
    }
  }
  return out;
}

const DEFAULT_SETTINGS: Required<TextHookConfig> = {
  enabled: false,
  auto_attach: true,
  auto_copy: false,
  auto_copy_lines: 1,
  copy_paused: false,
  pause_hotkey: "Ctrl+Shift+P",
  flush_delay_ms: 200,
  dedup_repeated_chars: true,
  merge_line_breaks: false,
  remove_spaces: false,
  drop_consecutive_duplicates: true,
  codepage: 932,
  count_skipped_in_progress: false,
  max_buffer_size: 3000,
  max_cache_len: 1000,
  max_output_len: 1000,
  inject_delay_ms: 0,
  win32_generic_hooks: false,
  auto_select_matching_contexts: false,
  text_filters: [],
};

const PROGRESS_MODES: ReadonlyArray<{ value: ProgressMode; key: string }> = [
  { value: "local_scan", key: "Local Scan" },
  { value: "japanese_jiten", key: "Japanese (Jiten)" },
  { value: "chinese_chars_only", key: "Chinese (Chars Only)" },
  { value: "chinese_estimated", key: "Chinese (~Est. from Jiten)" },
  { value: "custom_target", key: "Custom Target" },
];

const MAX_LOG_ITEMS = 300;

function formatRemainingDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "0m";
  const totalMins = Math.round(seconds / 60);
  if (totalMins < 60) return `${Math.max(1, totalMins)}m`;
  const hours = Math.floor(totalMins / 60);
  const mins = totalMins % 60;
  return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
}

const LINE_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

const SESSION_DATE_FMT = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

function formatLineTime(ms: number): string {
  try {
    return LINE_TIME_FMT.format(ms);
  } catch {
    return "";
  }
}

function formatSessionDate(ms: number): string {
  try {
    return SESSION_DATE_FMT.format(ms);
  } catch {
    return "";
  }
}

function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function appendHistoryBounded(
  entries: TextHookHistoryEntry[],
  batch: TextHookHistoryAppendEvent[],
): { entries: TextHookHistoryEntry[]; trimmed: boolean; nextBeforeOffset: number } {
  const next = entries.slice();
  for (let i = 0; i < batch.length; i++) {
    const { entry } = batch[i];
    if (next.length && next[next.length - 1].id === entry.id) next.pop();
    next.push(entry);
  }
  if (next.length > MAX_LIVE_HISTORY_ENTRIES) {
    const sliced = next.slice(next.length - MAX_LIVE_HISTORY_ENTRIES);
    const nextOffset = sliced[0]?.id ?? 0;
    return {
      entries: sliced,
      trimmed: nextOffset > 0,
      nextBeforeOffset: nextOffset,
    };
  }
  return {
    entries: next,
    trimmed: false,
    nextBeforeOffset: next[0]?.id ?? 0,
  };
}

interface HistoryBufferState {
  gameKey: string;
  entries: TextHookHistoryEntry[];
  hasMore: boolean;
  nextBeforeOffset: number;
  totalLines: number;
  totalExact: boolean;
  fileBytes: number;
  detachedTail: boolean;
  unreadBelow: number;
}

const EMPTY_HISTORY_BUFFER: HistoryBufferState = {
  gameKey: "",
  entries: [],
  hasMore: false,
  nextBeforeOffset: 0,
  totalLines: 0,
  totalExact: true,
  fileBytes: 0,
  detachedTail: false,
  unreadBelow: 0,
};

const HistoryRow = memo(function HistoryRow({
  entry,
  showDivider,
  isLatest,
  copyLabel,
  onCopy,
}: {
  entry: TextHookHistoryEntry;
  showDivider: boolean;
  isLatest: boolean;
  copyLabel: string;
  onCopy: (text: string) => void;
}) {
  return (
    <Fragment>
      {showDivider && (
        <div className="th-session-divider">
          <span>{formatSessionDate(entry.ts)}</span>
        </div>
      )}
      <div className="th-history-row" data-latest={isLatest ? "true" : "false"}>
        <div className="th-history-text selectable-text">{entry.text}</div>
        <div className="th-history-row-meta">
          <span className="th-history-time">{formatLineTime(entry.ts)}</span>
          <button
            type="button"
            className="btn th-copy-line-btn"
            onClick={() => onCopy(entry.text)}
          >
            {copyLabel}
          </button>
        </div>
      </div>
    </Fragment>
  );
});

const LogRow = memo(function LogRow({ entry }: { entry: HookLogEntry }) {
  return (
    <div className="th-log-row">
      <span className="th-log-time">{formatLineTime(entry.ts)}</span>
      <span className="th-log-level" data-level={entry.level}>
        {entry.level}
      </span>
      <span className="th-log-source">[{entry.source}]</span>
      <span className="th-log-msg selectable-text">{entry.message}</span>
    </div>
  );
});

const ThreadRow = memo(function ThreadRow({
  thread,
  selected,
  sharedCodeCount,
  embedLabel,
  selectSameLabel,
  waitingLabel,
  onToggle,
  onSelectSame,
}: {
  thread: HookThreadInfo;
  selected: boolean;
  sharedCodeCount: number;
  embedLabel: string;
  selectSameLabel: string;
  waitingLabel: string;
  onToggle: (threadId: string, selected?: boolean) => void;
  onSelectSame: (hookCode: string, hookName: string) => void;
}) {
  // ThreadKey IDs preserve all 64 bits across the JSON number boundary.
  const [, , ctx, ctx2] = thread.id.split(":");
  const ctxHex = (ctx ?? (thread.ctx ?? 0).toString(16)).toUpperCase();
  const ctx2Hex = (ctx2 ?? (thread.ctx2 ?? 0).toString(16)).toUpperCase();
  const showCtx = thread.ctx !== 0 || sharedCodeCount > 1;
  const showCtx2 = thread.ctx2 !== 0;
  const isEmbed = Boolean(thread.is_embed || thread.hook_code?.startsWith("E"));

  return (
    <div
      role="listitem"
      className="th-thread-row"
      data-selected={selected ? "true" : "false"}
      onClick={() => onToggle(thread.id)}
    >
      <div className="th-thread-meta">
        <input
          type="checkbox"
          className="th-thread-checkbox"
          checked={selected}
          aria-label={`${thread.hook_name || "Hook"} ${thread.hook_code} ctx 0x${ctxHex}`}
          onClick={(e) => e.stopPropagation()}
          onChange={(e) => onToggle(thread.id, e.target.checked)}
        />
        <span className="th-thread-name">{thread.hook_name || "Hook"}</span>
        <span className="th-thread-code">{thread.hook_code}</span>
        {showCtx && <span className="th-ctx-badge">ctx 0x{ctxHex}</span>}
        {showCtx2 && <span className="th-ctx-badge">ctx2 0x{ctx2Hex}</span>}
        {isEmbed && <span className="th-embed-badge">{embedLabel}</span>}
        {thread.hook_code && (
          <button
            type="button"
            className="th-select-same-btn"
            title={selectSameLabel}
            onClick={(e) => {
              e.stopPropagation();
              onSelectSame(thread.hook_code, thread.hook_name);
            }}
          >
            {selectSameLabel}
          </button>
        )}
      </div>
      <div className="th-thread-preview selectable-text">
        {thread.last_text || waitingLabel}
      </div>
    </div>
  );
});

export function TextHookPage({ openUpdates, active, activeGame, flash, autoFont, configuredEnabled, onSettings }: TextHookPageProps) {
  const { tr } = useI18n();

  const { pending, clear, local } = useToolUpdates();
  const [snap, setSnap] = useState<TextHookSnapshot | null>(null);
  const [history, setHistory] = useState<TextHookHistoryEntry[]>([]);
  const [historyHasMore, setHistoryHasMore] = useState<boolean>(false);
  const [nextBeforeOffset, setNextBeforeOffset] = useState<number>(0);
  const [historyTotalLines, setHistoryTotalLines] = useState<number>(0);
  const [historyTotalExact, setHistoryTotalExact] = useState<boolean>(true);
  const [historyFileBytes, setHistoryFileBytes] = useState<number>(0);
  const [detachedTail, setDetachedTail] = useState<boolean>(false);
  const [unreadBelowCount, setUnreadBelowCount] = useState<number>(0);
  const [loadingOlder, setLoadingOlder] = useState<boolean>(false);

  const [progress, setProgress] = useState<TextHookInstallProgress | null>(null);
  const [busy, setBusy] = useState<boolean>(false);
  const [hookCodeInput, setHookCodeInput] = useState<string>("");
  const [rememberCode, setRememberCode] = useState<boolean>(true);
  const [hotkeyDraft, setHotkeyDraft] = useState<string>(DEFAULT_SETTINGS.pause_hotkey);
  const [advancedOpen, setAdvancedOpen] = useState<boolean>(false);
  const [filtersOpen, setFiltersOpen] = useState<boolean>(false);
  const [regexErrors, setRegexErrors] = useState<Record<number, string>>({});
  const [codepageDraft, setCodepageDraft] = useState<string>(String(DEFAULT_HOST_SETTINGS.codepage));
  const [delayDraft, setDelayDraft] = useState<string>(String(DEFAULT_HOST_SETTINGS.flush_delay_ms));
  const [maxBufDraft, setMaxBufDraft] = useState<string>(String(DEFAULT_HOST_SETTINGS.max_buffer_size));
  const [maxCacheDraft, setMaxCacheDraft] = useState<string>(String(DEFAULT_HOST_SETTINGS.max_cache_len));
  const [maxOutputDraft, setMaxOutputDraft] = useState<string>(String(DEFAULT_HOST_SETTINGS.max_output_len));
  const [injectDelayDraft, setInjectDelayDraft] = useState<string>(String(DEFAULT_HOST_SETTINGS.inject_delay_ms));
  const [confirmUninstall, setConfirmUninstall] = useState<boolean>(false);
  const [confirmClear, setConfirmClear] = useState<boolean>(false);
  const [confirmResetStats, setConfirmResetStats] = useState<boolean>(false);

  const [rightTab, setRightTab] = useState<"history" | "log">("history");
  const [logs, setLogs] = useState<HookLogEntry[]>([]);
  const [logCount, setLogCount] = useState<number>(0);
  const [analyticsOverride, setAnalyticsOverride] = useState<HookAnalyticsSnapshot | null>(null);
  const [jitenBusy, setJitenBusy] = useState<boolean>(false);
  const [cnRatioDraft, setCnRatioDraft] = useState<string>("0.50");
  const [customTargetDraft, setCustomTargetDraft] = useState<string>("");

  const historyListRef = useRef<HTMLDivElement | null>(null);
  const historyEndRef = useRef<HTMLDivElement | null>(null);
  const logListRef = useRef<HTMLDivElement | null>(null);
  const logEndRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef<boolean>(true);
  const logStickToBottomRef = useRef<boolean>(true);
  const lastHistoryScrollTopRef = useRef<number>(0);
  const lastHistoryScrollHeightRef = useRef<number>(0);
  const effectiveGameKeyRef = useRef<string>("");
  const activeRef = useRef<boolean>(active);
  activeRef.current = active;
  const rightTabRef = useRef<"history" | "log">(rightTab);
  rightTabRef.current = rightTab;
  const hasHydratedSnapRef = useRef<boolean>(false);
  const pendingSnapRef = useRef<TextHookSnapshot | null>(null);
  const pendingAnalyticsRef = useRef<HookAnalyticsSnapshot | null>(null);
  const snapDirtyRef = useRef<boolean>(false);
  const lastAppliedHotkeyRef = useRef<string>(DEFAULT_SETTINGS.pause_hotkey);
  const historyBufferRef = useRef<HistoryBufferState>({ ...EMPTY_HISTORY_BUFFER });
  const historyDirtyRef = useRef<boolean>(false);
  const logsBufferRef = useRef<HookLogEntry[]>([]);
  const logsDirtyRef = useRef<boolean>(false);
  const historyScrollRafRef = useRef<number>(0);
  const logScrollRafRef = useRef<number>(0);
  const stateRevision = useRef(0);
  const historyGenRef = useRef(0);
  const historyRead = useRef<{
    gameKey: string;
    pending: TextHookHistoryAppendEvent[] | null;
    loadedBytes: number;
  } | null>(null);

  const snapHistoryToBottom = useCallback(() => {
    const el = historyListRef.current;
    if (!el || !activeRef.current || !stickToBottomRef.current) return;
    el.scrollTop = el.scrollHeight;
    lastHistoryScrollTopRef.current = el.scrollTop;
    lastHistoryScrollHeightRef.current = el.scrollHeight;
  }, []);

  const scheduleHistoryScrollToBottom = useCallback(() => {
    if (!activeRef.current) return;
    if (historyScrollRafRef.current) cancelAnimationFrame(historyScrollRafRef.current);
    historyScrollRafRef.current = requestAnimationFrame(() => {
      historyScrollRafRef.current = 0;
      snapHistoryToBottom();
    });
  }, [snapHistoryToBottom]);

  const scheduleLogScrollToBottom = useCallback(() => {
    if (!activeRef.current || rightTabRef.current !== "log") return;
    if (logScrollRafRef.current) cancelAnimationFrame(logScrollRafRef.current);
    logScrollRafRef.current = requestAnimationFrame(() => {
      logScrollRafRef.current = 0;
      const el = logListRef.current;
      if (el && activeRef.current && rightTabRef.current === "log" && logStickToBottomRef.current) {
        el.scrollTop = el.scrollHeight;
      }
    });
  }, []);

  useEffect(() => () => {
    if (historyScrollRafRef.current) cancelAnimationFrame(historyScrollRafRef.current);
    if (logScrollRafRef.current) cancelAnimationFrame(logScrollRafRef.current);
  }, []);

  const commitHistoryBuffer = useCallback((buf: HistoryBufferState) => {
    historyBufferRef.current = buf;
    historyDirtyRef.current = false;
    setHistory(buf.entries);
    setHistoryHasMore(buf.hasMore);
    setNextBeforeOffset(buf.nextBeforeOffset);
    setHistoryTotalLines(buf.totalLines);
    setHistoryTotalExact(buf.totalExact);
    setHistoryFileBytes(buf.fileBytes);
    setDetachedTail(buf.detachedTail);
    setUnreadBelowCount(buf.unreadBelow);
  }, []);

  const commitSnap = useCallback((nextSnap: TextHookSnapshot, overrideAnalytics?: HookAnalyticsSnapshot | null) => {
    pendingSnapRef.current = nextSnap;
    hasHydratedSnapRef.current = true;
    snapDirtyRef.current = false;
    setSnap(nextSnap);
    if (!nextSnap.installing) setProgress(null);
    const chosenAnalytics = overrideAnalytics !== undefined ? overrideAnalytics : nextSnap.analytics;
    if (
      chosenAnalytics &&
      (!effectiveGameKeyRef.current ||
        chosenAnalytics.game_key === effectiveGameKeyRef.current)
    ) {
      pendingAnalyticsRef.current = chosenAnalytics;
      setAnalyticsOverride(chosenAnalytics);
    }
    const nextHotkey = nextSnap.settings.pause_hotkey || "";
    if (nextHotkey !== lastAppliedHotkeyRef.current) {
      lastAppliedHotkeyRef.current = nextHotkey;
      setHotkeyDraft(nextHotkey);
    }
  }, []);

  const activeGameTitle =
    activeGame?.original || activeGame?.title || activeGame?.exe || "";
  const engineKey = readingKey(activeGame);
  const attached = !!snap?.attached_pid;
  const effectiveGameKey = (attached && snap?.target_game_key) || engineKey || snap?.target_game_key || "";
  const effectiveGameTitle = !attached && engineKey ? activeGameTitle : snap?.target_game_title || activeGameTitle;
  const exe = engineKey === effectiveGameKey ? activeGame?.exe : snap?.target_exe_lower;
  const enabled = !!snap?.settings.enabled;
  const listenForHook = enabled || configuredEnabled || active;
  const showHistory = enabled || active;
  const revision = useWordcountRevision(enabled);
  const requestId = useRef(0);

  effectiveGameKeyRef.current = effectiveGameKey;

  const loadHistoryTail = useCallback(async (gameKey: string) => {
    const gen = ++historyGenRef.current;
    const pending: TextHookHistoryAppendEvent[] = [];
    const read = { gameKey, pending, loadedBytes: 0 };
    historyRead.current = gameKey ? read : null;
    if (!gameKey) {
      commitHistoryBuffer({ ...EMPTY_HISTORY_BUFFER });
      return;
    }
    const prevBuf = historyBufferRef.current;
    const preReadEntries =
      prevBuf.gameKey === gameKey && !prevBuf.detachedTail ? prevBuf.entries.slice() : [];
    const preReadFileBytes =
      prevBuf.gameKey === gameKey && !prevBuf.detachedTail ? prevBuf.fileBytes : 0;
    try {
      const page = await invoke<TextHookHistoryPage>("texthook_history_page_cmd", {
        gameKey,
        beforeByteOffset: null,
        limit: INITIAL_PAGE_LIMIT,
      });
      if (
        historyGenRef.current !== gen ||
        historyRead.current !== read ||
        effectiveGameKeyRef.current !== gameKey
      ) {
        return;
      }
      // Appends and strict prefix extensions both grow the JSONL file. The
      // page may already include some or all of the events received mid-read.
      read.loadedBytes = page.file_size_bytes || 0;
      const preNewer: TextHookHistoryAppendEvent[] = preReadEntries
        .filter((entry) => entry.id >= read.loadedBytes)
        .map((entry) => ({
          replaces_tail: false,
          game_key: gameKey,
          entry,
          file_size_bytes: preReadFileBytes,
        }));
      const newer = [
        ...preNewer,
        ...pending.filter((item) => item.file_size_bytes > read.loadedBytes),
      ];
      const merged = appendHistoryBounded(page.entries || [], newer);
      const hasMore = Boolean(page.has_more) || merged.trimmed;
      const nextOffset = merged.trimmed
        ? merged.nextBeforeOffset
        : page.next_before_offset || 0;
      const nextBuf: HistoryBufferState = {
        gameKey,
        entries: merged.entries,
        hasMore,
        nextBeforeOffset: nextOffset,
        totalLines: (page.total_lines || 0) + newer.filter((item) => !item.replaces_tail).length,
        totalExact: Boolean(page.total_lines_exact),
        fileBytes: Math.max(
          read.loadedBytes,
          preReadFileBytes,
          newer[newer.length - 1]?.file_size_bytes ?? 0,
        ),
        detachedTail: false,
        unreadBelow: 0,
      };
      stickToBottomRef.current = true;
      if (activeRef.current) {
        commitHistoryBuffer(nextBuf);
        scheduleHistoryScrollToBottom();
      } else {
        historyBufferRef.current = nextBuf;
        historyDirtyRef.current = true;
      }
    } catch {
      // Non-Tauri preview fallback
    } finally {
      if (historyRead.current === read) historyRead.current.pending = null;
    }
  }, [commitHistoryBuffer, scheduleHistoryScrollToBottom]);

  const loadAnalyticsForGame = useCallback(async (gameKey: string, codepageHint?: number) => {
    const id = ++requestId.current;
    if (!gameKey) {
      pendingAnalyticsRef.current = null;
      setAnalyticsOverride(null);
      return;
    }
    try {
      const a = await invoke<HookAnalyticsSnapshot>("texthook_analytics_cmd", {
        gameKey, exe,
        codepageHint: codepageHint ?? null,
      });
      if (id === requestId.current && effectiveGameKeyRef.current === gameKey && a?.game_key === gameKey) {
        const cur = pendingAnalyticsRef.current;
        const staleLiveChars =
          cur &&
          cur.game_key === a.game_key &&
          cur.total_chars_read > a.total_chars_read &&
          cur.target_chars === a.target_chars &&
          cur.progress_mode === a.progress_mode &&
          cur.progress_language === a.progress_language &&
          cur.jiten_fetched_at === a.jiten_fetched_at &&
          cur.cn_ratio === a.cn_ratio;
        if (!staleLiveChars) {
          pendingAnalyticsRef.current = a;
          setAnalyticsOverride(a);
        }
      }
    } catch {
      // Non-Tauri preview fallback
    }
  }, [exe]);

  const loadInitial = useCallback(async () => {
    try {
      const [s, initialLogs] = await Promise.all([
        invoke<TextHookSnapshot>("texthook_state_cmd"),
        invoke<HookLogEntry[]>("texthook_logs_cmd").catch(() => [] as HookLogEntry[]),
      ]);
      if (s) {
        if (!hasHydratedSnapRef.current) {
          hasHydratedSnapRef.current = true;
          pendingSnapRef.current = s;
          setSnap(current => current ?? s);
          if (s.settings) {
            const hk = s.settings.pause_hotkey || "";
            lastAppliedHotkeyRef.current = hk;
            setHotkeyDraft(hk);
          }
        }
      }
      const boundedLogs = (initialLogs || []).slice(-MAX_LOG_ITEMS);
      logsBufferRef.current = boundedLogs;
      setLogCount(boundedLogs.length);
      if (activeRef.current && rightTabRef.current === "log") {
        setLogs(boundedLogs);
        logsDirtyRef.current = false;
      } else {
        logsDirtyRef.current = true;
      }
    } catch {
      // Non-Tauri preview fallback
    }
  }, []);

  useEffect(() => {
    if (!snap && (configuredEnabled || active)) void loadInitial();
  }, [active, configuredEnabled, snap, loadInitial]);

  // Flush any buffered live updates once when returning to the Text Hook tab.
  useLayoutEffect(() => {
    if (!active) return;
    if (snapDirtyRef.current && pendingSnapRef.current) {
      commitSnap(pendingSnapRef.current, pendingAnalyticsRef.current ?? pendingSnapRef.current.analytics);
    }
    if (historyDirtyRef.current) {
      commitHistoryBuffer(historyBufferRef.current);
      if (stickToBottomRef.current && !historyBufferRef.current.detachedTail) {
        scheduleHistoryScrollToBottom();
      }
    }
    if (logsDirtyRef.current) {
      setLogCount(logsBufferRef.current.length);
      if (rightTab === "log") {
        setLogs(logsBufferRef.current.slice());
        logsDirtyRef.current = false;
        scheduleLogScrollToBottom();
      }
    }
  }, [active, rightTab, commitSnap, commitHistoryBuffer, scheduleHistoryScrollToBottom, scheduleLogScrollToBottom]);

  // Sync logs when switching to the Hook Log sub-tab while active.
  useEffect(() => {
    if (active && rightTab === "log" && logsDirtyRef.current) {
      setLogs(logsBufferRef.current.slice());
      logsDirtyRef.current = false;
      scheduleLogScrollToBottom();
    }
  }, [active, rightTab, scheduleLogScrollToBottom]);

  // When Text Hook is disabled its event listeners sleep off-page.
  useEffect(() => {
    if (!active || !local.lunahook) return;
    let current = true;
    const revision = stateRevision.current;
    void invoke<TextHookSnapshot>("texthook_state_cmd").then(s => {
      if (current && s && revision === stateRevision.current) commitSnap(s);
    }).catch(() => {});
    return () => { current = false; };
  }, [active, local.lunahook, commitSnap]);

  useEffect(() => {
    if (!listenForHook) return;
    let alive = true;

    const listeners = [
      listen<TextHookSnapshot>("texthook://state", (event) => {
        if (!alive || !event.payload) return;
        const payload = event.payload;
        stateRevision.current++;
        onSettings(payload.settings);
        publishReading(payload.settings.enabled ? payload.analytics : null);
        const prev = pendingSnapRef.current;
        const lifecycleChanged =
          !hasHydratedSnapRef.current ||
          !prev ||
          prev.target_game_key !== payload.target_game_key ||
          prev.attached_pid !== payload.attached_pid ||
          prev.settings.enabled !== payload.settings.enabled ||
          prev.active_codepage !== payload.active_codepage;
        if (payload.attached_pid && payload.target_game_key) {
          effectiveGameKeyRef.current = payload.target_game_key;
        }
        pendingSnapRef.current = payload;
        if (
          payload.analytics &&
          (!effectiveGameKeyRef.current ||
            payload.analytics.game_key === effectiveGameKeyRef.current)
        ) {
          pendingAnalyticsRef.current = payload.analytics;
        }
        if (activeRef.current || lifecycleChanged) {
          commitSnap(payload);
        } else {
          snapDirtyRef.current = true;
        }
      }),
      listen<TextHookHistoryAppendEvent[]>("texthook://history-append", (event) => {
        if (!alive || !event.payload) return;
        const activeKey = effectiveGameKeyRef.current;
        const read = historyRead.current;
        const loaded = read?.gameKey === activeKey ? read.loadedBytes : 0;
        const batch = (Array.isArray(event.payload) ? event.payload : [event.payload])
          .filter(item => item.game_key === activeKey && item.file_size_bytes > loaded);
        if (!batch.length) return;
        if (read?.gameKey === activeKey && read.pending) {
          for (const item of batch) read.pending.push(item);
        }
        const cur =
          historyBufferRef.current.gameKey === activeKey
            ? historyBufferRef.current
            : { ...EMPTY_HISTORY_BUFFER, gameKey: activeKey };
        if (historyBufferRef.current.gameKey !== activeKey) {
          stickToBottomRef.current = true;
        }
        const addedLines = batch.filter((item) => !item.replaces_tail).length;
        const latestBytes = batch[batch.length - 1].file_size_bytes || cur.fileBytes;
        let nextBuf: HistoryBufferState;
        if (stickToBottomRef.current && !cur.detachedTail) {
          const merged = appendHistoryBounded(cur.entries, batch);
          nextBuf = {
            ...cur,
            entries: merged.entries,
            hasMore: cur.hasMore || merged.trimmed,
            nextBeforeOffset: merged.trimmed ? merged.nextBeforeOffset : cur.nextBeforeOffset,
            totalLines: cur.totalLines + addedLines,
            fileBytes: latestBytes,
            detachedTail: false,
            unreadBelow: 0,
          };
        } else {
          let nextEntries = cur.entries;
          if (
            !cur.detachedTail &&
            cur.unreadBelow === 0 &&
            batch.length === 1 &&
            batch[0].replaces_tail &&
            cur.entries.length > 0 &&
            cur.entries[cur.entries.length - 1].id === batch[0].entry.id
          ) {
            nextEntries = cur.entries.slice();
            nextEntries[nextEntries.length - 1] = batch[0].entry;
          }
          nextBuf = {
            ...cur,
            entries: nextEntries,
            totalLines: cur.totalLines + addedLines,
            fileBytes: latestBytes,
            detachedTail: cur.detachedTail || addedLines > 0,
            unreadBelow: cur.unreadBelow + addedLines,
          };
        }
        if (activeRef.current) {
          commitHistoryBuffer(nextBuf);
          if (stickToBottomRef.current && !nextBuf.detachedTail) {
            scheduleHistoryScrollToBottom();
          }
        } else {
          historyBufferRef.current = nextBuf;
          historyDirtyRef.current = true;
        }
      }),
      listen<HookLogEntry[]>("texthook://log-append", (event) => {
        if (!alive || !event.payload) return;
        const batch = Array.isArray(event.payload) ? event.payload : [event.payload];
        const buf = logsBufferRef.current;
        for (const entry of batch) {
          if (!buf.length || buf[buf.length - 1].id !== entry.id) buf.push(entry);
        }
        if (buf.length > MAX_LOG_ITEMS) {
          buf.splice(0, buf.length - MAX_LOG_ITEMS);
        }
        if (activeRef.current) {
          setLogCount(buf.length);
          if (rightTabRef.current === "log") {
            setLogs(buf.slice());
            logsDirtyRef.current = false;
            if (logStickToBottomRef.current) {
              scheduleLogScrollToBottom();
            }
          } else {
            logsDirtyRef.current = true;
          }
        } else {
          logsDirtyRef.current = true;
        }
      }),
      listen<TextHookInstallProgress>("texthook://install-progress", (event) => {
        if (!alive) return;
        setProgress(event.payload || null);
      }),
    ];

    return () => {
      alive = false;
      for (const p of listeners) {
        void p.then((un) => un()).catch(() => {});
      }
    };
  }, [listenForHook, onSettings, commitSnap, commitHistoryBuffer, scheduleHistoryScrollToBottom, scheduleLogScrollToBottom]);

  // Reload the latest 150 lines & analytics immediately whenever the active/selected game changes.
  useEffect(() => {
    setConfirmClear(false);
    setConfirmResetStats(false);
    if (showHistory) void loadHistoryTail(effectiveGameKey);
  }, [showHistory, effectiveGameKey, loadHistoryTail]);

  useEffect(() => {
    if (enabled) void loadAnalyticsForGame(effectiveGameKey, snap?.active_codepage);
    return () => { ++requestId.current; };
  }, [enabled, effectiveGameKey, loadAnalyticsForGame, snap?.active_codepage, revision, attached]);

  // Keep the latest dialogue line / log entry pinned synchronously after DOM commit so rapid
  // bursts or top-trim layout shifts never trigger a false "user scrolled up" detach.
  useLayoutEffect(() => {
    if (!active) return;
    if (rightTab === "history" && history.length > 0 && stickToBottomRef.current && !detachedTail) {
      snapHistoryToBottom();
    } else if (rightTab === "log" && logs.length > 0 && logStickToBottomRef.current) {
      const el = logListRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    }
  }, [active, rightTab, history, logs.length, detachedTail, snapHistoryToBottom]);

  const handleLoadOlder = useCallback(async () => {
    if (loadingOlder || !historyHasMore || !effectiveGameKey || nextBeforeOffset <= 0) {
      return;
    }
    const targetKey = effectiveGameKey;
    const gen = historyGenRef.current;
    const listEl = historyListRef.current;
    const prevScrollHeight = listEl?.scrollHeight ?? 0;
    const prevScrollTop = listEl?.scrollTop ?? 0;

    setLoadingOlder(true);
    try {
      const page = await invoke<TextHookHistoryPage>("texthook_history_page_cmd", {
        gameKey: targetKey,
        beforeByteOffset: nextBeforeOffset,
        limit: OLDER_PAGE_LIMIT,
      });
      if (historyGenRef.current !== gen || effectiveGameKeyRef.current !== targetKey) {
        return;
      }
      const cur = historyBufferRef.current;
      const existingIds = new Set(cur.entries.map((e) => e.id));
      const older = (page.entries || []).filter((e) => !existingIds.has(e.id));
      let combined = [...older, ...cur.entries];
      let droppedBottom = false;
      if (combined.length > MAX_LIVE_HISTORY_ENTRIES) {
        combined = combined.slice(0, MAX_LIVE_HISTORY_ENTRIES);
        droppedBottom = true;
      }
      const nextBuf: HistoryBufferState = {
        ...cur,
        entries: combined,
        hasMore: Boolean(page.has_more),
        nextBeforeOffset: page.next_before_offset || 0,
        fileBytes: page.file_size_bytes || cur.fileBytes,
        detachedTail: cur.detachedTail || droppedBottom,
      };
      stickToBottomRef.current = false;
      commitHistoryBuffer(nextBuf);
      requestAnimationFrame(() => {
        if (listEl) {
          const delta = listEl.scrollHeight - prevScrollHeight;
          listEl.scrollTop = Math.max(0, prevScrollTop + delta);
          lastHistoryScrollTopRef.current = listEl.scrollTop;
          lastHistoryScrollHeightRef.current = listEl.scrollHeight;
        }
      });
    } catch (err) {
      flash(String(err), 3.0);
    } finally {
      setLoadingOlder(false);
    }
  }, [loadingOlder, historyHasMore, effectiveGameKey, nextBeforeOffset, flash, commitHistoryBuffer]);

  const handleJumpToLatest = useCallback(() => {
    stickToBottomRef.current = true;
    void loadHistoryTail(effectiveGameKey);
  }, [effectiveGameKey, loadHistoryTail]);

  const handleHistoryScroll = useCallback(() => {
    const el = historyListRef.current;
    if (!el) return;
    const prevTop = lastHistoryScrollTopRef.current;
    const prevHeight = lastHistoryScrollHeightRef.current;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (distFromBottom < 48) {
      stickToBottomRef.current = true;
      lastHistoryScrollTopRef.current = el.scrollTop;
      lastHistoryScrollHeightRef.current = el.scrollHeight;
      return;
    }
    // If content height changed while pinned to bottom (rapid live append or top-trim),
    // re-snap instead of falsely detaching the live feed.
    if (stickToBottomRef.current && prevHeight !== el.scrollHeight) {
      el.scrollTop = el.scrollHeight;
      lastHistoryScrollTopRef.current = el.scrollTop;
      lastHistoryScrollHeightRef.current = el.scrollHeight;
      return;
    }
    stickToBottomRef.current = false;
    lastHistoryScrollTopRef.current = el.scrollTop;
    lastHistoryScrollHeightRef.current = el.scrollHeight;
    if (el.scrollTop <= 24 && el.scrollTop < prevTop && historyHasMore && !loadingOlder) {
      void handleLoadOlder();
    }
  }, [historyHasMore, loadingOlder, handleLoadOlder]);

  const handleLogScroll = useCallback(() => {
    const el = logListRef.current;
    if (!el) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    logStickToBottomRef.current = distFromBottom < 36;
  }, []);

  const settings = useMemo(() => ({ ...DEFAULT_SETTINGS, ...snap?.settings }), [snap?.settings]);
  const activeCodepage = !attached && activeGame?.texthook?.codepage && snap?.target_game_key !== engineKey
    ? activeGame.texthook.codepage : snap?.active_codepage ?? settings.codepage;
  const targetMatchesGame = Boolean(snap?.target_game_key && snap.target_game_key === effectiveGameKey);
  const useCustomGameSettings = targetMatchesGame && Boolean(snap?.use_custom_hook_settings);
  const effectiveHost: HookHostSettings = useMemo(() => {
    if (targetMatchesGame && snap?.effective_host_settings) {
      return { ...DEFAULT_HOST_SETTINGS, ...snap.effective_host_settings };
    }
    return {
      codepage: settings.codepage,
      flush_delay_ms: settings.flush_delay_ms,
      max_buffer_size: settings.max_buffer_size,
      max_cache_len: settings.max_cache_len,
      max_output_len: settings.max_output_len,
      inject_delay_ms: settings.inject_delay_ms,
      win32_generic_hooks: settings.win32_generic_hooks,
    };
  }, [snap?.effective_host_settings, targetMatchesGame, settings]);

  const effectiveFilters: TextFilterRule[] = useMemo(() => {
    const source =
      targetMatchesGame && Array.isArray(snap?.effective_text_filters) && snap.effective_text_filters.length > 0
        ? snap.effective_text_filters
        : settings.text_filters;
    return normalizeFilterChainClient(source, {
      dedup_repeated_chars: settings.dedup_repeated_chars,
      merge_line_breaks: settings.merge_line_breaks,
      remove_spaces: settings.remove_spaces,
    });
  }, [
    snap?.effective_text_filters,
    targetMatchesGame,
    settings.text_filters,
    settings.dedup_repeated_chars,
    settings.merge_line_breaks,
    settings.remove_spaces,
  ]);

  const enabledFilterCount = useMemo(
    () => effectiveFilters.filter((r) => r.enabled).length,
    [effectiveFilters],
  );

  const quickMergeLineBreaks = useMemo(
    () => effectiveFilters.find((r) => r.kind === "filter_line_breaks")?.enabled ?? settings.merge_line_breaks,
    [effectiveFilters, settings.merge_line_breaks],
  );
  const quickRemoveSpaces = useMemo(
    () => effectiveFilters.find((r) => r.kind === "remove_spaces")?.enabled ?? settings.remove_spaces,
    [effectiveFilters, settings.remove_spaces],
  );
  const quickDedupChars = useMemo(
    () => effectiveFilters.find((r) => r.kind === "dedup_char_repeat")?.enabled ?? settings.dedup_repeated_chars,
    [effectiveFilters, settings.dedup_repeated_chars],
  );

  useEffect(() => {
    setCodepageDraft(String(effectiveHost.codepage));
    setDelayDraft(String(effectiveHost.flush_delay_ms));
    setMaxBufDraft(String(effectiveHost.max_buffer_size));
    setMaxCacheDraft(String(effectiveHost.max_cache_len));
    setMaxOutputDraft(String(effectiveHost.max_output_len));
    setInjectDelayDraft(String(effectiveHost.inject_delay_ms));
  }, [
    effectiveHost.codepage,
    effectiveHost.flush_delay_ms,
    effectiveHost.max_buffer_size,
    effectiveHost.max_cache_len,
    effectiveHost.max_output_len,
    effectiveHost.inject_delay_ms,
  ]);
  const analytics: HookAnalyticsSnapshot | null = useMemo(() => {
    if (analyticsOverride && (!effectiveGameKey || analyticsOverride.game_key === effectiveGameKey)) {
      return analyticsOverride;
    }
    if (snap?.analytics && (!effectiveGameKey || snap.analytics.game_key === effectiveGameKey)) {
      return snap.analytics;
    }
    return null;
  }, [analyticsOverride, snap?.analytics, effectiveGameKey]);

  useEffect(() => {
    publishReading(enabled ? analytics : null);
  }, [enabled, analytics]);

  useEffect(() => {
    if (analytics) {
      setCnRatioDraft((analytics.cn_ratio || 0.5).toFixed(2));
      setCustomTargetDraft(
        analytics.custom_target_chars > 0 ? String(analytics.custom_target_chars) : "",
      );
    }
  }, [analytics?.game_key, analytics?.cn_ratio, analytics?.custom_target_chars]);
  const installStatus = snap?.install_status ?? { status: "not_installed" as const, hook_dir: "" };
  const isInstalled = installStatus.status === "installed";
  const isCorrupted = installStatus.status === "corrupted_or_blocked";
  const isInstalling = Boolean(snap?.installing);
  const isAttached = snap?.state === "attached";
  const isAttaching = snap?.state === "attaching";

  const selectedThreadIds = useMemo(() => {
    if (Array.isArray(snap?.selected_thread_ids)) return snap.selected_thread_ids;
    return snap?.selected_thread_id ? [snap.selected_thread_id] : [];
  }, [snap?.selected_thread_ids, snap?.selected_thread_id]);

  const selectedThreadIdSet = useMemo(() => new Set(selectedThreadIds), [selectedThreadIds]);

  const selectedThreads = useMemo(() => {
    if (!snap?.threads?.length || selectedThreadIdSet.size === 0) return [];
    return snap.threads.filter((t) => selectedThreadIdSet.has(t.id));
  }, [snap?.threads, selectedThreadIdSet]);

  const hookCodeCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const t of snap?.threads ?? []) {
      if (t.hook_code) counts.set(t.hook_code, (counts.get(t.hook_code) ?? 0) + 1);
    }
    return counts;
  }, [snap?.threads]);

  const activeThread = selectedThreads[0] ?? null;

  const hasPerGameHostOverride =
    targetMatchesGame &&
    (useCustomGameSettings || snap?.has_codepage_override || effectiveHost.codepage !== settings.codepage);

  const showAvWarning =
    isCorrupted ||
    snap?.error_code === "antivirus_blocked" ||
    snap?.error_code === "dll_load_failed" ||
    snap?.error_code === "access_denied";

  const saveSettings = useCallback(
    async (patch: Partial<Required<TextHookConfig>>) => {
      const next: Required<TextHookConfig> = { ...settings, ...patch };
      try {
        const updated = await invoke<TextHookSnapshot>("texthook_update_settings_cmd", {
          settings: next,
        });
        commitSnap(updated);
      } catch (err) {
        flash(tr("Could not save Text Hook settings."), 3.0);
      }
    },
    [settings, flash, tr, commitSnap],
  );

  const handleChangeCodepage = useCallback(
    async (codepage: number) => {
      try {
        const updated = await invoke<TextHookSnapshot>("texthook_set_codepage_cmd", {
          codepage,
        });
        commitSnap(updated);
        flash(tr("Encoding updated — advance dialogue to refresh"), 2.2);
      } catch (err) {
        flash(String(err), 3.0);
      }
    },
    [flash, tr, commitSnap],
  );

  const handleInstallRuntime = useCallback(
    async (enableAfter: boolean) => {
      setBusy(true);
      setProgress({
        stage: "fetching_release",
        downloaded_bytes: 0,
        total_bytes: 0,
        percent: 2,
        version: "",
        message: tr("Checking latest official LunaHook release…"),
      });
      try {
        const installed = await invoke<TextHookSnapshot>("texthook_install_runtime_cmd");
        commitSnap(installed);
        clear("lunahook");
        setProgress(null);
        if (enableAfter && installed.install_status.status === "installed") {
          const enabledSnap = await invoke<TextHookSnapshot>("texthook_update_settings_cmd", {
            settings: { ...installed.settings, enabled: true },
          });
          commitSnap(enabledSnap);
        }
        flash(tr("LunaHook runtime installed"), 2.5);
      } catch (err) {
        setProgress(null);
        flash(tr("Could not install the update."), 4.0);
      } finally {
        setBusy(false);
      }
    },
    [flash, tr, clear, commitSnap],
  );

  const handleUninstallRuntime = useCallback(async () => {
    setBusy(true);
    setConfirmUninstall(false);
    try {
      const updated = await invoke<TextHookSnapshot>("texthook_uninstall_runtime_cmd");
      commitSnap(updated);
      clear("lunahook");
      flash(tr("LunaHook runtime uninstalled"), 2.5);
    } catch {
      flash(tr("Could not uninstall LunaHook."), 4.0);
    } finally {
      setBusy(false);
    }
  }, [flash, tr, clear, commitSnap]);

  const handleAttachActive = useCallback(async () => {
    setBusy(true);
    try {
      const updated = await invoke<TextHookSnapshot>("texthook_attach_active_cmd");
      commitSnap(updated);
    } catch (err) {
      flash(String(err), 3.5);
    } finally {
      setBusy(false);
    }
  }, [flash, commitSnap]);

  const handleDetach = useCallback(async () => {
    try {
      const updated = await invoke<TextHookSnapshot>("texthook_detach_cmd");
      commitSnap(updated);
    } catch (err) {
      flash(String(err), 3.0);
    }
  }, [flash, commitSnap]);

  const handleToggleThread = useCallback(
    async (threadId: string, selected?: boolean) => {
      try {
        const updated = await invoke<TextHookSnapshot>("texthook_toggle_thread_cmd", {
          threadId,
          selected: selected ?? null,
          remember: rememberCode,
        });
        commitSnap(updated);
      } catch (err) {
        flash(String(err), 3.0);
      }
    },
    [rememberCode, flash, commitSnap],
  );

  const handleSelectAllHookCode = useCallback(
    async (hookCode: string, hookName: string) => {
      try {
        const updated = await invoke<TextHookSnapshot>("texthook_select_all_hookcode_cmd", {
          hookCode,
          hookName: hookName || null,
          remember: rememberCode,
        });
        commitSnap(updated);
        flash(tr("Selected all threads with matching hookcode"), 2.0);
      } catch (err) {
        flash(String(err), 3.0);
      }
    },
    [rememberCode, flash, tr, commitSnap],
  );

  const handleToggleCustomGameSettings = useCallback(
    async (useCustom: boolean) => {
      try {
        const updated = await invoke<TextHookSnapshot>("texthook_update_game_hook_settings_cmd", {
          useCustom,
          // The backend restores retained overrides, or seeds them on first enable.
          hostSettings: null,
          textFilters: null,
        });
        commitSnap(updated);
      } catch (err) {
        flash(String(err), 3.0);
      }
    },
    [flash, commitSnap],
  );

  const handleResetGameHookSettings = useCallback(async () => {
    try {
      const updated = await invoke<TextHookSnapshot>("texthook_reset_game_hook_settings_cmd");
      commitSnap(updated);
      setRegexErrors({});
      flash(tr("Reset per-game HOOK settings to global defaults"), 2.2);
    } catch (err) {
      flash(String(err), 3.0);
    }
  }, [flash, tr, commitSnap]);

  const applyHostSettingPatch = useCallback(
    async (patch: Partial<HookHostSettings>) => {
      const nextHost: HookHostSettings = { ...effectiveHost, ...patch };
      if (useCustomGameSettings && snap?.target_game_key) {
        try {
          const updated = await invoke<TextHookSnapshot>("texthook_update_game_hook_settings_cmd", {
            useCustom: true,
            hostSettings: nextHost,
            textFilters: null,
          });
          commitSnap(updated);
          if (patch.codepage !== undefined && patch.codepage !== effectiveHost.codepage) {
            flash(tr("Encoding updated — advance dialogue to refresh"), 2.2);
          }
        } catch (err) {
          flash(String(err), 3.0);
        }
        return;
      }
      await saveSettings(patch);
      if (patch.codepage !== undefined && patch.codepage !== effectiveHost.codepage) {
        flash(tr("Encoding updated — advance dialogue to refresh"), 2.2);
      }
    },
    [effectiveHost, effectiveFilters, useCustomGameSettings, snap?.target_game_key, saveSettings, flash, tr, commitSnap],
  );

  const applyFilterChainUpdate = useCallback(
    async (nextFilters: TextFilterRule[]) => {
      const normalized = normalizeFilterChainClient(nextFilters, {
        dedup_repeated_chars: settings.dedup_repeated_chars,
        merge_line_breaks: settings.merge_line_breaks,
        remove_spaces: settings.remove_spaces,
      });
      if (useCustomGameSettings && snap?.target_game_key) {
        try {
          const updated = await invoke<TextHookSnapshot>("texthook_update_game_hook_settings_cmd", {
            useCustom: true,
            hostSettings: null,
            textFilters: normalized,
          });
          commitSnap(updated);
        } catch (err) {
          flash(String(err), 3.0);
        }
        return;
      }
      const dedup = normalized.find((r) => r.kind === "dedup_char_repeat")?.enabled ?? true;
      const merge = normalized.find((r) => r.kind === "filter_line_breaks")?.enabled ?? false;
      const spaces = normalized.find((r) => r.kind === "remove_spaces")?.enabled ?? false;
      await saveSettings({
        text_filters: normalized,
        dedup_repeated_chars: dedup,
        merge_line_breaks: merge,
        remove_spaces: spaces,
      });
    },
    [
      settings.dedup_repeated_chars,
      settings.merge_line_breaks,
      settings.remove_spaces,
      useCustomGameSettings,
      snap?.target_game_key,
      effectiveHost,
      saveSettings,
      flash,
      commitSnap,
    ],
  );

  const handleToggleQuickFilter = useCallback(
    async (
      field: "merge_line_breaks" | "remove_spaces" | "dedup_repeated_chars",
      checked: boolean,
    ) => {
      const kind: FilterKind =
        field === "merge_line_breaks"
          ? "filter_line_breaks"
          : field === "remove_spaces"
            ? "remove_spaces"
            : "dedup_char_repeat";
      if (useCustomGameSettings && snap?.target_game_key) {
        const nextFilters = effectiveFilters.map((r) =>
          r.kind === kind ? { ...r, enabled: checked } : r,
        );
        await applyFilterChainUpdate(nextFilters);
        return;
      }
      const patch: Partial<Required<TextHookConfig>> = { [field]: checked };
      if (settings.text_filters && settings.text_filters.length > 0) {
        patch.text_filters = effectiveFilters.map((r) =>
          r.kind === kind ? { ...r, enabled: checked } : r,
        );
      }
      await saveSettings(patch);
    },
    [
      useCustomGameSettings,
      snap?.target_game_key,
      effectiveFilters,
      settings.text_filters,
      applyFilterChainUpdate,
      saveSettings,
    ],
  );

  const handleMoveFilter = useCallback(
    (index: number, delta: -1 | 1) => {
      const target = index + delta;
      if (target < 0 || target >= effectiveFilters.length) return;
      const next = [...effectiveFilters];
      const [moved] = next.splice(index, 1);
      next.splice(target, 0, moved);
      void applyFilterChainUpdate(next);
    },
    [effectiveFilters, applyFilterChainUpdate],
  );

  const handleUpdateFilterRule = useCallback(
    (kind: FilterKind, patch: Partial<TextFilterRule>) => {
      const next = effectiveFilters.map((r) => (r.kind === kind ? { ...r, ...patch } : r));
      void applyFilterChainUpdate(next);
    },
    [effectiveFilters, applyFilterChainUpdate],
  );

  const handleResetFilterOrder = useCallback(() => {
    const byKind = new Map<FilterKind, TextFilterRule>();
    for (const r of effectiveFilters) byKind.set(r.kind, r);
    const reordered = ALL_FILTER_KINDS.map((k) => byKind.get(k) ?? defaultFilterRule(k));
    void applyFilterChainUpdate(reordered);
    flash(tr("Reset filter chain to default order"), 2.0);
  }, [effectiveFilters, applyFilterChainUpdate, flash, tr]);

  // Rust and JavaScript accept different regex syntax. Validate saved rules too,
  // and ignore replies for a previous edit, row order or game.
  const regexPatterns = JSON.stringify(effectiveFilters.find(r => r.kind === "string_replace")
    ?.replace_rules?.map(r => r.is_regex ? r.pattern : "") ?? []);
  useEffect(() => {
    let current = true;
    setRegexErrors({});
    if (filtersOpen) {
      (JSON.parse(regexPatterns) as string[]).forEach((pattern, index) => {
        if (!pattern) return;
        void invoke<void>("texthook_validate_filter_regex_cmd", { pattern }).catch(err => {
          if (current) setRegexErrors(prev => ({ ...prev, [index]: String(err) }));
        });
      });
    }
    return () => { current = false; };
  }, [regexPatterns, filtersOpen]);

  const handleUpdateReplaceRules = useCallback(
    (nextRules: ReplaceRule[]) => {
      handleUpdateFilterRule("string_replace", { replace_rules: nextRules });
    },
    [handleUpdateFilterRule],
  );

  const handleInsertHookCode = useCallback(async () => {
    const code = hookCodeInput.trim();
    if (!code) return;
    try {
      const updated = await invoke<TextHookSnapshot>("texthook_insert_hook_code_cmd", {
        hookCode: code,
        remember: rememberCode,
      });
      commitSnap(updated);
      setHookCodeInput("");
      flash(tr("Hook code inserted"), 2.0);
    } catch (err) {
      flash(String(err), 3.5);
    }
  }, [hookCodeInput, rememberCode, flash, tr, commitSnap]);

  const handleRemoveHookCode = useCallback(
    async (code: string) => {
      try {
        const updated = await invoke<TextHookSnapshot>("texthook_remove_hook_code_cmd", {
          hookCode: code,
        });
        commitSnap(updated);
      } catch (err) {
        flash(String(err), 3.0);
      }
    },
    [flash, commitSnap],
  );

  const handleTogglePause = useCallback(async () => {
    try {
      const paused = await invoke<boolean>("texthook_toggle_pause_cmd");
      flash(paused ? tr("Auto-copy paused") : tr("Auto-copy resumed"), 1.8);
    } catch (err) {
      flash(String(err), 3.0);
    }
  }, [flash, tr]);

  const handleCopyLast = useCallback(
    async (count: number) => {
      try {
        const copied = await invoke<number>("texthook_copy_last_lines_cmd", {
          count,
          gameKey: effectiveGameKey || null,
        });
        flash(fmtTr(tr("Copied %d line(s) to clipboard"), copied), 2.0);
      } catch (err) {
        flash(String(err), 2.5);
      }
    },
    [effectiveGameKey, flash, tr],
  );

  const handleCopyText = useCallback(
    async (text: string) => {
      try {
        await invoke("texthook_copy_text_cmd", { text });
        flash(tr("Copied line to clipboard"), 1.5);
      } catch (err) {
        flash(String(err), 2.5);
      }
    },
    [flash, tr],
  );

  const handleClearHistory = useCallback(async () => {
    setConfirmClear(false);
    try {
      await invoke("texthook_clear_history_cmd", {
        gameKey: effectiveGameKey || null,
      });
      historyGenRef.current++;
      historyRead.current = null;
      stickToBottomRef.current = true;
      commitHistoryBuffer({ ...EMPTY_HISTORY_BUFFER, gameKey: effectiveGameKey });
      flash(tr("Dialogue history cleared"), 2.0);
    } catch (err) {
      flash(String(err), 2.5);
    }
  }, [effectiveGameKey, flash, tr, commitHistoryBuffer]);

  const handleExportHistory = useCallback(async () => {
    try {
      const savedPath = await invoke<string | null>("texthook_export_history_txt_cmd", {
        gameKey: effectiveGameKey || null,
        gameTitle: effectiveGameTitle || null,
      });
      if (savedPath) {
        flash(tr("Exported dialogue history (.txt)"), 2.5);
      }
    } catch (err) {
      flash(String(err), 3.0);
    }
  }, [effectiveGameKey, effectiveGameTitle, flash, tr]);

  const handleOpenHistoryFolder = useCallback(async () => {
    try {
      await invoke("texthook_open_history_folder_cmd");
    } catch (err) {
      flash(String(err), 2.5);
    }
  }, [flash]);

  const handleOpenHookFolder = useCallback(async () => {
    try {
      await invoke("texthook_open_hook_folder_cmd");
    } catch (err) {
      flash(String(err), 2.5);
    }
  }, [flash]);

  const handleUpdateProgress = useCallback(
    async (
      progressMode: ProgressMode | null,
      cnRatio?: number,
      customTargetChars?: number,
    ) => {
      if (!effectiveGameKey) {
        flash(tr("Start a tracked visual novel first"), 2.5);
        return;
      }
      try {
        const updated = await invoke<HookAnalyticsSnapshot>("texthook_update_progress_cmd", {
          gameKey: effectiveGameKey,
          codepageHint: activeCodepage,
          progressMode,
          cnRatio: cnRatio ?? null,
          customTargetChars: customTargetChars ?? null,
        });
        pendingAnalyticsRef.current = updated;
        setAnalyticsOverride(updated);
      } catch (err) {
        flash(tr(String(err)), 3.0);
      }
    },
    [effectiveGameKey, activeCodepage, flash, tr],
  );

  const handleFetchJiten = useCallback(
    async (forceRefresh = false) => {
      if (!effectiveGameKey) {
        flash(tr("Start a tracked visual novel first"), 2.5);
        return;
      }
      setJitenBusy(true);
      try {
        const vndbId = (snap?.target_vndb_id || activeGame?.vndb_id || "").trim() || null;
        const originalTitle = (activeGame?.original || snap?.target_game_title || "").trim() || null;
        const fallbackTitle = (activeGame?.title || effectiveGameTitle || "").trim() || null;
        const updated = await invoke<HookAnalyticsSnapshot>("texthook_fetch_jiten_cmd", {
          gameKey: effectiveGameKey,
          vndbId,
          originalTitle,
          fallbackTitle,
          codepageHint: activeCodepage,
          forceRefresh,
        });
        pendingAnalyticsRef.current = updated;
        setAnalyticsOverride(updated);
        flash(
          fmtTr(
            tr("Fetched Jiten count: %s chars"),
            updated.jiten_chars.toLocaleString(),
          ),
          2.8,
        );
      } catch (err) {
        flash(String(err), 3.5);
      } finally {
        setJitenBusy(false);
      }
    },
    [
      effectiveGameKey,
      snap?.target_vndb_id,
      snap?.target_game_title,
      activeGame?.vndb_id,
      activeGame?.original,
      activeGame?.title,
      effectiveGameTitle,
      activeCodepage,
      flash,
      tr,
    ],
  );

  const handleOpenJitenUrl = useCallback(
    async (url: string) => {
      if (!url) return;
      try {
        await invoke("open_url_cmd", { url });
      } catch (err) {
        flash(String(err), 2.5);
      }
    },
    [flash],
  );

  const handleCopyLog = useCallback(async () => {
    const currentLogs = logsBufferRef.current;
    if (currentLogs.length === 0) return;
    const formatted = currentLogs
      .map(
        (e) =>
          `[${formatLineTime(e.ts)}] [${e.level.toUpperCase()}] [${e.source}] ${e.message}`,
      )
      .join("\n");
    try {
      await invoke("texthook_copy_text_cmd", { text: formatted });
      flash(tr("Copied hook log to clipboard"), 2.0);
    } catch (err) {
      flash(String(err), 2.5);
    }
  }, [flash, tr]);

  const handleClearLog = useCallback(async () => {
    try {
      await invoke("texthook_clear_logs_cmd");
      logsBufferRef.current = [];
      logsDirtyRef.current = false;
      setLogs([]);
      setLogCount(0);
      flash(tr("Hook log cleared"), 1.8);
    } catch (err) {
      flash(String(err), 2.5);
    }
  }, [flash, tr]);

  const handleResetAnalytics = useCallback(async () => {
    setConfirmResetStats(false);
    if (!effectiveGameKey) return;
    try {
      const reset = await invoke<HookAnalyticsSnapshot>("texthook_reset_analytics_cmd", {
        gameKey: effectiveGameKey,
        codepageHint: activeCodepage,
      });
      pendingAnalyticsRef.current = reset;
      setAnalyticsOverride(reset);
      flash(tr("Reading stats reset for this game"), 2.2);
    } catch (err) {
      flash(String(err), 3.0);
    }
  }, [effectiveGameKey, activeCodepage, flash, tr]);

  const statusBadge = useMemo(() => {
    if (isInstalling) return { kind: "warn", label: tr("Downloading…") };
    if (!isInstalled) {
      return isCorrupted
        ? { kind: "err", label: tr("Blocked / Incomplete") }
        : { kind: "muted", label: tr("Not Installed") };
    }
    if (isAttached) return { kind: "ok", label: tr("Attached") };
    if (isAttaching) return { kind: "warn", label: tr("Attaching…") };
    if (snap?.state === "error") return { kind: "err", label: tr("Error") };
    return { kind: "idle", label: settings.enabled ? tr("Ready / Idle") : tr("Disabled") };
  }, [isInstalling, isInstalled, isCorrupted, isAttached, isAttaching, snap?.state, settings.enabled, tr]);

  const historyCountLabel = useMemo(() => {
    if (history.length === 0 && historyTotalLines === 0) return "0";
    const total = Math.max(history.length, historyTotalLines);
    const prefix = historyTotalExact ? "" : "~";
    const sizePart = historyFileBytes > 0 ? ` · ${formatBytes(historyFileBytes)}` : "";
    return `${prefix}${total.toLocaleString()}${sizePart}`;
  }, [history.length, historyTotalLines, historyTotalExact, historyFileBytes]);

  return (
    <div
      className="texthook-page"
      style={{ "--dialogue-font": autoFont ? dialogueFonts[activeCodepage] : undefined } as React.CSSProperties}
    >
      {/* Top Status & Primary Controls Card */}
      <div className="card texthook-header-card">
        <div className="texthook-header-row">
          <div className="texthook-title-group">
            <h2 className="texthook-title">{tr("Text Hook")}</h2>
            <span className={`th-badge th-badge-${statusBadge.kind}`}>{statusBadge.label}</span>
            {isAttached && snap?.target_arch_label && (
              <span className="th-badge th-badge-arch">{snap.target_arch_label}</span>
            )}
            {isAttached && snap?.attached_pid && (
              <span className="th-meta-chip">PID {snap.attached_pid}</span>
            )}
            {isInstalled && installStatus.status === "installed" && (
              <button type="button" className="th-badge hook-version" onClick={openUpdates}
                title={tr("Open update settings")}>
                {tr("LunaHook")} {pending.includes("lunahook") ? <ToolBadge tool="lunahook" /> : installStatus.version}
              </button>
            )}
          </div>

          <div className="texthook-header-actions">
            {!isInstalled ? (
              <button
                type="button"
                className="btn btn-primary"
                disabled={busy || isInstalling}
                onClick={() => void handleInstallRuntime(true)}
              >
                {isCorrupted ? tr("Re-download / Repair") : tr("Download / Enable Text Hook")}
              </button>
            ) : (
              <>
                <label className="th-inline-toggle">
                  <input
                    type="checkbox"
                    checked={settings.enabled}
                    onChange={(e) => void saveSettings({ enabled: e.target.checked })}
                  />
                  <span>{tr("Enable Text Hook")}</span>
                </label>

                {isAttached || isAttaching ? (
                  <button type="button" className="btn btn-danger" onClick={() => void handleDetach()}>
                    {tr("Detach")}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={busy || !activeGame}
                    title={
                      activeGame
                        ? fmtTr(tr("Attach to %s"), activeGameTitle)
                        : tr("Start a tracked visual novel first")
                    }
                    onClick={() => void handleAttachActive()}
                  >
                    {tr("Attach to Active Game")}
                  </button>
                )}

                <button
                  type="button"
                  className={`btn ${settings.copy_paused ? "btn-warn" : ""}`}
                  onClick={() => void handleTogglePause()}
                  title={
                    settings.pause_hotkey
                      ? fmtTr(tr("Global hotkey: %s"), settings.pause_hotkey)
                      : undefined
                  }
                >
                  {settings.copy_paused ? tr("Resume Clipboard") : tr("Pause Clipboard")}
                </button>
              </>
            )}
          </div>
        </div>

        {/* Active target / thread summary bar */}
        {isInstalled && (
          <div className="texthook-subbar">
            {isAttached ? (
              <>
                <span className="th-subbar-item">
                  <strong>{tr("Game")}:</strong> {snap?.target_game_title || activeGameTitle || "—"}
                </span>
                <span className="th-subbar-sep">•</span>
                <span className="th-subbar-item">
                  <strong>{tr("Active thread")}:</strong>{" "}
                  {selectedThreads.length > 1
                    ? fmtTr(tr("%d threads selected"), selectedThreads.length)
                    : activeThread
                      ? `${activeThread.hook_name} (${activeThread.hook_code})`
                      : tr("Select a dialogue thread below")}
                </span>
                <span className="th-subbar-sep">•</span>
                <span className="th-subbar-item">
                  <strong>{tr("Clipboard")}:</strong>{" "}
                  {!settings.auto_copy
                    ? tr("Manual")
                    : settings.copy_paused
                      ? tr("Paused")
                      : fmtTr(tr("Auto-copying (%d)"), settings.auto_copy_lines || 1)}
                </span>
              </>
            ) : (
              <span className="th-subbar-muted">
                {activeGame
                  ? fmtTr(tr("Tracked game running: %s — click Attach or enable Auto-attach."), activeGameTitle)
                  : tr("No tracked visual novel running. Text Hook uses zero background resources while idle.")}
              </span>
            )}
          </div>
        )}

        {/* Download / extraction progress bar */}
        {(isInstalling || progress) && (
          <div className="th-progress-wrap">
            <div className="th-progress-bar">
              <div
                className="th-progress-fill"
                style={{ width: `${Math.max(4, Math.min(100, progress?.percent ?? 10))}%` }}
              />
            </div>
            <div className="th-progress-label">
              {tr("Installing LunaHook runtime…")} {progress && progress.percent + "%"}
            </div>
          </div>
        )}

        {/* Not-installed onboarding note */}
        {!isInstalled && !isCorrupted && !isInstalling && (
          <div className="th-onboard-note">
            <p>
              {tr(
                "To keep HyggerPresence.exe clean and minimize antivirus false positives, LunaHook binaries are not bundled. Clicking Download / Enable Text Hook fetches the official signed LunaHook runtime (32-bit & 64-bit) into your AppData hook folder.",
              )}
            </p>
          </div>
        )}

        {/* Error / Antivirus warning banner */}
        {(showAvWarning || snap?.last_error) && (
          <div className="th-alert-box">
            <div className="th-alert-body">
              <div className="th-alert-title">
                {showAvWarning
                  ? tr("Antivirus or permission block detected")
                  : tr("Text Hook error")}
              </div>
              {snap?.last_error && <div className="th-alert-msg">{snap.error_code === "install_failed" ? tr("Could not install the update.") : tr(snap.last_error)}</div>}
              {showAvWarning && (
                <div className="th-alert-help">
                  {tr(
                    "Windows Defender or antivirus software may quarantine LunaHook DLLs because text hooking injects into game processes. Add the hook folder to your antivirus exclusions, then click Re-download / Repair. If the game runs as Administrator, run Hygger Presence as Administrator as well.",
                  )}
                </div>
              )}
            </div>
            <div className="th-alert-actions">
              <button type="button" className="btn" onClick={() => void handleOpenHookFolder()}>
                {tr("Open hook folder")}
              </button>
              {!isInstalled && <button
                type="button"
                className="btn btn-primary"
                disabled={busy || isInstalling}
                onClick={() => void handleInstallRuntime(settings.enabled)}
              >
                {tr("Re-download / Repair")}
              </button>}
            </div>
          </div>
        )}
      </div>

      {/* Compact Reading Analytics & Progress Card when installed */}
      {isInstalled && (
        <div className="card texthook-analytics-card">
          <div className="th-analytics-top">
            <div className="th-metrics-row">
              <div
                className="th-metric-box"
                title={tr("Characters read during the current hooked session (excludes Ctrl-Skip)")}
              >
                <span className="th-metric-label">{tr("Session Chars")}</span>
                <span className="th-metric-value">
                  {(analytics?.session_total_chars ?? 0).toLocaleString()}
                </span>
              </div>

              <div
                className="th-metric-box"
                title={tr(
                  "Isolated hooked reading speed (requires >= 30s active reading and >= 50 chars)",
                )}
              >
                <span className="th-metric-label">{tr("Session (chars/hr)")}</span>
                <ReadingRates
                  inCard
                  plain={analytics?.session_speed_cph}
                  full={analytics?.session_speed_with_punct_cph}
                />
              </div>

              <div className="th-metric-box">
                <span className="th-metric-label">{tr("Average (chars/hr)")}</span>
                <ReadingRates
                  inCard
                  plain={analytics?.overall_speed_cph}
                  full={analytics?.overall_speed_with_punct_cph}
                />
              </div>

              <div
                className="th-metric-box"
                title={tr(
                  "Deduplicated unique characters for this game (lines > 6 chars are hashed per game)",
                )}
              >
                <span className="th-metric-label">{tr("Unique Chars")}</span>
                <span className="th-metric-value">
                  {(analytics?.unique_chars_read ?? 0).toLocaleString()}
                </span>
              </div>

              <div className="th-metric-box">
                <span className="th-metric-label">{tr("Skip Filtered")}</span>
                <span className="th-metric-value">
                  <span
                    className="th-skip-badge"
                    data-active={analytics?.skip_active ? "true" : "false"}
                  >
                    {analytics?.skip_active
                      ? tr("Skipping…")
                      : fmtTr(
                          tr("%d lines"),
                          analytics?.skipped_lines ?? 0,
                        )}
                  </span>
                </span>
              </div>
            </div>

            <div className="th-analytics-controls">
              <select
                className="input th-mode-select"
                value={analytics?.progress_mode_explicit ? analytics.progress_mode : ""}
                disabled={!enabled || !effectiveGameKey || !analytics}
                title={tr("Language / Progress Mode")}
                onChange={(e) =>
                  void handleUpdateProgress((e.target.value || null) as ProgressMode | null)
                }
              >
                <option value="">
                  {tr("Auto")}{analytics && " · " + tr(PROGRESS_MODES.find(m => m.value === analytics.progress_mode)?.key ?? "Unknown")}
                </option>
                {PROGRESS_MODES.map((m) => (
                  <option key={m.value} value={m.value}>
                    {tr(m.key)}
                  </option>
                ))}
              </select>

              {(analytics?.progress_mode === "japanese_jiten" ||
                analytics?.progress_mode === "chinese_estimated" ||
                !analytics) && (
                <>
                  {analytics?.jiten_chars && analytics.jiten_chars > 0 ? (
                    <>
                      <button
                        type="button"
                        className="btn th-jiten-link-btn"
                        title={analytics.jiten_url}
                        onClick={() => void handleOpenJitenUrl(analytics.jiten_url)}
                      >
                        Jiten: {analytics.jiten_chars.toLocaleString()} ↗
                      </button>
                      <button
                        type="button"
                        className="btn"
                        disabled={jitenBusy || !effectiveGameKey}
                        title={tr("Refresh Jiten character count")}
                        onClick={() => void handleFetchJiten(true)}
                      >
                        {jitenBusy ? tr("Fetching…") : tr("Refresh")}
                      </button>
                    </>
                  ) : (
                    <button
                      type="button"
                      className="btn"
                      disabled={jitenBusy || !effectiveGameKey}
                      onClick={() => void handleFetchJiten(false)}
                    >
                      {jitenBusy ? tr("Fetching…") : tr("Fetch from Jiten")}
                    </button>
                  )}
                </>
              )}

              {(analytics?.progress_mode === "chinese_estimated" ||
                (analytics?.progress_mode === "local_scan" && analytics.is_estimated)) && (
                <label className="th-ratio-wrap" title={tr("Estimated Chinese-to-Japanese character ratio (0.35–0.75)")}>
                  <span>{tr("CN Ratio")}</span>
                  <input
                    type="number"
                    className="input th-ratio-input"
                    min={0.35}
                    max={0.75}
                    step={0.05}
                    value={cnRatioDraft}
                    onChange={(e) => setCnRatioDraft(e.target.value)}
                    onBlur={() => {
                      const v = Math.max(0.35, Math.min(0.75, Number(cnRatioDraft) || 0.5));
                      setCnRatioDraft(v.toFixed(2));
                      void handleUpdateProgress(null, v);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        const v = Math.max(0.35, Math.min(0.75, Number(cnRatioDraft) || 0.5));
                        setCnRatioDraft(v.toFixed(2));
                        void handleUpdateProgress(null, v);
                      }
                    }}
                  />
                </label>
              )}

              {analytics?.progress_mode === "custom_target" && (
                <label className="th-target-wrap">
                  <span>{tr("Target chars")}</span>
                  <input
                    type="number"
                    className="input th-target-input"
                    min={0}
                    step={10000}
                    placeholder="500000"
                    value={customTargetDraft}
                    onChange={(e) => setCustomTargetDraft(e.target.value)}
                    onBlur={() => {
                      const t = Math.max(0, Math.round(Number(customTargetDraft) || 0));
                      void handleUpdateProgress("custom_target", undefined, t);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        const t = Math.max(0, Math.round(Number(customTargetDraft) || 0));
                        void handleUpdateProgress("custom_target", undefined, t);
                      }
                    }}
                  />
                </label>
              )}

              <button
                type="button"
                className="btn btn-danger"
                disabled={
                  !effectiveGameKey ||
                  ((analytics?.total_chars_read ?? 0) === 0 &&
                    (analytics?.unique_chars_read ?? 0) === 0 &&
                    (analytics?.skipped_lines ?? 0) === 0 &&
                    (analytics?.hook_reading_seconds ?? 0) === 0)
                }
                title={tr(
                  "Reset character counts, reading speed, and seen-line hashes for this game (keeps Jiten link & playtime)",
                )}
                onClick={() => setConfirmResetStats(true)}
              >
                {tr("Reset stats")}
              </button>
            </div>
          </div>

          {analytics?.target_chars != null && analytics.progress_percent != null ? (
            <div className="th-analytics-progress-block">
              <div className="th-analytics-progress-meta">
                <div className="th-analytics-progress-left">
                  <span>
                    {analytics.unique_chars_read.toLocaleString()} /{" "}
                    {analytics.target_chars.toLocaleString()} {tr("chars")}
                  </span>
                  <span className="reading-language">{tr(languageLabel(analytics.progress_language))}</span>
                  {analytics.is_estimated && (
                    <span className="th-est-badge">{tr("~Est.")}</span>
                  )}
                  {analytics.jiten_title &&
                    (analytics.progress_mode === "japanese_jiten" ||
                      analytics.progress_mode === "chinese_estimated") && (
                      <span>· {analytics.jiten_title}</span>
                    )}
                </div>
                <div className="th-analytics-progress-right">
                  <span className="th-analytics-pct">
                    {analytics.progress_percent.toFixed(1)}%
                  </span>
                  {analytics.estimated_remaining_seconds != null && (
                    <span>
                      ·{" "}
                      {fmtTr(
                        tr("Est. remaining: %s"),
                        formatRemainingDuration(analytics.estimated_remaining_seconds),
                      )}
                    </span>
                  )}
                </div>
              </div>
              <div className="th-analytics-bar">
                <div
                  className="th-analytics-fill"
                  style={{ width: `${Math.max(0, Math.min(100, analytics.progress_percent))}%` }}
                />
              </div>
            </div>
          ) : (
            analytics?.progress_mode === "local_scan" ? (
              <div className="th-analytics-progress-meta">{tr("No local count available. Scan in Game Details.")}</div>
            ) : analytics?.progress_mode === "chinese_chars_only" && (
              <div className="th-analytics-progress-meta">
                <span>
                  {tr(
                    "Chinese Chars-Only mode tracks characters read & reading speed cleanly without a Japanese denominator.",
                  )}
                </span>
              </div>
            )
          )}
        </div>
      )}

      {/* Main Two-Column Workspace when installed */}
      {isInstalled && (
        <div className="texthook-grid">
          {/* Left Column: Detected Threads + Custom H-code + Pipeline Settings */}
          <div className="texthook-col-left">
            <div className="card texthook-threads-card">
              <div className="th-section-head">
                <h3>{tr("Detected Text Threads")}</h3>
                <div className="th-thread-head-pills">
                  {selectedThreadIds.length > 0 && (
                    <span className="th-count-pill th-count-pill-accent">
                      {fmtTr(tr("%d selected"), selectedThreadIds.length)}
                    </span>
                  )}
                  <span className="th-count-pill">{snap?.threads.length ?? 0}</span>
                </div>
              </div>

              {!snap?.threads.length ? (
                <div className="th-empty-hint">
                  {isAttached
                    ? tr("Advance dialogue in the game to detect text threads.")
                    : tr("Attach to a running visual novel to view live text threads.")}
                </div>
              ) : (
                <div className="th-thread-list" role="list">
                  {snap.threads.map((t) => (
                    <ThreadRow
                      key={t.id}
                      thread={t}
                      selected={selectedThreadIdSet.has(t.id)}
                      sharedCodeCount={hookCodeCounts.get(t.hook_code) ?? 0}
                      embedLabel={tr("Embed")}
                      selectSameLabel={tr("Select all with same hookcode")}
                      waitingLabel={tr("(waiting for text…)")}
                      onToggle={handleToggleThread}
                      onSelectSame={handleSelectAllHookCode}
                    />
                  ))}
                </div>
              )}

              {/* Custom H-code insertion */}
              <div className="th-hcode-bar">
                <input
                  type="text"
                  className="input th-hcode-input"
                  placeholder={tr("Custom hook code (H/B, E, R, or :JIT:, e.g. HSN-4@123456:game.exe)")}
                  value={hookCodeInput}
                  onChange={(e) => setHookCodeInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void handleInsertHookCode();
                  }}
                  disabled={!isAttached}
                />
                <button
                  type="button"
                  className="btn"
                  disabled={!isAttached || !hookCodeInput.trim()}
                  onClick={() => void handleInsertHookCode()}
                >
                  {tr("Insert H-code")}
                </button>
              </div>
              <label className="th-remember-row">
                <input
                  type="checkbox"
                  checked={rememberCode}
                  onChange={(e) => setRememberCode(e.target.checked)}
                />
                <span>{tr("Remember hook code & selected threads for this game")}</span>
              </label>

              <label className="th-remember-row">
                <input
                  type="checkbox"
                  checked={settings.auto_select_matching_contexts}
                  onChange={(e) =>
                    void saveSettings({ auto_select_matching_contexts: e.target.checked })
                  }
                />
                <span>{tr("Auto-select new contexts matching saved hookcodes")}</span>
              </label>

              {snap && snap.saved_hook_codes.length > 0 && (
                <div className="th-saved-codes">
                  {snap.saved_hook_codes.map((code) => (
                    <span key={code} className="th-code-chip">
                      <span>{code}</span>
                      <button
                        type="button"
                        className="th-code-chip-x"
                        title={tr("Remove saved hook code")}
                        onClick={() => void handleRemoveHookCode(code)}
                      >
                        ×
                      </button>
                    </span>
                  ))}
                </div>
              )}

              <div className="th-subtle-hint">
                {tr(
                  "Tip: Avoid injecting LunaTranslator and Hygger Presence into the same game process simultaneously to prevent hook conflicts.",
                )}
              </div>
            </div>

            {/* Pipeline & Clipboard Settings */}
            <div className="card texthook-settings-card">
              <div className="th-section-head">
                <h3>{tr("Text Cleaning & Clipboard")}</h3>
              </div>

              <div className="th-settings-grid">
                {(["merge_line_breaks", "remove_spaces"] as const).map((field) => (
                  <label key={field} className="th-check-row">
                    <input
                      type="checkbox"
                      checked={field === "merge_line_breaks" ? quickMergeLineBreaks : quickRemoveSpaces}
                      onChange={(e) => void handleToggleQuickFilter(field, e.target.checked)}
                    />
                    <span>{tr(field === "merge_line_breaks" ? "Merge Line Breaks" : "Remove Spaces")}</span>
                  </label>
                ))}
                <label className="th-check-row">
                  <input
                    type="checkbox"
                    checked={settings.auto_attach}
                    onChange={(e) => void saveSettings({ auto_attach: e.target.checked })}
                  />
                  <span>{tr("Auto-attach to tracked visual novel")}</span>
                </label>

                <label className="th-check-row">
                  <input
                    type="checkbox"
                    checked={settings.auto_copy}
                    onChange={(e) => void saveSettings({ auto_copy: e.target.checked })}
                  />
                  <span>{tr("Auto-copy cleaned lines to clipboard")}</span>
                </label>

                <div className="th-field-row">
                  <label className="th-field-label">{tr("Auto-copy line count")}</label>
                  <select
                    className="input th-select-input"
                    value={settings.auto_copy_lines || 1}
                    onChange={(e) =>
                      void saveSettings({ auto_copy_lines: Number(e.target.value) })
                    }
                  >
                    {AUTO_COPY_LINE_CHOICES.map((n) => (
                      <option key={n} value={n}>
                        {fmtTr(tr("Last %d line(s)"), n)}
                      </option>
                    ))}
                  </select>
                </div>

                <label className="th-check-row">
                  <input
                    type="checkbox"
                    checked={quickDedupChars}
                    onChange={(e) =>
                      void handleToggleQuickFilter("dedup_repeated_chars", e.target.checked)
                    }
                  />
                  <span>{tr("Collapse repeated-character artifacts")}</span>
                </label>

                <label className="th-check-row">
                  <input
                    type="checkbox"
                    checked={settings.drop_consecutive_duplicates}
                    onChange={(e) =>
                      void saveSettings({ drop_consecutive_duplicates: e.target.checked })
                    }
                  />
                  <span>{tr("Drop consecutive duplicate lines")}</span>
                </label>

                <label className="th-check-row">
                  <input
                    type="checkbox"
                    checked={settings.count_skipped_in_progress}
                    onChange={(e) =>
                      void saveSettings({ count_skipped_in_progress: e.target.checked })
                    }
                  />
                  <span>{tr("Count skipped lines toward unique progress")}</span>
                </label>

                <div className="th-field-row">
                  <label className="th-field-label">{tr("Pause/Resume hotkey")}</label>
                  <input
                    type="text"
                    className="input th-hotkey-input"
                    placeholder="Ctrl+Shift+P"
                    value={hotkeyDraft}
                    onChange={(e) => setHotkeyDraft(e.target.value)}
                    onBlur={() => void saveSettings({ pause_hotkey: hotkeyDraft.trim() })}
                  />
                </div>
              </div>

              {/* Collapsible Advanced HOOK Settings (collapsed by default) */}
              <div className="th-advanced-box">
                <button
                  type="button"
                  className="th-advanced-toggle"
                  aria-expanded={advancedOpen}
                  onClick={() => setAdvancedOpen((v) => !v)}
                >
                  <span className="th-advanced-chevron" data-open={advancedOpen ? "true" : "false"}>
                    ▸
                  </span>
                  <span className="th-advanced-title">{tr("Advanced HOOK Settings")}</span>
                  <span className="th-count-pill">CP {effectiveHost.codepage}</span>
                  {useCustomGameSettings && (
                    <span className="th-count-pill th-count-pill-accent">{tr("Per-game")}</span>
                  )}
                </button>

                {advancedOpen && (
                  <div className="th-advanced-body">
                    <div className="th-advanced-scope-row">
                      <label className="th-check-row">
                        <input
                          type="checkbox"
                          checked={useCustomGameSettings}
                          disabled={!targetMatchesGame}
                          onChange={(e) => void handleToggleCustomGameSettings(e.target.checked)}
                        />
                        <span>{tr("Use custom HOOK settings for this game")}</span>
                      </label>
                      <button
                        type="button"
                        className="btn th-reset-host-btn"
                        disabled={!hasPerGameHostOverride}
                        onClick={() => void handleResetGameHookSettings()}
                      >
                        {tr("Reset to Global Defaults")}
                      </button>
                    </div>

                    <div className="th-field-row">
                      <label className="th-field-label">{tr("Codepage")}</label>
                      <div className="th-codepage-controls">
                        <select
                          className="input th-select-input th-codepage-select"
                          value={
                            CODEPAGE_PRESETS.some((p) => p.value === effectiveHost.codepage)
                              ? String(effectiveHost.codepage)
                              : "custom"
                          }
                          onChange={(e) => {
                            const val = e.target.value;
                            if (val === "custom") return;
                            const cp = Number(val);
                            setCodepageDraft(String(cp));
                            if (!useCustomGameSettings && hasPerGameHostOverride) {
                              void handleChangeCodepage(cp);
                            } else {
                              void applyHostSettingPatch({ codepage: cp });
                            }
                          }}
                        >
                          {CODEPAGE_PRESETS.map((opt) => (
                            <option key={opt.value} value={String(opt.value)}>
                              {tr(opt.key)}
                            </option>
                          ))}
                          <option value="custom">{tr("Custom…")}</option>
                        </select>
                        <input
                          type="number"
                          className="input th-num-input th-cp-num-input"
                          aria-label={tr("Custom codepage")}
                          min={1}
                          max={65535}
                          value={codepageDraft}
                          onChange={(e) => setCodepageDraft(e.target.value)}
                          onBlur={() => {
                            const parsed = Math.max(
                              1,
                              Math.min(65535, Math.round(Number(codepageDraft) || 932)),
                            );
                            setCodepageDraft(String(parsed));
                            if (parsed !== effectiveHost.codepage) {
                              if (!useCustomGameSettings && hasPerGameHostOverride) {
                                void handleChangeCodepage(parsed);
                              } else {
                                void applyHostSettingPatch({ codepage: parsed });
                              }
                            }
                          }}
                        />
                      </div>
                    </div>

                    <div className="th-field-row">
                      <label className="th-field-label">{tr("Flush delay (ms)")}</label>
                      <input
                        type="number"
                        className="input th-num-input"
                        min={0}
                        max={10000}
                        step={20}
                        value={delayDraft}
                        onChange={(e) => setDelayDraft(e.target.value)}
                        onBlur={() => {
                          const v = Math.max(0, Math.min(10000, Math.round(Number(delayDraft) || 0)));
                          setDelayDraft(String(v));
                          void applyHostSettingPatch({ flush_delay_ms: v });
                        }}
                      />
                    </div>

                    <div className="th-field-row">
                      <label className="th-field-label">{tr("Max buffer size (chars)")}</label>
                      <input
                        type="number"
                        className="input th-num-input"
                        min={64}
                        max={100000}
                        step={100}
                        value={maxBufDraft}
                        onChange={(e) => setMaxBufDraft(e.target.value)}
                        onBlur={() => {
                          const v = Math.max(64, Math.min(100000, Math.round(Number(maxBufDraft) || 3000)));
                          setMaxBufDraft(String(v));
                          void applyHostSettingPatch({ max_buffer_size: v });
                        }}
                      />
                    </div>

                    <div className="th-field-row">
                      <label className="th-field-label">{tr("Max cache length (chars)")}</label>
                      <input
                        type="number"
                        className="input th-num-input"
                        min={100}
                        max={1000000}
                        step={100}
                        value={maxCacheDraft}
                        onChange={(e) => setMaxCacheDraft(e.target.value)}
                        onBlur={() => {
                          const v = Math.max(100, Math.min(1000000, Math.round(Number(maxCacheDraft) || 1000)));
                          setMaxCacheDraft(String(v));
                          void applyHostSettingPatch({ max_cache_len: v });
                        }}
                      />
                    </div>

                    <div className="th-field-row">
                      <label className="th-field-label">{tr("Max output length (chars, 0 = unlimited)")}</label>
                      <input
                        type="number"
                        className="input th-num-input"
                        min={0}
                        max={100000}
                        step={100}
                        value={maxOutputDraft}
                        onChange={(e) => setMaxOutputDraft(e.target.value)}
                        onBlur={() => {
                          const v = Math.max(0, Math.min(100000, Math.round(Number(maxOutputDraft) || 0)));
                          setMaxOutputDraft(String(v));
                          void applyHostSettingPatch({ max_output_len: v });
                        }}
                      />
                    </div>

                    <div className="th-field-row">
                      <label className="th-field-label">{tr("Inject delay (ms)")}</label>
                      <input
                        type="number"
                        className="input th-num-input"
                        min={0}
                        max={30000}
                        step={100}
                        value={injectDelayDraft}
                        onChange={(e) => setInjectDelayDraft(e.target.value)}
                        onBlur={() => {
                          const v = Math.max(0, Math.min(30000, Math.round(Number(injectDelayDraft) || 0)));
                          setInjectDelayDraft(String(v));
                          void applyHostSettingPatch({ inject_delay_ms: v });
                        }}
                      />
                    </div>

                    <label className="th-check-row">
                      <input
                        type="checkbox"
                        checked={effectiveHost.win32_generic_hooks}
                        onChange={(e) =>
                          void applyHostSettingPatch({ win32_generic_hooks: e.target.checked })
                        }
                      />
                      <span>{tr("Win32 generic hooks (GDI / D3DX / String)")}</span>
                    </label>
                  </div>
                )}
              </div>

              {/* Collapsible Ordered Text Processing Filter Chain (collapsed by default) */}
              <div className="th-advanced-box th-filters-box">
                <button
                  type="button"
                  className="th-advanced-toggle th-filters-toggle"
                  aria-expanded={filtersOpen}
                  onClick={() => setFiltersOpen((v) => !v)}
                >
                  <span className="th-advanced-chevron" data-open={filtersOpen ? "true" : "false"}>
                    ▸
                  </span>
                  <span className="th-advanced-title">{tr("Text Processing Filter Chain")}</span>
                  <span className="th-count-pill">
                    {enabledFilterCount}/{effectiveFilters.length}
                  </span>
                  {useCustomGameSettings && (
                    <span className="th-count-pill th-count-pill-accent">{tr("Per-game")}</span>
                  )}
                </button>

                {filtersOpen && (
                  <div className="th-advanced-body th-filters-body">
                    <div className="th-advanced-scope-row">
                      <span className="th-filter-scope-pill">
                        {useCustomGameSettings ? tr("Per-game") : tr("Global Defaults")}
                      </span>
                      <button
                        type="button"
                        className="btn th-reset-host-btn th-reset-filters-btn"
                        onClick={handleResetFilterOrder}
                      >
                        {tr("Reset Default Order")}
                      </button>
                    </div>

                    <div className="th-filter-list" role="list">
                      {effectiveFilters.map((rule, idx) => {
                        const isRepeatFilter =
                          rule.kind === "dedup_char_repeat" || rule.kind === "dedup_line_repeat";
                        const replaceRules = rule.replace_rules ?? [];
                        return (
                          <div
                            key={rule.kind}
                            role="listitem"
                            className="th-filter-row"
                            data-kind={rule.kind}
                            data-enabled={rule.enabled ? "true" : "false"}
                          >
                            <div className="th-filter-row-head">
                              <span className="th-filter-idx">{idx + 1}</span>
                              <label className="th-check-row th-filter-check">
                                <input
                                  type="checkbox"
                                  checked={rule.enabled}
                                  onChange={(e) =>
                                    handleUpdateFilterRule(rule.kind, { enabled: e.target.checked })
                                  }
                                />
                                <span>{tr(FILTER_LABELS[rule.kind])}</span>
                              </label>
                              <div className="th-filter-order-btns">
                                <button
                                  type="button"
                                  className="btn th-filter-move-btn"
                                  disabled={idx === 0}
                                  title={tr("Move filter up")}
                                  aria-label={tr("Move filter up")}
                                  onClick={() => handleMoveFilter(idx, -1)}
                                >
                                  ↑
                                </button>
                                <button
                                  type="button"
                                  className="btn th-filter-move-btn"
                                  disabled={idx === effectiveFilters.length - 1}
                                  title={tr("Move filter down")}
                                  aria-label={tr("Move filter down")}
                                  onClick={() => handleMoveFilter(idx, 1)}
                                >
                                  ↓
                                </button>
                              </div>
                            </div>

                            {isRepeatFilter && (
                              <div className="th-filter-params">
                                <label className="th-filter-param-label">
                                  <span>{tr("Repeat count (0 = Auto, 2–10)")}</span>
                                  <select
                                    className="input th-filter-mini-select"
                                    value={rule.repeat_count && rule.repeat_count >= 2 ? rule.repeat_count : 0}
                                    onChange={(e) =>
                                      handleUpdateFilterRule(rule.kind, {
                                        repeat_count: Number(e.target.value),
                                      })
                                    }
                                  >
                                    {REPEAT_COUNT_CHOICES.map((n) => (
                                      <option key={n} value={n}>
                                        {n === 0 ? tr("Auto") : `${n}×`}
                                      </option>
                                    ))}
                                  </select>
                                </label>
                              </div>
                            )}

                            {rule.kind === "filter_line_breaks" && (
                              <div className="th-filter-params">
                                <label className="th-check-row">
                                  <input
                                    type="checkbox"
                                    checked={Boolean(rule.replace_with_space_for_non_cjk)}
                                    onChange={(e) =>
                                      handleUpdateFilterRule("filter_line_breaks", {
                                        replace_with_space_for_non_cjk: e.target.checked,
                                      })
                                    }
                                  />
                                  <span>{tr("Replace with space for non-CJK text")}</span>
                                </label>
                              </div>
                            )}

                            {rule.kind === "truncate_lines" && (
                              <div className="th-filter-params">
                                <label className="th-filter-param-label">
                                  <span>{tr("Keep lines")}</span>
                                  <input
                                    type="number"
                                    className="input th-filter-mini-num"
                                    min={1}
                                    max={100}
                                    value={rule.line_count ?? 1}
                                    onChange={(e) => {
                                      const v = Math.max(
                                        1,
                                        Math.min(100, Math.round(Number(e.target.value) || 1)),
                                      );
                                      handleUpdateFilterRule("truncate_lines", { line_count: v });
                                    }}
                                  />
                                </label>
                                <label className="th-check-row">
                                  <input
                                    type="checkbox"
                                    checked={Boolean(rule.from_end)}
                                    onChange={(e) =>
                                      handleUpdateFilterRule("truncate_lines", {
                                        from_end: e.target.checked,
                                      })
                                    }
                                  />
                                  <span>{tr("From end")}</span>
                                </label>
                              </div>
                            )}

                            {rule.kind === "string_replace" && (
                              <div className="th-replace-rules">
                                {replaceRules.length === 0 ? (
                                  <div className="th-replace-empty">
                                    {tr("No replacement rules yet. Click Add rule to create one.")}
                                  </div>
                                ) : (
                                  replaceRules.map((rr, rIdx) => (
                                    <div key={rIdx} className="th-replace-rule-item">
                                      <div className="th-replace-rule-row">
                                        <input
                                          type="checkbox"
                                          checked={rr.enabled}
                                          onChange={(e) => {
                                            const next = replaceRules.map((item, i) =>
                                              i === rIdx
                                                ? { ...item, enabled: e.target.checked }
                                                : item,
                                            );
                                            handleUpdateReplaceRules(next);
                                          }}
                                        />
                                        <input
                                          type="text"
                                          className="input th-replace-input"
                                          placeholder={tr("Pattern")}
                                          value={rr.pattern}
                                          onChange={(e) => {
                                            const updatedRule = { ...rr, pattern: e.target.value };
                                            const next = replaceRules.map((item, i) =>
                                              i === rIdx ? updatedRule : item,
                                            );
                                            handleUpdateReplaceRules(next);
                                          }}
                                        />
                                        <input
                                          type="text"
                                          className="input th-replace-input"
                                          placeholder={tr("Replacement")}
                                          value={rr.replacement}
                                          onChange={(e) => {
                                            const next = replaceRules.map((item, i) =>
                                              i === rIdx
                                                ? { ...item, replacement: e.target.value }
                                                : item,
                                            );
                                            handleUpdateReplaceRules(next);
                                          }}
                                        />
                                        <button
                                          type="button"
                                          className="btn th-replace-remove-btn"
                                          title={tr("Remove rule")}
                                          aria-label={tr("Remove rule")}
                                          onClick={() => {
                                            const next = replaceRules.filter((_, i) => i !== rIdx);
                                            setRegexErrors({});
                                            handleUpdateReplaceRules(next);
                                          }}
                                        >
                                          ×
                                        </button>
                                      </div>
                                      <div className="th-replace-rule-flags">
                                        <label className="th-check-row">
                                          <input
                                            type="checkbox"
                                            checked={rr.is_regex}
                                            onChange={(e) => {
                                              const updatedRule = {
                                                ...rr,
                                                is_regex: e.target.checked,
                                              };
                                              const next = replaceRules.map((item, i) =>
                                                i === rIdx ? updatedRule : item,
                                              );
                                              handleUpdateReplaceRules(next);
                                            }}
                                          />
                                          <span>{tr("Regex")}</span>
                                        </label>
                                        <label className="th-check-row">
                                          <input
                                            type="checkbox"
                                            checked={rr.use_escape}
                                            onChange={(e) => {
                                              const next = replaceRules.map((item, i) =>
                                                i === rIdx
                                                  ? { ...item, use_escape: e.target.checked }
                                                  : item,
                                              );
                                              handleUpdateReplaceRules(next);
                                            }}
                                          />
                                          <span>{tr("Escape")}</span>
                                        </label>
                                      </div>
                                      {regexErrors[rIdx] && (
                                        <div className="th-regex-error">
                                          {fmtTr(tr("Invalid regex: %s"), regexErrors[rIdx])}
                                        </div>
                                      )}
                                    </div>
                                  ))
                                )}
                                <button
                                  type="button"
                                  className="btn th-add-replace-btn"
                                  onClick={() =>
                                    handleUpdateReplaceRules([
                                      ...replaceRules,
                                      {
                                        enabled: true,
                                        pattern: "",
                                        replacement: "",
                                        is_regex: false,
                                        use_escape: false,
                                      },
                                    ])
                                  }
                                >
                                  + {tr("Add rule")}
                                </button>
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>

              <div className="th-runtime-footer">
                <button type="button" className="btn" onClick={() => void handleOpenHookFolder()}>
                  {tr("Open hook folder")}
                </button>
                <button
                  type="button"
                  className="btn"
                  disabled={busy || isInstalling}
                  onClick={() => void handleInstallRuntime(settings.enabled)}
                >
                  {tr("Re-download")}
                </button>
                {confirmUninstall ? (
                  <button
                    type="button"
                    className="btn btn-danger"
                    disabled={busy}
                    onClick={() => void handleUninstallRuntime()}
                  >
                    {tr("Confirm Uninstall")}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() => setConfirmUninstall(true)}
                  >
                    {tr("Uninstall Runtime")}
                  </button>
                )}
              </div>
            </div>
          </div>

          {/* Right Column: Unlimited Persistent Per-Game Dialogue History + Hook Log */}
          <div className="texthook-col-right">
            <div className="card texthook-history-card">
              <div className="th-section-head">
                <div className="th-right-tabs" role="tablist">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={rightTab === "history"}
                    className="th-right-tab"
                    data-active={rightTab === "history" ? "true" : "false"}
                    onClick={() => setRightTab("history")}
                  >
                    <span>{tr("Dialogue History")}</span>
                    <span className="th-count-pill">{historyCountLabel}</span>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={rightTab === "log"}
                    className="th-right-tab"
                    data-active={rightTab === "log" ? "true" : "false"}
                    onClick={() => setRightTab("log")}
                  >
                    <span>{tr("Hook Log")}</span>
                    <span className="th-count-pill">{logCount}</span>
                  </button>
                </div>

                {rightTab === "history" && (
                  <div className="th-history-actions">
                    <button
                      type="button"
                      className="btn"
                      disabled={history.length === 0}
                      onClick={() => void handleCopyLast(1)}
                    >
                      {tr("Copy last 1")}
                    </button>
                    <button
                      type="button"
                      className="btn"
                      disabled={history.length === 0}
                      onClick={() => void handleCopyLast(5)}
                    >
                      {tr("Copy last 5 lines")}
                    </button>
                    <button
                      type="button"
                      className="btn"
                      disabled={history.length === 0}
                      onClick={() => void handleCopyLast(10)}
                    >
                      {tr("Copy last 10 lines")}
                    </button>
                  </div>
                )}
              </div>

              {rightTab === "history" ? (
                <>
                  {snap?.burst_throttled && (
                    <div className="th-burst-warning">
                      {tr(
                        "High-frequency output detected (>20 lines/sec). Disk writes are temporarily throttled — check that you selected a dialogue thread rather than a UI or timer thread.",
                      )}
                    </div>
                  )}

                  {history.length === 0 ? (
                    <div className="th-empty-hint th-history-empty">
                      {tr(
                        "Captured dialogue lines are saved per game across sessions. Use Copy last 1, 5, or 10 lines anytime to paste dialogue context into an AI.",
                      )}
                    </div>
                  ) : (
                    <div
                      ref={historyListRef}
                      className="th-history-list"
                      onScroll={handleHistoryScroll}
                    >
                      {historyHasMore && (
                        <div className="th-load-older-wrap">
                          <button
                            type="button"
                            className="btn th-load-older-btn"
                            disabled={loadingOlder}
                            onClick={() => void handleLoadOlder()}
                          >
                            {loadingOlder
                              ? tr("Loading older lines…")
                              : tr("Load older lines")}
                          </button>
                        </div>
                      )}

                      {history.map((entry, idx) => {
                        const prevSession = idx > 0 ? history[idx - 1].session : null;
                        const showDivider = idx === 0 || entry.session !== prevSession;
                        return (
                          <HistoryRow
                            key={entry.id}
                            entry={entry}
                            showDivider={showDivider}
                            isLatest={!detachedTail && idx === history.length - 1}
                            copyLabel={tr("Copy")}
                            onCopy={handleCopyText}
                          />
                        );
                      })}
                      {(detachedTail || unreadBelowCount > 0) && (
                        <div className="th-jump-latest-wrap">
                          <button
                            type="button"
                            className="btn th-jump-latest-btn"
                            onClick={handleJumpToLatest}
                          >
                            {unreadBelowCount > 0
                              ? fmtTr(tr("Jump to latest (%d new)"), unreadBelowCount)
                              : tr("Jump to latest")}
                          </button>
                        </div>
                      )}
                      <div ref={historyEndRef} />
                    </div>
                  )}

                  <div className="th-history-footer">
                    <button
                      type="button"
                      className="btn"
                      disabled={history.length === 0}
                      onClick={() => void handleExportHistory()}
                    >
                      {tr("Export .txt")}
                    </button>
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void handleOpenHistoryFolder()}
                    >
                      {tr("Open history folder")}
                    </button>
                    <div className="th-history-footer-spacer" />
                    {confirmClear ? (
                      <div className="th-confirm-inline">
                        <button
                          type="button"
                          className="btn btn-danger"
                          onClick={() => void handleClearHistory()}
                        >
                          {tr("Confirm Clear")}
                        </button>
                        <button
                          type="button"
                          className="btn"
                          onClick={() => setConfirmClear(false)}
                        >
                          {tr("Cancel")}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        className="btn"
                        disabled={history.length === 0}
                        onClick={() => setConfirmClear(true)}
                      >
                        {tr("Clear history")}
                      </button>
                    )}
                  </div>
                </>
              ) : (
                <>
                  {logs.length === 0 ? (
                    <div className="th-empty-hint th-history-empty">
                      {tr(
                        "LunaHook host messages and lifecycle events will appear here (kept in memory only, last 300 entries).",
                      )}
                    </div>
                  ) : (
                    <div
                      ref={logListRef}
                      className="th-log-list"
                      onScroll={handleLogScroll}
                    >
                      {logs.map((entry) => (
                        <LogRow key={entry.id} entry={entry} />
                      ))}
                      <div ref={logEndRef} />
                    </div>
                  )}

                  <div className="th-history-footer">
                    <button
                      type="button"
                      className="btn"
                      disabled={logs.length === 0}
                      onClick={() => void handleCopyLog()}
                    >
                      {tr("Copy Log")}
                    </button>
                    <div className="th-history-footer-spacer" />
                    <button
                      type="button"
                      className="btn"
                      disabled={logs.length === 0}
                      onClick={() => void handleClearLog()}
                    >
                      {tr("Clear Log")}
                    </button>
                  </div>
                </>
              )}
            </div>
          </div>
        </div>
      )}
      {confirmResetStats && (
        <MessageDialog
          dialog={{
            title: tr("Reset reading stats?"),
            message: fmtTr(
              tr("Reset Text Hook character counts, reading speed, and seen-line hashes for “%s”?"),
              effectiveGameTitle || effectiveGameKey,
            ),
            detail: tr(
              "Your playtime sessions, total playtime, dialogue history, and Jiten link will NOT be affected.",
            ),
            kind: "confirm",
            danger: true,
            confirmLabel: tr("Reset stats"),
            cancelLabel: tr("Cancel"),
            onConfirm: () => void handleResetAnalytics(),
          }}
          onClose={() => setConfirmResetStats(false)}
        />
      )}
    </div>
  );
}
