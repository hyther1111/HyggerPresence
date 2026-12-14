import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useI18n } from "../i18n";
import { localDay } from "../lib/statistics";

const WEEKDAY_KEYS = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"] as const;
const MONTH_FULL_KEYS = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
] as const;
const MONTH_SHORT_KEYS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

function parseYmd(value: string): { y: number; m: number; d: number } | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec((value || "").trim());
  if (!m) return null;
  const y = Number(m[1]);
  const mo = Number(m[2]);
  const d = Number(m[3]);
  if (mo < 1 || mo > 12 || d < 1 || d > 31) return null;
  return { y, m: mo, d };
}

function fmtYmd(y: number, m: number, d: number): string {
  return `${String(y).padStart(4, "0")}-${String(m).padStart(2, "0")}-${String(d).padStart(2, "0")}`;
}

interface CalendarCell {
  ymd: string;
  day: number;
  inMonth: boolean;
}

function buildCalendarGrid(year: number, monthIndex0: number): CalendarCell[] {
  const firstDow = new Date(Date.UTC(year, monthIndex0, 1)).getUTCDay();
  const daysInMonth = new Date(Date.UTC(year, monthIndex0 + 1, 0)).getUTCDate();
  const prevMonthDate = new Date(Date.UTC(year, monthIndex0, 0));
  const prevYear = prevMonthDate.getUTCFullYear();
  const prevMonth1 = prevMonthDate.getUTCMonth() + 1;
  const daysInPrev = prevMonthDate.getUTCDate();

  const nextMonthDate = new Date(Date.UTC(year, monthIndex0 + 1, 1));
  const nextYear = nextMonthDate.getUTCFullYear();
  const nextMonth1 = nextMonthDate.getUTCMonth() + 1;

  const cells: CalendarCell[] = [];
  for (let i = firstDow - 1; i >= 0; i--) {
    const d = daysInPrev - i;
    cells.push({ ymd: fmtYmd(prevYear, prevMonth1, d), day: d, inMonth: false });
  }
  for (let d = 1; d <= daysInMonth; d++) {
    cells.push({ ymd: fmtYmd(year, monthIndex0 + 1, d), day: d, inMonth: true });
  }
  let nextDay = 1;
  while (cells.length < 42) {
    cells.push({ ymd: fmtYmd(nextYear, nextMonth1, nextDay), day: nextDay, inMonth: false });
    nextDay += 1;
  }
  return cells;
}

export interface DatePickerProps {
  value: string;
  onChange: (next: string) => void;
  onClear?: () => void;
  allowClear?: boolean;
  displayValue?: string;
  placeholder?: string;
  ariaLabel?: string;
  variant?: "pill" | "input";
  disabled?: boolean;
}

