import { memo, useEffect, useMemo, useRef, useState } from "react";
import { usePlayback } from "../lib/playback";
import { invoke } from "@tauri-apps/api/core";
import { ColorPickerDialog, MessageDialog, type MessageDialogState } from "../components/Dialogs";
import { ContextMenu } from "../components/ContextMenu";
import { AllSessionsDialog } from "../components/AllSessionsDialog";
import { DatePicker } from "../components/DatePicker";
import { readingKey, useReading } from "../lib/reading";
import { ReadingRates, readingRates } from "../components/Wordcount";
import { ReadingHeatmap } from "../components/ReadingHeatmap";
import { useI18n } from "../i18n";
import { fmtTr, formatTime } from "../lib/format";
import { coverImgUrl } from "../lib/media";
import {
  chartColors,
  heatmapRangeFor,
  localDay,
  overlayHeatmapPending,
  period,
  presets,
  readStats,
  withPending,
  shift,
  type Dashboard,
  type GameStat,
  type HeatmapStats,
  type Range,
  type UiSave,
} from "../lib/statistics";
import type { ThemePalette } from "../theme";
import type { AppConfig, GameEntry, HookAnalyticsSnapshot } from "../types";

const loadShareDialog = () => import("../components/ShareDialog");

const DATE_FIELD_WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;

function DateField({
  label,
  value,
  change,
  onClear,
}: {
  label: string;
  value: string;
  change: (s: string) => void;
  onClear?: () => void;
}) {
  const { tr } = useI18n();
  const date = new Date(value + "T00:00:00Z");
  const wk = Number.isNaN(date.getTime()) ? "" : tr(DATE_FIELD_WEEKDAYS[date.getUTCDay()] || "");
  const display = wk ? `${wk}, ${value.split("-").reverse().join("/")}` : value;
  return (
    <div className="row help">
      <span>{label}</span>
      <DatePicker
        variant="pill"
        ariaLabel={label}
        value={value}
        displayValue={display}
        onChange={change}
        onClear={onClear}
      />
    </div>
  );
}

export const BarChart = memo(function BarChart({ data, pattern }: { data: Dashboard; pattern?: string }) {
  const { tr } = useI18n();
  const [hover, setHover] = useState<{ i: number; x: number; y: number } | null>(null);
  const { bars, palette } = data;
  const peak = Math.max(1, ...bars.map((b) => b.total));
  const bar = hover && bars[hover.i];
  const step = Math.max(1, Math.floor(bars.length / 9));
  return (
    <div className="stats-plot" onMouseLeave={() => setHover(null)}>
      <div
        className="bar-series"
        style={{ "--bar-gap": (bars.length < 32 ? 6 : 2) + "px" } as React.CSSProperties}
      >
        {bars.map((b, i) => (
          <div
            key={b.date}
            className="bar-slot"
            onMouseMove={(e) => setHover({ i, x: e.clientX, y: e.clientY })}
          >
            {b.parts.map(
              ([vn, sec]) =>
                sec > 0 && (
                  <i
                    key={vn}
                    style={{ background: palette.get(vn), height: (100 * sec) / peak + "%" }}
                  />
                ),
            )}
            {i % step === 0 && <span>{b.label}</span>}
          </div>
        ))}
      </div>
      {hover && bar && (
        <div
          className="chart-tip popup"
          role="tooltip"
          style={{
            left: Math.max(4, Math.min(innerWidth - 330, hover.x + 12)),
            top: Math.max(
              4,
              Math.min(
                innerHeight - Math.min(innerHeight * 0.65, 82 + bar.parts.length * 19),
                hover.y + 14,
              ),
            ),
          }}
        >
          <strong>{bar.date}</strong>
          {bar.parts.map(([vn, sec]) => (
            <div key={vn}>
              {formatTime(sec, pattern)} <span style={{ color: palette.get(vn) }}>■</span> {vn}
            </div>
          ))}
          {!bar.parts.length && <div>{tr("No reading")}</div>}
          <b>
            {tr("Total")} · {formatTime(bar.total, pattern)}
          </b>
        </div>
      )}
    </div>
  );
});

