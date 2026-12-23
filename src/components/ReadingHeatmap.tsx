import React, { memo, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { useI18n } from "../i18n";
import { fmtTr, formatTime } from "../lib/format";
import {
  buildHeatmapGrid,
  type HeatmapCell,
  type HeatmapStats,
} from "../lib/statistics";

interface ReadingHeatmapProps {
  stats: HeatmapStats;
  dayFrom: string;
  dayTo: string;
  selection: string; // "rolling" or "YYYY"
  pattern?: string;
  onSelectYear: (next: string) => void;
}

const WEEKDAY_LABELS: ReadonlyArray<readonly [number, string]> = [
  [1, "Mon"],
  [3, "Wed"],
  [5, "Fri"],
];

const WEEKDAY_SHORT = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;

function formatDateWithWeekday(isoDate: string, tr: (s: string) => string): string {
  const d = new Date(isoDate + "T00:00:00Z");
  if (Number.isNaN(d.getTime())) return isoDate;
  const wk = tr(WEEKDAY_SHORT[d.getUTCDay()] || "");
  return `${isoDate} (${wk})`;
}

export const ReadingHeatmap = memo(function ReadingHeatmap({
  stats,
  dayFrom,
  dayTo,
  selection,
  pattern,
  onSelectYear,
}: ReadingHeatmapProps) {
  const { tr } = useI18n();
  const [hover, setHover] = useState<{ cell: HeatmapCell; x: number; y: number } | null>(null);

  const grid = useMemo(
    () => buildHeatmapGrid(stats.days, dayFrom, dayTo),
    [stats.days, dayFrom, dayTo],
  );

  const yearOptions = useMemo(() => {
    const set = new Set<number>(stats.years);
    const curYear = parseInt(dayTo.slice(0, 4), 10);
    if (Number.isFinite(curYear)) set.add(curYear);
    return [...set].sort((a, b) => b - a);
  }, [stats.years, dayTo]);

  return (
    <div className="card heatmap-card">
      <div className="heatmap-header">
        <div className="heatmap-title-col">
          <div className="caps">{tr("READING ACTIVITY")}</div>
          <div className="help">
            {fmtTr(tr("%d active days"), stats.active_days)} · {formatTime(stats.total_seconds, pattern)}
          </div>
        </div>

        <div className="heatmap-streaks">
          <div className="heatmap-streak-pill" title={tr("Consecutive days with recorded reading time")}>
            <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M8.7 1.8c.4 2.2-1.1 3.5-1.1 5.1 0 .9.6 1.6 1.4 1.6 1.1 0 1.8-1 1.8-2.3 1.5 1.2 2.4 2.8 2.4 4.7a5.2 5.2 0 1 1-10.4 0c0-2.9 2.2-5.4 5.9-9.1Z"
                stroke="currentColor"
                strokeWidth="1.35"
                strokeLinejoin="round"
              />
            </svg>
            <span className="heatmap-streak-label">{tr("Current streak")}</span>
            <strong className="heatmap-streak-val">
              {fmtTr(tr("%d d"), stats.current_streak)}
            </strong>
          </div>

          <div className="heatmap-streak-pill" title={tr("Longest consecutive reading streak across all time")}>
            <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path
                d="M5 2.5h6v4.2a3 3 0 1 1-6 0V2.5ZM5 4H3a1.5 1.5 0 0 0 0 3h2M11 4h2a1.5 1.5 0 0 1 0 3h-2M8 9.7v2.8M5.8 13.5h4.4"
                stroke="currentColor"
                strokeWidth="1.35"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
            <span className="heatmap-streak-label">{tr("Longest streak")}</span>
            <strong className="heatmap-streak-val">
              {fmtTr(tr("%d d"), stats.longest_streak)}
            </strong>
          </div>
        </div>

        <select
          className="select heatmap-year-select"
          aria-label={tr("Activity year")}
          value={selection}
          onChange={(e) => onSelectYear(e.target.value)}
        >
          <option value="rolling">{tr("Past 52 weeks")}</option>
          {yearOptions.map((y) => (
            <option key={y} value={String(y)}>
              {y}
            </option>
          ))}
        </select>
      </div>

      <div
        className="heatmap-scroll"
        onMouseLeave={() => setHover(null)}
      >
        <div
          className="heatmap-matrix"
          style={{ "--hm-cols": grid.weeks.length } as React.CSSProperties}
        >
          {/* Month axis */}
          <div className="heatmap-months-row" aria-hidden="true">
            <div className="heatmap-day-spacer" />
            <div className="heatmap-months-track">
              {grid.months.map((m) => (
                <span
                  key={`${m.col}-${m.label}`}
                  className="heatmap-month-lbl"
                  style={{ left: `${(m.col / Math.max(1, grid.weeks.length)) * 100}%` }}
                >
                  {tr(m.label)}
                </span>
              ))}
            </div>
          </div>

          {/* Weekday labels + 53×7 cell grid */}
          <div className="heatmap-body-row">
            <div className="heatmap-weekdays" aria-hidden="true">
              {[0, 1, 2, 3, 4, 5, 6].map((r) => {
                const hit = WEEKDAY_LABELS.find(([idx]) => idx === r);
                return (
                  <span key={r} className="heatmap-weekday-lbl">
                    {hit ? tr(hit[1]) : ""}
                  </span>
                );
              })}
            </div>

            <div className="heatmap-weeks" role="grid" aria-label={tr("Reading Activity Heatmap")}>
              {grid.weeks.map((week, wIdx) => (
                <div key={wIdx} className="heatmap-col" role="row">
                  {week.map((cell) => (
                    <div
                      key={cell.date}
                      role={cell.inRange ? "gridcell" : "presentation"}
                      aria-hidden={cell.inRange ? undefined : "true"}
                      className="heatmap-cell"
                      data-level={cell.inRange ? cell.level : "out"}
                      onMouseEnter={(e) => {
                        if (!cell.inRange) {
                          setHover(null);
                          return;
                        }
                        setHover({ cell, x: e.clientX, y: e.clientY });
                      }}
                      onMouseMove={(e) => {
                        if (!cell.inRange) {
                          setHover(null);
                          return;
                        }
                        setHover({ cell, x: e.clientX, y: e.clientY });
                      }}
                    />
                  ))}
                </div>
              ))}
            </div>
          </div>
        </div>
      </div>

      <div className="heatmap-footer">
        <span className="help">
          {dayFrom} → {dayTo}
        </span>
        <div className="heatmap-legend" aria-hidden="true">
          <span className="help">{tr("Less")}</span>
          {([0, 1, 2, 3, 4] as const).map((lvl) => (
            <span key={lvl} className="heatmap-legend-cell" data-level={lvl} />
          ))}
          <span className="help">{tr("More")}</span>
        </div>
      </div>

      {hover &&
        createPortal(
          <div
            className="chart-tip popup heatmap-tip"
            role="tooltip"
            style={{
              left: Math.max(8, Math.min(window.innerWidth - 220, hover.x + 12)),
              top: Math.max(8, Math.min(window.innerHeight - 76, hover.y - 54)),
            }}
          >
            <strong>{formatDateWithWeekday(hover.cell.date, tr)}</strong>
            <div>
              {hover.cell.seconds > 0
                ? formatTime(hover.cell.seconds, pattern)
                : tr("No reading")}
            </div>
          </div>,
          document.body,
        )}
    </div>
  );
});
