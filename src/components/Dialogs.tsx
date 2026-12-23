import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import { fmtTr } from "../lib/format";
import { coverImgUrl } from "../lib/media";
import { M3E_SEED_DEFAULT, M3E_SEED_PRESETS, parseHexColor } from "../theme";
import type { LauncherEntry, LeProfile } from "../types";
import { CoverCropModal, type CoverCropMode } from "./CoverCropModal";

const CHART_COLOURS = [
  "#5b8def",
  "#4ade80",
  "#f59e0b",
  "#ec4899",
  "#a78bfa",
  "#22d3ee",
  "#fb7185",
  "#84cc16",
];

// ============================================================================
// Reusable Modal Shell
// ============================================================================

export function ModalShell({
  title,
  width = 480,
  onClose,
  children,
}: {
  title: string;
  width?: number;
  onClose: () => void;
  children: React.ReactNode;
}) {
  const { tr } = useI18n();
  const backdrop = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented && document.querySelectorAll(".modal-backdrop").item(document.querySelectorAll(".modal-backdrop").length-1) === backdrop.current) {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div
      ref={backdrop}
      className="modal-backdrop"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="modal-dialog"
        style={{ width: `min(${width}px, calc(100vw - 32px))` }}
        role="dialog"
        aria-modal="true"
        aria-label={title}
      >
        <div className="modal-header">
          <span className="h2">{title}</span>
          <button
            type="button"
            className="btn-flat modal-close"
            onClick={onClose}
            aria-label={tr("Close")}
          >
            &#10005;
          </button>
        </div>
        <div className="modal-body">{children}</div>
      </div>
    </div>
  );
}

// ============================================================================
// Generic Message / Confirm / Prompt Dialogs
// ============================================================================

export interface MessageDialogState {
  title: string;
  message: string;
  detail?: string;
  kind?: "info" | "warning" | "confirm";
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
  onConfirm?: () => void;
  onCancel?: () => void;
}

