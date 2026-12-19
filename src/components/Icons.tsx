/**
 * Exact 1:1 SVG translations of every QPainter vector icon from `hp2/ui.py`:
 * - `paint_burger` (`hp2/ui.py:283-295`)
 * - `paint_caption` (`hp2/ui.py:298-326`)
 * - `paint_nav_icon` (`hp2/ui.py:1054-1096`)
 * - `paint_sun` (`hp2/ui.py:1099-1116`)
 * - `paint_moon` (`hp2/ui.py:1119-1132`)
 * - `gamepad_pixmap` (`hp2/ui.py:1135-1160`)
 * - `view_mode_pixmap` (`hp2/ui.py:1614-1638`)
 * - `trash_pixmap` (`hp2/ui.py:3866-3895`)
 * - `reload_pixmap` (`hp2/ui.py:3898-3953`)
 * - `RouteGrip.paintEvent` (`hp2/ui.py:8629-8644`)
 */

import { useId } from "react";

export type NavIconKind =
  | "library"
  | "detection"
  | "statistics"
  | "screenshots"
  | "texthook"
  | "settings";
export type CaptionIconKind = "min" | "max" | "restore" | "close";

export function BurgerIcon({ size = 18, color = "#8b95a5" }: { size?: number; color?: string }) {
  const step = size / 4.0;
  const x1 = size * 0.18;
  const x2 = size * 0.82;
  return (
    <svg
      width={size}
      height={size}
      viewBox={`0 0 ${size} ${size}`}
      fill="none"
      aria-hidden="true"
    >
      {[1, 2, 3].map((idx) => (
        <line
          key={idx}
          x1={x1}
          y1={step * idx}
          x2={x2}
          y2={step * idx}
          stroke={color}
          strokeWidth={1.8}
          strokeLinecap="round"
        />
      ))}
    </svg>
  );
}

export function CaptionIcon({
  kind,
  size = 13,
  color = "#9aa4b2",
}: {
  kind: CaptionIconKind;
  size?: number;
  color?: string;
}) {
  const margin = 2.5;
  return (
    <svg
      width={size}
      height={size}
      viewBox={`0 0 ${size} ${size}`}
      fill="none"
      style={{ color }}
      aria-hidden="true"
    >
      {kind === "min" && (
        <line
          x1={margin}
          y1={size - margin - 1}
          x2={size - margin}
          y2={size - margin - 1}
          stroke="currentColor"
          strokeWidth={1.3}
          strokeLinecap="round"
        />
      )}
      {kind === "max" && (
        <rect
          x={margin}
          y={margin}
          width={size - 2 * margin}
          height={size - 2 * margin}
          rx={1.5}
          ry={1.5}
          stroke="currentColor"
          strokeWidth={1.3}
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      )}
      {kind === "restore" && (
        <>
          <rect
            x={margin}
            y={margin + 2}
            width={size - 2 * margin - 2}
            height={size - 2 * margin - 2}
            rx={1.5}
            ry={1.5}
            stroke="currentColor"
            strokeWidth={1.3}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
          <line
            x1={margin + 2}
            y1={margin + 2}
            x2={size - margin}
            y2={margin + 2}
            stroke="currentColor"
            strokeWidth={1.3}
            strokeLinecap="round"
          />
          <line
            x1={size - margin}
            y1={margin + 2}
            x2={size - margin}
            y2={size - margin - 1}
            stroke="currentColor"
            strokeWidth={1.3}
            strokeLinecap="round"
          />
        </>
      )}
      {kind === "close" && (
        <>
          <line
            x1={margin}
            y1={margin}
            x2={size - margin}
            y2={size - margin}
            stroke="currentColor"
            strokeWidth={1.3}
            strokeLinecap="round"
          />
          <line
            x1={size - margin}
            y1={margin}
            x2={margin}
            y2={size - margin}
            stroke="currentColor"
            strokeWidth={1.3}
            strokeLinecap="round"
          />
        </>
      )}
    </svg>
  );
}

