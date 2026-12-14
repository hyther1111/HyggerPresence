import { formatTime, fmtTr } from "./format";
import {
  buildHeatmapGrid,
  colors,
  type Dashboard,
  type HeatmapStats,
} from "./statistics";
import { DARK, LIGHT, parseHexColor, type ThemePalette } from "../theme";

export type ShareHeatmapInput = {
  stats: HeatmapStats;
  dayFrom: string;
  dayTo: string;
};

export const blocks = {
  header: "Title & date range",
  metrics: "Summary cards",
  chart: "Activity chart",
  heatmap: "Reading heatmap & streak",
  list: "Most read visual novels",
};
export type Key = keyof typeof blocks;
export const keys = Object.keys(blocks) as Key[];
export type Block = { x: number; y: number; w: number; h: number; visible: boolean };
export type Options = {
  canvas_w: number;
  canvas_h: number;
  blocks: Record<Key, Block>;
  theme: string;
  show_covers: boolean;
  top_n: number;
  snap: boolean;
  title: string;
  subtitle: string;
  background: string;
};
export const clamp = (n: number, min: number, max: number) =>
  Math.max(min, Math.min(max, Math.round(n)));
function box(x: number, y: number, w: number, h: number, visible = true) {
  return { x, y, w, h, visible };
}
export function preset(name: string, n: number, includeHeatmap = false) {
  if (name === "banner") {
    const hmH = 184;
    const h = includeHeatmap ? 520 + hmH + 12 : 520;
    return {
      canvas_w: 1120,
      canvas_h: h,
      blocks: {
        header: box(28, 22, 520, 62),
        metrics: box(564, 20, 528, 84),
        chart: box(28, 116, 520, 376),
        heatmap: box(28, 508, 1064, hmH, includeHeatmap),
        list: box(564, 116, 528, 376),
      },
    };
  }
  if (name === "two_col") {
    const baseH = Math.max(560, 132 + Math.max(360, n * 54 + 54));
    const hmH = 174;
    const h = includeHeatmap ? baseH + hmH + 16 : baseH;
    return {
      canvas_w: 1040,
      canvas_h: h,
      blocks: {
        header: box(28, 24, 984, 62),
        metrics: box(28, 100, 432, 92),
        chart: box(28, 208, 432, baseH - 232),
        heatmap: box(28, baseH - 8, 984, hmH, includeHeatmap),
        list: box(480, 100, 532, baseH - 124),
      },
    };
  }
  const list = Math.max(180, n * 60 + 52);
  const hmH = 156;
  return {
    canvas_w: 880,
    canvas_h: (includeHeatmap ? 412 + hmH + 16 : 412) + list,
    blocks: {
      header: box(28, 24, 824, 60),
      metrics: box(28, 100, 824, 88),
      chart: box(28, 204, 824, 164),
      heatmap: box(28, 384, 824, hmH, includeHeatmap),
      list: box(28, includeHeatmap ? 384 + hmH + 16 : 384, 824, list),
    },
  };
}
export function normalize(raw: unknown): Options {
  const src = (raw || {}) as Partial<Options>;
  const n = clamp(Number(src.top_n) || 8, 1, 12);
  const hmVisible = Boolean(src.blocks?.heatmap?.visible);
  const def = preset("stacked", n, hmVisible);
  const cw = clamp(src.canvas_w || def.canvas_w, 560, 1400),
    ch = clamp(src.canvas_h || def.canvas_h, 320, 2000);
  for (const k of keys) {
    const b = { ...def.blocks[k], ...src.blocks?.[k] };
    b.w = clamp(b.w, 160, cw - 16);
    b.h = clamp(b.h, 52, ch - 16);
    b.x = clamp(b.x, 8, cw - b.w - 8);
    b.y = clamp(b.y, 8, ch - b.h - 8);
    def.blocks[k] = b;
  }
  return {
    theme: "auto",
    snap: true,
    show_covers: true,
    title: "",
    subtitle: "",
    background: "",
    ...src,
    canvas_w: cw,
    canvas_h: ch,
    top_n: n,
    blocks: def.blocks,
  };
}

function mixHex(aHex: string, bHex: string, weightA: number): string {
  const a = parseHexColor(aHex);
  const b = parseHexColor(bHex);
  if (!a || !b) return aHex;
  const w = Math.max(0, Math.min(1, weightA));
  const r = Math.round((a.r * w + b.r * (1 - w)) * 255);
  const g = Math.round((a.g * w + b.g * (1 - w)) * 255);
  const bl = Math.round((a.b * w + b.b * (1 - w)) * 255);
  return `rgb(${r}, ${g}, ${bl})`;
}

