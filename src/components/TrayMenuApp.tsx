import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { applyThemeToDocument, resolveThemePalette } from "../theme";
import { fontStack } from "../lib/fonts";
import type { AppConfig } from "../types";

interface TrayMenuLabels {
  menu_label?: string;
  toggle: string;
  presence: string;
  record_time: string;
  update: string;
  quit: string;
}

interface TrayMenuState {
  theme: string;
  m3e_seed: string;
  win_visible: boolean;
  status_state: string;
  status_label: string;
  game_title: string;
  presence_on: boolean;
  record_time_on: boolean;
  pending_update: boolean;
  open_seq: number;
  labels: TrayMenuLabels;
}

const DEFAULT_STATE: TrayMenuState = {
  theme: "dark",
  m3e_seed: "#7c9cff",
  win_visible: false,
  status_state: "Waiting",
  status_label: "Waiting for a game\u2026",
  game_title: "",
  presence_on: true,
  record_time_on: true,
  pending_update: false,
  open_seq: 0,
  labels: {
    menu_label: "Hygger Presence Tray Menu",
    toggle: "Open",
    presence: "Presence: ON",
    record_time: "Record Time: ON",
    update: "Restart to install the update",
    quit: "Quit",
  },
};

function statusDotColor(statusState: string): string {
  switch (statusState) {
    case "Reading":
      return "#3ba55d";
    case "Paused":
      return "#e05a4a";
    case "Idle":
      return "#f5c451";
    case "Error":
      return "#e5484d";
    default:
      return "var(--subtext)";
  }
}