/** Exact port of `hp2/ui.py:paint_nav_icon(kind, colour, size=18)`. */
export function NavIcon({
  kind,
  size = 18,
  color = "currentColor",
}: {
  kind: NavIconKind;
  size?: number;
  color?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 18 18"
      fill="none"
      style={{ flex: "0 0 auto" }}
      aria-hidden="true"
    >
      {kind === "library" && (
        <>
          <rect x={2.5} y={2.5} width={5.5} height={5.5} rx={1.5} ry={1.5} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <rect x={10.0} y={2.5} width={5.5} height={5.5} rx={1.5} ry={1.5} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <rect x={2.5} y={10.0} width={5.5} height={5.5} rx={1.5} ry={1.5} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <rect x={10.0} y={10.0} width={5.5} height={5.5} rx={1.5} ry={1.5} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
        </>
      )}
      {kind === "detection" && (
        <>
          <circle cx={9} cy={9} r={6.5} stroke={color} strokeWidth={1.7} />
          <polygon points="7.4,6.0 12.2,9.0 7.4,12.0" fill={color} />
        </>
      )}
      {kind === "statistics" && (
        <>
          <rect x={2.5} y={10.0} width={3.2} height={5.5} rx={1.2} ry={1.2} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <rect x={7.4} y={6.0} width={3.2} height={9.5} rx={1.2} ry={1.2} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <rect x={12.3} y={3.0} width={3.2} height={12.5} rx={1.2} ry={1.2} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
        </>
      )}
      {kind === "screenshots" && (
        <>
          <rect x={2.0} y={4.5} width={14.0} height={10.5} rx={2.5} ry={2.5} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <circle cx={9.0} cy={9.7} r={2.5} stroke={color} strokeWidth={1.7} />
          <polyline points="6.0,4.5 7.2,2.8 10.8,2.8 12.0,4.5" stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
        </>
      )}
      {kind === "texthook" && (
        <>
          <rect x={2.5} y={3.0} width={13.0} height={9.2} rx={2.2} ry={2.2} stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
          <line x1={5.3} y1={6.4} x2={12.7} y2={6.4} stroke={color} strokeWidth={1.6} strokeLinecap="round" />
          <line x1={5.3} y1={9.2} x2={10.4} y2={9.2} stroke={color} strokeWidth={1.6} strokeLinecap="round" />
          <polyline points="5.5,12.2 5.5,15.2 8.7,12.2" stroke={color} strokeWidth={1.7} strokeLinecap="round" strokeLinejoin="round" />
        </>
      )}
      {kind === "settings" && (
        <>
          <circle cx={9} cy={9} r={2.5} stroke={color} strokeWidth={1.7} />
          <circle cx={9} cy={9} r={6.0} stroke={color} strokeWidth={1.7} />
        </>
      )}
    </svg>
  );
}

/** Exact port of `hp2/ui.py:view_mode_pixmap(mode, size=20, colour)`. */
export function ViewModeIcon({
  mode,
  size = 20,
  color = "currentColor",
}: {
  mode: "list" | "grid";
  size?: number;
  color?: string;
}) {
  if (mode === "grid") {
    const side = 7.0;
    const gap = 2.4;
    return (
      <svg width={size} height={size} viewBox="0 0 20 20" fill="none" aria-hidden="true">
        {[0, 1].map((row) =>
          [0, 1].map((col) => (
            <rect
              key={`${row}-${col}`}
              x={1.8 + col * (side + gap)}
              y={1.8 + row * (side + gap)}
              width={side}
              height={side}
              rx={1.8}
              ry={1.8}
              fill={color}
            />
          )),
        )}
      </svg>
    );
  }
  return (
    <svg width={size} height={size} viewBox="0 0 20 20" fill="none" aria-hidden="true">
      {[0, 1, 2].map((row) => {
        const y = 3.4 + row * 5.6;
        return (
          <g key={row}>
            <rect x={1.8} y={y} width={3.2} height={3.2} rx={1.0} ry={1.0} fill={color} />
            <rect x={6.8} y={y + 0.6} width={11.4} height={2.0} rx={1.0} ry={1.0} fill={color} />
          </g>
        );
      })}
    </svg>
  );
}

