/**
 * Exact 1:1 port of the theme palettes and Material 3 Expressive HSL palette generator
 * from `hp2/ui.py` (`DARK`, `LIGHT`, `M3E_DARK`, `M3E_LIGHT`, `M3E_SEED_PRESETS`,
 * `build_m3e_palette`, `resolve_theme_palette`, `ink_on`).
 */

export type ThemeKey = "dark" | "light" | "m3e_dark" | "m3e_light";

export interface ThemePalette {
  bg: string;
  sidebar_bg: string;
  surface: string;
  surface2: string;
  surface3: string;
  border: string;
  text: string;
  subtext: string;
  accent: string;
  on_accent: string;
  primary_container: string;
  on_primary_container: string;
  secondary_container: string;
  on_secondary_container: string;
  tertiary_container: string;
  on_tertiary_container: string;
  tertiary: string;
  titlebar: string;
  green: string;
  red: string;
  yellow: string;
  dark: boolean;
  expressive: boolean;
  seed?: string;
}

export const DARK: ThemePalette = {
  bg: "#121212",
  sidebar_bg: "#121212",
  surface: "#1c1c1e",
  surface2: "#26262a",
  surface3: "#2f2f34",
  border: "#2f2f34",
  text: "#e8e8ea",
  subtext: "#9aa0aa",
  accent: "#5b8def",
  on_accent: "#ffffff",
  primary_container: "#5b8def",
  on_primary_container: "#ffffff",
  secondary_container: "#26262a",
  on_secondary_container: "#e8e8ea",
  tertiary_container: "#26262a",
  on_tertiary_container: "#e8e8ea",
  tertiary: "#5b8def",
  titlebar: "#26262a",
  green: "#4ade80",
  red: "#ef4444",
  yellow: "#facc15",
  dark: true,
  expressive: false,
};

export const LIGHT: ThemePalette = {
  bg: "#f4f5f7",
  sidebar_bg: "#f4f5f7",
  surface: "#ffffff",
  surface2: "#e9ebef",
  surface3: "#d5d8de",
  border: "#d5d8de",
  text: "#17181a",
  subtext: "#5d626b",
  accent: "#2f6fed",
  on_accent: "#ffffff",
  primary_container: "#2f6fed",
  on_primary_container: "#ffffff",
  secondary_container: "#e9ebef",
  on_secondary_container: "#17181a",
  tertiary_container: "#e9ebef",
  on_tertiary_container: "#17181a",
  tertiary: "#2f6fed",
  titlebar: "#e9ebef",
  green: "#16a34a",
  red: "#dc2626",
  yellow: "#d97706",
  dark: false,
  expressive: false,
};

// Material 3 Expressive static defaults (violet seed) matching `hp2/ui.py:427-446`
export const M3E_DARK: ThemePalette = {
  bg: "#141218",
  sidebar_bg: "#1c1923",
  surface: "#211e29",
  surface2: "#2c2838",
  surface3: "#353042",
  border: "#3f3850",
  text: "#ece6f5",
  subtext: "#b8aec9",
  accent: "#b69df8",
  on_accent: "#21005d",
  primary_container: "#4f378b",
  on_primary_container: "#eaddff",
  secondary_container: "#3c3248",
  on_secondary_container: "#ece6f5",
  tertiary_container: "#4d2f44",
  on_tertiary_container: "#f5e3ee",
  tertiary: "#f2b8d8",
  titlebar: "#141218",
  green: "#6ee7a8",
  red: "#f28b82",
  yellow: "#fdd663",
  dark: true,
  expressive: true,
};

export const M3E_LIGHT: ThemePalette = {
  bg: "#fef7ff",
  sidebar_bg: "#f3edf7",
  surface: "#ffffff",
  surface2: "#ece6f0",
  surface3: "#e3dce9",
  border: "#d6cde0",
  text: "#1d1b20",
  subtext: "#5c5569",
  accent: "#6750a4",
  on_accent: "#ffffff",
  primary_container: "#eaddff",
  on_primary_container: "#21005d",
  secondary_container: "#ebe3f0",
  on_secondary_container: "#2d2238",
  tertiary_container: "#f5e1eb",
  on_tertiary_container: "#3d2030",
  tertiary: "#7d5260",
  titlebar: "#fef7ff",
  green: "#1e8e3e",
  red: "#b3261e",
  yellow: "#d97706",
  dark: false,
  expressive: true,
};

