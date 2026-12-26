import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ContextMenu, type ContextMenuEntry } from "../components/ContextMenu";
import { NumberInput } from "../components/NumberInput";
import { UpdateCards, useToolUpdates } from "../components/ToolUpdates";
import {
  ColorPickerDialog,
  ExternalGuideLink,
  HotkeyDialog,
  LauncherDialog,
  LeProfilesDialog,
  MessageDialog,
  renderRichTemplate,
  ScopeChip,
  TokenGuideDialog,
  type MessageDialogState,
} from "../components/Dialogs";
import { useI18n } from "../i18n";
import { fontStack, recommendedFonts } from "../lib/fonts";
import { usePointerReorder } from "../lib/pointerReorder";
import {
  DEFAULT_PRESENCE,
  DEFAULT_TEMPLATES,
  fmtTr,
  IDLE_SECONDS_DEFAULT,
  IDLE_SECONDS_MAX,
  IDLE_SECONDS_MIN,
  TIMEFORMAT,
} from "../lib/format";
import {
  M3E_SEED_DEFAULT,
  M3E_SEED_PRESETS,
  normalizeThemeKey,
  THEME_CHOICES,
  type ThemeKey,
} from "../theme";
import type {
  AppConfig,
  AppInfo,
  BackupStatus,
  DataSummary,
  EngineStateSnapshot,
  GameEntry,
  LauncherEntry,
  StartupStatusInfo,
  TemplateConfig,
  UpdateReleaseInfo,
} from "../types";

interface ReloadDataResult {
  config: AppConfig;
  games: GameEntry[];
  summary: DataSummary;
  engine_state: EngineStateSnapshot;
}

interface RestoreBackupResult {
  restored_files: string[];
  safety_backup_path: string | null;
  reload: ReloadDataResult;
}

export interface SettingsPageHandle {
  selectTab: (idx: number) => void;
}

interface SettingsPageProps {
  active: boolean;
  config: AppConfig;
  appInfo: AppInfo | null;
  summary: DataSummary;
  themeKey: ThemeKey;
  m3eSeed: string;
  shotDir: string;
  onThemeChange: (key: ThemeKey) => void;
  onSeedChange: (hex: string) => void;
  onLanguageChange: (code: string) => Promise<void>;
  onReloadTranslations: () => Promise<void>;
  onPersistConfig: (nextConfig: AppConfig) => Promise<void>;
  onReloadData: () => Promise<DataSummary>;
  onApplyReloadResult: (res: ReloadDataResult) => Promise<DataSummary>;
  onSyncVndbNow: () => void;
  onPendingUpdateReady: (version: string) => void;
  onRestartForUpdate: () => void;
}

const MAIN_TABS = [
  "General",
  "Presence",
  "VNDB & Ratings",
  "Launchers",
  "Updates",
  "Screenshots",
] as const;

const PRESENCE_TABS = ["Reading", "Paused", "Idle", "Advanced", "Variables"] as const;

const VARIABLES_LIST: ReadonlyArray<readonly [string, string]> = [
  ["{title}", "{title} \u2013 game title (original script)"],
  ["{romanized_title}", "{romanized_title} \u2013 romanised title"],
  ["{developer}", "{developer} \u2013 developer name"],
  ["{year}", "{year} \u2013 release year"],
  ["{status}", "{status} \u2013 Reading / Paused / Idle"],
  ["{session_time}", "{session_time} \u2013 this session, formatted"],
  ["{total_time}", "{total_time} \u2013 all playtime, formatted"],
  ["{rating_average}", "{rating_average} \u2013 VNDB raw average rating"],
  ["{rating_weighted}", "{rating_weighted} \u2013 VNDB Bayesian rating"],
  ["{vndb_rank}", "{vndb_rank} \u2013 VNDB rating rank (e.g. #4)"],
  ["{vndb_popularity}", "{vndb_popularity} \u2013 VNDB popularity rank"],
  ["{bangumi_rating}", "{bangumi_rating} \u2013 Bangumi score"],
  ["{bangumi_rank}", "{bangumi_rank} \u2013 Bangumi rank"],
  ["{egs_median}", "{egs_median} \u2013 ErogameScape median score"],
  ["{egs_average}", "{egs_average} \u2013 ErogameScape average score"],
  ["{egs_rank}", "{egs_rank} \u2013 ErogameScape rank"],
  ["{vndb_user_vote}", "{vndb_user_vote} \u2013 your personal VNDB vote"],
  ["{vndb_label}", "{vndb_label} \u2013 your VNDB list status"],
  ["{vndb}", "{vndb} \u2013 VNDB id (used in the button URL)"],
];

const FORMAT_PRESETS: ReadonlyArray<readonly [string, string]> = [
  ["1h 23m 04s", TIMEFORMAT],
  ["01:23:04", "{hh}:{mm}:{ss}"],
  ["1:23:04 / 12:03", "{h:}{mm}:{ss}"],
  ["1h 23m 4s", "{h}h {m}m {s}s"],
  ["01h23m04s", "{hh}h{mm}m{ss}s"],
];

const SYNC_LABEL_ITEMS: ReadonlyArray<readonly [number, string]> = [
  [1, "Playing"],
  [2, "Finished"],
  [3, "Stalled"],
  [4, "Dropped"],
  [5, "Wishlist"],
];

function clampIdle(val: unknown): number {
  const num = Number(val);
  if (!Number.isFinite(num) || num <= 0) return IDLE_SECONDS_DEFAULT;
  return Math.max(IDLE_SECONDS_MIN, Math.min(IDLE_SECONDS_MAX, Math.round(num)));
}

const MERGE_GAP_DEFAULT = 3;
const MERGE_GAP_MIN = 1;
const MERGE_GAP_MAX = 60;

function clampMergeGap(val: unknown): number {
  const num = Number(val);
  if (!Number.isFinite(num) || num <= 0) return MERGE_GAP_DEFAULT;
  return Math.max(MERGE_GAP_MIN, Math.min(MERGE_GAP_MAX, Math.round(num)));
}

function normalizeShotPath(raw: unknown): string {
  if (typeof raw !== "string") return "";
  let s = raw.trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    s = s.slice(1, -1).trim();
  }
  return s;
}

function isFullConfigLoaded(cfg: AppConfig | null | undefined): boolean {
  if (!cfg || typeof cfg !== "object") return false;
  return "theme" in cfg || "screenshot" in cfg || "templates" in cfg || "presence" in cfg;
}

function buildTemplatesDraft(config: AppConfig): Record<"Reading" | "Paused" | "Idle", TemplateConfig> {
  const src = config.templates || {};
  return {
    Reading: { ...DEFAULT_TEMPLATES.Reading, ...(src.Reading || {}) },
    Paused: { ...DEFAULT_TEMPLATES.Paused, ...(src.Paused || {}) },
    Idle: { ...DEFAULT_TEMPLATES.Idle, ...(src.Idle || {}) },
  };
}