export function MessageDialog({
  dialog,
  onClose,
}: {
  dialog: MessageDialogState;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const isConfirm = dialog.kind === "confirm";
  return (
    <ModalShell title={dialog.title} width={440} onClose={onClose}>
      <div className="col" style={{ gap: 10 }}>
        <div className="selectable-text" style={{ whiteSpace: "pre-wrap", lineHeight: 1.45 }}>
          {dialog.message}
        </div>
        {dialog.detail && (
          <div className="help selectable-text" style={{ whiteSpace: "pre-wrap" }}>
            {dialog.detail}
          </div>
        )}
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 8 }}>
          {isConfirm && (
            <button
              type="button"
              className="btn"
              onClick={() => {
                onClose();
                dialog.onCancel?.();
              }}
            >
              {dialog.cancelLabel || tr("Cancel")}
            </button>
          )}
          <button
            type="button"
            className={dialog.danger ? "btn-danger" : "btn-primary"}
            onClick={() => {
              onClose();
              dialog.onConfirm?.();
            }}
          >
            {dialog.confirmLabel || (isConfirm ? tr("Yes") : tr("OK"))}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

export function TextPromptDialog({
  title,
  label,
  initialValue = "",
  placeholder = "",
  onSubmit,
  onClose,
}: {
  title: string;
  label: string;
  initialValue?: string;
  placeholder?: string;
  onSubmit: (value: string) => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const [val, setVal] = useState(initialValue);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    inputRef.current?.focus();
    inputRef.current?.select();
  }, []);

  const submit = () => {
    const trimmed = val.trim();
    if (!trimmed) return;
    onSubmit(trimmed);
    onClose();
  };

  return (
    <ModalShell title={title} width={400} onClose={onClose}>
      <div className="col" style={{ gap: 10 }}>
        <label className="sub">{label}</label>
        <input
          ref={inputRef}
          type="text"
          className="input"
          value={val}
          placeholder={placeholder}
          onChange={(e) => setVal(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              submit();
            }
          }}
        />
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 4 }}>
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button
            type="button"
            className="btn-primary"
            disabled={!val.trim()}
            onClick={submit}
          >
            {tr("OK")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// CoverPickerDialog (VNDB covers + local image picker + interactive CoverCropModal)
// ============================================================================

export function CoverPickerDialog({
  vndbId,
  currentImage,
  gameTitle,
  gameDeveloper,
  onSelect,
  onClose,
}: {
  vndbId?: string;
  currentImage?: string;
  gameTitle?: string;
  gameDeveloper?: string;
  onSelect: (urlOrPath: string, remoteUrl?: string) => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const cleanId = (vndbId || "").trim();
  const [urls, setUrls] = useState<string[]>([]);
  const [status, setStatus] = useState<string>(
    cleanId
      ? tr("Loading\u2026")
      : tr("Choose a local image file to crop and frame as this game's cover."),
  );
  const [selected, setSelected] = useState<string | null>(null);
  const [cropTarget, setCropTarget] = useState<{ source: string; mode: CoverCropMode } | null>(null);

  useEffect(() => {
    if (!cleanId) return;
    let alive = true;
    void invoke<string[]>("vndb_cover_urls_cmd", { vndbId: cleanId })
      .then((list) => {
        if (!alive) return;
        if (!list || list.length === 0) {
          setStatus(tr("No VNDB covers found. You can still choose a local image file below."));
          return;
        }
        setUrls(list);
        setStatus(fmtTr(tr("%d cover(s) \u2013 click one to select or crop for Discord"), list.length));
      })
      .catch((err) => {
        if (!alive) return;
        setStatus(fmtTr(tr("Could not load the cover page: %s"), String(err)));
      });
    return () => {
      alive = false;
    };
  }, [cleanId, tr]);

  const browseLocalImage = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select cover image"),
      initialDir: null,
      filters: [
        { name: tr("Images"), pattern: "*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif" },
        { name: tr("All files"), pattern: "*.*" },
      ],
    }).catch(() => null);
    if (picked) {
      setCropTarget({ source: picked, mode: "new-local" });
    }
  };

  if (cropTarget) {
    return (
      <CoverCropModal
        source={cropTarget.source}
        mode={cropTarget.mode}
        title={gameTitle}
        developer={gameDeveloper}
        onApply={onSelect}
        onClose={(applied) => applied ? onClose() : setCropTarget(null)}
      />
    );
  }

  return (
    <ModalShell title={tr("Choose a cover")} width={600} onClose={onClose}>
      <div className="col" style={{ gap: 10 }}>
        <div className="row" style={{ justifyContent: "space-between", gap: 8 }}>
          <div style={{ flex: 1, minWidth: 0 }}>
            {cleanId ? fmtTr(tr("Covers of https://vndb.org/%s"), cleanId) : tr("Custom cover")}
          </div>
          <button
            type="button"
            className="btn-primary"
            onClick={() => void browseLocalImage()}
          >
            {tr("Choose local image\u2026")}
          </button>
          {currentImage && (
            <button
              type="button"
              className="btn"
              title={tr("Re-frame the existing cover into a 1:1 square for Discord Rich Presence without changing the app cover")}
              onClick={() => setCropTarget({ source: currentImage, mode: "reframe-existing" })}
            >
              {tr("Frame for Discord (1:1)\u2026")}
            </button>
          )}
        </div>
        <div className="sub">{status}</div>
        {urls.length > 0 && (
          <div className="cover-picker-grid">
            {urls.map((u) => (
              <button
                key={u}
                type="button"
                className="btn-cover cover-picker-item"
                data-selected={selected === u ? "true" : "false"}
                title={u}
                onClick={() => setSelected(u)}
                onDoubleClick={() => setCropTarget({ source: u, mode: "new-remote" })}
              >
                <img src={coverImgUrl(u)} alt="" loading="lazy" />
              </button>
            ))}
          </div>
        )}
        <div className="row" style={{ marginTop: 4 }}>
          {urls.length > 0 && (
            <>
              <button
                type="button"
                className="btn-primary"
                disabled={!selected}
                onClick={() => {
                  if (selected) setCropTarget({ source: selected, mode: "new-remote" });
                }}
              >
                {tr("Use & crop for Discord\u2026")}
              </button>
              <button
                type="button"
                className="btn"
                disabled={!selected}
                onClick={() => {
                  if (selected) onSelect(selected);
                  onClose();
                }}
              >
                {tr("Use cover")}
              </button>
            </>
          )}
          {cleanId && (
            <button
              type="button"
              className="btn"
              onClick={() => {
                onSelect("");
                onClose();
              }}
            >
              {tr("Reset to default")}
            </button>
          )}
          <div style={{ flex: 1 }} />
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// ColorPickerDialog (1:1 port of `hp2/ui.py:ColorPickerDialog`)
// ============================================================================

function rgbToHsv(r: number, g: number, b: number): [number, number, number] {
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  const d = max - min;
  const v = max;
  const s = max === 0 ? 0 : d / max;
  let h = 0;
  if (d !== 0) {
    if (max === r) h = ((g - b) / d + (g < b ? 6 : 0)) / 6;
    else if (max === g) h = ((b - r) / d + 2) / 6;
    else h = ((r - g) / d + 4) / 6;
  }
  return [h, s, v];
}

function hsvToHex(h: number, s: number, v: number): string {
  const i = Math.floor(h * 6);
  const f = h * 6 - i;
  const p = v * (1 - s);
  const q = v * (1 - f * s);
  const t = v * (1 - (1 - f) * s);
  let r = 0,
    g = 0,
    b = 0;
  switch (i % 6) {
    case 0:
      [r, g, b] = [v, t, p];
      break;
    case 1:
      [r, g, b] = [q, v, p];
      break;
    case 2:
      [r, g, b] = [p, v, t];
      break;
    case 3:
      [r, g, b] = [p, q, v];
      break;
    case 4:
      [r, g, b] = [t, p, v];
      break;
    case 5:
      [r, g, b] = [v, p, q];
      break;
  }
  const toHex = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n * 255)))
      .toString(16)
      .padStart(2, "0");
  return `#${toHex(r)}${toHex(g)}${toHex(b)}`;
}