type Props = {
  active: boolean;
  config: AppConfig;
  games: GameEntry[];
  palette: ThemePalette;
  statsRevision: number;
  currentTitle: string;
  currentId: string;
  saveUi: UiSave;
  refreshLibrary: () => Promise<void>;
};
export function StatsPage({ active, config, games, palette, statsRevision, currentTitle, currentId, saveUi, refreshLibrary }: Props) {
  const { tr } = useI18n();
  const ui = config.ui || {};
  const mergeEnabled = Boolean(config.merge_sessions_enabled);
  const mergeGapMinutes = mergeEnabled
    ? Math.max(1, Math.min(60, Math.round(Number(config.merge_sessions_gap_minutes) || 3)))
    : 0;
  const key = String(ui.stats_range || "30d");
  const mode = String(ui.chart_color_mode || "fixed");
  const custom = (ui.game_colors || {}) as Record<string, string>;
  const [first, setFirst] = useState("");
  const [today, setToday] = useState(localDay);
  const { dayFrom, dayTo } = period(key, today, first, ui.stats_custom as Range);
  const range = { dayFrom, dayTo };
  const [snapshot, setSnapshot] = useState<Awaited<ReturnType<typeof readStats>>>();
  const [revision, bump] = useState(0);
  const [selected, select] = useState("");
  const [savedRates, setSavedRates] = useState<HookAnalyticsSnapshot | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; game: GameStat } | null>(null);
  const [sessions, setSessions] = useState<GameStat | null>();
  const [share, setShare] = useState(false);
  const [ShareDialog, setShareDialog] = useState<typeof import("../components/ShareDialog").ShareDialog>();
  // Warm the embedded canvas code after Statistics is visible. Keep every tab mounted.
  useEffect(() => {
    if ((!active && !share) || ShareDialog) return;
    let live = true;
    void loadShareDialog().then((module) => {
      if (live) setShareDialog(() => module.ShareDialog);
    }).catch((err) => {
      if (live && share) {
        setShare(false);
        setError(String(err));
      }
    });
    return () => { live = false; };
  }, [active, share, ShareDialog]);
  const [picker, pick] = useState("");
  const [msg, setMsg] = useState<MessageDialogState | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const heatmapYear = String(ui.stats_heatmap_year || "rolling");
  const heatmapRange = useMemo(() => heatmapRangeFor(heatmapYear, today), [heatmapYear, today]);
  const [heatmapBase, setHeatmapBase] = useState<HeatmapStats>({
    days: [],
    current_streak: 0,
    longest_streak: 0,
    active_days: 0,
    total_seconds: 0,
    years: [],
  });
  const cache = useRef("");
  const heatmapCache = useRef("");
  const current = games.find(g => currentId ? g.vndb_id === currentId : currentTitle && g.title === currentTitle);
  const rateGame = games.find(g => selected && (g.vndb_id || "") + "-" + g.title === selected) ?? current;
  const rateKey = readingKey(rateGame);
  const liveRates = useReading(active ? rateKey : "");
  const rates = readingRates(liveRates ?? (savedRates?.game_key === rateKey ? savedRates : null));
  useEffect(() => {
    if (!active || !rateKey || liveRates) return;
    let cancelled = false;
    void invoke<HookAnalyticsSnapshot>("texthook_analytics_cmd", {
      gameKey: rateKey, exe: rateGame?.exe || "", codepageHint: null,
    }).then(data => { if (!cancelled) setSavedRates(data); }).catch(() => {});
    return () => { cancelled = true; };
  }, [active, rateKey, rateGame?.exe, !!liveRates, statsRevision]);

  const { pending } = usePlayback(active && !!currentTitle && dayFrom <= today && today <= dayTo);
  const label = key === "custom" ? dayFrom + " → " + dayTo : tr(presets[key] || "30 days");
  const setPeriod = (name: string, dates?: Range) =>
    saveUi({ stats_range: name, ...(dates ? { stats_custom: dates } : {}) });
  const change = (a: string, b: string) =>
    setPeriod("custom", { dayFrom: a < b ? a : b, dayTo: a < b ? b : a });
  useEffect(() => {
    if (!active) return;
    const update = () => setToday(localDay());
    update();
    const midnight = new Date();
    midnight.setHours(24, 0, 0, 0);
    const id = window.setTimeout(update, Math.max(1, midnight.getTime() - Date.now() + 50));
    document.addEventListener("visibilitychange", update);
    return () => {
      clearTimeout(id);
      document.removeEventListener("visibilitychange", update);
    };
  }, [active, today]);

  useEffect(() => {
    if (!active) return;
    const cacheKey = [dayFrom, dayTo, revision, statsRevision, mergeGapMinutes].join("/");
    if (cache.current === cacheKey) return;
    let valid = true;
    void Promise.all([
      invoke<string | null>("stats_first_day_cmd"),
      readStats({ dayFrom, dayTo }, mergeGapMinutes || undefined),
    ]).then(([firstDay, result]) => {
      if (!valid) return;
      cache.current = cacheKey;
      setFirst(firstDay || "");
      setSnapshot(result);
      setError("");
    }).catch(e => { if (valid) setError(String(e)); });
    return () => { valid = false; };
  }, [active, statsRevision, revision, dayFrom, dayTo, mergeGapMinutes]);

  useEffect(() => {
    if (!active) return;
    const hmKey = [heatmapRange.dayFrom, heatmapRange.dayTo, today, revision, statsRevision].join("/");
    if (heatmapCache.current === hmKey) return;
    let valid = true;
    void invoke<HeatmapStats>("stats_heatmap_cmd", {
      dayFrom: heatmapRange.dayFrom,
      dayTo: heatmapRange.dayTo,
      today,
    })
      .then((res) => {
        if (!valid) return;
        heatmapCache.current = hmKey;
        setHeatmapBase(res);
      })
      .catch(() => {});
    return () => {
      valid = false;
    };
  }, [active, heatmapRange.dayFrom, heatmapRange.dayTo, today, revision, statsRevision]);

  const heatmapData = useMemo(
    () =>
      overlayHeatmapPending(
        heatmapBase,
        today,
        heatmapRange.dayFrom,
        heatmapRange.dayTo,
        pending,
      ),
    [heatmapBase, today, heatmapRange.dayFrom, heatmapRange.dayTo, pending],
  );

  const covers = useMemo(() => {
    const byId = new Map<string, string | undefined>();
    const byTitle = new Map<string, string | undefined>();
    for (const g of games) {
      if (g.vndb_id && !byId.has(g.vndb_id)) byId.set(g.vndb_id, g.image);
      for (const name of [g.title, g.original]) if (name && !byTitle.has(name)) byTitle.set(name, g.image);
    }
    return { byId, byTitle };
  }, [games]);
  const data = useMemo<Dashboard>(() => {
    const raw = snapshot ? withPending(snapshot, today, currentTitle, currentId, pending) : {
      dayFrom,
      dayTo,
      days: 0,
      seconds: 0,
      sessions: 0,
      rows: [],
      bars: [],
      monthly: false,
    };
    const rows = raw.rows.map((r) => ({
      ...r,
      image: r.vndb_id ? covers.byId.get(r.vndb_id) : covers.byTitle.get(r.title),
    }));
    return { ...raw, label, rows, palette: chartColors(raw.bars, mode, custom, palette.accent) };
  }, [snapshot, pending, currentTitle, currentId, today, covers, label, mode, ui.game_colors, palette.accent, dayFrom, dayTo]);
  const refresh = async (flush = false) => {
    try {
      if (flush) await invoke("engine_flush_open_segment_cmd");
      await refreshLibrary();
      bump((x) => x + 1);
    } catch (e) {
      setError(String(e));
    }
  };
  const askDelete = (game: GameStat | null, ids?: number[], mergedRowCount?: number) => {
    const title = game?.title || "",
      vndbId = game?.vndb_id || "";
    const isMergedDelete = Boolean(
      ids && mergedRowCount != null && mergedRowCount > 0 && ids.length > mergedRowCount,
    );
    setMsg({
      title: tr(ids ? "Delete sessions" : "Delete range"),
      kind: "confirm",
      danger: true,
      confirmLabel: tr("Delete"),
      message: ids
        ? isMergedDelete
          ? fmtTr(
              tr("Delete %d merged session(s) (%d raw database records)? This cannot be undone."),
              mergedRowCount!,
              ids.length,
            )
          : fmtTr(tr("Delete %d session(s)? This cannot be undone."), ids.length)
        : fmtTr(
            tr("Delete every session of %s between %s and %s?"),
            game ? "“" + title + "”" : tr("every visual novel"),
            dayFrom,
            dayTo,
          ),
      onConfirm: async () => {
        setBusy(true);
        try {
          const n = await invoke<number>(
            ids
              ? "stats_delete_sessions_cmd"
              : game
                ? "stats_delete_range_for_cmd"
                : "stats_delete_range_cmd",
            ids ? { ids } : { ...range, title, vndbId },
          );
          if (!n) throw Error(tr("No sessions deleted."));
          select("");
        } catch (e) {
          setMsg({ title: tr("Delete"), message: String(e) });
        } finally {
          await refresh();
          setBusy(false);
        }
      },
    });
  };
  const setColor = (hex?: string) => {
    const next = { ...custom };
    if (hex) next[picker] = hex;
    else delete next[picker];
    saveUi({ game_colors: next });
  };
  return (
    <>
      <div className="row stats-head">
        <h1 className="h1">{tr("Statistics")}</h1>
        <button className="btn" onClick={() => void refresh(true)}>
          {tr("Refresh")}
        </button>
        <button className="btn" onClick={() => setSessions(null)}>
          {tr("All Sessions…")}
        </button>
        <button
          className="btn-primary"
          disabled={!snapshot || data.dayFrom !== dayFrom || data.dayTo !== dayTo}
          onClick={() => setShare(true)}
        >
          {tr("Share…")}
        </button>
      </div>
      <div className="row stats-period">
        <DateField
          label={tr("From")}
          value={dayFrom}
          change={(v) => change(v, dayTo)}
          onClear={() => setPeriod("30d")}
        />
        <DateField
          label={tr("To")}
          value={dayTo}
          change={(v) => change(dayFrom, v)}
          onClear={() => setPeriod("30d")}
        />
        {[-1, 1].map((n) => (
          <button
            key={n}
            className="btn-step"
            title={tr(n < 0 ? "Previous period" : "Next period")}
            onClick={() => setPeriod("custom", shift(range, key, n))}
          >
            {n < 0 ? "‹" : "›"}
          </button>
        ))}
        <select
          className="btn-range"
          value={key}
          onChange={(e) => setPeriod(e.target.value)}
          aria-label={tr("Range")}
        >
          {Object.entries(presets).map(([k, v]) => (
            <option value={k} key={k}>
              {tr(v)}
            </option>
          ))}
          {key === "custom" && <option value="custom">{label}</option>}
        </select>
        <button className="btn-chip" aria-pressed={key === "all"} onClick={() => setPeriod("all")}>
          {tr("All time")}
        </button>
      </div>
      {error && <div role="alert">{error}</div>}
      <div className="kpi-grid">
        {["TIME READ", "VISUAL NOVELS", "SESSIONS"].map((s, i) => (
          <div className={"kpi" + i} key={s}>
            <div className="caps">{tr(s)}</div>
            {i === 2 && mergeEnabled && data.mergedSessions != null ? (
              <div className="metric metric-with-sub">
                <span>{data.mergedSessions}</span>
                <span className="metric-sub">{fmtTr(tr("%d raw"), data.sessions)}</span>
              </div>
            ) : (
              <div className="metric">
                {[formatTime(data.seconds), data.rows.length, data.sessions][i]}
              </div>
            )}
          </div>
        ))}
      </div>
      {rateGame && rates.plain != null && (
        <div className="card rate-summary stats-rates">
          <span>{tr("Reading Speed")} · {rateGame.title}</span>
          <ReadingRates {...rates} />
        </div>
      )}
      <div className="card stats-chart">
        <div className="row">
          <div className="caps" style={{ marginRight: "auto" }}>
            {tr(data.monthly ? "PER MONTH" : "PER DAY")}
          </div>
          <label className="row sub">
            {tr("Colors")}
            <select
              className="select"
              value={mode}
              onChange={(e) => saveUi({ chart_color_mode: e.target.value })}
            >
              <option value="fixed">{tr("Fixed per game")}</option>
              <option value="order">{tr("By date order")}</option>
              <option value="accent">{tr("Single accent")}</option>
            </select>
          </label>
        </div>
        <BarChart data={data} pattern={config.presence?.total_time_format} />
        <div className="stats-legend">
          {[...data.palette].slice(0, 14).map(([game, color]) => (
            <button
              key={game}
              className="help"
              onClick={() => pick(game)}
              title={tr("Click a game to set its chart color")}
            >
              <span style={{ color }}>■</span> {game}
            </button>
          ))}
        </div>
      </div>
      <ReadingHeatmap
        stats={heatmapData}
        dayFrom={heatmapRange.dayFrom}
        dayTo={heatmapRange.dayTo}
        selection={heatmapYear}
        pattern={config.presence?.total_time_format}
        onSelectYear={(next) => saveUi({ stats_heatmap_year: next })}
      />
      <div className="stats-games">
        {data.rows.map((g) => {
          const id = g.vndb_id + "-" + g.title;
          return (
            <button
              key={id}
              className="media-card stats-game"
              data-selected={selected === id}
              onClick={() => select(id)}
              onDoubleClick={() => setSessions(g)}
              onKeyDown={(e) => {
                if (e.key === "Enter") setSessions(g);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                select(id);
                setMenu({ x: e.clientX, y: e.clientY, game: g });
              }}
            >
              <div className="stats-cover">
                {g.image ? <img src={coverImgUrl(g.image)} loading="lazy" alt="VN" /> : "VN"}
              </div>
              <div className="stats-game-title" title={g.title}>
                {g.title}
              </div>
              <div className="stats-game-meta">
                <div className="h3">{formatTime(g.seconds)}</div>
                <div className="help">
                  {(data.seconds ? (100 * g.seconds) / data.seconds : 0).toFixed(1)}% ·{" "}
                  {fmtTr(tr("%d sessions"), g.count)}
                </div>
              </div>
            </button>
          );
        })}
      </div>
      {!data.rows.length && (
        <div className="sub" style={{ textAlign: "center" }}>
          {tr("Nothing recorded in this range yet.")}
        </div>
      )}
      <div className="sub">
        {dayFrom} → {dayTo} · {fmtTr(tr("%d days"), data.days)}
      </div>
      {menu && (
        <ContextMenu
          {...menu}
          onClose={() => setMenu(null)}
          items={[
            {
              id: "sessions",
              type: "item",
              label: tr("Sessions…"),
              onClick: () => setSessions(menu.game),
            },
            { type: "separator" },
            {
              id: "delete",
              type: "item",
              label: tr("Delete whole range"),
              onClick: () => askDelete(menu.game),
            },
          ]}
        />
      )}
      {sessions !== undefined && (
        <AllSessionsDialog
          {...range}
          game={sessions}
          revision={revision + statsRevision}
          busy={busy}
          config={config}
          saveUi={saveUi}
          onDelete={(ids, mergedRowCount) => askDelete(sessions, ids, mergedRowCount)}
          onPick={pick}
          onClose={() => setSessions(undefined)}
        />
      )}
      {share && ShareDialog && (
        <ShareDialog
          data={data}
          heatmap={{
            stats: heatmapData,
            dayFrom: heatmapRange.dayFrom,
            dayTo: heatmapRange.dayTo,
          }}
          palette={palette}
          options={ui.share_options}
          saveUi={saveUi}
          onClose={() => setShare(false)}
        />
      )}
      {picker && (
        <ColorPickerDialog
          title={fmtTr(tr("Chart color – %s"), picker)}
          initialHex={custom[picker] || data.palette.get(picker)}
          allowReset={!!custom[picker]}
          onApply={setColor}
          onReset={() => setColor()}
          onClose={() => pick("")}
        />
      )}
      {msg && <MessageDialog dialog={msg} onClose={() => setMsg(null)} />}
    </>
  );
}
