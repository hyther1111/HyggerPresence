import React, { useCallback, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useI18n } from "../i18n";
import { appIconUrl } from "../lib/media";
import { ContextMenu } from "./ContextMenu";
import { NAV_ITEMS } from "./Sidebar";
import type { NavIndex } from "../types";
import { BurgerIcon, CaptionIcon } from "./Icons";

interface LogicalRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface TitleBarProps {
  expressive: boolean;
  maximized: boolean;
  updateHint: string;
  pendingUpdate: boolean;
  onToggleSidebar: () => void;
  collapsed: boolean;
  onSelectTab: (index: NavIndex) => void;
  onClickUpdateHint: () => void;
}

export function TitleBar({
  expressive,
  maximized,
  updateHint,
  pendingUpdate,
  onToggleSidebar,
  collapsed,
  onSelectTab,
  onClickUpdateHint,
}: TitleBarProps) {
  const { tr } = useI18n();
  const [menu, setMenu] = React.useState<{ x: number; y: number } | null>(null);
  const burgerRef = useRef<HTMLButtonElement | null>(null);
  const updateRef = useRef<HTMLButtonElement | null>(null);
  const minRef = useRef<HTMLButtonElement | null>(null);
  const maxRef = useRef<HTMLButtonElement | null>(null);
  const closeRef = useRef<HTMLButtonElement | null>(null);

  // Report interactive titlebar button hit rects to Win32 WM_NCHITTEST so
  // caption buttons always return HTCLIENT while empty titlebar space returns HTCAPTION.
  const syncSkipRects = useCallback(() => {
    const rects: LogicalRect[] = [];
    for (const ref of [burgerRef, updateRef, minRef, maxRef, closeRef]) {
      const el = ref.current;
      if (!el) continue;
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) {
        rects.push({ x: r.left, y: r.top, w: r.width, h: r.height });
      }
    }
    void invoke("winframe_set_skip_rects_cmd", { rects }).catch(() => {});
  }, []);

  useEffect(() => {
    void invoke("winframe_set_title_height_cmd", { height: expressive ? 42 : 36 }).catch(() => {});
    const raf = requestAnimationFrame(syncSkipRects);
    window.addEventListener("resize", syncSkipRects);
    return () => {
      cancelAnimationFrame(raf);
      window.removeEventListener("resize", syncSkipRects);
    };
  }, [expressive, updateHint, pendingUpdate, syncSkipRects]);

  const handleDragMouseDown = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0 || e.detail !== 1) return;
    const target = e.target as HTMLElement | null;
    if (target && target.closest("button, .title-top-resize")) return;
    void getCurrentWindow()
      .startDragging()
      .catch(() => {});
  }, []);

  const handleDoubleClick = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    const target = e.target as HTMLElement | null;
    if (target && target.closest("button, .title-top-resize")) return;
    void getCurrentWindow()
      .toggleMaximize()
      .catch(() => {});
  }, []);

  const handleTopResizeDown = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    void getCurrentWindow()
      .startResizeDragging("North")
      .catch(() => {});
  }, []);

  const handleMinimize = useCallback(() => {
    void getCurrentWindow()
      .minimize()
      .catch(() => {});
  }, []);

  const handleToggleMaximize = useCallback(() => {
    void getCurrentWindow()
      .toggleMaximize()
      .catch(() => {});
  }, []);

  const handleClose = useCallback(() => {
    void getCurrentWindow()
      .close()
      .catch(() => {});
  }, []);

  return (
    <header className="title-strip">
      {!maximized && (
        <div className="title-top-resize" onMouseDown={handleTopResizeDown} aria-hidden="true" />
      )}
      <div className="title-bar" onMouseDown={handleDragMouseDown} onDoubleClick={handleDoubleClick}>
        <button
          ref={burgerRef}
          type="button"
          className="btn-burger"
          title={tr("Show / hide the sidebar")}
          aria-label={tr("Show / hide the sidebar")}
          onClick={onToggleSidebar}
          onContextMenu={(e) => {
            e.preventDefault();
            if (collapsed) setMenu({ x: e.clientX, y: e.clientY });
          }}
        >
          <BurgerIcon size={18} />
        </button>

        <img src={appIconUrl()} alt="" className="title-icon" draggable={false} />

        <span className="title-text">Hygger Presence</span>

        <div className="title-spacer" />

        {(pendingUpdate || updateHint) && (
          <button
            ref={updateRef}
            type="button"
            className="title-update-btn"
            onClick={onClickUpdateHint}
            title={pendingUpdate ? tr("Restart to install the update") : updateHint}
          >
            <span>&#9679;</span>
            <span>{pendingUpdate ? tr("Restart to install the update") : updateHint}</span>
          </button>
        )}

        <div className="title-caption-group">
          <button
            ref={minRef}
            type="button"
            className="btn-win"
            title={tr("Minimise")}
            aria-label={tr("Minimise")}
            onClick={handleMinimize}
          >
            <CaptionIcon kind="min" size={13} />
          </button>
          <button
            ref={maxRef}
            type="button"
            className="btn-win"
            title={tr(maximized ? "Restore" : "Maximise")}
            aria-label={tr(maximized ? "Restore" : "Maximise")}
            onClick={handleToggleMaximize}
          >
            <CaptionIcon kind={maximized ? "restore" : "max"} size={13} />
          </button>
          <button
            ref={closeRef}
            type="button"
            className="btn-close"
            title={tr("Close")}
            aria-label={tr("Close")}
            onClick={handleClose}
          >
            <CaptionIcon kind="close" size={13} />
          </button>
        </div>
      </div>
      {menu && (
        <ContextMenu
          {...menu}
          onClose={() => setMenu(null)}
          items={[
            ...NAV_ITEMS.map((item) => ({
              id: item.kind,
              type: "item" as const,
              label: tr(item.label),
              onClick: () => onSelectTab(item.index),
            })),
            { type: "separator" },
            { id: "sidebar", type: "item", label: tr("Show sidebar"), onClick: onToggleSidebar },
          ]}
        />
      )}
      <div className="title-line" />
    </header>
  );
}