export const THEMES: Record<ThemeKey, ThemePalette> = {
  dark: DARK,
  light: LIGHT,
  m3e_dark: M3E_DARK,
  m3e_light: M3E_LIGHT,
};

export const THEME_CHOICES: ReadonlyArray<readonly [ThemeKey, string]> = [
  ["dark", "Dark"],
  ["light", "Light"],
  ["m3e_dark", "Material 3 Expressive (Dark)"],
  ["m3e_light", "Material 3 Expressive (Light)"],
];

export const M3E_SEED_DEFAULT = "#6750a4";

export const M3E_SEED_PRESETS: ReadonlyArray<readonly [string, string]> = [
  ["#6750a4", "Violet"],
  ["#d81b60", "Rose"],
  ["#1976d2", "Ocean"],
  ["#0f9d58", "Emerald"],
  ["#ef6c00", "Amber"],
  ["#00838f", "Teal"],
];

/** Parse `#rgb` or `#rrggbb` into normalized `[r, g, b]` in `[0, 1]` and canonical `#rrggbb`. */
export function parseHexColor(
  hex: string | null | undefined,
): { r: number; g: number; b: number; name: string } | null {
  if (!hex) return null;
  let clean = hex.trim().toLowerCase();
  if (clean.startsWith("#")) clean = clean.slice(1);
  if (/^[0-9a-f]{3}$/.test(clean)) {
    clean = clean
      .split("")
      .map((ch) => ch + ch)
      .join("");
  }
  if (!/^[0-9a-f]{6}$/.test(clean)) return null;
  const r = parseInt(clean.slice(0, 2), 16) / 255;
  const g = parseInt(clean.slice(2, 4), 16) / 255;
  const b = parseInt(clean.slice(4, 6), 16) / 255;
  return { r, g, b, name: `#${clean}` };
}

/** Exact Qt `QColor::hslHueF()` and `QColor::hslSaturationF()` conversion. */
function rgbToQtHsl(r: number, g: number, b: number): { h: number; s: number; l: number } {
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const d = max - min;
  const l = (max + min) / 2;

  if (d === 0) {
    return { h: -1, s: 0, l };
  }

  const s = d / (1 - Math.abs(2 * l - 1));
  let h = 0;
  if (max === r) {
    h = ((g - b) / d + (g < b ? 6 : 0)) / 6;
  } else if (max === g) {
    h = ((b - r) / d + 2) / 6;
  } else {
    h = ((r - g) / d + 4) / 6;
  }
  return { h, s, l };
}

function byteHex(v: number): string {
  const clamped = Math.max(0, Math.min(255, Math.round(v * 255)));
  return clamped.toString(16).padStart(2, "0");
}

/**
 * Exact port of `hp2/ui.py:_hsl_hex(h, s, l)` using `QColor.fromHslF`.
 * `h` in `[0, 360)`, `s` in `[0, 1]`, `l` in `[0, 1]`.
 */
export function hslHex(h: number, s: number, l: number): string {
  const hNorm = (((h % 360) + 360) % 360) / 360;
  const sc = Math.max(0, Math.min(1, s));
  const lc = Math.max(0, Math.min(1, l));

  if (sc === 0) {
    const ch = byteHex(lc);
    return `#${ch}${ch}${ch}`;
  }

  const q = lc < 0.5 ? lc * (1 + sc) : lc + sc - lc * sc;
  const p = 2 * lc - q;

  const hue2rgb = (t: number): number => {
    let tt = t;
    if (tt < 0) tt += 1;
    if (tt > 1) tt -= 1;
    if (tt < 1 / 6) return p + (q - p) * 6 * tt;
    if (tt < 1 / 2) return q;
    if (tt < 2 / 3) return p + (q - p) * (2 / 3 - tt) * 6;
    return p;
  };

  const r = hue2rgb(hNorm + 1 / 3);
  const g = hue2rgb(hNorm);
  const b = hue2rgb(hNorm - 1 / 3);
  return `#${byteHex(r)}${byteHex(g)}${byteHex(b)}`;
}