export function TrayMenuApp() {
  const [state, setState] = useState<TrayMenuState>(DEFAULT_STATE);
  const [appFont, setAppFont] = useState(() => fontStack());

  useEffect(() => {
    // The popup may be created after the main window's initial font event.
    let alive = true;
    let initial = true;
    const subscription = listen<string>("config://font", ({ payload }) => {
      if (!alive) return;
      initial = false;
      setAppFont(payload);
    });
    void invoke<AppConfig>("load_config_cmd").then((cfg) => {
      if (alive && initial && cfg) setAppFont(fontStack(cfg.language, cfg.ui?.font_family, cfg.ui?.font_apply_all));
    }).catch(() => {});
    return () => {
      alive = false;
      initial = false;
      void subscription.then((unlisten) => unlisten()).catch(() => {});
    };
  }, []);

  useLayoutEffect(() => {
    document.documentElement.style.setProperty("--app-font", appFont);
  }, [appFont]);

  const cardRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    let alive = true;
    document.documentElement.classList.add("tray-popup-mode");
    document.body.classList.add("tray-popup-mode");

    const preventContext = (e: MouseEvent) => e.preventDefault();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        void invoke("tray_menu_hide_cmd").catch(() => {});
      }
    };
    const onBlur = () => {
      void invoke("tray_menu_hide_cmd").catch(() => {});
    };

    window.addEventListener("contextmenu", preventContext);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("blur", onBlur);

    void invoke<TrayMenuState>("tray_menu_state_cmd")
      .then((initial) => {
        if (alive && initial) setState(initial);
      })
      .catch(() => {});

    const subscription = listen<TrayMenuState>("tray://state", (ev) => {
      if (alive && ev.payload) setState(ev.payload);
    });

    return () => {
      alive = false;
      window.removeEventListener("contextmenu", preventContext);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("blur", onBlur);
      void subscription.then((unlisten) => unlisten()).catch(() => {});
    };
  }, []);

  useLayoutEffect(() => {
    const palette = resolveThemePalette(state.theme, state.m3e_seed);
    applyThemeToDocument(palette);
  }, [state.theme, state.m3e_seed]);

  useLayoutEffect(() => {
    const el = cardRef.current;
    if (!el) return;
    // Measure exact card height + 20px transparent shadow gutter and resize popup cleanly
    const measured = Math.ceil(el.getBoundingClientRect().height) + 20;
    void invoke("tray_menu_resize_cmd", { height: measured }).catch(() => {});
  }, [
    appFont,
    state.pending_update,
    state.game_title,
    state.status_label,
    state.open_seq,
    state.theme,
  ]);

  const runAction = (action: string) => {
    void invoke("tray_menu_action_cmd", { action }).catch(() => {});
  };

  const fullStatusTip = state.game_title
    ? `${state.status_label}: ${state.game_title}`
    : state.status_label;

  return (
    <div
      className="tray-popup-backdrop"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) {
          void invoke("tray_menu_hide_cmd").catch(() => {});
        }
      }}
    >
      <div
        key={state.open_seq}
        ref={cardRef}
        className="tray-popup-card"
        role="menu"
        aria-label={state.labels.menu_label || "Hygger Presence Tray Menu"}
      >
        {/* Status Header (Fixed width, single-line ellipsis truncation with full tooltip) */}
        <div className="tray-popup-status" title={fullStatusTip}>
          <span
            className="tray-popup-dot"
            style={{ background: statusDotColor(state.status_state) }}
            aria-hidden="true"
          />
          <div className="tray-popup-status-text">
            <span className="tray-popup-status-label">{state.status_label}</span>
            {state.game_title && (
              <span className="tray-popup-game-title" title={state.game_title}>
                {state.game_title}
              </span>
            )}
          </div>
        </div>

        <div className="tray-popup-sep" />

        {/* Show / Hide */}
        <button
          type="button"
          className="tray-popup-item"
          role="menuitem"
          onClick={() => runAction("toggle_window")}
        >
          <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            {state.win_visible ? (
              <path
                d="M3 10.5h10M8 3.5v5.5m0 0l-2.5-2.5M8 9l2.5-2.5"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            ) : (
              <path
                d="M3 4.5h10v7.5H3V4.5zm0 2.5h10"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            )}
          </svg>
          <span className="tray-popup-item-label">{state.labels.toggle}</span>
        </button>

        <div className="tray-popup-sep" />

        {/* Presence ON/OFF */}
        <button
          type="button"
          className="tray-popup-item"
          role="menuitemcheckbox"
          aria-checked={state.presence_on}
          onClick={() => runAction("toggle_presence")}
        >
          <span
            className="tray-popup-state-dot"
            data-on={state.presence_on ? "true" : "false"}
            aria-hidden="true"
          />
          <span className="tray-popup-item-label">{state.labels.presence}</span>
        </button>

        {/* Record Time ON/OFF */}
        <button
          type="button"
          className="tray-popup-item"
          role="menuitemcheckbox"
          aria-checked={state.record_time_on}
          onClick={() => runAction("toggle_record_time")}
        >
          <span
            className="tray-popup-state-dot"
            data-on={state.record_time_on ? "true" : "false"}
            aria-hidden="true"
          />
          <span className="tray-popup-item-label">{state.labels.record_time}</span>
        </button>

        {/* Optional Update Ready Item */}
        {state.pending_update && (
          <>
            <div className="tray-popup-sep" />
            <button
              type="button"
              className="tray-popup-item is-accent"
              role="menuitem"
              onClick={() => runAction("restart_update")}
            >
              <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <path
                  d="M8 2.5v7m0 0l-2.8-2.8M8 9.5l2.8-2.8M3 12.5h10"
                  stroke="currentColor"
                  strokeWidth="1.5"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
              <span className="tray-popup-item-label">{state.labels.update}</span>
            </button>
          </>
        )}

        <div className="tray-popup-sep" />

        {/* Quit */}
        <button
          type="button"
          className="tray-popup-item is-danger"
          role="menuitem"
          onClick={() => runAction("quit")}
        >
          <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            <path
              d="M8 2.5v5M5.2 4.2a4.8 4.8 0 1 0 5.6 0"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinecap="round"
            />
          </svg>
          <span className="tray-popup-item-label">{state.labels.quit}</span>
        </button>
      </div>
    </div>
  );
}
