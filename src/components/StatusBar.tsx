import React, { useCallback } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useI18n } from "../i18n";
import { formatTime } from "../lib/format";
import { usePlayback } from "../lib/playback";
import type { EngineStateSnapshot } from "../types";
import { SizeGripIcon } from "./Icons";

const STATUS_COLOURS: Record<string, string> = {
  Reading: "#3ba55d",
  Paused: "#e05a4a",
  Idle: "#f5c451",
};

interface StatusBarProps {
  engine: EngineStateSnapshot | null;
  flashMessage: string | null;
  maximized: boolean;
}

/**
 * Exact 1:1 port of `hp2/ui.py:MainWindow.update_status_bar()` (`lines 12295-12318`).
 */
export function StatusBar({ engine, flashMessage, maximized }: StatusBarProps) {
  const { tr } = useI18n();
  const clock = usePlayback();

  const handleGripMouseDown = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    void getCurrentWindow()
      .startResizeDragging("SouthEast")
      .catch(() => {});
  }, []);

  const renderStatusContent = () => {
    if (flashMessage) {
      return <span>{flashMessage}</span>;
    }

    const preview = engine?.preview;
    if (!preview) {
      const message = engine?.last_error
        ? tr("Detection error")
        : tr("Waiting for a game\u2026");
      return (
        <>
          <span className="status-dot" style={{ color: "#5f6672" }}>
            &#9679;
          </span>
          <span>{message}</span>
        </>
      );
    }

    const status = preview.status || "";
    const colour = STATUS_COLOURS[status] ?? "#5f6672";
    const statusLabel = status ? tr(status) : "\u2014";
    const sessionStr = formatTime(clock.session);
    const totalStr = formatTime(clock.total);

    return (
      <>
        <span className="status-dot" style={{ color: colour }}>
          &#9679;
        </span>
        <span>
          {statusLabel}
          <strong>:</strong> {preview.title || ""}{" "}
          &nbsp;&bull;&nbsp; {tr("Session")} {sessionStr} &nbsp;&bull;&nbsp;{" "}
          {tr("Total")} {totalStr}
          {engine?.time_suppressed_finished && (
            <> &nbsp;&bull;&nbsp; {tr("Finished — time not recorded")}</>
          )}
        </span>
      </>
    );
  };

  return (
    <footer className="status-bar">
      <div className="status-text" title={engine?.last_error || undefined}>
        {renderStatusContent()}
      </div>
      {!maximized && (
        <div
          className="size-grip"
          onMouseDown={handleGripMouseDown}
          aria-hidden="true"
        >
          <SizeGripIcon />
        </div>
      )}
    </footer>
  );
}
