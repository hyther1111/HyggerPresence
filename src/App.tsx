import { memo, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { emit, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { fontStack } from "./lib/fonts";
import { preferences, type Component, type Preferences } from "./lib/updates";
import { ToolBanner, ToolUpdates, useToolChecks } from "./components/ToolUpdates";
import { Sidebar as SidebarView } from "./components/Sidebar";
import { StatusBar as StatusBarView } from "./components/StatusBar";
import { TitleBar as TitleBarView } from "./components/TitleBar";
import { useI18n } from "./i18n";
import { StatsPage as StatsView } from "./pages/StatsPage";
import { ScreenshotsPage as ScreenshotsView } from "./pages/ScreenshotsPage";
import { TextHookPage as TextHookView } from "./pages/TextHookPage";
import { fmtTr, gameIdentityKey, isSameGame } from "./lib/format";
import { PlaybackClock } from "./lib/playback";
import { DetectionPage as DetectionView } from "./pages/DetectionPage";
import { LibraryPage as LibraryView, type LibraryPageHandle } from "./pages/LibraryPage";
import { SettingsPage as SettingsView, type SettingsPageHandle } from "./pages/SettingsPage";
import {
  applyThemeToDocument,
  M3E_SEED_DEFAULT,
  normalizeThemeKey,
  parseHexColor,
  resolveThemePalette,
  type ThemeKey,
} from "./theme";
import type {
  AppConfig,
  AppInfo,
  DataSummary,
  EngineStateSnapshot,
  GameEntry,
  NavIndex,
} from "./types";

const Sidebar = memo(SidebarView);
const TitleBar = memo(TitleBarView);
const StatusBar = memo(StatusBarView);
const keepInactive = <P extends { active: boolean }>(prev: P, next: P) => {
  if (!prev.active && !next.active) return true;
  const keys = Object.keys(next) as (keyof P)[];
  if (keys.length !== Object.keys(prev).length) return false;
  for (const k of keys) {
    if (!Object.is(prev[k], next[k])) return false;
  }
  return true;
};
const StatsPage = memo(StatsView, keepInactive);
const ScreenshotsPage = memo(ScreenshotsView, keepInactive);
const TextHookPage = memo(TextHookView);
const DetectionPage = memo(DetectionView, keepInactive);
const LibraryPage = memo(LibraryView);
const SettingsPage = memo(SettingsView);

interface ReloadDataResult {
  config: AppConfig;
  games: GameEntry[];
  summary: DataSummary;
  engine_state: EngineStateSnapshot;
}

export default function App() {
  const { tr, language, setLanguage, reloadTranslations } = useI18n();

  const [config, setConfig] = useState<AppConfig>({});
  const appFont = useMemo(
    () => fontStack(language, config.ui?.font_family, config.ui?.font_apply_all),
    [language, config.ui?.font_family, config.ui?.font_apply_all],
  );
  useLayoutEffect(() => {
    document.documentElement.style.setProperty("--app-font", appFont);
    void emit("config://font", appFont).catch(() => {});
  }, [appFont]);

  const [themeKey, setThemeKey] = useState<ThemeKey>("dark");
  const [m3eSeed, setM3eSeed] = useState<string>(M3E_SEED_DEFAULT);
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(false);
  const [activeTab, setActiveTab] = useState<NavIndex>(0);
  // Switch visible panels immediately. Defer their refresh effects and timers.
  const refreshTab = useDeferredValue(activeTab);
  const [maximized, setMaximized] = useState<boolean>(false);

  const [appInfo, setAppInfo] = useState<AppInfo | null>(null);
  const [summary, setSummary] = useState<DataSummary>({ games: 0, sessions: 0 });
  const [games, setGames] = useState<GameEntry[]>([]);
  const [engineState, applyEngineState] = useState<EngineStateSnapshot | null>(null);
  const lastSeqRef = useRef<number>(0);
  const setEngineState = useCallback((next: EngineStateSnapshot) => {
    // An older command reply may arrive after a newer status event.
    if (next.sequence < lastSeqRef.current) return;
    lastSeqRef.current = next.sequence;
    applyEngineState(next);
    // Keep the React games list's persisted total_seconds synchronized whenever Rust banks a segment
    // so subsequent UI save_games_cmd calls never overwrite live playtime with stale totals.
    const snapGame = next.game;
    if (snapGame && typeof snapGame.total_seconds === "number") {
      const bankedTotal = snapGame.total_seconds;
      setGames((prev) => {
        const idx = prev.findIndex((g) => isSameGame(g, snapGame));
        if (idx < 0) return prev;
        const curTotal = Number(prev[idx].total_seconds) || 0;
        if (Math.abs(curTotal - bankedTotal) < 0.01) return prev;
        const copy = prev.slice();
        copy[idx] = { ...copy[idx], total_seconds: bankedTotal };
        return copy;
      });
    }
  }, []);
  const [shotDir, setShotDir] = useState<string>("");

  const [readyHint, setUpdateHint] = useState<string>("");
  const [manualPending, setPendingUpdate] = useState<boolean>(false);
  const [flashMessage, setFlashMessage] = useState<string | null>(null);

  const flashTimerRef = useRef<number | null>(null);
  const trRef = useRef(tr);
  trRef.current = tr;
  const lastTextHookSettingsJsonRef = useRef<string>("");
  const configRef = useRef<AppConfig>(config);
  configRef.current = config;
  const libraryRef = useRef<LibraryPageHandle | null>(null);
  const settingsRef = useRef<SettingsPageHandle | null>(null);

  const palette = useMemo(() => resolveThemePalette(themeKey, m3eSeed), [themeKey, m3eSeed]);

  // Apply CSS Custom Properties & sync Win32 DWM dark mode whenever palette changes
  useEffect(() => {
    applyThemeToDocument(palette);
    void invoke("winframe_set_dark_mode_cmd", { dark: palette.dark }).catch(() => {});
  }, [palette]);

  // Disable native WebView2 browser context menu globally while letting custom menus work
  useEffect(() => {
    const suppressNativeContextMenu = (e: MouseEvent) => {
      e.preventDefault();
    };
    document.addEventListener("contextmenu", suppressNativeContextMenu);
    return () => document.removeEventListener("contextmenu", suppressNativeContextMenu);
  }, []);

  useEffect(() => () => {
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
  }, []);

  const flashStatus = useCallback((message: string, seconds = 2.5) => {
    if (flashTimerRef.current !== null) {
      window.clearTimeout(flashTimerRef.current);
    }
    setFlashMessage(message);
    flashTimerRef.current = window.setTimeout(
      () => {
        setFlashMessage(null);
        flashTimerRef.current = null;
      },
      Math.round(seconds * 1000),
    );
  }, []);

  const saveUpdate = useCallback((key: Component, patch: Partial<Preferences>) => {
    const cfg = configRef.current;
    const previous = preferences(cfg, key);
    const value = { ...previous, ...patch };
    const apply = (p: Preferences) => {
      const current = configRef.current;
      configRef.current = { ...current, updates: { ...current.updates, [key]: p } };
      setConfig(configRef.current);
    };
    apply(value);
    void invoke("update_config_section_cmd", { section: "updates", values: { [key]: value } })
      .catch(() => {
        if (configRef.current.updates?.[key] === value) apply(previous);
        flashStatus(tr("Could not save update settings."));
      });
  }, [flashStatus, tr]);
  const tools = useToolChecks(appInfo?.version, config, saveUpdate);
  const pendingUpdate = manualPending || tools.info?.outcome === "scheduled";
  const updateHint = readyHint || (pendingUpdate ? tr("Restart to install the update") : "");

  const syncTextHookSettings = useCallback((settings: NonNullable<AppConfig["texthook"]>) => {
    const serialized = JSON.stringify(settings);
    if (serialized === lastTextHookSettingsJsonRef.current) return;
    if (JSON.stringify(configRef.current.texthook) === serialized) {
      lastTextHookSettingsJsonRef.current = serialized;
      return;
    }
    lastTextHookSettingsJsonRef.current = serialized;
    configRef.current = { ...configRef.current, texthook: settings };
    setConfig(prev => ({ ...prev, texthook: settings }));
  }, []);

  const persistConfig = useCallback(async (nextConfig: AppConfig) => {
    nextConfig = { ...nextConfig, updates: configRef.current.updates };
    setConfig(nextConfig);
    configRef.current = nextConfig;
    try {
      await invoke("save_config_cmd", { config: nextConfig });
      const snap = await invoke<EngineStateSnapshot>("engine_state_cmd");
      setEngineState(snap);
    } catch {
      // Non-Tauri browser preview fallback
    }
  }, []);

  const saveGames = useCallback(async (nextGames: GameEntry[], editedTotalIndex?: number) => {
    setGames(nextGames);
    setSummary((prev) => ({ ...prev, games: nextGames.length }));
    try {
      const corrections = await invoke<[number, number][]>("save_games_cmd", {
        games: nextGames,
        editedTotalIndex,
      });
      if (corrections?.length) {
        setGames((current) => {
          if (current !== nextGames) return current;
          const updated = current.slice();
          for (const [index, total] of corrections) {
            updated[index] = { ...updated[index], total_seconds: total };
          }
          return updated;
        });
      }
    } catch (err) {
      flashStatus(String(err));
    }
  }, [flashStatus]);

  const refreshEngineState = useCallback(async () => {
    try {
      const [snap, loadedGames, sum] = await Promise.all([
        invoke<EngineStateSnapshot>("engine_state_cmd"),
        invoke<GameEntry[]>("load_games_cmd"),
        invoke<DataSummary>("data_summary_cmd"),
      ]);
      setEngineState(snap);
      setGames(loadedGames || []);
      setSummary(sum);
    } catch {
      // Ignore outside Tauri
    }
  }, []);

  // Initial load from Rust backend + live Tauri event subscriptions
  useEffect(() => {
    let alive = true;

    void (async () => {
      try {
        const [cfg, info, sum, loadedGames, engSnap, defaultShotDir, isMax] = await Promise.all([
          invoke<AppConfig>("load_config_cmd"),
          invoke<AppInfo>("app_info"),
          invoke<DataSummary>("data_summary_cmd"),
          invoke<GameEntry[]>("load_games_cmd"),
          invoke<EngineStateSnapshot>("engine_state_cmd"),
          invoke<string>("screenshot_default_dir_cmd"),
          getCurrentWindow()
            .isMaximized()
            .catch(() => false),
        ]);

        if (!alive) return;
        const normalizedCfg = cfg || {};
        setConfig(normalizedCfg);
        configRef.current = normalizedCfg;

        const key = normalizeThemeKey(normalizedCfg.theme);
        const seed = (normalizedCfg.m3e_seed || M3E_SEED_DEFAULT).trim() || M3E_SEED_DEFAULT;
        setThemeKey(key);
        setM3eSeed(seed);
        setSidebarCollapsed(Boolean(normalizedCfg.ui?.sidebar_collapsed));

        setAppInfo(info);
        setSummary(sum);
        setGames(loadedGames || []);
        setEngineState(engSnap);
        setShotDir(defaultShotDir || "");
        setMaximized(Boolean(isMax));
      } catch {
        // Non-Tauri browser preview fallback
      }
    })();

    const unlistenPromises = [
      listen<EngineStateSnapshot>("engine://state", (event) => {
        if (alive) setEngineState(event.payload);
      }),
      listen<{ maximized: boolean }>("window://maximized", (event) => {
        if (alive) setMaximized(Boolean(event.payload?.maximized));
      }),
      listen<{ record_time: boolean }>("config://record-time", (event) => {
        if (!alive) return;
        const nextRt = Boolean(event.payload?.record_time);
        setConfig((prev) => ({ ...prev, record_time: nextRt }));
      }),
      listen("updater://restarting", () => {
        if (alive) {
          setPendingUpdate(true);
          setFlashMessage(trRef.current("Restarting to finish the update\u2026"));
        }
      }),
    ];

    return () => {
      alive = false;
      for (const p of unlistenPromises) {
        void p.then((unlisten) => unlisten()).catch(() => {});
      }
    };
  }, [setEngineState]);

  useEffect(() => {
    const vndbTimer = window.setTimeout(() => {
      const vcfg = configRef.current.vndb || {};
      if (vcfg.enable_list_sync && vcfg.auto_sync_on_start && (vcfg.api_token || "").trim()) {
        libraryRef.current?.syncVndbLibrary(true);
      }
    }, 3200);

    return () => {
      window.clearTimeout(vndbTimer);
    };
  }, []);

  const handleSelectTab = useCallback((index: NavIndex) => setActiveTab(index), []);

  const handleToggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      const nextCfg: AppConfig = {
        ...configRef.current,
        ui: {
          ...(configRef.current.ui || {}),
          sidebar_collapsed: next,
        },
      };
      void persistConfig(nextCfg);
      return next;
    });
  }, [persistConfig]);

  const handleThemeChange = useCallback(
    (nextKey: ThemeKey) => {
      setThemeKey(nextKey);
      const nextCfg: AppConfig = { ...configRef.current, theme: nextKey };
      void persistConfig(nextCfg);
    },
    [persistConfig],
  );

  const handleSeedChange = useCallback(
    (rawHex: string) => {
      const parsed = parseHexColor(rawHex);
      if (!parsed) return;
      setM3eSeed(parsed.name);
      const nextCfg: AppConfig = { ...configRef.current, m3e_seed: parsed.name };
      void persistConfig(nextCfg);
    },
    [persistConfig],
  );

  const handleLanguageChange = useCallback(
    async (code: string) => {
      const applied = await setLanguage(code);
      const nextCfg: AppConfig = { ...configRef.current, language: applied };
      await persistConfig(nextCfg);
    },
    [persistConfig, setLanguage],
  );

  const handleReloadTranslations = useCallback(async () => {
    const count = await reloadTranslations();
    flashStatus(`${tr("Reload translations")} (${count})`, 2.0);
  }, [flashStatus, reloadTranslations, tr]);

  const handleTogglePresence = useCallback(async () => {
    const next = !(engineState?.presence_enabled ?? true);
    try {
      const snap = await invoke<EngineStateSnapshot>("engine_set_presence_enabled_cmd", {
        enabled: next,
      });
      setEngineState(snap);
    } catch {
      // Ignore outside Tauri
    }
  }, [engineState?.presence_enabled]);

  const handleToggleRecordTime = useCallback(async () => {
    const next = !(engineState?.record_time ?? true);
    try {
      const snap = await invoke<EngineStateSnapshot>("engine_set_record_time_cmd", {
        enabled: next,
      });
      setEngineState(snap);
      const nextCfg: AppConfig = { ...configRef.current, record_time: next };
      await persistConfig(nextCfg);
    } catch {
      // Ignore outside Tauri
    }
  }, [engineState?.record_time, persistConfig]);

  const handleSetPin = useCallback(async (exePath: string) => {
    try {
      const snap = await invoke<EngineStateSnapshot>("engine_set_pin_cmd", {
        exePath: exePath || null,
      });
      setEngineState(snap);
    } catch {
      // Ignore outside Tauri
    }
  }, []);

  const handleClearPresence = useCallback(async () => {
    try {
      const snap = await invoke<EngineStateSnapshot>("engine_clear_now_cmd");
      setEngineState(snap);
    } catch {
      // Ignore outside Tauri
    }
  }, []);

  const applyReloadResult = useCallback(
    async (res: ReloadDataResult): Promise<DataSummary> => {
      setConfig(res.config || {});
      configRef.current = res.config || {};
      setThemeKey(normalizeThemeKey(res.config.theme));
      setM3eSeed(res.config.m3e_seed || M3E_SEED_DEFAULT);
      setSidebarCollapsed(!!res.config.ui?.sidebar_collapsed);
      await setLanguage(res.config.language || "en");
      setGames(res.games || []);
      setSummary(res.summary);
      setEngineState(res.engine_state);
      libraryRef.current?.refreshLastRead();
      return res.summary;
    },
    [setLanguage, setEngineState],
  );

  const handleReloadData = useCallback(async (): Promise<DataSummary> => {
    try {
      const res = await invoke<ReloadDataResult>("reload_data_cmd");
      return await applyReloadResult(res);
    } catch (e) {
      flashStatus(String(e));
      throw e;
    }
  }, [applyReloadResult, flashStatus]);

  const handleGotoLaunchers = useCallback(() => {
    handleSelectTab(5);
    settingsRef.current?.selectTab(3);
  }, [handleSelectTab]);

  const handleSyncVndbFromSettings = useCallback(() => {
    libraryRef.current?.syncVndbLibrary(false);
  }, []);

  const handlePendingUpdateReady = useCallback(
    (version: string) => {
      setPendingUpdate(true);
      const hint = version ? fmtTr(tr("Update %s ready"), version) : tr("An update is ready");
      setUpdateHint(hint);
      void invoke("tray_set_badge_cmd", {
        enabled: true,
        tooltip: hint,
        updateVersion: version || null,
      }).catch(() => {});
    },
    [tr],
  );

  useEffect(() => {
    if (tools.info?.outcome === "scheduled") handlePendingUpdateReady(tools.info.version || "");
  }, [tools.info, handlePendingUpdateReady]);

  const handleRestartForUpdate = useCallback(() => {
    setPendingUpdate(true);
    window.setTimeout(() => {
      void invoke("app_quit_cmd").catch(() => {});
    }, 150);
  }, []);

  const openUpdates = useCallback(() => {
    handleSelectTab(5);
    settingsRef.current?.selectTab(4);
  }, [handleSelectTab]);

  const handleClickUpdateHint = useCallback(() => {
    if (pendingUpdate) {
      void invoke("app_quit_cmd").catch(() => {});
    } else {
      openUpdates();
    }
  }, [openUpdates, pendingUpdate]);

  const saveUi = useCallback(
    (patch: Record<string, unknown>) => {
      const current = configRef.current;
      const next = { ...current, ui: { ...current.ui, ...patch } };
      configRef.current = next;
      setConfig(next);
      void invoke("update_config_section_cmd", { section: "ui", values: patch }).catch((e) =>
        flashStatus(String(e)),
      );
    },
    [flashStatus],
  );

  const game = engineState?.game;
  const activeKey = gameIdentityKey(game);
  const textHookGame = useMemo<GameEntry | null>(
    () =>
      game
        ? {
            title: game.title,
            original: game.original,
            exe: game.exe,
            vndb_id: game.vndb_id,
            texthook: game.texthook?.codepage ? { codepage: game.texthook.codepage } : undefined,
          }
        : null,
    [
      activeKey,
      game?.title,
      game?.original,
      game?.exe,
      game?.vndb_id,
      game?.texthook?.codepage,
    ],
  );
  const runningKey = useMemo(() => {
    if (!game) return "";
    const match = games.find((entry) => game.exe && entry.exe === game.exe &&
      entry.emulator_title_id === game.emulator_title_id) ?? games.find((entry) => isSameGame(entry, game));
    return gameIdentityKey(match);
  }, [games, activeKey]);
  const previousKey = useRef<string>(undefined);
  useEffect(() => {
    if (previousKey.current && previousKey.current !== activeKey) void refreshEngineState();
    previousKey.current = activeKey;
  }, [activeKey, refreshEngineState]);

  return (
    <PlaybackClock engine={engineState}>
    <ToolUpdates.Provider value={tools}>
    <div className="app-shell">
      <TitleBar
        expressive={palette.expressive}
        maximized={maximized}
        updateHint={updateHint}
        pendingUpdate={pendingUpdate}
        onToggleSidebar={handleToggleSidebar}
        collapsed={sidebarCollapsed}
        onSelectTab={handleSelectTab}
        onClickUpdateHint={handleClickUpdateHint}
      />

      <ToolBanner open={openUpdates} />

      <div className="app-body">
        <Sidebar
          toolCount={tools.pending.length}
          activeTab={activeTab}
          collapsed={sidebarCollapsed}
          expressive={palette.expressive}
          updateHint={updateHint}
          onSelectTab={handleSelectTab}
          onClickUpdateHint={handleClickUpdateHint}
        />

        <main className="page-stack">
          {/* Page 0: Library (Phase 5 complete) */}
          <section className="page-panel" data-active={activeTab === 0 ? "true" : "false"}>
            <LibraryPage
              ref={libraryRef}
              active={refreshTab === 0}
              games={games}
              config={config}
              runningKey={runningKey}
              onSaveGames={saveGames}
              onPersistConfig={persistConfig}
              onClearPresence={handleClearPresence}
              onGotoLaunchers={handleGotoLaunchers}
              onRefreshEngine={refreshEngineState}
            />
          </section>

          {/* Page 1: Detection (Phase 5 complete) */}
          <section className="page-panel" data-active={activeTab === 1 ? "true" : "false"}>
            <DetectionPage
              active={refreshTab === 1}
              darkSurface={palette.dark}
              debugEnvEnabled={Boolean(appInfo?.debug_env_enabled)}
              config={config}
              games={games}
              engineState={engineState}
              onTogglePresence={handleTogglePresence}
              onToggleRecordTime={handleToggleRecordTime}
              onSetPin={handleSetPin}
              onSaveGames={saveGames}
              onRefreshEngine={refreshEngineState}
            />
          </section>

          <section className="page-panel page-panel-scroll stats-page" data-active={activeTab === 2}>
            <StatsPage
              active={refreshTab === 2}
              config={config}
              games={games}
              palette={palette}
              statsRevision={engineState?.stats_revision ?? 0}
              currentTitle={game?.original || game?.title || game?.exe || ""}
              currentId={game?.vndb_id || ""}
              saveUi={saveUi}
              refreshLibrary={refreshEngineState}
            />
          </section>
          <section className="page-panel shots-page" data-active={activeTab === 3}>
            <ScreenshotsPage
              active={refreshTab === 3}
              config={config}
              games={games}
              flash={flashStatus}
            />
          </section>

          {/* Page 4: Text Hook (On-Demand LunaHook) */}
          <section className="page-panel page-panel-scroll" data-active={activeTab === 4 ? "true" : "false"}>
            <TextHookPage
              openUpdates={openUpdates}
              autoFont={!config.ui?.font_family}
              configuredEnabled={!!config.texthook?.enabled}
              onSettings={syncTextHookSettings}
              active={refreshTab === 4}
              activeGame={textHookGame}
              flash={flashStatus}
            />
          </section>

          {/* Page 5: Settings (Phase 5 complete) */}
          <section className="page-panel" data-active={activeTab === 5 ? "true" : "false"}>
            <SettingsPage
              ref={settingsRef}
              active={refreshTab === 5}
              config={config}
              appInfo={appInfo}
              summary={summary}
              themeKey={themeKey}
              m3eSeed={m3eSeed}
              shotDir={shotDir}
              onThemeChange={handleThemeChange}
              onSeedChange={handleSeedChange}
              onLanguageChange={handleLanguageChange}
              onReloadTranslations={handleReloadTranslations}
              onPersistConfig={persistConfig}
              onReloadData={handleReloadData}
              onApplyReloadResult={applyReloadResult}
              onSyncVndbNow={handleSyncVndbFromSettings}
              onPendingUpdateReady={handlePendingUpdateReady}
              onRestartForUpdate={handleRestartForUpdate}
            />
          </section>
        </main>
      </div>

      <StatusBar engine={engineState} flashMessage={flashMessage} maximized={maximized} />
    </div>
    </ToolUpdates.Provider>
    </PlaybackClock>
  );
}