/** Compact vertical double-arrow sort icon (`⇅`) matching Library header icon buttons. */
export function SortIcon({
  size = 17,
  color = "currentColor",
}: {
  size?: number;
  color?: string;
}) {
  return (
    <svg width={size} height={size} viewBox="0 0 18 18" fill="none" aria-hidden="true">
      <path
        d="M6.2 14.2V3.8M6.2 3.8L3.6 6.4M6.2 3.8L8.8 6.4"
        stroke={color}
        strokeWidth={1.65}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M11.8 3.8V14.2M11.8 14.2L9.2 11.6M11.8 14.2L14.4 11.6"
        stroke={color}
        strokeWidth={1.65}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/** Compact horizontal sliders icon matching Library icon buttons. */
export function SlidersIcon({
  size = 16,
  color = "currentColor",
}: {
  size?: number;
  color?: string;
}) {
  return (
    <svg width={size} height={size} viewBox="0 0 18 18" fill="none" aria-hidden="true">
      <line x1={2.5} y1={5.5} x2={5.5} y2={5.5} stroke={color} strokeWidth={1.65} strokeLinecap="round" />
      <line x1={9.5} y1={5.5} x2={15.5} y2={5.5} stroke={color} strokeWidth={1.65} strokeLinecap="round" />
      <circle cx={7.5} cy={5.5} r={2} stroke={color} strokeWidth={1.65} />
      <line x1={2.5} y1={12.5} x2={8.5} y2={12.5} stroke={color} strokeWidth={1.65} strokeLinecap="round" />
      <line x1={12.5} y1={12.5} x2={15.5} y2={12.5} stroke={color} strokeWidth={1.65} strokeLinecap="round" />
      <circle cx={10.5} cy={12.5} r={2} stroke={color} strokeWidth={1.65} />
    </svg>
  );
}

/** Exact port of `hp2/ui.py:reload_pixmap(size=20, colour)`. */
export function ReloadIcon({
  size = 18,
  color = "currentColor",
}: {
  size?: number;
  color?: string;
}) {
  const c = 32;
  const r = 64 * 0.3;
  const pt = (deg: number): [number, number] => {
    const rad = (deg * Math.PI) / 180;
    return [c + r * Math.cos(rad), c - r * Math.sin(rad)];
  };
  const startDeg = 55;
  const endDeg = 355;
  const [sx, sy] = pt(startDeg);
  const [ex, ey] = pt(endDeg);
  const rad = (endDeg * Math.PI) / 180;
  const tanX = -Math.sin(rad);
  const tanY = -Math.cos(rad);
  const norX = Math.cos(rad);
  const norY = -Math.sin(rad);
  const headLen = 64 * 0.25;
  const headHalf = 64 * 0.17;
  const p1 = `${(ex + tanX * headLen).toFixed(2)},${(ey + tanY * headLen).toFixed(2)}`;
  const p2 = `${(ex + norX * headHalf).toFixed(2)},${(ey + norY * headHalf).toFixed(2)}`;
  const p3 = `${(ex - norX * headHalf).toFixed(2)},${(ey - norY * headHalf).toFixed(2)}`;

  return (
    <svg width={size} height={size} viewBox="0 0 64 64" fill="none" aria-hidden="true">
      <path
        d={`M ${sx.toFixed(2)} ${sy.toFixed(2)} A ${r.toFixed(2)} ${r.toFixed(2)} 0 1 0 ${ex.toFixed(2)} ${ey.toFixed(2)}`}
        stroke={color}
        strokeWidth={64 * 0.115}
        strokeLinecap="butt"
      />
      <polygon points={`${p1} ${p2} ${p3}`} fill={color} />
    </svg>
  );
}

/** Exact port of `hp2/ui.py:trash_pixmap(size=16, colour="#c0453f")`. */
export function TrashIcon({
  size = 16,
  color = "#c0453f",
}: {
  size?: number;
  color?: string;
}) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <line x1={3} y1={4.5} x2={13} y2={4.5} stroke={color} strokeWidth={1.5} strokeLinecap="round" />
      <polyline
        points="6.2,4.5 6.8,2.9 9.2,2.9 9.8,4.5"
        stroke={color}
        strokeWidth={1.5}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M 4.6 6.2 L 5.3 13.1 Q 5.4 13.6 5.9 13.6 L 10.1 13.6 Q 10.6 13.6 10.7 13.1 L 11.4 6.2"
        stroke={color}
        strokeWidth={1.5}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <line x1={6.9} y1={7.4} x2={7.1} y2={12.3} stroke={color} strokeWidth={1.5} strokeLinecap="round" />
      <line x1={9.1} y1={7.4} x2={8.9} y2={12.3} stroke={color} strokeWidth={1.5} strokeLinecap="round" />
    </svg>
  );
}