export function drawShare(
  canvas: HTMLCanvasElement,
  opt: Options,
  data: Dashboard,
  app: ThemePalette,
  tr: (s: string) => string,
  images: Map<string, HTMLImageElement>,
  heatmap?: ShareHeatmapInput,
) {
  const ctx = canvas.getContext("2d")!;
  const p = opt.theme === "dark" ? DARK : opt.theme === "light" ? LIGHT : app;
  ctx.fillStyle = opt.background || p.bg;
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.textBaseline = "middle";
  function text(
    s: string,
    x: number,
    y: number,
    w: number,
    pt = 10,
    weight = 400,
    color = p.subtext,
    align: CanvasTextAlign = "left",
  ) {
    ctx.font = weight + " " + pt + 'pt "Segoe UI", "Microsoft JhengHei UI", sans-serif';
    ctx.textAlign = align;
    ctx.fillStyle = color;
    if (ctx.measureText(s).width > w) {
      const chars = Array.from(s);
      let lo = 0,
        hi = chars.length;
      while (lo < hi) {
        const mid = Math.ceil((lo + hi) / 2);
        if (ctx.measureText(chars.slice(0, mid).join("") + "…").width <= w) lo = mid;
        else hi = mid - 1;
      }
      s = chars.slice(0, lo).join("") + "…";
    }
    ctx.fillText(s, x, y);
  }
  function rect(x: number, y: number, w: number, h: number, r = 10, color = p.surface, stroke = true) {
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, r);
    ctx.fillStyle = color;
    ctx.fill();
    if (stroke) {
      ctx.strokeStyle = p.border;
      ctx.stroke();
    }
  }
  for (const k of keys) {
    const { x, y, w, h, visible } = opt.blocks[k];
    if (!visible) continue;
    ctx.save();
    ctx.translate(x, y);
    ctx.beginPath();
    ctx.rect(0, 0, w, h);
    ctx.clip();
    if (k === "header") {
      text(opt.title || tr("Reading Statistics"), 0, 16, w, 18, 700, p.text);
      text(
        opt.subtitle ||
          data.label +
            "  ·  " +
            data.dayFrom +
            " → " +
            data.dayTo +
            " (" +
            fmtTr(tr("%d days"), data.days) +
            ")",
        0,
        42,
        w,
      );
    } else if (k === "metrics") {
      const horizontal = w >= 360 || w >= h * 1.4;
      const width = horizontal ? (w - 20) / 3 : w,
        height = horizontal ? h : Math.max(36, (h - 16) / 3);
      ["TIME READ", "VISUAL NOVELS", "SESSIONS"].forEach((label, i) => {
        const left = horizontal ? (width + 10) * i : 0,
          top = horizontal ? 0 : (height + 8) * i;
        rect(left, top, width, height);
        text(tr(label), left + 12, top + (horizontal ? 19 : 14), width - 24, 8, 700);
        text(
          [formatTime(data.seconds), String(data.rows.length), String(data.sessions)][i],
          left + 12,
          top + (horizontal ? 30 + Math.max(24, h - 36) / 2 : 20 + Math.max(18, height - 24) / 2),
          width - 24,
          horizontal && width >= 130 ? 16 : 13,
          700,
          p.text,
        );
      });
    } else if (k === "chart") {
      rect(0, 0, w, h);
      text(tr(data.monthly ? "PER MONTH" : "PER DAY"), 14, 19, w - 28, 8, 700);
      const plot = Math.max(24, h - 58),
        step = (w - 32) / Math.max(1, data.bars.length),
        bw = Math.max(2.5, Math.min(28, step * 0.68));
      const max = Math.max(...data.bars.map((b) => b.total), 0) || 1;
      data.bars.forEach((b, i) => {
        let by = 34 + plot;
        for (const [vn, secs] of b.parts) {
          if (secs <= 0) continue;
          const bh = (secs / max) * plot;
          by -= bh;
          rect(
            16 + i * step + (step - bw) / 2,
            by,
            bw,
            Math.max(1.5, bh),
            2,
            data.palette.get(vn) || colors[0],
            false,
          );
        }
      });
      if (data.bars.length) text(data.bars[0].label, 16, h - 14, 120, 8);
      if (data.bars.length > 1)
        text(data.bars.at(-1)!.label, w - 16, h - 14, 120, 8, 400, p.subtext, "right");
    } else if (k === "heatmap") {
      rect(0, 0, w, h);
      text(tr("READING ACTIVITY"), 14, 19, w * 0.45, 8, 700);
      const hmStats = heatmap?.stats;
      const streakLabel = hmStats
        ? `${tr("Current streak")}: ${fmtTr(tr("%d d"), hmStats.current_streak)}  \u00b7  ${tr("Longest streak")}: ${fmtTr(tr("%d d"), hmStats.longest_streak)}`
        : "";
      if (streakLabel) {
        text(streakLabel, w - 14, 19, w * 0.62, 8.5, 600, p.text, "right");
      }
      if (heatmap) {
        const grid = buildHeatmapGrid(hmStats?.days || [], heatmap.dayFrom, heatmap.dayTo);
        const cols = Math.max(1, grid.weeks.length);
        const padX = 14;
        const topY = 34;
        const botPad = 14;
        const availW = Math.max(60, w - padX * 2);
        const availH = Math.max(42, h - topY - botPad);
        // Scale cell size and gap dynamically from available block dimensions to fill card width & height cleanly
        const baseGap = Math.max(1.5, Math.min(4.5, availW / (cols * 5.2)));
        const cellW = (availW - baseGap * (cols - 1)) / cols;
        const cellH = (availH - baseGap * 6) / 7;
        const cell = Math.max(2.5, Math.min(cellW, cellH));
        const maxGapX = Math.max(baseGap, cell * 0.45);
        const idealGapX = cols > 1 ? (availW - cols * cell) / (cols - 1) : baseGap;
        const gapX = Math.max(baseGap, Math.min(maxGapX, idealGapX));
        const gapY = baseGap;
        const gridW = cols * cell + (cols - 1) * gapX;
        const gridH = 7 * cell + 6 * gapY;
        const startX = padX + Math.max(0, (availW - gridW) / 2);
        const startY = topY + Math.max(0, (availH - gridH) / 2);
        const outFill = p.dark
          ? mixHex("#7d838f", p.surface, 0.14)
          : mixHex("#8a909b", p.surface, 0.12);
        const outStroke = p.dark
          ? "rgba(175, 182, 196, 0.28)"
          : "rgba(120, 128, 142, 0.34)";
        const levelColors: Record<0 | 1 | 2 | 3 | 4, string> = {
          0: mixHex(p.border, p.surface2, 0.48),
          1: mixHex(p.accent, p.surface2, 0.28),
          2: mixHex(p.accent, p.surface2, 0.52),
          3: mixHex(p.accent, p.surface2, 0.76),
          4: p.accent,
        };
        const radius = Math.max(1.5, Math.min(4, cell * 0.24));
        grid.weeks.forEach((week, colIdx) => {
          week.forEach((c, rowIdx) => {
            const cx = startX + colIdx * (cell + gapX);
            const cy = startY + rowIdx * (cell + gapY);
            if (c.inRange) {
              rect(cx, cy, cell, cell, radius, levelColors[c.level], false);
            } else {
              rect(cx, cy, cell, cell, radius, outFill, false);
              if (cell >= 4) {
                ctx.beginPath();
                ctx.roundRect(cx + 0.5, cy + 0.5, cell - 1, cell - 1, Math.max(1, radius - 0.5));
                ctx.strokeStyle = outStroke;
                ctx.lineWidth = 1;
                ctx.stroke();
              }
            }
          });
        });
      }
    } else {
      rect(0, 0, w, h);
      text(tr("MOST READ VISUAL NOVELS"), 16, 21, w - 32, 8, 700);
      const games = data.rows.slice(0, opt.top_n);
      if (!games.length)
        text(
          tr("Nothing recorded in this range yet."),
          w / 2,
          h / 2,
          w - 32,
          10,
          400,
          p.subtext,
          "center",
        );
      const rh = Math.min(62, Math.max(38, (h - 44) / games.length)),
        th = Math.max(26, Math.min(46, rh - 12)),
        tw = th * 0.75;
      games.forEach((g, i) => {
        const top = 36 + i * rh;
        if (top + rh * 0.55 > h - 4) return;
        let left = 16;
        if (opt.show_covers && w >= 260) {
          const ty = top + (rh - th) / 2,
            img = g.image && images.get(g.image);
          rect(16, ty, tw, th, 4, p.surface2);
          if (img instanceof HTMLImageElement && img.naturalWidth) {
            ctx.save();
            ctx.clip();
            const scale = Math.max(tw / img.naturalWidth, th / img.naturalHeight);
            const iw = img.naturalWidth * scale,
              ih = img.naturalHeight * scale;
            ctx.drawImage(img, 16 + (tw - iw) / 2, ty + (th - ih) / 2, iw, ih);
            ctx.restore();
          } else text("#" + (i + 1), 16 + tw / 2, ty + th / 2, tw, 8, 700, p.subtext, "center");
          left += tw + 12;
        }
        const width = w - 16 - left,
          timeW = Math.min(155, width * 0.42),
          pt = rh >= 46 ? 10 : 9;
        text(
          g.title || g.vndb_id || tr("Untitled"),
          left,
          top + 14,
          width - timeW - 8,
          pt,
          600,
          p.text,
        );
        text(
          formatTime(g.seconds) +
            "  ·  " +
            (data.seconds ? (100 * g.seconds) / data.seconds : 0).toFixed(1) +
            "%",
          w - 16,
          top + 14,
          timeW,
          pt,
          600,
          p.subtext,
          "right",
        );
        const by = top + Math.min(rh - 12, 29);
        rect(left, by, width, 7, 3.5, p.surface2, false);
        rect(
          left,
          by,
          Math.max(5, (width * g.seconds) / (games[0].seconds || 1)),
          7,
          3.5,
          colors[i % colors.length],
          false,
        );
      });
    }
    ctx.restore();
  }
}