/**
 * Exact 1:1 port of `hp2/ui.py:build_m3e_palette(seed_hex, dark)`.
 * Generates a cohesive Material 3 Expressive tonal palette from any seed color.
 */
export function buildM3ePalette(
  seedHex: string = M3E_SEED_DEFAULT,
  dark = true,
): ThemePalette {
  const parsed = parseHexColor(seedHex) ?? parseHexColor(M3E_SEED_DEFAULT)!;
  const { h, s } = rgbToQtHsl(parsed.r, parsed.g, parsed.b);
  const hDeg = h >= 0 ? h * 360.0 : 260.0;
  const sat = Math.max(0.28, Math.min(0.85, h >= 0 ? s : 0.45));

  if (dark) {
    return {
      bg: hslHex(hDeg, Math.min(0.18, sat * 0.25), 0.075),
      sidebar_bg: hslHex(hDeg, Math.min(0.22, sat * 0.3), 0.11),
      surface: hslHex(hDeg, Math.min(0.22, sat * 0.3), 0.135),
      surface2: hslHex(hDeg, Math.min(0.24, sat * 0.34), 0.185),
      surface3: hslHex(hDeg, Math.min(0.26, sat * 0.36), 0.23),
      border: hslHex(hDeg, Math.min(0.22, sat * 0.3), 0.27),
      text: hslHex(hDeg, 0.22, 0.94),
      subtext: hslHex(hDeg, 0.16, 0.72),
      accent: hslHex(hDeg, Math.min(0.85, sat * 1.1), 0.78),
      on_accent: hslHex(hDeg, Math.min(0.9, sat * 1.1), 0.15),
      primary_container: hslHex(hDeg, Math.min(0.55, sat * 0.85), 0.3),
      on_primary_container: hslHex(hDeg, 0.78, 0.94),
      secondary_container: hslHex((hDeg + 28.0) % 360.0, Math.min(0.38, sat * 0.55), 0.23),
      on_secondary_container: hslHex((hDeg + 28.0) % 360.0, 0.55, 0.92),
      tertiary_container: hslHex((hDeg + 62.0) % 360.0, Math.min(0.45, sat * 0.65), 0.25),
      on_tertiary_container: hslHex((hDeg + 62.0) % 360.0, 0.72, 0.93),
      tertiary: hslHex((hDeg + 62.0) % 360.0, 0.65, 0.82),
      titlebar: hslHex(hDeg, Math.min(0.18, sat * 0.25), 0.075),
      green: "#6ee7a8",
      red: "#f28b82",
      yellow: "#fdd663",
      dark: true,
      expressive: true,
      seed: parsed.name,
    };
  }

  return {
    bg: hslHex(hDeg, Math.min(0.45, sat * 0.55), 0.985),
    sidebar_bg: hslHex(hDeg, Math.min(0.38, sat * 0.48), 0.945),
    surface: hslHex(hDeg, Math.min(0.28, sat * 0.35), 0.965),
    surface2: hslHex(hDeg, Math.min(0.32, sat * 0.42), 0.915),
    surface3: hslHex(hDeg, Math.min(0.35, sat * 0.45), 0.875),
    border: hslHex(hDeg, Math.min(0.26, sat * 0.35), 0.83),
    text: hslHex(hDeg, 0.18, 0.12),
    subtext: hslHex(hDeg, 0.15, 0.38),
    accent: hslHex(hDeg, Math.min(0.75, sat * 1.0), 0.44),
    on_accent: "#ffffff",
    primary_container: hslHex(hDeg, Math.min(0.8, sat * 1.0), 0.9),
    on_primary_container: hslHex(hDeg, Math.min(0.85, sat * 1.1), 0.18),
    secondary_container: hslHex((hDeg + 28.0) % 360.0, Math.min(0.5, sat * 0.65), 0.91),
    on_secondary_container: hslHex((hDeg + 28.0) % 360.0, 0.55, 0.2),
    tertiary_container: hslHex((hDeg + 62.0) % 360.0, Math.min(0.65, sat * 0.8), 0.91),
    on_tertiary_container: hslHex((hDeg + 62.0) % 360.0, 0.65, 0.22),
    tertiary: hslHex((hDeg + 62.0) % 360.0, 0.4, 0.4),
    titlebar: hslHex(hDeg, Math.min(0.45, sat * 0.55), 0.985),
    green: "#1e8e3e",
    red: "#b3261e",
    yellow: "#d97706",
    dark: false,
    expressive: true,
    seed: parsed.name,
  };
}