/** Exact port of `hp2/ui.py:gamepad_pixmap(colour="#57f287", size=14)`. */
export function GamepadIcon({
  size = 14,
  color = "#57f287",
}: {
  size?: number;
  color?: string;
}) {
  const maskId = useId();
  const w = Math.round(size * 1.2);
  return (
    <svg
      width={w}
      height={size}
      viewBox={`0 0 ${w} ${size}`}
      fill="none"
      style={{ flex: "0 0 auto", display: "block" }}
      aria-hidden="true"
    >
      <defs>
        <mask id={maskId}>
          <rect width={w} height={size} fill="white" />
          <rect x={3.6} y={3.9} width={1.2} height={4.6} rx={0.55} fill="black" />
          <rect x={2.3} y={5.3} width={3.9} height={1.2} rx={0.55} fill="black" />
          <circle cx={w - 5.1 + 0.7} cy={4.4 + 0.7} r={0.7} fill="black" />
          <circle cx={w - 3.5 + 0.7} cy={6.2 + 0.7} r={0.7} fill="black" />
        </mask>
      </defs>
      <g mask={`url(#${maskId})`} fill={color}>
        <ellipse cx={1.1 + 2.3} cy={5.1 + 3.0} rx={2.3} ry={3.0} />
        <ellipse cx={w - 5.7 + 2.3} cy={5.1 + 3.0} rx={2.3} ry={3.0} />
        <rect x={1.5} y={2.3} width={w - 3.0} height={7.2} rx={3.5} ry={3.5} />
      </g>
    </svg>
  );
}

/** Exact port of `hp2/ui.py:RouteGrip.paintEvent()`. */
export function RouteGripIcon() {
  return (
    <svg width={16} height={30} viewBox="0 0 16 30" fill="none" aria-hidden="true">
      {[-6, -2, 2, 6].map((step) => (
        <line
          key={step}
          x1={4}
          y1={15 + step}
          x2={12}
          y2={15 + step}
          stroke="currentColor"
          strokeWidth={2}
          strokeLinecap="round"
        />
      ))}
    </svg>
  );
}

export function SunIcon({ size = 18, color = "#f5c451" }: { size?: number; color?: string }) {
  const c = size / 2;
  return (
    <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} fill="none" aria-hidden="true">
      <circle cx={c} cy={c} r={4} fill={color} />
      {Array.from({ length: 8 }, (_, step) => {
        const rad = (step * 45 * Math.PI) / 180;
        return (
          <line
            key={step}
            x1={c + 5.6 * Math.cos(rad)}
            y1={c + 5.6 * Math.sin(rad)}
            x2={c + 8.0 * Math.cos(rad)}
            y2={c + 8.0 * Math.sin(rad)}
            stroke={color}
            strokeWidth={1.6}
            strokeLinecap="round"
          />
        );
      })}
    </svg>
  );
}

export function MoonIcon({ size = 18, color = "#f2f4f8" }: { size?: number; color?: string }) {
  return (
    <svg width={size} height={size} viewBox="0 0 18 18" fill="none" aria-hidden="true">
      <defs>
        <mask id="hp-moon-mask">
          <rect width="18" height="18" fill="white" />
          <circle cx="13" cy="7.5" r="6" fill="black" />
        </mask>
      </defs>
      <circle cx="9" cy="9" r="6" fill={color} mask="url(#hp-moon-mask)" />
    </svg>
  );
}

export function SizeGripIcon() {
  return (
    <svg width={12} height={12} viewBox="0 0 12 12" fill="none" aria-hidden="true">
      <line x1={3} y1={11} x2={11} y2={3} stroke="currentColor" strokeWidth={1.2} strokeLinecap="round" />
      <line x1={7} y1={11} x2={11} y2={7} stroke="currentColor" strokeWidth={1.2} strokeLinecap="round" />
    </svg>
  );
}