export function ColorPickerDialog({
  initialHex = M3E_SEED_DEFAULT,
  title,
  allowReset = false,
  onApply,
  onReset,
  onClose,
}: {
  initialHex?: string;
  title?: string;
  allowReset?: boolean;
  onApply: (hex: string) => void;
  onReset?: () => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const initialParsed = parseHexColor(initialHex) ?? parseHexColor("#5b8def")!;
  const [initH, initS, initV] = rgbToHsv(initialParsed.r, initialParsed.g, initialParsed.b);
  const [h, setH] = useState(initH);
  const [s, setS] = useState(initS);
  const [v, setV] = useState(initV);
  const currentHex = hsvToHex(h, s, v);
  const [hexText, setHexText] = useState(currentHex);

  const svRef = useRef<HTMLDivElement | null>(null);
  const hueRef = useRef<HTMLDivElement | null>(null);

  const swatches = [
    ...M3E_SEED_PRESETS.map(([hx]) => hx),
    ...CHART_COLOURS.slice(0, 8),
  ].slice(0, 14);

  const updateSvFromPointer = useCallback(
    (clientX: number, clientY: number) => {
      const el = svRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const ns = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
      const nv = Math.max(0, Math.min(1, 1 - (clientY - rect.top) / rect.height));
      setS(ns);
      setV(nv);
      setHexText(hsvToHex(h, ns, nv));
    },
    [h],
  );

  const updateHueFromPointer = useCallback(
    (clientY: number) => {
      const el = hueRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const nh = Math.max(0, Math.min(0.9999, (clientY - rect.top) / rect.height));
      setH(nh);
      setHexText(hsvToHex(nh, s, v));
    },
    [s, v],
  );

  const pickHex = (hx: string) => {
    const parsed = parseHexColor(hx);
    if (!parsed) return;
    const [nh, ns, nv] = rgbToHsv(parsed.r, parsed.g, parsed.b);
    setH(nh);
    setS(ns);
    setV(nv);
    setHexText(parsed.name);
  };

  return (
    <ModalShell title={title || tr("Material 3 Expressive color")} width={340} onClose={onClose}>
      <div className="col" style={{ gap: 12 }}>
        <div className="row" style={{ gap: 12, flexWrap: "nowrap", alignItems: "stretch" }}>
          <div
            ref={svRef}
            className="color-sv-square"
            style={{ background: hsvToHex(h, 1, 1) }}
            onPointerDown={(e) => {
              e.currentTarget.setPointerCapture(e.pointerId);
              updateSvFromPointer(e.clientX, e.clientY);
            }}
            onPointerMove={(e) => {
              if (e.buttons & 1) updateSvFromPointer(e.clientX, e.clientY);
            }}
          >
            <div className="color-sv-white" />
            <div className="color-sv-black" />
            <div
              className="color-sv-knob"
              style={{ left: `${s * 100}%`, top: `${(1 - v) * 100}%` }}
            />
          </div>

          <div
            ref={hueRef}
            className="color-hue-bar"
            onPointerDown={(e) => {
              e.currentTarget.setPointerCapture(e.pointerId);
              updateHueFromPointer(e.clientY);
            }}
            onPointerMove={(e) => {
              if (e.buttons & 1) updateHueFromPointer(e.clientY);
            }}
          >
            <div className="color-hue-knob" style={{ top: `${h * 100}%` }} />
          </div>
        </div>

        <div className="color-swatch-grid">
          {swatches.map((hx) => (
            <button
              key={hx}
              type="button"
              className="color-swatch-btn"
              style={{ background: hx }}
              title={hx}
              onClick={() => pickHex(hx)}
            />
          ))}
        </div>

        <div className="row" style={{ gap: 10 }}>
          <div className="color-preview-chip" style={{ background: currentHex }} />
          <input
            type="text"
            className="input"
            style={{ flex: 1, fontFamily: "var(--font-mono)" }}
            value={hexText}
            placeholder="#5b8def"
            onChange={(e) => {
              const raw = e.target.value;
              setHexText(raw);
              const parsed = parseHexColor(raw);
              if (parsed) {
                const [nh, ns, nv] = rgbToHsv(parsed.r, parsed.g, parsed.b);
                setH(nh);
                setS(ns);
                setV(nv);
              }
            }}
          />
        </div>

        <div className="row" style={{ gap: 8 }}>
          {allowReset && (
            <button
              type="button"
              className="btn"
              onClick={() => {
                onReset?.();
                onClose();
              }}
            >
              {tr("Reset")}
            </button>
          )}
          <div style={{ flex: 1 }} />
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button
            type="button"
            className="btn-primary"
            onClick={() => {
              onApply(currentHex);
              onClose();
            }}
          >
            {tr("Apply")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// HotkeyDialog (1:1 port of `hp2/ui.py:HotkeyDialog`)
// ============================================================================

const MODIFIER_KEYS: Record<string, string> = {
  Control: "Ctrl",
  Alt: "Alt",
  Shift: "Shift",
  Meta: "Win",
};

function keyEventToSpec(e: KeyboardEvent): string | null {
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Win");

  let keyName = "";
  const code = e.code || "";
  const k = e.key || "";

  if (/^F([1-9]|1[0-9]|2[0-4])$/i.test(k)) {
    keyName = k.toUpperCase();
  } else if (/^Key([A-Z])$/.test(code)) {
    keyName = code.slice(3);
  } else if (/^Digit([0-9])$/.test(code)) {
    keyName = code.slice(5);
  } else if (code === "PrintScreen" || k === "PrintScreen") {
    keyName = "PrintScreen";
  } else if (code === "Insert" || k === "Insert") {
    keyName = "Insert";
  } else if (code === "Delete" || k === "Delete") {
    keyName = "Delete";
  } else if (code === "Home" || k === "Home") {
    keyName = "Home";
  } else if (code === "End" || k === "End") {
    keyName = "End";
  } else if (code === "PageUp" || k === "PageUp") {
    keyName = "PageUp";
  } else if (code === "PageDown" || k === "PageDown") {
    keyName = "PageDown";
  } else if (code === "Space" || k === " ") {
    keyName = "Space";
  } else if (code === "Tab" || k === "Tab") {
    keyName = "Tab";
  } else if (code === "Pause" || k === "Pause") {
    keyName = "Pause";
  } else if (code === "ScrollLock" || k === "ScrollLock") {
    keyName = "ScrollLock";
  } else if (code.startsWith("Numpad") && /^Numpad[0-9]$/.test(code)) {
    keyName = code;
  } else if (k.length === 1 && /[a-z0-9]/i.test(k)) {
    keyName = k.toUpperCase();
  }

  if (!keyName) return null;
  return [...mods, keyName].join("+");
}

export function HotkeyDialog({
  onSave,
  onClose,
}: {
  current?: string;
  onSave: (spec: string) => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const [candidate, setCandidate] = useState("");
  const [held, setHeld] = useState<string[]>([]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();

      if (e.key === "Escape") {
        onSave("");
        onClose();
        return;
      }
      if (e.key === "Enter") {
        if (candidate) {
          onSave(candidate);
          onClose();
        }
        return;
      }
      if (e.key === "Backspace") {
        return;
      }
      const modName = MODIFIER_KEYS[e.key];
      if (modName) {
        setHeld((prev) => (prev.includes(modName) ? prev : [...prev, modName]));
        return;
      }
      const rawSpec = keyEventToSpec(e);
      if (!rawSpec) return;
      void invoke<string | null>("hotkey_parse_describe_cmd", { spec: rawSpec })
        .then((canonical) => {
          setCandidate(canonical || rawSpec);
          setHeld([]);
        })
        .catch(() => {
          setCandidate(rawSpec);
          setHeld([]);
        });
    };

    const onKeyUp = (e: KeyboardEvent) => {
      const modName = MODIFIER_KEYS[e.key];
      if (modName) {
        setHeld((prev) => prev.filter((x) => x !== modName));
      }
    };

    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
    };
  }, [candidate, onClose, onSave]);

  const pills = [...held, ...(candidate ? [candidate] : [])];

  return (
    <ModalShell title={tr("Screenshot hotkey")} width={440} onClose={onClose}>
      <div className="col" style={{ gap: 10 }}>
        <div
          className="h2"
          style={{
            minHeight: 54,
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            background: "var(--surface2)",
            borderRadius: 10,
          }}
        >
          {candidate || tr("Not set")}
        </div>

        <div className="row" style={{ gap: 6, minHeight: 24 }}>
          {pills.map((label, i) => (
            <span key={`${label}-${i}`} className="pill">
              {label}
            </span>
          ))}
        </div>

        <div className="help">
          {tr("Press the combination, then Save. Escape removes the hotkey, Cancel keeps the old one.")}
        </div>

        {candidate && !candidate.includes("+") && (
          <div className="help" style={{ color: "var(--yellow)" }}>
            {tr(
              "Without Ctrl, Alt or Shift this key also fires while you type in the game: every press takes a screenshot.",
            )}
          </div>
        )}

        <div className="row" style={{ marginTop: 8 }}>
          <button
            type="button"
            className="btn"
            onClick={() => {
              setCandidate("");
              setHeld([]);
            }}
          >
            {tr("Clear")}
          </button>
          <div style={{ flex: 1 }} />
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button
            type="button"
            className="btn-primary"
            disabled={!candidate}
            onClick={() => {
              if (!candidate) return;
              onSave(candidate);
              onClose();
            }}
          >
            {tr("Save")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// LauncherDialog (1:1 port of `hp2/ui.py:LauncherDialog`)
// ============================================================================

export function LauncherDialog({
  launcher,
  kind,
  onSave,
  onClose,
}: {
  launcher?: LauncherEntry | null;
  kind: "le" | "galfc" | "custom";
  onSave: (entry: LauncherEntry) => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const isEdit = Boolean(launcher);
  const activeKind = launcher?.type || kind;

  const [name, setName] = useState(launcher?.name || "");
  const [lePath, setLePath] = useState(launcher?.le_path || "");
  const [profiles, setProfiles] = useState<LeProfile[]>([]);
  const [guid, setGuid] = useState(launcher?.guid || "");
  const [galfcPath, setGalfcPath] = useState(launcher?.galfc_path || "");
  const [command, setCommand] = useState(launcher?.command || "");
  const [error, setError] = useState("");

  const loadProfiles = useCallback(
    async (path: string) => {
      if (!path.trim()) {
        setProfiles([]);
        return;
      }
      try {
        const list = await invoke<LeProfile[]>("read_le_profiles_cmd", { lePath: path });
        setProfiles(list || []);
        if (list.length > 0) {
          setGuid((cur) => (cur && list.some((p) => p.guid === cur) ? cur : list[0].guid));
          setName((cur) => cur.trim() || `LE \u2013 ${list[0].name}`);
        }
      } catch {
        setProfiles([]);
      }
    },
    [],
  );

  useEffect(() => {
    if (activeKind === "le" && lePath) {
      void loadProfiles(lePath);
    }
  }, [activeKind, lePath, loadProfiles]);

  const selectedProfile = profiles.find((p) => p.guid === guid);
  const displayCommand =
    activeKind === "le"
      ? `"${lePath.trim()}" -runas ${guid} "%1"`
      : activeKind === "galfc"
        ? `"${galfcPath.trim()}" "%1"`
        : command;

  const commandHelp =
    activeKind === "le"
      ? fmtTr(
          tr("Generated from LEProc.exe and the profile (%s) \u2013 read only. %1 is the game."),
          selectedProfile?.name || tr("none"),
        )
      : activeKind === "galfc"
        ? tr("Generated from GalFC.exe \u2013 read only. %1 is the game.")
        : tr('Use %1 for the game path, e.g. \u201c"C:\\tool.exe" "%1"\u201d.');

  const browseLe = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select LEProc.exe"),
      initialDir: lePath || null,
      filters: [
        { name: "LEProc.exe", pattern: "LEProc.exe" },
        { name: tr("Executable"), pattern: "*.exe" },
      ],
    }).catch(() => null);
    if (picked) {
      setLePath(picked);
      await loadProfiles(picked);
    }
  };

  const browseGalfc = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select GalFC.exe"),
      initialDir: galfcPath || null,
      filters: [
        { name: "GalFC.exe", pattern: "GalFC.exe" },
        { name: tr("Executable"), pattern: "*.exe" },
      ],
    }).catch(() => null);
    if (picked) {
      setGalfcPath(picked);
      if (!name.trim()) setName("GalFC");
    }
  };

  const handleSave = () => {
    const trimmedName = name.trim();
    if (!trimmedName) {
      setError(tr("A name is required."));
      return;
    }
    if (activeKind === "le") {
      if (!lePath.trim()) {
        setError(tr("Select LEProc.exe."));
        return;
      }
      if (!guid) {
        setError(tr("Select an LE profile."));
        return;
      }
      onSave({ name: trimmedName, type: "le", le_path: lePath.trim(), guid });
      onClose();
      return;
    }
    if (activeKind === "galfc") {
      if (!galfcPath.trim()) {
        setError(tr("Select GalFC.exe."));
        return;
      }
      onSave({ name: trimmedName, type: "galfc", galfc_path: galfcPath.trim() });
      onClose();
      return;
    }
    if (!command.trim()) {
      setError(tr("Enter a command."));
      return;
    }
    onSave({ name: trimmedName, type: "custom", command: command.trim() });
    onClose();
  };

  return (
    <ModalShell
      title={isEdit ? tr("Edit launcher") : tr("Add launcher")}
      width={560}
      onClose={onClose}
    >
      <div className="col" style={{ gap: 10 }}>
        <div className="form-grid">
          <label className="form-label">{tr("Name")}</label>
          <input
            type="text"
            className="input"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
          <div />

          {activeKind === "le" && (
            <>
              <label className="form-label">{tr("LEProc.exe")}</label>
              <input
                type="text"
                className="input"
                value={lePath}
                onChange={(e) => setLePath(e.target.value)}
                onBlur={() => void loadProfiles(lePath)}
              />
              <button type="button" className="btn" onClick={() => void browseLe()}>
                {tr("Browse\u2026")}
              </button>

              <label className="form-label">{tr("LE profile")}</label>
              <select
                className="select"
                value={guid}
                onChange={(e) => setGuid(e.target.value)}
              >
                {profiles.length === 0 && <option value="">{tr("None")}</option>}
                {profiles.map((p) => (
                  <option key={p.guid} value={p.guid}>
                    {p.name}
                  </option>
                ))}
              </select>
              <div />
            </>
          )}

          {activeKind === "galfc" && (
            <>
              <label className="form-label">GalFC.exe</label>
              <input
                type="text"
                className="input"
                value={galfcPath}
                onChange={(e) => setGalfcPath(e.target.value)}
              />
              <button type="button" className="btn" onClick={() => void browseGalfc()}>
                {tr("Browse\u2026")}
              </button>
            </>
          )}

          <label className="form-label">{tr("Command")}</label>
          <input
            type="text"
            className="input"
            value={displayCommand}
            readOnly={activeKind !== "custom"}
            onChange={(e) => setCommand(e.target.value)}
          />
          <div />
        </div>

        <div className="help">{commandHelp}</div>
        {error && (
          <div className="help" style={{ color: "var(--red)" }}>
            {error}
          </div>
        )}

        <div className="row" style={{ justifyContent: "flex-end", marginTop: 4 }}>
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button type="button" className="btn-primary" onClick={handleSave}>
            {tr("Save")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// LeProfilesDialog (1:1 port of `hp2/ui.py:LeProfilesDialog`)
// ============================================================================

export function LeProfilesDialog({
  existing,
  onAdd,
  onClose,
}: {
  existing: LauncherEntry[];
  onAdd: (entries: LauncherEntry[]) => void;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const initialLe = existing.find((l) => l.type === "le" && l.le_path)?.le_path || "";
  const [path, setPath] = useState(initialLe);
  const [profiles, setProfiles] = useState<LeProfile[]>([]);
  const [checked, setChecked] = useState<Record<string, boolean>>({});
  const taken = new Set(existing.filter((l) => l.type === "le").map((l) => l.guid || ""));

  const loadProfiles = useCallback(async (p: string) => {
    if (!p.trim()) {
      setProfiles([]);
      return;
    }
    try {
      const list = await invoke<LeProfile[]>("read_le_profiles_cmd", { lePath: p });
      setProfiles(list || []);
      setChecked({});
    } catch {
      setProfiles([]);
    }
  }, []);

  useEffect(() => {
    if (initialLe) {
      void loadProfiles(initialLe);
    }
  }, [initialLe, loadProfiles]);

  const browse = async () => {
    const picked = await invoke<string | null>("pick_file_cmd", {
      title: tr("Select LEProc.exe"),
      initialDir: path || null,
      filters: [
        { name: "LEProc.exe", pattern: "LEProc.exe" },
        { name: tr("Executable"), pattern: "*.exe" },
      ],
    }).catch(() => null);
    if (picked) {
      setPath(picked);
      await loadProfiles(picked);
    }
  };

  const setAll = (val: boolean) => {
    const next: Record<string, boolean> = {};
    for (const p of profiles) {
      if (!taken.has(p.guid)) next[p.guid] = val;
    }
    setChecked(next);
  };

  const handleAdd = () => {
    const chosen: LauncherEntry[] = [];
    for (const p of profiles) {
      if (!taken.has(p.guid) && checked[p.guid]) {
        chosen.push({
          name: `LE \u2013 ${p.name}`,
          type: "le",
          le_path: path.trim(),
          guid: p.guid,
        });
      }
    }
    onAdd(chosen);
    onClose();
  };

  return (
    <ModalShell title={tr("Locale Emulator profiles")} width={460} onClose={onClose}>
      <div className="col" style={{ gap: 10 }}>
        <label className="sub">{tr("LEProc.exe")}</label>
        <div className="row" style={{ gap: 8 }}>
          <input
            type="text"
            className="input"
            style={{ flex: 1 }}
            value={path}
            onChange={(e) => setPath(e.target.value)}
            onBlur={() => void loadProfiles(path)}
          />
          <button type="button" className="btn" onClick={() => void browse()}>
            {tr("Browse\u2026")}
          </button>
        </div>

        <label className="sub">{tr("Profiles to add")}</label>
        <div className="le-profile-list">
          {profiles.length === 0 ? (
            <div className="sub" style={{ padding: 10 }}>
              {tr("Select LEProc.exe first (LEConfig.xml next to it)")}
            </div>
          ) : (
            profiles.map((p) => {
              const already = taken.has(p.guid);
              return (
                <label
                  key={p.guid}
                  className="checkbox-label"
                  data-disabled={already ? "true" : "false"}
                  style={{ width: "100%", padding: "4px 8px" }}
                >
                  <input
                    type="checkbox"
                    className="checkbox"
                    disabled={already}
                    checked={!already && Boolean(checked[p.guid])}
                    onChange={(e) =>
                      setChecked((prev) => ({ ...prev, [p.guid]: e.target.checked }))
                    }
                  />
                  <span>
                    {already ? fmtTr(tr("%s (already added)"), p.name) : p.name}
                  </span>
                </label>
              );
            })
          )}
        </div>

        <div className="row" style={{ gap: 8 }}>
          <button type="button" className="btn" onClick={() => setAll(true)}>
            {tr("Select all")}
          </button>
          <button type="button" className="btn" onClick={() => setAll(false)}>
            {tr("Deselect all")}
          </button>
        </div>

        <div className="row" style={{ justifyContent: "flex-end", marginTop: 4 }}>
          <button type="button" className="btn" onClick={onClose}>
            {tr("Cancel")}
          </button>
          <button type="button" className="btn-primary" onClick={handleAdd}>
            {tr("Add selected")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}

// ============================================================================
// Upgraded Token Guide Dialog (VNDB & Bangumi with clickable hyperlinks & chips)
// ============================================================================

export interface TokenGuideStep {
  content: React.ReactNode;
}

export function ExternalGuideLink({
  href,
  label,
}: {
  href: string;
  label?: string;
}) {
  return (
    <a
      href={href}
      className="token-guide-link"
      rel="noreferrer"
      onClick={(e) => {
        e.preventDefault();
        void invoke("open_url_cmd", { url: href }).catch(() => {});
      }}
    >
      <span className="token-guide-link-text">{label || href}</span>
      <span className="token-guide-link-arrow" aria-hidden="true">
        &#8599;
      </span>
    </a>
  );
}

export function ScopeChip({ children }: { children: React.ReactNode }) {
  return <code className="token-scope-chip">{children}</code>;
}

/** Split a localized template on `{token}` markers and substitute React nodes safely. */
export function renderRichTemplate(
  template: string,
  tokens: Record<string, React.ReactNode>,
): React.ReactNode[] {
  const parts: React.ReactNode[] = [];
  const re = /\{(\w+)\}/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = re.exec(template)) !== null) {
    if (match.index > lastIndex) {
      parts.push(template.slice(lastIndex, match.index));
    }
    const key = match[1];
    const replacement = tokens[key];
    parts.push(
      replacement !== undefined ? (
        <React.Fragment key={`${key}-${match.index}`}>{replacement}</React.Fragment>
      ) : (
        match[0]
      ),
    );
    lastIndex = re.lastIndex;
  }
  if (lastIndex < template.length) {
    parts.push(template.slice(lastIndex));
  }
  return parts;
}

export function TokenGuideDialog({
  title,
  provider,
  subtitle,
  steps,
  tip,
  onClose,
}: {
  title: string;
  provider: "vndb" | "bangumi";
  subtitle?: string;
  steps: TokenGuideStep[];
  tip?: React.ReactNode;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  return (
    <ModalShell title={title} width={540} onClose={onClose}>
      <div className="token-guide-body" data-provider={provider}>
        {subtitle && <div className="token-guide-subtitle">{subtitle}</div>}
        <ol className="token-guide-steps">
          {steps.map((step, idx) => (
            <li key={idx} className="token-guide-step">
              <span className="token-guide-badge" aria-hidden="true">
                {idx + 1}
              </span>
              <div className="token-guide-step-content">{step.content}</div>
            </li>
          ))}
        </ol>
        {tip && <div className="token-guide-tip">{tip}</div>}
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 4 }}>
          <button type="button" className="btn-primary" onClick={onClose}>
            {tr("OK")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}