export const SettingsPage = forwardRef<SettingsPageHandle, SettingsPageProps>(function SettingsPage(
  {
    active,
    config,
    appInfo,
    summary,
    themeKey,
    m3eSeed,
    shotDir,
    onThemeChange,
    onSeedChange,
    onLanguageChange,
    onReloadTranslations,
    onPersistConfig,
    onReloadData,
    onApplyReloadResult,
    onSyncVndbNow,
    onPendingUpdateReady,
    onRestartForUpdate,
  },
  ref,
) {
  const { language, languages, tr } = useI18n();
  const [mainTab, setMainTab] = useState(0);
  const [presenceTab, setPresenceTab] = useState(0);

  // ---- General state ----
  const [fontFamily, setFontFamily] = useState(config.ui?.font_family ?? "");
  const [fontApplyAll, setFontApplyAll] = useState(config.ui?.font_apply_all ?? false);
  const [installedFonts, setInstalledFonts] = useState<string[] | null>(null);
  const fontsRequested = useRef(false);
  useEffect(() => {
    if (!active || fontsRequested.current) return;
    fontsRequested.current = true;
    void invoke<string[]>("list_system_fonts_cmd")
      .then((fonts) => setInstalledFonts(Array.isArray(fonts) ? fonts : []))
      .catch(() => setInstalledFonts([]));
  }, [active]);

  const savedFont = config.ui?.font_family;
  const fontOptions = useMemo(() => {
    const installed = new Map(installedFonts?.map((name) => [name.toLowerCase(), name]));
    const pinned = recommendedFonts.flatMap((name) => installed.get(name.toLowerCase()) ?? []);
    const choices = installedFonts?.length ? installedFonts : recommendedFonts;
    const missing = savedFont && (!installedFonts || !choices.includes(savedFont));
    return (
      <>
        <option value="">{tr("Auto (Default)")}</option>
        {missing && (
          <option value={savedFont}>
            {installed.size && !installed.has(savedFont.toLowerCase())
              ? fmtTr(tr("%s (not installed)"), savedFont) : savedFont}
          </option>
        )}
        {pinned.length > 0 && (
          <optgroup label={tr("Recommended CJK")}>
            {pinned.map((name) => <option key={name} value={name}>{name}</option>)}
          </optgroup>
        )}
        {installedFonts && (
          <optgroup label={installed.size ? tr("All installed fonts") : tr("Common Windows fonts")}>
            {choices.map((name) => <option key={name} value={name}>{name}</option>)}
          </optgroup>
        )}
      </>
    );
  }, [installedFonts, savedFont, tr]);

  const [clientId, setClientId] = useState(config.client_id || "");
  const [closeToTray, setCloseToTray] = useState(config.close_to_tray !== false);
  const [startWindows, setStartWindows] = useState(false);
  const [startupLabel, setStartupLabel] = useState(tr("Reading the startup shortcut\u2026"));
  const [debugLog, setDebugLog] = useState(Boolean(config.debug_log));
  const [autoFetchVndb, setAutoFetchVndb] = useState(Boolean(config.auto_fetch_vndb));
  const [titleMode, setTitleMode] = useState<"original" | "romanized">(
    config.library_title_mode === "romanized" ? "romanized" : "original",
  );
  const [idleSeconds, setIdleSeconds] = useState<number>(clampIdle(config.idle_seconds));
  const [stopCountingFinished, setStopCountingFinished] = useState<boolean>(
    Boolean(config.stop_counting_finished_games),
  );
  const [mergeSessionsEnabled, setMergeSessionsEnabled] = useState<boolean>(
    Boolean(config.merge_sessions_enabled),
  );
  const [mergeSessionsGap, setMergeSessionsGap] = useState<number>(
    clampMergeGap(config.merge_sessions_gap_minutes),
  );
  const [backupStatus, setBackupStatus] = useState<BackupStatus | null>(null);
  const [backupBusy, setBackupBusy] = useState(false);

  // ---- Presence state ----
  const [templates, setTemplates] = useState(() => buildTemplatesDraft(config));
  const [largeMode, setLargeMode] = useState<"vndb" | "custom">(
    config.presence?.large_image_mode === "custom" ? "custom" : "vndb",
  );
  const [customLarge, setCustomLarge] = useState(config.presence?.custom_large_image || "");
  const [largeText, setLargeText] = useState(config.presence?.large_text ?? DEFAULT_PRESENCE.large_text);
  const [smallMode, setSmallMode] = useState<"none" | "custom">(
    config.presence?.small_image_mode === "custom" ? "custom" : "none",
  );
  const [customSmall, setCustomSmall] = useState(config.presence?.custom_small_image || "");
  const [smallText, setSmallText] = useState(config.presence?.small_text ?? "");
  const [showTimer, setShowTimer] = useState(config.presence?.show_timer !== false);
  const [buttonEnabled, setButtonEnabled] = useState(config.presence?.button_enabled !== false);
  const [buttonLabel, setButtonLabel] = useState(
    config.presence?.button_label || DEFAULT_PRESENCE.button_label,
  );
  const [buttonUrl, setButtonUrl] = useState(
    config.presence?.button_url || DEFAULT_PRESENCE.button_url,
  );
  const [sessionFmt, setSessionFmt] = useState(
    config.presence?.session_time_format || TIMEFORMAT,
  );
  const [totalFmt, setTotalFmt] = useState(
    config.presence?.total_time_format || TIMEFORMAT,
  );
  const [copiedToken, setCopiedToken] = useState<string | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  // ---- VNDB & Ratings state ----
  const [vndbToken, setVndbToken] = useState(config.vndb?.api_token || "");
  const [showToken, setShowToken] = useState(false);
  const [verifyingToken, setVerifyingToken] = useState(false);
  const [tokenErrorMsg, setTokenErrorMsg] = useState("");
  const [bangumiToken, setBangumiToken] = useState(config.bangumi_token || "");
  const [showBangumiToken, setShowBangumiToken] = useState(false);
  const [verifyingBangumiToken, setVerifyingBangumiToken] = useState(false);
  const [bangumiTokenError, setBangumiTokenError] = useState("");
  const [tokenGuide, setTokenGuide] = useState<"vndb" | "bangumi" | null>(null);
  const [vndbSearch, setVndbSearch] = useState(config.vndb?.enable_search !== false);
  const [vndbSync, setVndbSync] = useState(Boolean(config.vndb?.enable_list_sync));
  const [syncLabels, setSyncLabels] = useState<number[]>(
    Array.isArray(config.vndb?.sync_labels) ? config.vndb!.sync_labels! : [],
  );
  const [autoSyncStart, setAutoSyncStart] = useState(Boolean(config.vndb?.auto_sync_on_start));
  const [autoMarkPlaying, setAutoMarkPlaying] = useState(Boolean(config.vndb?.auto_mark_playing));
  const [rateVndbRank, setRateVndbRank] = useState(config.ratings?.fetch_vndb_rank !== false);
  const [rateBangumi, setRateBangumi] = useState(config.ratings?.fetch_bangumi !== false);
  const [rateEgs, setRateEgs] = useState(config.ratings?.fetch_erogamescape !== false);

  // ---- Launchers state ----
  const [selectedLauncherIdx, setSelectedLauncherIdx] = useState<number>(-1);
  const launchersScrollRef = useRef<HTMLDivElement | null>(null);
  const [addLauncherMenu, setAddLauncherMenu] = useState<{
    x: number;
    y: number;
    items: ContextMenuEntry[];
  } | null>(null);
  const addLauncherBtnRef = useRef<HTMLButtonElement | null>(null);
  const [showLeDialog, setShowLeDialog] = useState(false);
  const [launcherModal, setLauncherModal] = useState<{
    kind: "le" | "galfc" | "custom";
    editIndex: number | null;
    entry: LauncherEntry | null;
  } | null>(null);

  // ---- Updates state ----
  const { info: updateInfo, check, save, clear, config: updateConfig } = useToolUpdates();
  const [downloadingUpdate, setDownloadingUpdate] = useState(false);
  const [updateNotes, setUpdateNotes] = useState("");
  const [updatePercent, setUpdatePercent] = useState<number | null>(null);
  const [updateReadyVersion, setUpdateReadyVersion] = useState<string | null>(null);

  // ---- Screenshots state ----
  const [shotPath, setShotPath] = useState(() => normalizeShotPath(config.screenshot?.path));
  const [shotHotkey, setShotHotkey] = useState(config.screenshot?.hotkey || "");
  const [shotSound, setShotSound] = useState(() => normalizeShotPath(config.screenshot?.sound));
  const [shotTrim, setShotTrim] = useState(config.screenshot?.trim_bars !== false);
  const [shotCopy, setShotCopy] = useState(Boolean(config.screenshot?.copy_clipboard));
  const [shotHideCursor, setShotHideCursor] = useState(Boolean(config.screenshot?.hide_cursor));
  const [showHotkeyDialog, setShowHotkeyDialog] = useState(false);

  const shotDraftRef = useRef({
    path: normalizeShotPath(config.screenshot?.path),
    hotkey: config.screenshot?.hotkey || "",
    sound: normalizeShotPath(config.screenshot?.sound),
    trim_bars: config.screenshot?.trim_bars !== false,
    copy_clipboard: Boolean(config.screenshot?.copy_clipboard),
    hide_cursor: Boolean(config.screenshot?.hide_cursor),
  });
  const shotDirtyRef = useRef(false);
  const persistQueueRef = useRef<Promise<void>>(Promise.resolve());

  // ---- Color picker & generic dialogs & Saved flash ----
  const [showColorPicker, setShowColorPicker] = useState(false);
  const [dialog, setDialog] = useState<MessageDialogState | null>(null);
  const [savedFlash, setSavedFlash] = useState(false);
  const savedTimerRef = useRef<number | null>(null);

  const hydratedRef = useRef(false);
  const configRef = useRef(config);
  configRef.current = config;

  const enqueuePersistConfig = useCallback(
    (nextCfg: AppConfig): Promise<void> => {
      configRef.current = nextCfg;
      const run = persistQueueRef.current
        .catch(() => {})
        .then(() => onPersistConfig(nextCfg));
      persistQueueRef.current = run;
      return run;
    },
    [onPersistConfig],
  );

  useImperativeHandle(
    ref,
    () => ({
      selectTab: (idx: number) => setMainTab(idx),
    }),
    [],
  );

  // Hydrate form fields from config once loaded (and whenever reloadData updates config)
  const syncFromConfig = useCallback(
    (cfg: AppConfig) => {
      setFontFamily(cfg.ui?.font_family ?? "");
      setFontApplyAll(cfg.ui?.font_apply_all ?? false);
      setClientId(cfg.client_id || "");
      setCloseToTray(cfg.close_to_tray !== false);
      setDebugLog(Boolean(cfg.debug_log));
      setAutoFetchVndb(Boolean(cfg.auto_fetch_vndb));
      setTitleMode(cfg.library_title_mode === "romanized" ? "romanized" : "original");
      setIdleSeconds(clampIdle(cfg.idle_seconds));
      setStopCountingFinished(Boolean(cfg.stop_counting_finished_games));
      setMergeSessionsEnabled(Boolean(cfg.merge_sessions_enabled));
      setMergeSessionsGap(clampMergeGap(cfg.merge_sessions_gap_minutes));

      setTemplates(buildTemplatesDraft(cfg));
      const p = cfg.presence || {};
      setLargeMode(p.large_image_mode === "custom" ? "custom" : "vndb");
      setCustomLarge(p.custom_large_image || "");
      setLargeText(p.large_text ?? DEFAULT_PRESENCE.large_text);
      setSmallMode(p.small_image_mode === "custom" ? "custom" : "none");
      setCustomSmall(p.custom_small_image || "");
      setSmallText(p.small_text ?? "");
      setShowTimer(p.show_timer !== false);
      setButtonEnabled(p.button_enabled !== false);
      setButtonLabel(p.button_label || DEFAULT_PRESENCE.button_label);
      setButtonUrl(p.button_url || DEFAULT_PRESENCE.button_url);
      setSessionFmt(p.session_time_format || TIMEFORMAT);
      setTotalFmt(p.total_time_format || TIMEFORMAT);

      const v = cfg.vndb || {};
      setVndbToken(v.api_token || "");
      setTokenErrorMsg("");
      setBangumiToken(cfg.bangumi_token || "");
      setBangumiTokenError("");
      setVndbSearch(v.enable_search !== false);
      setVndbSync(Boolean(v.enable_list_sync));
      setSyncLabels(Array.isArray(v.sync_labels) ? v.sync_labels.map(Number) : []);
      setAutoSyncStart(Boolean(v.auto_sync_on_start));
      setAutoMarkPlaying(Boolean(v.auto_mark_playing));

      const r = cfg.ratings || {};
      setRateVndbRank(r.fetch_vndb_rank !== false);
      setRateBangumi(r.fetch_bangumi !== false);
      setRateEgs(r.fetch_erogamescape !== false);

      const s = cfg.screenshot || {};
      const nextShot = {
        path: normalizeShotPath(s.path),
        hotkey: (s.hotkey || "").trim(),
        sound: normalizeShotPath(s.sound),
        trim_bars: s.trim_bars !== false,
        copy_clipboard: Boolean(s.copy_clipboard),
        hide_cursor: Boolean(s.hide_cursor),
      };
      shotDraftRef.current = nextShot;
      shotDirtyRef.current = false;
      setShotPath(nextShot.path);
      setShotHotkey(nextShot.hotkey);
      setShotSound(nextShot.sound);
      setShotTrim(nextShot.trim_bars);
      setShotCopy(nextShot.copy_clipboard);
      setShotHideCursor(nextShot.hide_cursor);
    },
    [],
  );

  useEffect(() => {
    if (!hydratedRef.current && isFullConfigLoaded(config)) {
      hydratedRef.current = true;
      syncFromConfig(config);
    } else if (hydratedRef.current && !shotDirtyRef.current && config.screenshot) {
      const s = config.screenshot;
      const nextShot = {
        path: normalizeShotPath(s.path),
        hotkey: (s.hotkey || "").trim(),
        sound: normalizeShotPath(s.sound),
        trim_bars: s.trim_bars !== false,
        copy_clipboard: Boolean(s.copy_clipboard),
        hide_cursor: Boolean(s.hide_cursor),
      };
      const cur = shotDraftRef.current;
      if (
        cur.path !== nextShot.path ||
        cur.hotkey !== nextShot.hotkey ||
        cur.sound !== nextShot.sound ||
        cur.trim_bars !== nextShot.trim_bars ||
        cur.copy_clipboard !== nextShot.copy_clipboard ||
        cur.hide_cursor !== nextShot.hide_cursor
      ) {
        shotDraftRef.current = nextShot;
        setShotPath(nextShot.path);
        setShotHotkey(nextShot.hotkey);
        setShotSound(nextShot.sound);
        setShotTrim(nextShot.trim_bars);
        setShotCopy(nextShot.copy_clipboard);
        setShotHideCursor(nextShot.hide_cursor);
      }
    }
  }, [config, syncFromConfig]);

  // Refresh Windows startup shortcut status when Settings tab is opened
  const refreshStartupStatus = useCallback(async () => {
    try {
      const st = await invoke<StartupStatusInfo>("startup_status_cmd");
      setStartWindows(Boolean(st.enabled));
      if (!st.enabled || !st.target) {
        setStartupLabel(tr("Not set: Hygger Presence does not start with Windows."));
      } else {
        setStartupLabel(
          fmtTr(tr("Shortcut points to: %s"), st.target) +
            (st.exists ? "" : tr(" (file is missing)")),
        );
      }
    } catch {
      setStartupLabel(tr("Adds a single shortcut to your Windows Startup folder."));
    }
  }, [tr]);

  const refreshBackupStatus = useCallback(async () => {
    try {
      const st = await invoke<BackupStatus>("backup_status_cmd");
      setBackupStatus(st);
    } catch {
      // Ignore outside Tauri
    }
  }, []);

  const startupLoadedLangRef = useRef<string | null>(null);
  useEffect(() => {
    if (active && startupLoadedLangRef.current !== language) {
      startupLoadedLangRef.current = language;
      void refreshStartupStatus();
    }
    if (active) {
      void refreshBackupStatus();
    }
  }, [active, language, refreshStartupStatus, refreshBackupStatus]);

  const trRef = useRef(tr);
  trRef.current = tr;

  // Listen to updater download progress
  useEffect(() => {
    let alive = true;
    const unlistenP = listen<{ received: number; total: number }>(
      "updater://download-progress",
      (ev) => {
        if (!alive) return;
        const received = ev.payload?.received ?? 0;
        const total = ev.payload?.total ?? 0;
        if (total > 0) {
          const pct = Math.max(0, Math.min(99, Math.floor((received * 100) / total)));
          setUpdatePercent(pct);
          setUpdateNotes(fmtTr(trRef.current("Downloading the new version\u2026 %d%%"), pct));
        } else {
          setUpdatePercent(-1);
          setUpdateNotes(
            fmtTr(trRef.current("Downloading the new version\u2026 %.1f MB"), received / (1024 * 1024)),
          );
        }
      },
    );
    return () => {
      alive = false;
      void unlistenP.then((u) => u()).catch(() => {});
    };
  }, []);

  useEffect(() => () => {
    if (savedTimerRef.current !== null) window.clearTimeout(savedTimerRef.current);
    if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
  }, []);

  const flashSaved = () => {
    setSavedFlash(true);
    if (savedTimerRef.current !== null) window.clearTimeout(savedTimerRef.current);
    savedTimerRef.current = window.setTimeout(() => {
      setSavedFlash(false);
      savedTimerRef.current = null;
    }, 2500);
  };

  // ---- General actions ----
  const handleTitleModeClick = (mode: "original" | "romanized") => {
    setTitleMode(mode);
    void onPersistConfig({ ...configRef.current, library_title_mode: mode });
  };

  const handleReloadData = async (imported:string[]=[],skipped:string[]=[]) => {
    const freshSummary = await onReloadData().catch(e=>{setDialog({title:tr("Reload"),message:String(e),kind:"warning"});return null});
    if(!freshSummary)return;
    const freshCfg = await invoke<AppConfig>("load_config_cmd").catch(() => configRef.current);
    syncFromConfig(freshCfg);
    setDialog({
      title: tr(imported.length?"Import":"Reload"),
      detail:[imported.length?tr("Imported")+" · "+imported.join(", "):"",skipped.length?tr("Skipped")+" · "+skipped.join(", "):"",appInfo?.app_dir].filter(Boolean).join("\n"),
      message: fmtTr(
        tr("Loaded %d game(s) and %d session(s)."),
        freshSummary.games,
        freshSummary.sessions,
      ),
    });
  };

  const handleImportLegacy = async () => {
    try {
      const imported = await invoke<string[]>("import_legacy_cmd");
      if (imported && imported.length > 0) {
        await handleReloadData(imported);
        return;
      }
      setDialog({
        title: tr("Import 1.x data"),
        message: fmtTr(
          tr(
            "Nothing was copied from the folder above.\n\nThis folder already has %d game(s) and %d session(s), so it is probably already imported - press \u201cReload data\u201d if you just replaced the files.\n\nPick the files manually instead?",
          ),
          summary.games,
          summary.sessions,
        ),
        kind: "confirm",
        onConfirm: () => void pickAndImportFiles(),
      });
    } catch (err) {
      setDialog({ title: tr("Import"), message: String(err), kind: "warning" });
    }
  };

  const pickAndImportFiles = async () => {
    const paths = await invoke<string[]>("pick_files_cmd", {
      title: tr("Select 1.x data files"),
      initialDir: appInfo?.app_dir || null,
      filters: [
        { name: tr("Hygger data"), pattern: "games.json;config.json;stats.db" },
        { name: tr("All files"), pattern: "*.*" },
      ],
    }).catch(() => []);
    if (!paths || paths.length === 0) return;
    const imported: string[] = [];
    const skipped: string[] = [];
    for (const p of paths) {
      const done = await invoke<string | null>("import_file_cmd", { path: p }).catch(() => null);
      if (done) imported.push(done);
      else skipped.push(p.split(/[\\/]/).pop() || p);
    }
    if (imported.length > 0) {
      await handleReloadData(imported,skipped);
    } else {
      setDialog({
        title: tr("Import"),
        message: tr("Nothing imported (those files already hold data).") + "\n" + skipped.join("\n"),
        kind: "warning",
      });
    }
  };

  // ---- Backup & Restore actions ----
  const handleExportBackupZip = async () => {
    setBackupBusy(true);
    try {
      const savedPath = await invoke<string | null>("backup_export_zip_cmd");
      if (savedPath) {
        setDialog({
          title: tr("Export Backup"),
          message: tr("Backup archive saved successfully."),
          detail: savedPath,
        });
      }
    } catch (err) {
      setDialog({
        title: tr("Export Backup"),
        message: String(err),
        kind: "warning",
      });
    } finally {
      setBackupBusy(false);
    }
  };

  const handleRestoreBackupZip = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select backup archive (.zip)"),
      initialDir: backupStatus?.backups_dir || appInfo?.app_dir || null,
      filters: [{ name: tr("Hygger Backup (*.zip)"), pattern: "*.zip" }],
    }).catch(() => null);
    if (!picked) return;

    setDialog({
      title: tr("Restore Backup"),
      kind: "confirm",
      confirmLabel: tr("Restore"),
      message: tr(
        "Restore library, settings, and playtime history from this backup archive?\n\nA safety backup of your current data will be created automatically before restoring.",
      ),
      detail: picked,
      onConfirm: () => {
        void (async () => {
          setBackupBusy(true);
          try {
            const res = await invoke<RestoreBackupResult>("backup_restore_zip_cmd", {
              zipPath: picked,
            });
            await onApplyReloadResult(res.reload);
            syncFromConfig(res.reload.config);
            await refreshBackupStatus();
            setDialog({
              title: tr("Restore Backup"),
              message: fmtTr(
                tr("Restored %d game(s) and %d session(s)."),
                res.reload.summary.games,
                res.reload.summary.sessions,
              ),
              detail: [
                `${tr("Restored files")}: ${res.restored_files.join(", ")}`,
                res.safety_backup_path
                  ? `${tr("Safety backup")}: ${res.safety_backup_path}`
                  : "",
              ]
                .filter(Boolean)
                .join("\n"),
            });
          } catch (err) {
            setDialog({
              title: tr("Restore Backup"),
              message: String(err),
              kind: "warning",
            });
          } finally {
            setBackupBusy(false);
          }
        })();
      },
    });
  };

  // ---- Presence helpers ----
  const copyVariableToken = (token: string) => {
    void navigator.clipboard?.writeText(token).catch(() => {});
    setCopiedToken(token);
    if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
    copyTimerRef.current = window.setTimeout(() => {
      setCopiedToken(null);
      copyTimerRef.current = null;
    }, 900);
  };

  const resetStatusTemplate = (status: "Reading" | "Paused" | "Idle") => {
    setTemplates((prev) => ({
      ...prev,
      [status]: { ...DEFAULT_TEMPLATES[status] },
    }));
  };

  const resetPresenceDefaults = () => {
    setLargeMode("vndb");
    setCustomLarge(DEFAULT_PRESENCE.custom_large_image);
    setLargeText(DEFAULT_PRESENCE.large_text);
    setSmallMode("none");
    setCustomSmall(DEFAULT_PRESENCE.custom_small_image);
    setSmallText(DEFAULT_PRESENCE.small_text);
    setShowTimer(DEFAULT_PRESENCE.show_timer);
    setButtonEnabled(DEFAULT_PRESENCE.button_enabled);
    setButtonLabel(DEFAULT_PRESENCE.button_label);
    setButtonUrl(DEFAULT_PRESENCE.button_url);
    setSessionFmt(TIMEFORMAT);
    setTotalFmt(TIMEFORMAT);
  };

  // ---- VNDB helpers ----
  const tokenStatusText = (() => {
    if (tokenErrorMsg) return tokenErrorMsg;
    const vcfg = config.vndb || {};
    const user = (vcfg.username || "").trim();
    const perms = (vcfg.permissions || []).filter(Boolean);
    const savedTok = (vcfg.api_token || "").trim();
    if (user && vndbToken.trim() === savedTok) {
      const permText = perms.length > 0 ? perms.join(", ") : tr("none");
      return fmtTr(tr("Linked account: @%s (permissions: %s)"), user, permText);
    }
    if (vndbToken.trim()) {
      return tr("Token entered \u2014 click Verify to test permissions.");
    }
    return tr("No VNDB token linked (optional).");
  })();

  const handleVerifyToken = async () => {
    const token = vndbToken.trim();
    setTokenErrorMsg("");
    if (!token) {
      const nextCfg: AppConfig = {
        ...configRef.current,
        vndb: {
          ...(configRef.current.vndb || {}),
          api_token: "",
          username: "",
          user_id: "",
          permissions: [],
        },
      };
      await onPersistConfig(nextCfg);
      return;
    }
    setVerifyingToken(true);
    try {
      const res = await invoke<{
        ok?: boolean;
        username?: string;
        id?: string;
        permissions?: string[];
        error?: string;
      }>("vndb_verify_token_cmd", { token, useCache: false });
      if (res?.ok) {
        const nextCfg: AppConfig = {
          ...configRef.current,
          vndb: {
            ...(configRef.current.vndb || {}),
            api_token: token,
            username: res.username || "",
            user_id: res.id || "",
            permissions: Array.isArray(res.permissions) ? res.permissions : [],
          },
        };
        await onPersistConfig(nextCfg);
      } else {
        const err = res?.error || tr("Verification failed.");
        setTokenErrorMsg(err);
        setDialog({ title: "VNDB", message: err, kind: "warning" });
      }
    } catch (err) {
      const msg = String(err);
      setTokenErrorMsg(msg);
      setDialog({ title: "VNDB", message: msg, kind: "warning" });
    } finally {
      setVerifyingToken(false);
    }
  };

  // ---- Bangumi token helpers ----
  const bangumiStatusText = (() => {
    if (bangumiTokenError) return bangumiTokenError;
    const user = (config.bangumi_username || "").trim();
    const nick = (config.bangumi_nickname || "").trim();
    const savedTok = (config.bangumi_token || "").trim();
    if ((user || nick) && bangumiToken.trim() && bangumiToken.trim() === savedTok) {
      if (nick && user && nick !== user) {
        return fmtTr(tr("Linked Bangumi account: %s (@%s)"), nick, user);
      }
      return fmtTr(tr("Linked Bangumi account: @%s"), user || nick);
    }
    if (bangumiToken.trim()) {
      return tr("Token entered \u2014 click Verify to check your Bangumi account.");
    }
    return tr("No Bangumi token linked (optional).");
  })();

  const handleVerifyBangumiToken = async () => {
    const token = bangumiToken.trim();
    setBangumiTokenError("");
    if (!token) {
      const nextCfg: AppConfig = {
        ...configRef.current,
        bangumi_token: "",
        bangumi_username: "",
        bangumi_nickname: "",
      };
      await onPersistConfig(nextCfg);
      return;
    }
    setVerifyingBangumiToken(true);
    try {
      const res = await invoke<{
        ok?: boolean;
        username?: string;
        nickname?: string;
        error?: string;
      }>("bangumi_verify_token_cmd", { token });
      if (res?.ok) {
        const nextCfg: AppConfig = {
          ...configRef.current,
          bangumi_token: token,
          bangumi_username: res.username || "",
          bangumi_nickname: res.nickname || "",
        };
        await onPersistConfig(nextCfg);
      } else {
        const err = res?.error || tr("Verification failed.");
        setBangumiTokenError(err);
        setDialog({ title: "Bangumi", message: err, kind: "warning" });
      }
    } catch (err) {
      const msg = String(err);
      setBangumiTokenError(msg);
      setDialog({ title: "Bangumi", message: msg, kind: "warning" });
    } finally {
      setVerifyingBangumiToken(false);
    }
  };

  // ---- Launchers helpers ----
  const launchers = config.launchers || [];
  const launchersRef = useRef(launchers);
  launchersRef.current = launchers;

  const commitLaunchers = async (nextLaunchers: LauncherEntry[]) => {
    await onPersistConfig({ ...configRef.current, launchers: nextLaunchers });
  };

  const launcherReorder = usePointerReorder({
    axis: "y",
    threshold: 5,
    scrollContainerRef: launchersScrollRef,
    onCommit: (fromIdx, toIdx) => {
      if (fromIdx === toIdx) return;
      const next = [...launchersRef.current];
      const [moved] = next.splice(fromIdx, 1);
      if (!moved) return;
      next.splice(toIdx, 0, moved);
      setSelectedLauncherIdx(toIdx);
      void commitLaunchers(next);
    },
  });

  const openAddLauncherMenu = () => {
    const el = addLauncherBtnRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setAddLauncherMenu({
      x: rect.left,
      y: rect.bottom + 4,
      items: [
        {
          type: "item",
          id: "add-le",
          label: tr("Locale Emulator profiles\u2026"),
          onClick: () => setShowLeDialog(true),
        },
        {
          type: "item",
          id: "add-galfc",
          label: tr("GalFC\u2026"),
          onClick: () => {
            if (launchers.some((l) => l.type === "galfc")) {
              setDialog({
                title: tr("Launchers"),
                message: tr(
                  "GalFC can only be added once. Select the existing one and use Edit\u2026",
                ),
              });
              return;
            }
            setLauncherModal({ kind: "galfc", editIndex: null, entry: null });
          },
        },
        {
          type: "item",
          id: "add-custom",
          label: tr("Custom command\u2026"),
          onClick: () => setLauncherModal({ kind: "custom", editIndex: null, entry: null }),
        },
      ],
    });
  };

  const handleEditLauncher = () => {
    if (selectedLauncherIdx < 0 || selectedLauncherIdx >= launchers.length) {
      setDialog({ title: tr("Launchers"), message: tr("Select a launcher first.") });
      return;
    }
    const target = launchers[selectedLauncherIdx];
    setLauncherModal({
      kind: target.type || "custom",
      editIndex: selectedLauncherIdx,
      entry: target,
    });
  };

  const handleRemoveLauncher = () => {
    if (selectedLauncherIdx < 0 || selectedLauncherIdx >= launchers.length) {
      setDialog({ title: tr("Launchers"), message: tr("Select a launcher first.") });
      return;
    }
    const target = launchers[selectedLauncherIdx];
    setDialog({
      title: tr("Remove launcher"),
      message: fmtTr(tr("Remove \u201c%s\u201d from the Start menu?"), target.name || ""),
      kind: "confirm",
      danger: true,
      onConfirm: () => {
        const next = launchers.filter((_, i) => i !== selectedLauncherIdx);
        setSelectedLauncherIdx(-1);
        void commitLaunchers(next);
      },
    });
  };

  // ---- Updates helpers ----
  const handleCheckUpdates = async () => {
    setUpdateNotes("");
    const info = await check("app");
    if (!info?.is_newer || !info.version) return;
    const version = info.version;
    setDialog({
      title: tr("Update available"),
      message: [fmtTr(tr("Version %s is available."), version), (info.notes || "").slice(0, 400),
        tr("Update now?")].filter(Boolean).join("\n\n"),
      kind: "confirm",
      confirmLabel: tr("Update now"),
      cancelLabel: tr("Later"),
      onConfirm: () => void handleInstallUpdate(info),
      onCancel: () => {
        if ((updateConfig.updates?.app?.skipped_version ?? updateConfig.skip_version) !== version) {
          setDialog({
            title: tr("Skip this version"),
            message: fmtTr(tr("Stop telling me about %s?"), version),
            kind: "confirm",
            onConfirm: () => save("app", { skipped_version: version }),
          });
        }
      },
    });
  };

  const handleInstallUpdate = async (infoOverride?: UpdateReleaseInfo | null) => {
    const info = infoOverride ?? updateInfo;
    if (!info) return;
    if (!info.exe_asset) {
      setDialog({
        title: tr("Update"),
        message: tr("This release has no .exe asset."),
        kind: "warning",
      });
      return;
    }
    if (info.can_self_update === false) {
      setDialog({
        title: tr("Update"),
        message: tr("This build runs from source, so it cannot replace itself."),
      });
      return;
    }
    if (downloadingUpdate) return;
    setDownloadingUpdate(true);
    setUpdatePercent(-1);
    setUpdateNotes(tr("Downloading the new version\u2026"));

    try {
      const res = await invoke<{ ok: boolean; message: string; path?: string | null }>(
        "updater_download_cmd",
      );
      if (!res.ok) {
        setUpdatePercent(null);
        setUpdateNotes(tr("Could not install the update."));
        setDialog({ title: tr("Update"), message: tr("Could not install the update."), kind: "warning" });
        return;
      }
      setUpdatePercent(100);
      clear("app");
      setUpdateReadyVersion(info.version || "");
    } catch (err) {
      setUpdatePercent(null);
      setUpdateNotes(tr("Could not install the update."));
      setDialog({ title: tr("Update"), message: tr("Could not install the update."), kind: "warning" });
    } finally {
      setDownloadingUpdate(false);
    }
  };

  // ---- Screenshots immediate section updates (`ScreenshotSettingsMixin`) ----
  const updateShotOption = async (patch: Partial<typeof shotDraftRef.current>) => {
    shotDirtyRef.current = true;
    const merged = {
      ...shotDraftRef.current,
      ...patch,
    };
    merged.path = normalizeShotPath(merged.path);
    merged.hotkey = (merged.hotkey || "").trim();
    merged.sound = normalizeShotPath(merged.sound);
    shotDraftRef.current = merged;
    const nextCfg: AppConfig = {
      ...configRef.current,
      screenshot: {
        ...(configRef.current.screenshot || {}),
        ...merged,
      },
    };
    await enqueuePersistConfig(nextCfg);
  };

  const pickShotFolder = async () => {
    const folder = await invoke<string | null>("pick_folder_cmd", {
      title: tr("Screenshot folder"),
      initialDir: normalizeShotPath(shotDraftRef.current.path) || shotDir || null,
    }).catch(() => null);
    if (folder) {
      const clean = normalizeShotPath(folder);
      setShotPath(clean);
      await updateShotOption({ path: clean });
    }
  };

  const resetShotFolder = async () => {
    setShotPath("");
    await updateShotOption({ path: "" });
  };

  const handleOpenShotFolder = async () => {
    const clean = normalizeShotPath(shotPath);
    if (clean !== shotPath) {
      setShotPath(clean);
    }
    const persistedPath = normalizeShotPath(configRef.current.screenshot?.path);
    if (clean !== persistedPath) {
      await updateShotOption({ path: clean });
    } else {
      await persistQueueRef.current.catch(() => {});
    }
    await invoke("screenshot_open_folder_cmd", { folder: null }).catch(() => {});
  };

  const pickShotSound = async () => {
    const file = await invoke<string | null>("pick_file_cmd", {
      title: tr("Choose a sound"),
      initialDir: normalizeShotPath(shotDraftRef.current.sound) || null,
      filters: [{ name: tr("Sound files (*.wav)"), pattern: "*.wav" }],
    }).catch(() => null);
    if (file) {
      const clean = normalizeShotPath(file);
      setShotSound(clean);
      await updateShotOption({ sound: clean });
    }
  };

  const applyHotkey = async (spec: string) => {
    const clean = spec.trim();
    setShotHotkey(clean);
    shotDraftRef.current = { ...shotDraftRef.current, hotkey: clean };
    shotDirtyRef.current = true;
    try {
      await invoke("hotkey_set_cmd", { spec: clean });
    } catch {
      // ignore outside Tauri
    }
    await updateShotOption({ hotkey: clean });
  };

  // ---- Save All Settings ----
  const handleSave = async (): Promise<void> => {
    const prevVcfg = configRef.current.vndb || {};
    const trimmedToken = vndbToken.trim();
    const tokenChanged = trimmedToken !== (prevVcfg.api_token || "").trim();
    const trimmedBgmToken = bangumiToken.trim();
    const bgmTokenChanged = trimmedBgmToken !== (configRef.current.bangumi_token || "").trim();

    const cleanShotPath = normalizeShotPath(shotPath);
    if (cleanShotPath !== shotPath) {
      setShotPath(cleanShotPath);
    }
    const cleanShotSound = normalizeShotPath(shotSound);
    if (cleanShotSound !== shotSound) {
      setShotSound(cleanShotSound);
    }
    const nextShot = {
      path: cleanShotPath,
      hotkey: shotHotkey.trim(),
      sound: cleanShotSound,
      trim_bars: shotTrim,
      copy_clipboard: shotCopy,
      hide_cursor: shotHideCursor,
    };
    shotDraftRef.current = nextShot;

    const nextVndb = {
      ...prevVcfg,
      api_token: trimmedToken,
      username: tokenChanged ? "" : prevVcfg.username || "",
      user_id: tokenChanged ? "" : prevVcfg.user_id || "",
      permissions: tokenChanged ? [] : prevVcfg.permissions || [],
      enable_search: vndbSearch,
      enable_list_sync: vndbSync,
      sync_labels: syncLabels,
      auto_sync_on_start: autoSyncStart,
      auto_mark_playing: autoMarkPlaying,
    };

    const nextConfig: AppConfig = {
      ...configRef.current,
      ui: { ...configRef.current.ui, font_family: fontFamily, font_apply_all: fontApplyAll },
      client_id: clientId.trim(),
      debug_log: debugLog,
      close_to_tray: closeToTray,
      idle_seconds: clampIdle(idleSeconds),
      stop_counting_finished_games: stopCountingFinished,
      merge_sessions_enabled: mergeSessionsEnabled,
      merge_sessions_gap_minutes: clampMergeGap(mergeSessionsGap),
      auto_fetch_vndb: autoFetchVndb,
      vndb: nextVndb,
      bangumi_token: trimmedBgmToken,
      bangumi_username: bgmTokenChanged ? "" : configRef.current.bangumi_username || "",
      bangumi_nickname: bgmTokenChanged ? "" : configRef.current.bangumi_nickname || "",
      ratings: {
        fetch_vndb_rank: rateVndbRank,
        fetch_bangumi: rateBangumi,
        fetch_erogamescape: rateEgs,
      },
      templates: {
        Reading: { ...templates.Reading },
        Paused: { ...templates.Paused },
        Idle: { ...templates.Idle },
      },
      presence: {
        large_image_mode: largeMode,
        custom_large_image: customLarge.trim(),
        large_text: largeText,
        small_image_mode: smallMode,
        custom_small_image: customSmall.trim(),
        small_text: smallText,
        show_timer: showTimer,
        button_enabled: buttonEnabled,
        button_label: buttonLabel.trim() || "View on VNDB",
        button_url: buttonUrl.trim() || "https://vndb.org/{vndb}",
        session_time_format: sessionFmt.trim() || TIMEFORMAT,
        total_time_format: totalFmt.trim() || TIMEFORMAT,
      },
      screenshot: {
        ...(configRef.current.screenshot || {}),
        ...nextShot,
      },
    };

    await enqueuePersistConfig(nextConfig);
    void invoke("set_debug_enabled", { enabled: debugLog }).catch(() => {});

    // Sync Windows Startup shortcut if toggled
    try {
      const currentEnabled = await invoke<boolean>("startup_enabled_cmd");
      if (startWindows !== currentEnabled) {
        const ok = await invoke<boolean>("set_startup_cmd", { enabled: startWindows });
        if (ok && startWindows) {
          const st = await invoke<StartupStatusInfo>("startup_status_cmd");
          if (st.current_exe) {
            await enqueuePersistConfig({ ...nextConfig, startup_exe: st.current_exe });
          }
        } else if (!ok) {
          setStartWindows(currentEnabled);
          setDialog({
            title: tr("Start with Windows"),
            message: tr(
              "Windows did not accept the Startup shortcut. Try again, or add Hygger Presence to shell:startup yourself.",
            ),
            kind: "warning",
          });
        }
      }
      await refreshStartupStatus();
    } catch {
      // Ignore outside Tauri
    }

    flashSaved();
  };

  const handleSyncFromSettings = async () => {
    await handleSave();
    onSyncVndbNow();
  };

  const isM3e = themeKey === "m3e_dark" || themeKey === "m3e_light";

  return (
    <div className="settings-page">
      <h1 className="h1">{tr("Settings")}</h1>

      <div className="tabs settings-tabs-host">
        {/* Top-level 6 Tabs */}
        <div className="tab-bar" role="tablist">
          {MAIN_TABS.map((caption, idx) => (
            <button
              key={caption}
              type="button"
              role="tab"
              className="tab"
              data-selected={mainTab === idx ? "true" : "false"}
              aria-selected={mainTab === idx}
              onClick={() => setMainTab(idx)}
            >
              {tr(caption)}
            </button>
          ))}
        </div>

        {/* Tab Pane */}
        <div className="tab-pane settings-tab-pane">
          {/* ============ TAB 0: GENERAL ============ */}
          {mainTab === 0 && (
            <div className="settings-scroll-body">
              <div className="settings-field-group">
                <label className="settings-label">{tr("Discord Application ID")}</label>
                <div className="row" style={{ gap: 8, flexWrap: "nowrap" }}>
                  <input
                    type="text"
                    className="input"
                    style={{ flex: 1 }}
                    value={clientId}
                    placeholder={tr("Optional \u2014 required only for Discord Rich Presence")}
                    onChange={(e) => setClientId(e.target.value)}
                  />
                  <button
                    type="button"
                    className="btn"
                    onClick={() =>
                      setDialog({
                        title: tr("How to get ID?"),
                        message: tr(
                          "1. Open https://discord.com/developers/applications\n2. Click \u201cNew Application\u201d, enter a name (e.g. Hygger Presence), and create it\n3. Under \u201cGeneral Information\u201d, copy the Application ID\n4. Paste it here and click Save",
                        ),
                      })
                    }
                  >
                    {tr("How to get ID?")}
                  </button>
                </div>
                <div className="help">
                  {tr(
                    "Paste your Discord Application ID to display your game status on Discord. Playtime tracking and statistics still work if left blank.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 10 }}>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={closeToTray}
                    onChange={(e) => setCloseToTray(e.target.checked)}
                  />
                  <span>{tr("Minimize to system tray when closing the window")}</span>
                </label>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={startWindows}
                    onChange={(e) => setStartWindows(e.target.checked)}
                  />
                  <span>{tr("Launch automatically with Windows (minimized to tray)")}</span>
                </label>
                <div className="help selectable-text">{startupLabel}</div>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={debugLog}
                    onChange={(e) => setDebugLog(e.target.checked)}
                  />
                  <span>{tr("Debug mode \u2013 write presence_debug.log")}</span>
                </label>
                <div className="help">
                  {tr(
                    "Logs window focus and process-matching details to presence_debug.log for troubleshooting. Everything stays local on your PC.",
                  )}
                </div>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={autoFetchVndb}
                    onChange={(e) => setAutoFetchVndb(e.target.checked)}
                  />
                  <span>{tr("Refresh metadata & ratings when a game starts")}</span>
                </label>
                <div className="help">
                  {tr(
                    "Automatically updates title, developer, release year, and platform ratings once per launch. Requires an internet connection; failures are ignored.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="settings-label">{tr("Theme")}</label>
                <div className="row">
                  <select
                    className="select"
                    value={themeKey}
                    onWheel={(e) => e.currentTarget.blur()}
                    onChange={(e) => onThemeChange(normalizeThemeKey(e.target.value))}
                  >
                    {THEME_CHOICES.map(([key, label]) => (
                      <option key={key} value={key}>
                        {tr(label)}
                      </option>
                    ))}
                  </select>
                </div>

                {isM3e && (
                  <div className="row" style={{ gap: 6, marginTop: 6 }}>
                    <span>{tr("Accent color")}</span>
                    {M3E_SEED_PRESETS.map(([hx, lbl]) => (
                      <button
                        key={hx}
                        type="button"
                        className="m3e-swatch-pill"
                        data-active={m3eSeed.toLowerCase() === hx.toLowerCase() ? "true" : "false"}
                        style={{ background: hx }}
                        title={`${tr(lbl)} (${hx})`}
                        aria-label={tr(lbl)}
                        onClick={() => onSeedChange(hx)}
                      />
                    ))}
                    <button
                      type="button"
                      className="btn"
                      onClick={() => setShowColorPicker(true)}
                    >
                      {tr("Custom\u2026")}
                    </button>
                  </div>
                )}
                <div className="help">
                  {tr("Switches between Dark, Light, and Material 3 Expressive themes immediately.")}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="settings-label">{tr("Language")}</label>
                <div className="row" style={{ gap: 8 }}>
                  <select
                    className="select"
                    value={language}
                    onWheel={(e) => e.currentTarget.blur()}
                    onChange={(e) => void onLanguageChange(e.target.value)}
                  >
                    {languages.map((l) => (
                      <option key={l.code} value={l.code}>
                        {l.label}
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void onReloadTranslations()}
                  >
                    {tr("Reload translations")}
                  </button>
                </div>
                <div className="help">
                  {tr("Switches the interface language immediately \u2014 no restart needed.")}
                </div>
              </div>

              <div className="settings-field-group settings-font">
                <label className="settings-label" htmlFor="ui-font">{tr("Font")}</label>
                <select
                  id="ui-font"
                  className="select"
                  value={fontFamily}
                  onWheel={(e) => e.currentTarget.blur()}
                  onChange={(e) => setFontFamily(e.target.value)}
                >
                  {fontOptions}
                </select>
                <label className="checkbox-label" data-disabled={!fontFamily}>
                  <input
                    type="checkbox"
                    className="checkbox"
                    disabled={!fontFamily}
                    checked={fontApplyAll}
                    aria-describedby="font-hint"
                    onChange={(e) => setFontApplyAll(e.target.checked)}
                  />
                  <span>{tr("Also apply to English / Latin UI")}</span>
                </label>
                <div id="font-hint" className="help">
                  {tr("Leave unchecked to change only CJK text and keep English and numbers in Segoe UI.")}
                </div>
                <output
                  className="font-preview"
                  aria-label={tr("Font preview")}
                  style={{ fontFamily: fontStack(language, fontFamily, fontApplyAll) }}
                >
                  {tr("終のステラ · 繁體中文 / 简体中文 · Reading 12,345 chars/hr")}
                </output>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="settings-label">{tr("Library title")}</label>
                <div className="row" style={{ gap: 6 }}>
                  <button
                    type="button"
                    className="btn-segment"
                    data-checked={titleMode === "original" ? "true" : "false"}
                    onClick={() => handleTitleModeClick("original")}
                  >
                    {tr("Original title")}
                  </button>
                  <button
                    type="button"
                    className="btn-segment"
                    data-checked={titleMode === "romanized" ? "true" : "false"}
                    onClick={() => handleTitleModeClick("romanized")}
                  >
                    {tr("Romanised title")}
                  </button>
                </div>
                <div className="help">
                  {tr(
                    "Choose whether the Library displays original titles (e.g. Japanese) or romanized titles.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="settings-label">{tr("Idle after")}</label>
                <div className="row" style={{ gap: 6 }}>
                  <NumberInput
                    value={idleSeconds}
                    min={IDLE_SECONDS_MIN}
                    max={IDLE_SECONDS_MAX}
                    step={10}
                    suffix="s"
                    width={132}
                    ariaLabel={tr("Idle after")}
                    onChange={(v) => setIdleSeconds(v)}
                    onBlur={() => setIdleSeconds((v) => clampIdle(v))}
                  />
                </div>
                <div className="help">
                  {tr(
                    "Marks your status as Idle after this many seconds without keyboard or mouse input (10 s to 4 h). Idle time is excluded from your session, total playtime, and statistics.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={stopCountingFinished}
                    onChange={(e) => setStopCountingFinished(e.target.checked)}
                  />
                  <span>{tr("Stop counting time for Finished games")}</span>
                </label>
                <div className="help">
                  {tr(
                    "Games marked Finished will not record playtime or sessions. Discord Rich Presence still follows the Detection Presence toggle.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={mergeSessionsEnabled}
                    onChange={(e) => setMergeSessionsEnabled(e.target.checked)}
                  />
                  <span>{tr("Merge adjacent sessions visually")}</span>
                </label>
                <div className="row settings-inline-number" data-disabled={!mergeSessionsEnabled ? "true" : "false"}>
                  <span className="sub">{tr("Max gap (minutes)")}</span>
                  <NumberInput
                    value={mergeSessionsGap}
                    min={MERGE_GAP_MIN}
                    max={MERGE_GAP_MAX}
                    step={1}
                    suffix="m"
                    width={110}
                    disabled={!mergeSessionsEnabled}
                    ariaLabel={tr("Max gap (minutes)")}
                    onChange={(v) => setMergeSessionsGap(v)}
                    onBlur={() => setMergeSessionsGap((v) => clampMergeGap(v))}
                  />
                </div>
                <div className="help">
                  {tr(
                    "Visually combines back-to-back sessions of the same game separated by less than the gap (AFK gaps are never added). Actual database records and raw playtime are never modified.",
                  )}
                </div>
              </div>


              <div className="settings-field-group backup-section" style={{ marginTop: 20 }}>
                <label className="settings-label">{tr("Backup & Restore")}</label>
                <div className="help">
                  {backupStatus?.last_auto_backup
                    ? fmtTr(
                        tr("Last automatic daily backup: %s (%d / 5 snapshots kept)"),
                        backupStatus.last_auto_backup,
                        backupStatus.auto_backup_count,
                      )
                    : tr("Automatic daily backups keep the latest 5 snapshots in the backups folder.")}
                </div>
                <div className="row" style={{ gap: 8, marginTop: 4 }}>
                  <button
                    type="button"
                    className="btn-primary"
                    disabled={backupBusy}
                    onClick={() => void handleExportBackupZip()}
                  >
                    {tr("Export Backup (.zip)")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={backupBusy}
                    onClick={() => void handleRestoreBackupZip()}
                  >
                    {tr("Restore Backup (.zip)")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void invoke("backup_open_folder_cmd").catch(() => {})}
                  >
                    {tr("Open backups folder")}
                  </button>
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 18 }}>
                <label className="settings-label">{tr("Data files")}</label>
                <div className="help">
                  {fmtTr(
                    tr("Currently loaded: %d game(s), %d session(s)"),
                    summary.games,
                    summary.sessions,
                  )}
                </div>
                <div className="help selectable-text">
                  {tr(
                    "Your library, settings, and playtime history (games.json, config.json, stats.db) live in %APPDATA%\\HyggerPresence. To restore a backup, copy your files there and click Reload data.",
                  )}
                </div>
                <div className="row" style={{ gap: 8, marginTop: 4 }}>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleReloadData()}
                  >
                    {tr("Reload data")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleImportLegacy()}
                  >
                    {tr("Import 1.x data\u2026")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void invoke("open_data_folder_cmd").catch(() => {})}
                  >
                    {tr("Open data folder")}
                  </button>
                </div>
              </div>
            </div>
          )}

          {/* ============ TAB 1: PRESENCE (5 SUB-TABS) ============ */}
          {mainTab === 1 && (
            <div className="tabs sub-tabs settings-subtabs-host">
              <div className="tab-bar" role="tablist">
                {PRESENCE_TABS.map((caption, idx) => (
                  <button
                    key={caption}
                    type="button"
                    role="tab"
                    className="tab"
                    data-selected={presenceTab === idx ? "true" : "false"}
                    aria-selected={presenceTab === idx}
                    onClick={() => setPresenceTab(idx)}
                  >
                    {tr(caption)}
                  </button>
                ))}
              </div>

              <div className="tab-pane settings-subtab-pane">
                {/* Reading / Paused / Idle */}
                {presenceTab <= 2 &&
                  (() => {
                    const statusKey = PRESENCE_TABS[presenceTab] as
                      | "Reading"
                      | "Paused"
                      | "Idle";
                    const tpl = templates[statusKey];
                    const updateTpl = (patch: Partial<TemplateConfig>) => {
                      setTemplates((prev) => ({
                        ...prev,
                        [statusKey]: { ...prev[statusKey], ...patch },
                      }));
                    };
                    return (
                      <div className="settings-scroll-body">
                        <div className="settings-field-group">
                          <label className="settings-label">{tr("Title")}</label>
                          <input
                            type="text"
                            className="input"
                            value={tpl.name}
                            onChange={(e) => updateTpl({ name: e.target.value })}
                          />
                          <div className="help">
                            {tr("Top bold line on your Discord card (e.g. {title}).")}
                          </div>
                        </div>

                        <div className="settings-field-group" style={{ marginTop: 8 }}>
                          <div className="row" style={{ justifyContent: "space-between" }}>
                            <label className="settings-label">{tr("Line 1")}</label>
                            <label className="checkbox-label">
                              <input
                                type="checkbox"
                                className="checkbox"
                                checked={tpl.details_enabled !== false}
                                onChange={(e) =>
                                  updateTpl({ details_enabled: e.target.checked })
                                }
                              />
                              <span>{tr("show")}</span>
                            </label>
                          </div>
                          <input
                            type="text"
                            className="input"
                            disabled={tpl.details_enabled === false}
                            value={tpl.details}
                            onChange={(e) => updateTpl({ details: e.target.value })}
                          />
                          <div className="help">
                            {tr("Second line on the card (e.g. {developer} | {year}).")}
                          </div>
                        </div>

                        <div className="settings-field-group" style={{ marginTop: 8 }}>
                          <div className="row" style={{ justifyContent: "space-between" }}>
                            <label className="settings-label">{tr("Line 2")}</label>
                            <label className="checkbox-label">
                              <input
                                type="checkbox"
                                className="checkbox"
                                checked={tpl.state_enabled !== false}
                                onChange={(e) => updateTpl({ state_enabled: e.target.checked })}
                              />
                              <span>{tr("show")}</span>
                            </label>
                          </div>
                          <input
                            type="text"
                            className="input"
                            disabled={tpl.state_enabled === false}
                            value={tpl.state}
                            onChange={(e) => updateTpl({ state: e.target.value })}
                          />
                          <div className="help">
                            {tr("Third line on the card (e.g. {status} \u2022 Total {total_time}).")}
                          </div>
                        </div>

                        <div style={{ marginTop: 10 }}>
                          <button
                            type="button"
                            className="btn"
                            style={{width:"100%"}}
                            onClick={() => resetStatusTemplate(statusKey)}
                          >
                            {fmtTr(tr("Reset \u201c%s\u201d to default"), tr(statusKey))}
                          </button>
                        </div>
                      </div>
                    );
                  })()}

                {/* Advanced */}
                {presenceTab === 3 && (
                  <div className="settings-scroll-body">
                    <div className="settings-field-group">
                      <label className="settings-label">{tr("Large image")}</label>
                      <div className="row" style={{ gap: 8, flexWrap: "nowrap" }}>
                        <select
                          className="select"
                          value={largeMode}
                          onWheel={(e) => e.currentTarget.blur()}
                          onChange={(e) =>
                            setLargeMode(e.target.value === "custom" ? "custom" : "vndb")
                          }
                        >
                          <option value="vndb">{tr("Game cover")}</option>
                          <option value="custom">{tr("Custom")}</option>
                        </select>
                        <input
                          type="text"
                          className="input"
                          style={{ flex: 1 }}
                          disabled={largeMode !== "custom"}
                          placeholder={tr("Discord asset / https://\u2026")}
                          value={customLarge}
                          onChange={(e) => setCustomLarge(e.target.value)}
                        />
                      </div>
                      <div className="help">
                        {largeMode === "custom"
                          ? tr("Discord asset key or an https:// image URL.")
                          : tr("Discord uses your 1:1 crop or the VNDB cover if available.")}
                      </div>

                      <label className="settings-label" style={{ marginTop: 4 }}>
                        {tr("Large image hover text")}
                      </label>
                      <input
                        type="text"
                        className="input"
                        value={largeText}
                        onChange={(e) => setLargeText(e.target.value)}
                      />
                      <div className="help">
                        {tr(
                          "Displayed when hovering over the large image. Supports all variables, such as {title} or {bangumi_rating}.",
                        )}
                      </div>
                    </div>

                    <div className="settings-field-group" style={{ marginTop: 10 }}>
                      <label className="settings-label">{tr("Small image")}</label>
                      <div className="row" style={{ gap: 8, flexWrap: "nowrap" }}>
                        <select
                          className="select"
                          value={smallMode}
                          onWheel={(e) => e.currentTarget.blur()}
                          onChange={(e) =>
                            setSmallMode(e.target.value === "custom" ? "custom" : "none")
                          }
                        >
                          <option value="none">{tr("None")}</option>
                          <option value="custom">{tr("Custom")}</option>
                        </select>
                        <input
                          type="text"
                          className="input"
                          style={{ flex: 1 }}
                          disabled={smallMode !== "custom"}
                          placeholder="https://…"
                          value={customSmall}
                          onChange={(e) => setCustomSmall(e.target.value)}
                        />
                      </div>

                      <label className="settings-label" style={{ marginTop: 4 }}>
                        {tr("Small image hover text")}
                      </label>
                      <input
                        type="text"
                        className="input"
                        disabled={smallMode !== "custom"}
                        placeholder="{romanized_title}"
                        value={smallText}
                        onChange={(e) => setSmallText(e.target.value)}
                      />
                      <div className="help">
                        {tr(
                          "Disabled while Small image is set to None. Hover text supports all variables and can be previewed on the Detection page.",
                        )}
                      </div>
                    </div>

                    <div className="settings-field-group" style={{ marginTop: 10 }}>
                      <label className="checkbox-label">
                        <input
                          type="checkbox"
                          className="checkbox"
                          checked={showTimer}
                          onChange={(e) => setShowTimer(e.target.checked)}
                        />
                        <span>{tr("Show the elapsed timer while Reading")}</span>
                      </label>

                      <label className="checkbox-label">
                        <input
                          type="checkbox"
                          className="checkbox"
                          checked={buttonEnabled}
                          onChange={(e) => setButtonEnabled(e.target.checked)}
                        />
                        <span>{tr("Show a button under the presence")}</span>
                      </label>

                      <label className="settings-label">{tr("Button label")}</label>
                      <input
                        type="text"
                        className="input"
                        disabled={!buttonEnabled}
                        value={buttonLabel}
                        onChange={(e) => setButtonLabel(e.target.value)}
                      />

                      <label className="settings-label">{tr("Button URL")}</label>
                      <input
                        type="text"
                        className="input"
                        disabled={!buttonEnabled}
                        value={buttonUrl}
                        onChange={(e) => setButtonUrl(e.target.value)}
                      />
                      <div className="help">
                        {tr(
                          "Shown as a clickable button at the bottom of your Discord card. {vndb} is replaced with the VNDB ID (e.g. v2002).",
                        )}
                      </div>
                    </div>

                    <div className="settings-field-group" style={{ marginTop: 10 }}>
                      <label className="settings-label">{tr("Time formats")}</label>
                      <label className="sub">{tr("Session time")}</label>
                      <input
                        type="text"
                        className="input"
                        value={sessionFmt}
                        onChange={(e) => setSessionFmt(e.target.value)}
                      />
                      <label className="sub">{tr("Total time")}</label>
                      <input
                        type="text"
                        className="input"
                        value={totalFmt}
                        onChange={(e) => setTotalFmt(e.target.value)}
                      />
                      <div className="row" style={{ gap: 6, marginTop: 4 }}>
                        {FORMAT_PRESETS.map(([lbl, fmt]) => (
                          <button
                            key={lbl}
                            type="button"
                            className="btn"
                            onClick={() => {
                              setSessionFmt(fmt);
                              setTotalFmt(fmt);
                            }}
                          >
                            {lbl}
                          </button>
                        ))}
                      </div>
                      <div className="help" style={{ whiteSpace: "pre-line" }}>
                        {tr(
                          "Tokens: {h} {m} {s} (no leading zero), {hh} {mm} {ss} (zero-padded), {h:} {mm}:{ss} (with colons).\nConditionals: {h?}\u2026{/h} renders only if hours > 0; {!h}\u2026{/!h} only if hours == 0 (works for m and s too).",
                        )}
                      </div>
                    </div>

                    <div className="settings-field-group" style={{ marginTop: 10 }}>
                      <label className="settings-label">
                        {tr("Variables available in every line")}
                      </label>
                      <div className="help" style={{ fontFamily: "var(--font-mono)" }}>
                        {"{title}  {romanized_title}  {developer}  {year}  {status}  {session_time}  {total_time}  {rating_average}  {rating_weighted}  {vndb_rank}  {vndb_popularity}  {bangumi_rating}  {bangumi_rank}  {egs_median}  {egs_average}  {egs_rank}  {vndb_user_vote}  {vndb_label}  {vndb}"}
                      </div>
                      <div style={{ marginTop: 6 }}>
                        <button
                          type="button"
                          className="btn"
                          onClick={resetPresenceDefaults}
                        >
                          {tr("Reset presence settings to default")}
                        </button>
                      </div>
                    </div>
                  </div>
                )}

                {/* Variables (all 19 click-to-copy pills) */}
                {presenceTab === 4 && (
                  <div className="settings-scroll-body">
                    {VARIABLES_LIST.map(([token, desc]) => {
                      const translated = tr(desc);
                      const parts = translated.split("\u2013");
                      const explanation =
                        parts.length > 1 ? parts.slice(1).join("\u2013").trim() : translated;
                      const isCopied = copiedToken === token;
                      return (
                        <div key={token} className="var-row">
                          <button
                            type="button"
                            className="pill var-pill-btn"
                            title={tr("Click to copy")}
                            onClick={() => copyVariableToken(token)}
                          >
                            {token}
                          </button>
                          <span
                            className="var-tick"
                            style={{ visibility: isCopied ? "visible" : "hidden" }}
                          >
                            &#10003;
                          </span>
                          <span className="var-desc">{explanation}</span>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </div>
          )}

          {/* ============ TAB 2: VNDB & RATINGS ============ */}
          {mainTab === 2 && (
            <div className="settings-scroll-body">
              <div className="settings-field-group" data-provider="vndb">
                <label className="settings-label">{tr("VNDB API token (optional)")}</label>
                <div className="row settings-token-row">
                  <input
                    type={showToken ? "text" : "password"}
                    className="input settings-token-input"
                    value={vndbToken}
                    placeholder={tr("Optional \u2014 paste your personal VNDB token")}
                    onChange={(e) => {
                      setVndbToken(e.target.value);
                      setTokenErrorMsg("");
                    }}
                  />
                  <button
                    type="button"
                    className="btn"
                    aria-pressed={showToken}
                    onClick={() => setShowToken((s) => !s)}
                  >
                    {tr("Show")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={verifyingToken}
                    onClick={() => void handleVerifyToken()}
                  >
                    {verifyingToken ? tr("Checking\u2026") : tr("Verify")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => setTokenGuide("vndb")}
                  >
                    {tr("How to get a token?")}
                  </button>
                </div>
                <div className="help" data-error={tokenErrorMsg ? "true" : undefined}>
                  {tokenStatusText}
                </div>
                <div className="help">
                  {tr(
                    "Your token is stored locally in config.json and only sent to api.vndb.org. Every feature below is optional and can be toggled on or off independently.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" data-provider="bangumi" style={{ marginTop: 12 }}>
                <label className="settings-label">{tr("Bangumi access token (optional)")}</label>
                <div className="row settings-token-row">
                  <input
                    type={showBangumiToken ? "text" : "password"}
                    className="input settings-token-input"
                    value={bangumiToken}
                    placeholder={tr("Optional \u2014 paste your Bangumi personal access token")}
                    onChange={(e) => {
                      setBangumiToken(e.target.value);
                      setBangumiTokenError("");
                    }}
                  />
                  <button
                    type="button"
                    className="btn"
                    aria-pressed={showBangumiToken}
                    onClick={() => setShowBangumiToken((s) => !s)}
                  >
                    {tr("Show")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={verifyingBangumiToken}
                    onClick={() => void handleVerifyBangumiToken()}
                  >
                    {verifyingBangumiToken ? tr("Checking\u2026") : tr("Verify")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => setTokenGuide("bangumi")}
                  >
                    {tr("How to get a token?")}
                  </button>
                </div>
                <div className="help" data-error={bangumiTokenError ? "true" : undefined}>
                  {bangumiStatusText}
                </div>
                <div className="help">
                  {renderRichTemplate(
                    tr(
                      "Optional \u2014 enables R18 / NSFW visual novel ratings from Bangumi. Only read-only {scope} is needed. Stored locally in config.json and only sent to api.bgm.tv.",
                    ),
                    { scope: <ScopeChip>read:user</ScopeChip> },
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 12 }}>
                <label className="settings-label">{tr("VNDB features (optional)")}</label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={vndbSearch}
                    onChange={(e) => setVndbSearch(e.target.checked)}
                  />
                  <span>{tr("Enable VNDB title search when adding or editing games")}</span>
                </label>
                <div className="help">
                  {tr(
                    "Search VNDB by game name right inside Add Game and Edit Game instead of pasting a URL or ID manually.",
                  )}
                </div>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={vndbSync}
                    onChange={(e) => setVndbSync(e.target.checked)}
                  />
                  <span>
                    {tr("Enable VNDB library sync (show every game from your VNDB list)")}
                  </span>
                </label>
                <div className="help">
                  {tr(
                    "Requires a token with listread permission. Games on your VNDB list without a local .exe appear as unlinked entries until you attach an executable.",
                  )}
                </div>

                <div className="row" style={{ paddingLeft: 22, gap: 10 }}>
                  <span>{tr("Sync labels:")}</span>
                  {SYNC_LABEL_ITEMS.map(([lid, lname]) => {
                    const checked = syncLabels.includes(lid);
                    return (
                      <label
                        key={lid}
                        className="checkbox-label"
                        data-disabled={!vndbSync ? "true" : "false"}
                      >
                        <input
                          type="checkbox"
                          className="checkbox"
                          disabled={!vndbSync}
                          checked={checked}
                          onChange={(e) => {
                            setSyncLabels((prev) =>
                              e.target.checked
                                ? Array.from(new Set([...prev, lid]))
                                : prev.filter((x) => x !== lid),
                            );
                          }}
                        />
                        <span>{tr(lname)}</span>
                      </label>
                    );
                  })}
                </div>
                <div className="help">
                  {tr("Leave all unchecked to sync every game on your VNDB list.")}
                </div>

                <div className="row" style={{ paddingLeft: 22, gap: 10 }}>
                  <label
                    className="checkbox-label"
                    data-disabled={!vndbSync ? "true" : "false"}
                  >
                    <input
                      type="checkbox"
                      className="checkbox"
                      disabled={!vndbSync}
                      checked={autoSyncStart}
                      onChange={(e) => setAutoSyncStart(e.target.checked)}
                    />
                    <span>{tr("Auto-sync VNDB list when the app starts")}</span>
                  </label>
                  <button
                    type="button"
                    className="btn"
                    disabled={!vndbSync}
                    onClick={() => void handleSyncFromSettings()}
                  >
                    {tr("Sync now")}
                  </button>
                </div>

                <label className="checkbox-label" style={{ marginTop: 6 }}>
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={autoMarkPlaying}
                    onChange={(e) => setAutoMarkPlaying(e.target.checked)}
                  />
                  <span>
                    {tr("Automatically mark a game as \u201cPlaying\u201d on VNDB when launched")}
                  </span>
                </label>
                <div className="help">
                  {tr(
                    "Requires a token with listwrite permission. Only updates titles not yet marked Playing or Finished, so replays keep your Finished status.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 14 }}>
                <label className="settings-label">{tr("Platform ratings & rankings")}</label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={rateVndbRank}
                    onChange={(e) => setRateVndbRank(e.target.checked)}
                  />
                  <span>{tr("Fetch VNDB rating rank and popularity rank")}</span>
                </label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={rateBangumi}
                    onChange={(e) => setRateBangumi(e.target.checked)}
                  />
                  <span>{tr("Fetch Bangumi (bgm.tv) rating and rank")}</span>
                </label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={rateEgs}
                    onChange={(e) => setRateEgs(e.target.checked)}
                  />
                  <span>{tr("Fetch ErogameScape median, average, and rank")}</span>
                </label>
                <div className="help">
                  {tr(
                    "ErogameScape is open to overseas users globally, though it is behind Cloudflare protection. If Cloudflare blocks automated requests or the site is unreachable, it displays N/A automatically.",
                  )}
                </div>
              </div>
            </div>
          )}

          {/* ============ TAB 3: LAUNCHERS ============ */}
          {mainTab === 3 && (
            <div className="settings-launchers-body">
              <div className="library-table-wrap" ref={launchersScrollRef} style={{ flex: 1 }}>
                <table className="table">
                  <thead>
                    <tr>
                      <th>{tr("Launcher")}</th>
                    </tr>
                  </thead>
                  <tbody ref={launcherReorder.containerRef as React.RefObject<HTMLTableSectionElement>}>
                    {launchers.map((l, idx) => {
                      const detail = l.le_path || l.galfc_path || l.command || "";
                      const tip = `${l.name || ""}\n${(l.type || "").toUpperCase()}\n${detail}`;
                      return (
                        <tr
                          key={`${l.name}-${idx}`}
                          className="draggable-row"
                          data-reorder-idx={idx}
                          data-selected={selectedLauncherIdx === idx ? "true" : "false"}
                          data-dragging={launcherReorder.dragState?.fromIndex === idx ? "true" : "false"}
                          data-settled={launcherReorder.settledIdx === idx ? "true" : undefined}
                          style={launcherReorder.getItemStyle(idx)}
                          onClick={() => setSelectedLauncherIdx(idx)}
                          onDoubleClick={() => {
                            setSelectedLauncherIdx(idx);
                            setLauncherModal({
                              kind: l.type || "custom",
                              editIndex: idx,
                              entry: l,
                            });
                          }}
                          onPointerDown={(e) => launcherReorder.startDrag(idx, e)}
                        >
                          <td title={tip}>{l.name || ""}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>

              <div className="help">
                {tr(
                  "Configured launchers appear under the Start \u25be menu in the Library. Locale Emulator profiles are imported from LEConfig.xml next to LEProc.exe.",
                )}
              </div>

              <div className="row" style={{ gap: 8 }}>
                <button
                  ref={addLauncherBtnRef}
                  type="button"
                  className="btn"
                  onClick={openAddLauncherMenu}
                >
                  <span>{tr("Add\u2026")}</span>
                  <span style={{ fontSize: "7.5pt", opacity: 0.85 }}>&#9662;</span>
                </button>
                <button type="button" className="btn" onClick={handleEditLauncher}>
                  {tr("Edit\u2026")}
                </button>
                <button type="button" className="btn" onClick={handleRemoveLauncher}>
                  {tr("Remove")}
                </button>
              </div>
            </div>
          )}

          {/* ============ TAB 4: UPDATES ============ */}
          {mainTab === 4 && (
            <UpdateCards checkApp={handleCheckUpdates} installApp={() => void handleInstallUpdate()}
              downloading={downloadingUpdate}>
              {updateNotes && (
                <div className="help selectable-text" style={{ whiteSpace: "pre-wrap", marginTop: 4 }}>
                  {updateNotes}
                </div>
              )}

              {updatePercent !== null && (
                <div className="progress" style={{ maxWidth: 420, height: 16 }}>
                  {updatePercent >= 0 ? (
                    <div
                      className="progress-chunk"
                      style={{ width: `${Math.min(100, updatePercent)}%` }}
                    />
                  ) : (
                    <div className="progress-chunk progress-indeterminate" />
                  )}
                </div>
              )}

            </UpdateCards>
          )}

          {/* ============ TAB 5: SCREENSHOTS ============ */}
          {mainTab === 5 && (
            <div className="settings-scroll-body">
              <div className="settings-field-group" data-section="screenshot-folder">
                <label className="settings-label" htmlFor="shot-folder-input">
                  {tr("Screenshot folder")}
                </label>
                <div className="row" style={{ gap: 8, flexWrap: "nowrap" }}>
                  <input
                    id="shot-folder-input"
                    type="text"
                    className="input"
                    style={{ flex: 1, minWidth: 0 }}
                    value={shotPath}
                    placeholder={shotDir || ""}
                    onChange={(e) => {
                      const val = e.target.value;
                      shotDirtyRef.current = true;
                      shotDraftRef.current = {
                        ...shotDraftRef.current,
                        path: normalizeShotPath(val),
                      };
                      setShotPath(val);
                    }}
                    onBlur={(e) => {
                      const clean = normalizeShotPath(e.currentTarget.value);
                      if (clean !== shotPath) {
                        setShotPath(clean);
                      }
                      shotDraftRef.current = { ...shotDraftRef.current, path: clean };
                      const nextTarget = e.relatedTarget as HTMLElement | null;
                      if (nextTarget?.closest(".settings-save-bar")) {
                        return;
                      }
                      const persisted = normalizeShotPath(configRef.current.screenshot?.path);
                      if (clean !== persisted) {
                        void updateShotOption({ path: clean });
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void pickShotFolder()}
                  >
                    {tr("Browse\u2026")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    title={tr("Reset to default")}
                    disabled={!shotPath.trim()}
                    onClick={() => void resetShotFolder()}
                  >
                    {tr("Reset")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleOpenShotFolder()}
                  >
                    {tr("Open folder")}
                  </button>
                </div>
                <div className="help">
                  {tr("One folder per game, named after the title.")}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 10 }}>
                <label className="settings-label">{tr("Hotkey")}</label>
                <div className="row" style={{ gap: 8, flexWrap: "nowrap" }}>
                  <span>{tr("Capture the game")}</span>
                  <div style={{ flex: 1 }} />
                  <input
                    type="text"
                    className="input"
                    style={{ flex: 1, maxWidth: 260 }}
                    readOnly
                    value={shotHotkey}
                    placeholder={tr("Not set")}
                  />
                  <button
                    type="button"
                    className="btn"
                    onClick={() => setShowHotkeyDialog(true)}
                  >
                    {tr("Set\u2026")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void applyHotkey("")}
                  >
                    {tr("Clear")}
                  </button>
                </div>
                <div className="help">
                  {tr(
                    "Click Set\u2026 and press your desired key combination. The hotkey only captures while the detected game is in focus, so it will not interfere elsewhere.",
                  )}
                </div>
                <div className="help">
                  {tr(
                    "If Magpie is upscaling the game, the upscaled window is captured automatically.",
                  )}
                </div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 12 }}>
                <label className="settings-label">{tr("Sound")}</label>
                <div className="row" style={{ gap: 8, flexWrap: "nowrap" }}>
                  <input
                    type="text"
                    className="input"
                    style={{ flex: 1 }}
                    readOnly
                    value={shotSound}
                    placeholder={tr("System default")}
                  />
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void pickShotSound()}
                  >
                    {tr("Choose\u2026")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() =>
                      void invoke("screenshot_play_sound_cmd", {
                        soundPath: shotSound || null,
                      }).catch(() => {})
                    }
                  >
                    {tr("Test")}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      setShotSound("");
                      void updateShotOption({ sound: "" });
                    }}
                  >
                    {tr("Clear")}
                  </button>
                </div>
                <div className="help">{tr("WAV file played after each screenshot.")}</div>
              </div>

              <div className="settings-field-group" style={{ marginTop: 12 }}>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={shotTrim}
                    onChange={(e) => {
                      setShotTrim(e.target.checked);
                      void updateShotOption({ trim_bars: e.target.checked });
                    }}
                  />
                  <span>{tr("Trim black bars left and right")}</span>
                </label>
                <div className="help">
                  {tr("Useful for upscalers that add bars to keep the original aspect ratio.")}
                </div>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={shotCopy}
                    onChange={(e) => {
                      setShotCopy(e.target.checked);
                      void updateShotOption({ copy_clipboard: e.target.checked });
                    }}
                  />
                  <span>{tr("Copy the screenshot to the clipboard")}</span>
                </label>
                <div className="help">
                  {tr("Paste straight into Discord or an image editor.")}
                </div>

                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    className="checkbox"
                    checked={shotHideCursor}
                    onChange={(e) => {
                      setShotHideCursor(e.target.checked);
                      void updateShotOption({ hide_cursor: e.target.checked });
                    }}
                  />
                  <span>{tr("Hide cursor when taking screenshots")}</span>
                </label>
                <div className="help">
                  {tr(
                    "Parks the pointer at the edge for ~35 ms during capture so software and Magpie cursors stay out of the frame.",
                  )}
                </div>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Bottom Save Bar */}
      <div className="settings-save-bar">
        <button type="button" className="btn-primary" onClick={() => void handleSave()}>
          {tr("Save")}
        </button>
        {savedFlash && <span className="settings-saved-flash">{tr("Saved")}</span>}
      </div>

      {/* Floating Menu & Dialogs */}
      {addLauncherMenu && (
        <ContextMenu
          x={addLauncherMenu.x}
          y={addLauncherMenu.y}
          items={addLauncherMenu.items}
          onClose={() => setAddLauncherMenu(null)}
        />
      )}

      {dialog && <MessageDialog dialog={dialog} onClose={() => setDialog(null)} />}

      {tokenGuide === "vndb" && (
        <TokenGuideDialog
          provider="vndb"
          title={tr("How to get a VNDB API token?")}
          steps={[
            {
              content: renderRichTemplate(
                tr("Log in to VNDB and open your token page: {link} (Profile \u2192 Applications)."),
                { link: <ExternalGuideLink href="https://vndb.org/u/tokens" /> },
              ),
            },
            {
              content: renderRichTemplate(
                tr("Click \u201cCreate new token\u201d and give it a label (e.g., {label})."),
                { label: <ScopeChip>HyggerPresence</ScopeChip> },
              ),
            },
            {
              content: renderRichTemplate(
                tr(
                  "Tick {listread} (to sync your VNDB library) and optionally {listwrite} (to auto-mark games as Playing and edit votes/lists).",
                ),
                {
                  listread: <ScopeChip>listread</ScopeChip>,
                  listwrite: <ScopeChip>listwrite</ScopeChip>,
                },
              ),
            },
            {
              content: tr("Copy the token, paste it into the field above, and click Verify."),
            },
          ]}
          onClose={() => setTokenGuide(null)}
        />
      )}

      {tokenGuide === "bangumi" && (
        <TokenGuideDialog
          provider="bangumi"
          title={tr("How to get a Bangumi access token?")}
          steps={[
            {
              content: renderRichTemplate(
                tr("Log in to Bangumi and open the Personal Access Token page: {link}."),
                {
                  link: (
                    <ExternalGuideLink href="https://next.bgm.tv/demo/access-token/create" />
                  ),
                },
              ),
            },
            {
              content: renderRichTemplate(
                tr("Enter a name (e.g., {label}) and choose an expiration period (e.g., {days})."),
                {
                  label: <ScopeChip>HyggerPresence</ScopeChip>,
                  days: <ScopeChip>{tr("365 days")}</ScopeChip>,
                },
              ),
            },
            {
              content: renderRichTemplate(
                tr(
                  "Tick only {read_user} (read-only \u2014 used to verify your account and unlock R18/NSFW game ratings; leave all {write_scopes} scopes unchecked) and click Submit.",
                ),
                {
                  read_user: <ScopeChip>read:user</ScopeChip>,
                  write_scopes: <ScopeChip>write:*</ScopeChip>,
                },
              ),
            },
            {
              content: tr(
                "Copy the generated token immediately (shown once), paste it into the field above, and click Verify.",
              ),
            },
          ]}
          tip={renderRichTemplate(
            tr(
              "Tip: After saving your token, run {action} (or Force refresh) in Library to backfill any previously N/A R18 titles.",
            ),
            {
              action: (
                <strong>
                  {tr("Fetch info & ratings")} {"\u2192"} {tr("Bangumi only")}
                </strong>
              ),
            },
          )}
          onClose={() => setTokenGuide(null)}
        />
      )}

      {showColorPicker && (
        <ColorPickerDialog
          initialHex={m3eSeed}
          allowReset={m3eSeed.toLowerCase() !== M3E_SEED_DEFAULT}
          onApply={(hex) => onSeedChange(hex)}
          onReset={() => onSeedChange(M3E_SEED_DEFAULT)}
          onClose={() => setShowColorPicker(false)}
        />
      )}

      {showHotkeyDialog && (
        <HotkeyDialog
          current={shotHotkey}
          onSave={(spec) => void applyHotkey(spec)}
          onClose={() => setShowHotkeyDialog(false)}
        />
      )}

      {showLeDialog && (
        <LeProfilesDialog
          existing={launchers}
          onAdd={(entries) => {
            if (entries.length === 0) {
              setDialog({
                title: tr("Launchers"),
                message: tr("Those profiles are already added."),
              });
              return;
            }
            void commitLaunchers([...launchers, ...entries]);
          }}
          onClose={() => setShowLeDialog(false)}
        />
      )}

      {launcherModal && (
        <LauncherDialog
          launcher={launcherModal.entry}
          kind={launcherModal.kind}
          onSave={(entry) => {
            if (launcherModal.editIndex !== null) {
              const next = launchers.map((l, i) =>
                i === launcherModal.editIndex ? entry : l,
              );
              void commitLaunchers(next);
            } else {
              void commitLaunchers([...launchers, entry]);
            }
          }}
          onClose={() => setLauncherModal(null)}
        />
      )}

      {updateReadyVersion !== null && (
        <MessageDialog
          dialog={{
            title: tr("Update ready"),
            message: updateReadyVersion
              ? fmtTr(tr("Version %s has been downloaded."), updateReadyVersion)
              : tr("The new version has been downloaded."),
            detail: tr(
              "Restart now to install it, or choose Later and it is installed the next time you close Hygger Presence.",
            ),
            kind: "confirm",
            confirmLabel: tr("Restart now"),
            cancelLabel: tr("Later"),
            onConfirm: () => {
              setUpdateNotes(tr("Restarting to finish the update\u2026"));
              onRestartForUpdate();
            },
            onCancel: () => {
              setUpdateNotes(
                tr("The update will be installed when you close Hygger Presence."),
              );
              onPendingUpdateReady(updateReadyVersion);
            },
          }}
          onClose={() => setUpdateReadyVersion(null)}
        />
      )}
    </div>
  );
});