export function normalizeThemeKey(key: string | null | undefined): ThemeKey {
  const k = (key ?? "dark").trim().toLowerCase();
  if (k === "light" || k === "m3e_dark" || k === "m3e_light") return k;
  return "dark";
}

export function resolveThemePalette(
  themeKey: string | null | undefined,
  seedHex: string = M3E_SEED_DEFAULT,
): ThemePalette {
  const key = normalizeThemeKey(themeKey);
  if (key === "light") return LIGHT;
  if (key === "m3e_dark") return buildM3ePalette(seedHex, true);
  if (key === "m3e_light") return buildM3ePalette(seedHex, false);
  return DARK;
}

/** Exact port of `hp2/ui.py:ink_on(colour)`. */
export function inkOn(colour: string): string {
  const parsed = parseHexColor(colour);
  if (!parsed) return "#ffffff";
  const { l } = rgbToQtHsl(parsed.r, parsed.g, parsed.b);
  return l > 0.55 ? "#0b1114" : "#ffffff";
}

/** Preserve the theme ink when it passes normal-text contrast. */
export function readableInk(background: string, preferred = "#ffffff"): string {
  const luminance = (hex: string) => {
    const c = parseHexColor(hex);
    if (!c) return 0;
    const [r, g, b] = [c.r, c.g, c.b]
      .map(v => v <= 0.04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4);
    return .2126 * r + .7152 * g + .0722 * b;
  };
  const bg = luminance(background), fg = luminance(preferred);
  if ((Math.max(bg, fg) + .05) / (Math.min(bg, fg) + .05) >= 4.5) return preferred;
  return bg > .179 ? "#000000" : "#ffffff";
}

/** Apply a resolved palette onto `:root` CSS Custom Properties & data attributes. */
export function applyThemeToDocument(palette: ThemePalette): void {
  const root = document.documentElement;
  root.dataset.themeMode = palette.dark ? "dark" : "light";
  root.dataset.expressive = palette.expressive ? "true" : "false";

  const vars: Record<string, string> = {
    "--bg": palette.bg,
    "--sidebar-bg": palette.sidebar_bg,
    "--surface": palette.surface,
    "--surface2": palette.surface2,
    "--surface3": palette.surface3,
    "--border": palette.border,
    "--text": palette.text,
    "--subtext": palette.subtext,
    "--accent": palette.accent,
    "--on-accent": readableInk(palette.accent, palette.on_accent),
    "--on-green": readableInk(palette.green),
    "--on-red": readableInk(palette.red),
    "--primary-container": palette.primary_container,
    "--on-primary-container": palette.on_primary_container,
    "--secondary-container": palette.secondary_container,
    "--on-secondary-container": palette.on_secondary_container,
    "--tertiary-container": palette.tertiary_container,
    "--on-tertiary-container": palette.on_tertiary_container,
    "--tertiary": palette.tertiary,
    "--titlebar": palette.titlebar,
    "--green": palette.green,
    "--red": palette.red,
    "--yellow": palette.yellow,
  };

  for (const [prop, val] of Object.entries(vars)) {
    root.style.setProperty(prop, val);
  }
}
