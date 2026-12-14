import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import { bustCoverCache, localImagePreviewUrl } from "../lib/media";
import { GamepadIcon } from "./Icons";
import { ModalShell } from "./Dialogs";

/** Strict 1:1 square aspect ratio required by Discord Rich Presence `large_image`. */
export const COVER_ASPECT = 1;

/** App big cover card ratio (`168 / 262`) for previewing how the full uncropped cover appears in the app. */
export const COVER_CARD_W = 168;
export const COVER_CARD_H = 262;

/** Interactive 1:1 crop viewport dimensions. */
const FRAME_W = 280;
const FRAME_H = 280;

/** High-DPI 1:1 square export dimensions strictly for Discord Rich Presence upload. */
const EXPORT_W = 600;
const EXPORT_H = 600;

const MIN_ZOOM = 1;
const MAX_ZOOM = 4;

export type CoverCropMode = "new-local" | "new-remote" | "reframe-existing";

interface CoverCropModalProps {
  /** Local file path or remote HTTP(S) URL to display uncropped in-app and crop 1:1 for Discord RPC. */
  source: string;
  mode?: CoverCropMode;
  title?: string;
  developer?: string;
  onApply: (appCoverPathOrUrl: string, discordCropUrl?: string) => void;
  onClose: (applied: boolean) => void;
}

