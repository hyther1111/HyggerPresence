import React, { useEffect, useRef, useState } from "react";
import { useI18n } from "../i18n";

interface NumberInputProps {
  value: number;
  onChange: (value: number) => void;
  onBlur?: () => void;
  onCommit?: () => void;
  min?: number;
  max?: number;
  step?: number;
  suffix?: string;
  width?: number;
  disabled?: boolean;
  ariaLabel?: string;
}

/**
 * Custom themed numeric input with styled up/down stepper controls.
 * Replaces native browser `<input type="number">` spin buttons across all 4 themes
 * (`Dark`, `Light`, `M3E Dark`, `M3E Light`) with hover/press feedback and hold-to-repeat.
 */
export function NumberInput({
  value,
  onChange,
  onBlur,
  onCommit,
  min,
  max,
  step = 1,
  suffix,
  width = 132,
  disabled = false,
  ariaLabel,
}: NumberInputProps) {
  const { tr } = useI18n();
  const [draft, setDraft] = useState<string | null>(null);
  const focusedRef = useRef(false);
  const valRef = useRef(value);
  valRef.current = value;
  const repeatDelayRef = useRef<number | null>(null);
  const repeatIntervalRef = useRef<number | null>(null);

  useEffect(() => {
    if (!focusedRef.current) {
      setDraft(null);
    }
  }, [value]);

  const stopRepeat = () => {
    if (repeatDelayRef.current !== null) {
      window.clearTimeout(repeatDelayRef.current);
      repeatDelayRef.current = null;
    }
    if (repeatIntervalRef.current !== null) {
      window.clearInterval(repeatIntervalRef.current);
      repeatIntervalRef.current = null;
    }
  };

  useEffect(() => stopRepeat, []);

  const clampVal = (v: number) => {
    let n = v;
    if (min !== undefined) n = Math.max(min, n);
    if (max !== undefined) n = Math.min(max, n);
    return n;
  };

  const stepBy = (dir: 1 | -1) => {
    if (disabled) return;
    const base = Number.isFinite(valRef.current) ? valRef.current : (min ?? 0);
    const next = clampVal(base + dir * step);
    valRef.current = next;
    setDraft(null);
    onChange(next);
  };

  const startHold = (dir: 1 | -1, e: React.PointerEvent) => {
    if (e.button !== 0 || disabled) return;
    e.preventDefault();
    stepBy(dir);
    stopRepeat();
    repeatDelayRef.current = window.setTimeout(() => {
      repeatIntervalRef.current = window.setInterval(() => stepBy(dir), 65);
    }, 360);
  };

  const atMax = max !== undefined && value >= max;
  const atMin = min !== undefined && value <= min;

  return (
    <div
      className="number-input"
      style={{ width }}
      data-disabled={disabled ? "true" : "false"}
    >
      <input
        type="number"
        className="number-input-field"
        min={min}
        max={max}
        step={step}
        value={draft !== null ? draft : value}
        disabled={disabled}
        aria-label={ariaLabel}
        onWheel={(e) => e.currentTarget.blur()}
        onFocus={() => {
          focusedRef.current = true;
        }}
        onChange={(e) => {
          const raw = e.target.value;
          setDraft(raw);
          if (raw.trim() === "" || raw.trim() === "-") return;
          const parsed = Number(raw);
          if (Number.isFinite(parsed)) {
            onChange(parsed);
          }
        }}
        onBlur={() => {
          focusedRef.current = false;
          setDraft(null);
          onBlur?.();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            setDraft(null);
            onCommit?.();
          }
        }}
      />
      {suffix && <span className="number-input-suffix">{suffix}</span>}
      <div className="number-input-steppers">
        <button
          type="button"
          className="number-input-btn"
          tabIndex={-1}
          disabled={disabled || atMax}
          aria-label={tr("Increment")}
          onPointerDown={(e) => startHold(1, e)}
          onPointerUp={stopRepeat}
          onPointerLeave={stopRepeat}
          onPointerCancel={stopRepeat}
        >
          <svg width="9" height="9" viewBox="0 0 10 10" fill="none" aria-hidden="true">
            <path
              d="M2.2 6.5L5 3.5L7.8 6.5"
              stroke="currentColor"
              strokeWidth="1.55"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
        </button>
        <button
          type="button"
          className="number-input-btn"
          tabIndex={-1}
          disabled={disabled || atMin}
          aria-label={tr("Decrement")}
          onPointerDown={(e) => startHold(-1, e)}
          onPointerUp={stopRepeat}
          onPointerLeave={stopRepeat}
          onPointerCancel={stopRepeat}
        >
          <svg width="9" height="9" viewBox="0 0 10 10" fill="none" aria-hidden="true">
            <path
              d="M2.2 3.5L5 6.5L7.8 3.5"
              stroke="currentColor"
              strokeWidth="1.55"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
        </button>
      </div>
    </div>
  );
}