export function DatePicker({
  value,
  onChange,
  onClear,
  allowClear = true,
  displayValue,
  placeholder,
  ariaLabel,
  variant = "pill",
  disabled = false,
}: DatePickerProps) {
  const { tr, language } = useI18n();
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<"days" | "months">("days");
  const todayStr = localDay();
  const parsedValue = parseYmd(value);
  const parsedToday = parseYmd(todayStr) || { y: 2026, m: 1, d: 1 };

  const [viewYear, setViewYear] = useState<number>(() => (parsedValue || parsedToday).y);
  const [viewMonth0, setViewMonth0] = useState<number>(() => (parsedValue || parsedToday).m - 1);

  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popRef = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{
    left: number;
    top: number;
    placement: "bottom" | "top";
    ready: boolean;
  }>({ left: -9999, top: -9999, placement: "bottom", ready: false });

  const openPopover = () => {
    if (disabled) return;
    if (open) {
      setOpen(false);
      return;
    }
    const base = parseYmd(value) || parseYmd(localDay()) || { y: 2026, m: 1, d: 1 };
    setViewYear(base.y);
    setViewMonth0(base.m - 1);
    setMode("days");
    setOpen(true);
  };

  const closePopover = useCallback(() => {
    setOpen(false);
    setMode("days");
  }, []);

  useLayoutEffect(() => {
    if (!open) {
      setPos((p) => (p.ready ? { ...p, ready: false } : p));
      return;
    }
    const syncPosition = () => {
      const trigger = triggerRef.current;
      const pop = popRef.current;
      if (!trigger || !pop) return;
      const trRect = trigger.getBoundingClientRect();
      const popRect = pop.getBoundingClientRect();
      const margin = 8;
      const gap = 6;
      const vw = window.innerWidth;
      const vh = window.innerHeight;

      let placement: "bottom" | "top" = "bottom";
      let top = trRect.bottom + gap;
      if (top + popRect.height > vh - margin && trRect.top - gap - popRect.height >= margin) {
        placement = "top";
        top = trRect.top - gap - popRect.height;
      } else if (top + popRect.height > vh - margin) {
        top = Math.max(margin, vh - popRect.height - margin);
      }

      const maxLeft = Math.max(margin, vw - popRect.width - margin);
      const left = Math.max(margin, Math.min(maxLeft, trRect.left));
      setPos({ left, top, placement, ready: true });
    };

    syncPosition();
    window.addEventListener("resize", syncPosition);
    window.addEventListener("scroll", syncPosition, true);
    return () => {
      window.removeEventListener("resize", syncPosition);
      window.removeEventListener("scroll", syncPosition, true);
    };
  }, [open, mode, viewYear, viewMonth0]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node;
      if (
        popRef.current &&
        !popRef.current.contains(target) &&
        triggerRef.current &&
        !triggerRef.current.contains(target)
      ) {
        closePopover();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closePopover();
        triggerRef.current?.focus();
      }
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("blur", closePopover);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("blur", closePopover);
    };
  }, [open, closePopover]);

  const cells = useMemo(() => buildCalendarGrid(viewYear, viewMonth0), [viewYear, viewMonth0]);

  const stepMonth = (delta: number) => {
    const d = new Date(Date.UTC(viewYear, viewMonth0 + delta, 1));
    const y = Math.max(1, Math.min(9999, d.getUTCFullYear()));
    setViewYear(y);
    setViewMonth0(d.getUTCMonth());
  };

  const stepYear = (delta: number) => {
    setViewYear((y) => Math.max(1, Math.min(9999, y + delta)));
  };

  const isCjk = language === "zh_TW" || language === "zh_CN";
  const monthFullLabel = tr(MONTH_FULL_KEYS[viewMonth0] || "January");
  const headerTitle = isCjk
    ? `${viewYear}\u5e74 ${monthFullLabel}`
    : `${monthFullLabel} ${viewYear}`;

  const triggerText = displayValue ?? (value || placeholder || tr("Select date"));
  const isPlaceholder = !displayValue && !value;

  const handleSelectDay = (ymd: string) => {
    onChange(ymd);
    closePopover();
  };

  const handleToday = () => {
    const t = localDay();
    onChange(t);
    closePopover();
  };

  const handleClear = () => {
    if (onClear) {
      onClear();
    } else {
      onChange("");
    }
    closePopover();
  };

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        disabled={disabled}
        aria-label={ariaLabel || tr("Select date")}
        aria-haspopup="dialog"
        aria-expanded={open}
        className={
          variant === "pill"
            ? "btn-date date-picker-trigger"
            : "input date-picker-trigger date-picker-trigger-input"
        }
        data-open={open ? "true" : "false"}
        data-placeholder={isPlaceholder ? "true" : "false"}
        onClick={(e) => {
          e.stopPropagation();
          openPopover();
        }}
      >
        <span className="date-picker-trigger-text">{triggerText}</span>
        {variant === "input" && (
          <svg
            className="date-picker-cal-icon"
            width="14"
            height="14"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
          >
            <rect x="2" y="3.2" width="12" height="10.8" rx="2" stroke="currentColor" strokeWidth="1.35" />
            <path d="M2 6.5H14M5.2 1.8V4M10.8 1.8V4" stroke="currentColor" strokeWidth="1.35" strokeLinecap="round" />
          </svg>
        )}
      </button>

      {open &&
        createPortal(
          <div
            ref={popRef}
            onMouseDown={(e) => e.stopPropagation()}
            onClick={(e) => e.stopPropagation()}
            className="date-picker-popover"
            role="dialog"
            aria-label={ariaLabel || tr("Select date")}
            data-placement={pos.placement}
            data-ready={pos.ready ? "true" : "false"}
            style={{ left: pos.left, top: pos.top }}
            onContextMenu={(e) => e.preventDefault()}
          >
            <div className="date-picker-head">
              <button
                type="button"
                className="date-picker-title-btn"
                title={tr("Choose month & year")}
                onClick={() => setMode((m) => (m === "days" ? "months" : "days"))}
              >
                <span>{mode === "days" ? headerTitle : `${viewYear}`}</span>
                <span className="date-picker-caret" data-open={mode === "months" ? "true" : "false"}>
                  &#9662;
                </span>
              </button>

              {mode === "days" ? (
                <div className="date-picker-nav">
                  <button
                    type="button"
                    className="date-picker-nav-btn"
                    title={tr("Previous month")}
                    aria-label={tr("Previous month")}
                    onClick={() => stepMonth(-1)}
                  >
                    &#8249;
                  </button>
                  <button
                    type="button"
                    className="date-picker-nav-btn"
                    title={tr("Next month")}
                    aria-label={tr("Next month")}
                    onClick={() => stepMonth(1)}
                  >
                    &#8250;
                  </button>
                </div>
              ) : (
                <div className="date-picker-nav">
                  <button
                    type="button"
                    className="date-picker-nav-btn"
                    title={tr("Previous year")}
                    aria-label={tr("Previous year")}
                    onClick={() => stepYear(-1)}
                  >
                    &#8249;
                  </button>
                  <button
                    type="button"
                    className="date-picker-nav-btn"
                    title={tr("Next year")}
                    aria-label={tr("Next year")}
                    onClick={() => stepYear(1)}
                  >
                    &#8250;
                  </button>
                </div>
              )}
            </div>

            {mode === "days" ? (
              <>
                <div className="date-picker-weekdays" aria-hidden="true">
                  {WEEKDAY_KEYS.map((wk) => (
                    <span key={wk} className="date-picker-weekday">
                      {tr(wk)}
                    </span>
                  ))}
                </div>
                <div className="date-picker-days" role="grid">
                  {cells.map((cell) => {
                    const isSelected = cell.ymd === value;
                    const isToday = cell.ymd === todayStr;
                    return (
                      <button
                        key={cell.ymd}
                        type="button"
                        className="date-picker-day"
                        data-outside={!cell.inMonth ? "true" : "false"}
                        data-selected={isSelected ? "true" : "false"}
                        data-today={isToday ? "true" : "false"}
                        aria-pressed={isSelected}
                        onClick={() => handleSelectDay(cell.ymd)}
                      >
                        {cell.day}
                      </button>
                    );
                  })}
                </div>
              </>
            ) : (
              <div className="date-picker-months">
                {MONTH_SHORT_KEYS.map((mk, idx) => {
                  const isActive = idx === viewMonth0;
                  const isCurrent =
                    viewYear === parsedToday.y && idx === parsedToday.m - 1;
                  return (
                    <button
                      key={mk}
                      type="button"
                      className="date-picker-month-btn"
                      data-selected={isActive ? "true" : "false"}
                      data-today={isCurrent ? "true" : "false"}
                      onClick={() => {
                        setViewMonth0(idx);
                        setMode("days");
                      }}
                    >
                      {tr(mk)}
                    </button>
                  );
                })}
              </div>
            )}

            <div className="date-picker-foot">
              {allowClear || onClear ? (
                <button
                  type="button"
                  className="date-picker-foot-btn"
                  onClick={handleClear}
                >
                  {tr("Clear")}
                </button>
              ) : (
                <span />
              )}
              <button
                type="button"
                className="date-picker-foot-btn is-accent"
                onClick={handleToday}
              >
                {tr("Today")}
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