export function CoverCropModal({
  source,
  mode = "new-local",
  title,
  developer,
  onApply,
  onClose,
}: CoverCropModalProps) {
  const { tr } = useI18n();
  const imgUrl = useMemo(() => localImagePreviewUrl(source), [source]);

  const [imgSize, setImgSize] = useState<{ w: number; h: number } | null>(null);
  const [loadError, setLoadError] = useState("");
  const [zoom, setZoom] = useState(1);
  const [offset, setOffset] = useState<{ x: number; y: number }>({ x: 0, y: 0 });
  const [dragging, setDragging] = useState(false);
  const [saving, setSaving] = useState(false);
  const [statusPhase, setStatusPhase] = useState<"idle" | "saving" | "uploading" | "fallback">("idle");
  const [statusNote, setStatusNote] = useState("");
  const [savedCover, setSavedCover] = useState("");
  const close = () => {
    if (!saving) onClose(Boolean(savedCover));
  };

  const imgRef = useRef<HTMLImageElement | null>(null);
  const discordPreviewCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const dragRef = useRef<{
    startX: number;
    startY: number;
    origX: number;
    origY: number;
  } | null>(null);

  // Base cover scale (image fills FRAME_W x FRAME_H at zoom = 1 with zero gaps)
  const baseScale = useMemo(() => {
    if (!imgSize || imgSize.w <= 0 || imgSize.h <= 0) return 1;
    return Math.max(FRAME_W / imgSize.w, FRAME_H / imgSize.h);
  }, [imgSize]);

  const clampOffset = useCallback(
    (x: number, y: number, z: number) => {
      if (!imgSize) return { x: 0, y: 0 };
      const dispW = imgSize.w * baseScale * z;
      const dispH = imgSize.h * baseScale * z;
      const maxX = Math.max(0, (dispW - FRAME_W) / 2);
      const maxY = Math.max(0, (dispH - FRAME_H) / 2);
      return {
        x: Math.max(-maxX, Math.min(maxX, x)),
        y: Math.max(-maxY, Math.min(maxY, y)),
      };
    },
    [imgSize, baseScale],
  );

  // Reset framing whenever source changes
  useEffect(() => {
    setImgSize(null);
    setLoadError("");
    setZoom(1);
    setOffset({ x: 0, y: 0 });
  }, [imgUrl]);

  // Compute source crop rectangle in natural image pixels
  const computeSourceRect = useCallback(() => {
    if (!imgSize) return null;
    const totalScale = baseScale * zoom;
    const sw = FRAME_W / totalScale;
    const sh = FRAME_H / totalScale;
    const cx = imgSize.w / 2 - offset.x / totalScale;
    const cy = imgSize.h / 2 - offset.y / totalScale;
    const sx = Math.max(0, Math.min(imgSize.w - sw, cx - sw / 2));
    const sy = Math.max(0, Math.min(imgSize.h - sh, cy - sh / 2));
    return { sx, sy, sw, sh };
  }, [imgSize, baseScale, zoom, offset]);

  // Sync live Discord Rich Presence 1:1 square preview (App cover preview always stays uncropped)
  useEffect(() => {
    const img = imgRef.current;
    const rect = computeSourceRect();
    if (!img || !img.complete || !rect) return;

    const discordCanvas = discordPreviewCanvasRef.current;
    if (discordCanvas) {
      const ctx = discordCanvas.getContext("2d");
      if (ctx) {
        ctx.clearRect(0, 0, discordCanvas.width, discordCanvas.height);
        ctx.imageSmoothingEnabled = true;
        ctx.imageSmoothingQuality = "high";
        ctx.drawImage(
          img,
          rect.sx,
          rect.sy,
          rect.sw,
          rect.sh,
          0,
          0,
          discordCanvas.width,
          discordCanvas.height,
        );
      }
    }
  }, [computeSourceRect, imgSize]);

  const applyZoom = useCallback(
    (nextZoomRaw: number) => {
      const nextZ = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, nextZoomRaw));
      setZoom((prevZ) => {
        const ratio = prevZ > 0 ? nextZ / prevZ : 1;
        setOffset((prevOff) => clampOffset(prevOff.x * ratio, prevOff.y * ratio, nextZ));
        return nextZ;
      });
    },
    [clampOffset],
  );

  const handleWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    e.preventDefault();
    if (saving) return;
    const factor = e.deltaY < 0 ? 1.1 : 1 / 1.1;
    applyZoom(zoom * factor);
  };

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (saving || e.button !== 0 || !imgSize) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    setDragging(true);
    dragRef.current = {
      startX: e.clientX,
      startY: e.clientY,
      origX: offset.x,
      origY: offset.y,
    };
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    const nx = drag.origX + (e.clientX - drag.startX);
    const ny = drag.origY + (e.clientY - drag.startY);
    setOffset(clampOffset(nx, ny, zoom));
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    if (dragRef.current && e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    dragRef.current = null;
    setDragging(false);
  };

  const handleApply = async () => {
    const img = imgRef.current;
    const rect = computeSourceRect();
    if (!img || !rect || saving) return;

    setSaving(true);
    setLoadError("");
    setStatusPhase("saving");
    setStatusNote(
      mode === "new-local" && !savedCover
        ? tr("Saving full app cover\u2026")
        : tr("Preparing 1:1 Discord artwork\u2026"),
    );

    try {
      // 1. Preserve the full uncropped image as the app's cover (only copy into custom covers for new local files)
      let appCoverTarget = savedCover || source;
      if (mode === "new-local" && !savedCover) {
        appCoverTarget = await invoke<string>("save_custom_cover_file_cmd", {
          sourcePath: source,
        });
        bustCoverCache();
      }

      // 2. Render strictly the 1:1 cropped square PNG for Discord Rich Presence upload
      const canvas = document.createElement("canvas");
      canvas.width = EXPORT_W;
      canvas.height = EXPORT_H;
      const ctx = canvas.getContext("2d");
      if (!ctx) throw new Error(tr("Could not initialize image canvas."));
      ctx.imageSmoothingEnabled = true;
      ctx.imageSmoothingQuality = "high";
      ctx.drawImage(img, rect.sx, rect.sy, rect.sw, rect.sh, 0, 0, EXPORT_W, EXPORT_H);

      const blob = await new Promise<Blob>((resolve, reject) =>
        canvas.toBlob(
          (b) => (b ? resolve(b) : reject(new Error(tr("Could not encode cropped cover.")))),
          "image/png",
        ),
      );
      const bytes = new Uint8Array(await blob.arrayBuffer());

      // The host only receives the square PNG, never the source path or game title.
      setStatusPhase("uploading");
      setStatusNote(tr("Uploading and checking the Discord image…"));
      let remoteUrl: string;
      try {
        remoteUrl = await invoke<string>("upload_custom_cover_bytes_cmd", bytes);
      } catch (error) {
        // Apply the full cover once, clear any stale Discord URL and keep framing for retry.
        if (!savedCover) {
          setSavedCover(appCoverTarget);
          onApply(appCoverTarget);
        }
        setStatusPhase("fallback");
        const reason = String(error).startsWith("Private cover upload failed:")
          ? tr("The configured host failed. No public upload was attempted.")
          : tr("Could not upload or verify the Discord image.");
        setStatusNote(`${reason} ${tr("Your full cover is kept. Discord will use the VNDB cover if available. Try again.")}`);
        return;
      }

      onApply(appCoverTarget, remoteUrl);
      onClose(true);
    } catch (err) {
      setStatusPhase("idle");
      setStatusNote("");
      setLoadError(String(err));
    } finally {
      setSaving(false);
    }
  };

  const dispW = imgSize ? imgSize.w * baseScale * zoom : FRAME_W;
  const dispH = imgSize ? imgSize.h * baseScale * zoom : FRAME_H;
  const modalTitle =
    mode === "reframe-existing"
      ? tr("Frame Discord artwork (1:1)")
      : tr("Cover & Discord 1:1 framing");

  return (
    <ModalShell title={modalTitle} width={740} onClose={close}>
      <div className="col" style={{ gap: 14 }}>
        <div className="cover-crop-layout">
          {/* Interactive 1:1 Discord Crop Stage */}
          <div className="cover-crop-stage-col">
            <div
              className="cover-crop-viewport"
              style={{ width: FRAME_W, height: FRAME_H }}
              data-dragging={dragging ? "true" : "false"}
              onWheel={handleWheel}
              onPointerDown={handlePointerDown}
              onPointerMove={handlePointerMove}
              onPointerUp={handlePointerUp}
              onPointerCancel={handlePointerUp}
            >
              {imgUrl && (
                <img
                  ref={imgRef}
                  src={imgUrl}
                  alt=""
                  crossOrigin="anonymous"
                  draggable={false}
                  className="cover-crop-img"
                  style={{
                    width: `${dispW}px`,
                    height: `${dispH}px`,
                    transform: `translate(calc(-50% + ${offset.x}px), calc(-50% + ${offset.y}px))`,
                    opacity: imgSize ? 1 : 0,
                  }}
                  onLoad={(e) => {
                    const el = e.currentTarget;
                    setImgSize({ w: el.naturalWidth, h: el.naturalHeight });
                    setLoadError("");
                  }}
                  onError={() => {
                    setLoadError(tr("Could not load this image."));
                  }}
                />
              )}
              <div className="cover-crop-grid" aria-hidden="true" />
              {!imgSize && !loadError && (
                <div className="cover-crop-loading sub">{tr("Loading\u2026")}</div>
              )}
            </div>

            <div className="cover-crop-controls">
              <span className="sub" style={{ minWidth: 42 }}>
                {tr("Zoom")}
              </span>
              <input
                type="range"
                className="cover-crop-slider"
                disabled={saving}
                min={MIN_ZOOM}
                max={MAX_ZOOM}
                step={0.01}
                value={zoom}
                aria-label={tr("Zoom")}
                onChange={(e) => applyZoom(parseFloat(e.target.value))}
              />
              <span className="sub" style={{ minWidth: 38, textAlign: "right" }}>
                {Math.round(zoom * 100)}%
              </span>
              <button
                type="button"
                className="btn"
                disabled={saving}
                onClick={() => {
                  setZoom(1);
                  setOffset({ x: 0, y: 0 });
                }}
              >
                {tr("Reset")}
              </button>
            </div>
            <div className="help">
              {tr("Drag to pan and scroll or use the slider to zoom. Only the 1:1 Discord Rich Presence artwork is cropped; your app cover stays uncropped.")}
            </div>
          </div>

          {/* Side-by-Side Previews: Full Uncropped App Cover vs 1:1 Cropped Discord Artwork */}
          <div className="cover-crop-previews">
            <div className="cover-crop-preview-block">
              <span className="caps">{tr("APP COVER (UNCROPPED)")}</span>
              <div className="cover-crop-lib-preview">
                {imgUrl && (
                  <img
                    src={imgUrl}
                    alt=""
                    className="cover-crop-uncropped-img"
                    draggable={false}
                  />
                )}
                {title && (
                  <div className="cover-crop-lib-caption">
                    <div className="cover-crop-lib-title">{title}</div>
                  </div>
                )}
              </div>
              <div className="help">{tr("Shown in Library and Detection as-is.")}</div>
            </div>

            <div className="cover-crop-preview-block">
              <span className="caps">{tr("DISCORD PREVIEW (1:1 CROPPED)")}</span>
              <div className="cover-crop-discord-preview">
                <canvas ref={discordPreviewCanvasRef} width={168} height={168} />
                <div className="cover-crop-det-meta">
                  <span className="cover-crop-det-title">{title || tr("Visual novel")}</span>
                  <span className="help">{developer || tr("Unknown")}</span>
                  <div className="cover-crop-discord-timer">
                    <GamepadIcon size={12} color="#57f287" />
                    <span>0:00</span>
                  </div>
                </div>
              </div>
              <div className="help">{tr("By default, applying uploads the square PNG publicly to kappalol.com, i.nuuls.com, or pomf2.lain.la.")}</div>
            </div>
          </div>
        </div>

        {statusNote && (
          <div
            className="cover-upload-status"
            data-phase={statusPhase}
            role="status"
          >
            {(statusPhase === "saving" || statusPhase === "uploading") && (
              <span className="cover-upload-spinner" aria-hidden="true" />
            )}
            <span>{statusNote}</span>
          </div>
        )}

        {loadError && (
          <div className="help selectable-text" style={{ color: "var(--red)" }}>
            {loadError}
          </div>
        )}

        <div className="row" style={{ justifyContent: "flex-end", gap: 8 }}>
          <button type="button" className="btn" disabled={saving} onClick={close}>
            {savedCover ? tr("Close") : tr("Cancel")}
          </button>
          <button
            type="button"
            className="btn-primary"
            disabled={!imgSize || saving}
            onClick={() => void handleApply()}
          >
            {statusPhase === "uploading"
              ? tr("Uploading\u2026")
              : saving
                ? tr("Saving\u2026")
                : savedCover
                  ? tr("Retry upload")
                  : mode === "reframe-existing"
                    ? tr("Apply Discord crop")
                    : tr("Apply cover")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}
