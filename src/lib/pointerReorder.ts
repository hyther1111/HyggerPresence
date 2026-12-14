import { useCallback, useEffect, useRef, useState } from "react";

export type ReorderAxis = "y" | "x" | "grid";

export interface PointerReorderState {
  fromIndex: number;
  overIndex: number;
  rects: DOMRect[];
}

interface UsePointerReorderOptions {
  axis: ReorderAxis;
  threshold?: number;
  /** Selector inside the item that should NOT initiate drag (e.g. column resizer or buttons). */
  ignoreSelector?: string;
  /** Optional scroll container ref to auto-scroll near top/bottom edges during drag. */
  scrollContainerRef?: React.RefObject<HTMLElement | null>;
  /** Called once when the user drops an item at a different index. */
  onCommit: (fromIndex: number, toIndex: number) => void;
}

function buildFloatingGhost(sourceEl: HTMLElement, rect: DOMRect, axis: ReorderAxis): HTMLElement {
  const host = document.createElement("div");
  host.className = `reorder-ghost reorder-ghost-${axis}`;
  host.style.left = `${rect.left}px`;
  host.style.top = `${rect.top}px`;
  host.style.width = `${rect.width}px`;
  host.style.height = `${rect.height}px`;

  if (sourceEl.tagName === "TR") {
    const srcCells = Array.from(sourceEl.children) as HTMLElement[];
    const cellWidths = srcCells.map((c) => c.getBoundingClientRect().width);
    const table = document.createElement("table");
    table.className = "table reorder-ghost-table";
    table.style.width = `${rect.width}px`;
    const tbody = document.createElement("tbody");
    const clone = sourceEl.cloneNode(true) as HTMLTableRowElement;
    clone.removeAttribute("data-dragging");
    clone.style.transform = "";
    clone.style.transition = "";
    const cloneCells = Array.from(clone.children) as HTMLElement[];
    cloneCells.forEach((cell, i) => {
      if (cellWidths[i]) {
        cell.style.width = `${cellWidths[i]}px`;
        cell.style.maxWidth = `${cellWidths[i]}px`;
      }
    });
    tbody.appendChild(clone);
    table.appendChild(tbody);
    host.appendChild(table);
  } else if (sourceEl.tagName === "TH") {
    const pill = document.createElement("div");
    pill.className = "reorder-ghost-th";
    pill.textContent = sourceEl.textContent?.trim() || "";
    host.appendChild(pill);
  } else {
    const clone = sourceEl.cloneNode(true) as HTMLElement;
    clone.removeAttribute("data-dragging");
    clone.style.transform = "";
    clone.style.transition = "";
    clone.style.width = `${rect.width}px`;
    clone.style.height = `${rect.height}px`;
    clone.style.margin = "0";
    host.appendChild(clone);
  }

  document.body.appendChild(host);
  return host;
}

function computeTargetIndex(
  axis: ReorderAxis,
  rects: DOMRect[],
  clientX: number,
  clientY: number,
  currentOver: number,
): number {
  if (rects.length === 0) return currentOver;
  if (axis === "y") {
    for (let i = 0; i < rects.length; i++) {
      const r = rects[i];
      if (clientY < r.top + r.height / 2) {
        return i;
      }
    }
    return rects.length - 1;
  }
  if (axis === "x") {
    for (let i = 0; i < rects.length; i++) {
      const r = rects[i];
      if (clientX < r.left + r.width / 2) {
        return i;
      }
    }
    return rects.length - 1;
  }
  // 2D Grid: direct hit test first, else nearest card center
  for (let i = 0; i < rects.length; i++) {
    const r = rects[i];
    if (clientX >= r.left && clientX <= r.right && clientY >= r.top && clientY <= r.bottom) {
      return i;
    }
  }
  let nearest = currentOver;
  let bestDist = Infinity;
  for (let i = 0; i < rects.length; i++) {
    const r = rects[i];
    const cx = r.left + r.width / 2;
    const cy = r.top + r.height / 2;
    const d = (clientX - cx) * (clientX - cx) + (clientY - cy) * (clientY - cy);
    if (d < bestDist) {
      bestDist = d;
      nearest = i;
    }
  }
  return nearest;
}

/**
 * Reusable Pointer-Events drag-to-reorder hook with lifted floating ghost,
 * smooth GPU-accelerated sibling `translate3d` displacement, and settle feedback.
 * Replaces HTML5 DnD so Tauri WebView2 native file drop never intercepts reordering.
 */
export function usePointerReorder({
  axis,
  threshold = 5,
  ignoreSelector = "button, input, select, textarea, a, .library-col-resizer",
  scrollContainerRef,
  onCommit,
}: UsePointerReorderOptions) {
  const containerRef = useRef<HTMLElement | null>(null);
  const [dragState, setDragState] = useState<PointerReorderState | null>(null);
  const [settledIdx, setSettledIdx] = useState<number | null>(null);

  const onCommitRef = useRef(onCommit);
  onCommitRef.current = onCommit;
  const settleTimerRef = useRef<number | null>(null);
  const cleanupRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    return () => {
      cleanupRef.current?.();
      if (settleTimerRef.current !== null) {
        window.clearTimeout(settleTimerRef.current);
      }
    };
  }, []);

  const startDrag = useCallback(
    (index: number, e: React.PointerEvent<HTMLElement>) => {
      if (e.button !== 0) return;
      if (ignoreSelector && (e.target as HTMLElement | null)?.closest(ignoreSelector)) {
        return;
      }

      const sourceEl = e.currentTarget;
      const startX = e.clientX;
      const startY = e.clientY;
      const pointerId = e.pointerId;
      let active = false;
      let ghost: HTMLElement | null = null;
      let origRect: DOMRect | null = null;
      let rects: DOMRect[] = [];
      let overIndex = index;
      let scrollRaf: number | null = null;
      let lastClientY = startY;
      let initialScrollTop = 0;

      const stopAutoScroll = () => {
        if (scrollRaf !== null) {
          cancelAnimationFrame(scrollRaf);
          scrollRaf = null;
        }
      };

      const snapshotRects = () => {
        const container = containerRef.current;
        if (!container) return [];
        const els = Array.from(
          container.querySelectorAll<HTMLElement>("[data-reorder-idx]"),
        ).sort(
          (a, b) =>
            Number(a.dataset.reorderIdx || 0) - Number(b.dataset.reorderIdx || 0),
        );
        return els.map((el) => el.getBoundingClientRect());
      };

      const finish = (cancelled: boolean) => {
        stopAutoScroll();
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onCancel);
        window.removeEventListener("keydown", onKeyDown);
        cleanupRef.current = null;
        document.body.classList.remove("is-pointer-reordering");

        if (!active) return;

        // Swallow the trailing synthetic click event right after a pointer drag
        const swallowClick = (ce: MouseEvent) => {
          ce.preventDefault();
          ce.stopPropagation();
        };
        window.addEventListener("click", swallowClick, { capture: true, once: true });
        window.setTimeout(() => {
          window.removeEventListener("click", swallowClick, { capture: true });
        }, 60);

        const finalOver = cancelled ? index : overIndex;
        const targetRect = rects[finalOver] || origRect;
        const g = ghost;
        ghost = null;

        if (g && origRect && targetRect) {
          const scrollDeltaY = scrollContainerRef?.current
            ? scrollContainerRef.current.scrollTop - initialScrollTop
            : 0;
          const settleX = targetRect.left - origRect.left;
          const settleY = targetRect.top - scrollDeltaY - origRect.top;
          g.classList.add("is-settling");
          g.style.transform = `translate3d(${settleX}px, ${settleY}px, 0) scale(1)`;
          window.setTimeout(() => {
            g.remove();
          }, 150);
        } else if (g) {
          g.remove();
        }

        setDragState(null);

        if (!cancelled && finalOver !== index) {
          onCommitRef.current(index, finalOver);
          setSettledIdx(finalOver);
          if (settleTimerRef.current !== null) {
            window.clearTimeout(settleTimerRef.current);
          }
          settleTimerRef.current = window.setTimeout(() => {
            setSettledIdx(null);
            settleTimerRef.current = null;
          }, 260);
        }
      };

      const tickAutoScroll = () => {
        scrollRaf = null;
        const scroller = scrollContainerRef?.current;
        if (!active || !scroller) return;
        const sr = scroller.getBoundingClientRect();
        const edge = 38;
        let delta = 0;
        if (lastClientY < sr.top + edge) {
          delta = -Math.ceil(((sr.top + edge - lastClientY) / edge) * 10);
        } else if (lastClientY > sr.bottom - edge) {
          delta = Math.ceil(((lastClientY - (sr.bottom - edge)) / edge) * 10);
        }
        if (delta !== 0) {
          scroller.scrollTop += delta;
          scrollRaf = requestAnimationFrame(tickAutoScroll);
        }
      };

      const onMove = (ev: PointerEvent) => {
        if (ev.pointerId !== pointerId) return;
        const dx = ev.clientX - startX;
        const dy = ev.clientY - startY;
        lastClientY = ev.clientY;

        if (!active) {
          if (Math.hypot(dx, dy) < threshold) return;
          rects = snapshotRects();
          origRect = rects[index] || sourceEl.getBoundingClientRect();
          if (rects.length < 2) return;
          active = true;
          initialScrollTop = scrollContainerRef?.current?.scrollTop ?? 0;
          ghost = buildFloatingGhost(sourceEl, origRect, axis);
          document.body.classList.add("is-pointer-reordering");
          // Force layout before adding lifted class for smooth lift transition
          ghost.getBoundingClientRect();
          ghost.classList.add("is-lifted");
          setDragState({ fromIndex: index, overIndex: index, rects });
        }

        ev.preventDefault();
        if (ghost) {
          const tx = axis === "y" ? dx * 0.14 : dx;
          const ty = axis === "x" ? dy * 0.14 : dy;
          ghost.style.transform = `translate3d(${tx}px, ${ty}px, 0) scale(${axis === "grid" ? 1.04 : 1.015})`;
        }

        const scrollDeltaY = scrollContainerRef?.current
          ? scrollContainerRef.current.scrollTop - initialScrollTop
          : 0;
        const nextOver = computeTargetIndex(
          axis,
          rects,
          ev.clientX,
          ev.clientY + scrollDeltaY,
          overIndex,
        );
        if (nextOver !== overIndex) {
          overIndex = nextOver;
          setDragState((prev) => (prev ? { ...prev, overIndex: nextOver } : prev));
        }

        if (scrollContainerRef?.current && scrollRaf === null && axis !== "x") {
          const sr = scrollContainerRef.current.getBoundingClientRect();
          if (ev.clientY < sr.top + 38 || ev.clientY > sr.bottom - 38) {
            scrollRaf = requestAnimationFrame(tickAutoScroll);
          }
        }
      };

      const onUp = (ev: PointerEvent) => {
        if (ev.pointerId !== pointerId) return;
        finish(false);
      };

      const onCancel = (ev: PointerEvent) => {
        if (ev.pointerId !== pointerId) return;
        finish(true);
      };

      const onKeyDown = (ev: KeyboardEvent) => {
        if (ev.key === "Escape") {
          ev.preventDefault();
          finish(true);
        }
      };

      cleanupRef.current = () => finish(true);
      window.addEventListener("pointermove", onMove, { passive: false });
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onCancel);
      window.addEventListener("keydown", onKeyDown);
    },
    [axis, ignoreSelector, scrollContainerRef, threshold],
  );

  /** Compute GPU-accelerated sibling shift style during an active drag. */
  const getItemStyle = useCallback(
    (index: number): React.CSSProperties | undefined => {
      if (!dragState) return undefined;
      const { fromIndex, overIndex, rects } = dragState;
      if (index === fromIndex) return undefined;
      let targetSlot = index;
      if (fromIndex < overIndex && index > fromIndex && index <= overIndex) {
        targetSlot = index - 1;
      } else if (fromIndex > overIndex && index >= overIndex && index < fromIndex) {
        targetSlot = index + 1;
      }
      if (targetSlot === index) {
        return {
          transform: "translate3d(0, 0, 0)",
          transition: "transform 180ms cubic-bezier(0.2, 0.9, 0.25, 1)",
        };
      }
      const cur = rects[index];
      const dst = rects[targetSlot];
      if (!cur || !dst) return undefined;
      const dx = Math.round(dst.left - cur.left);
      const dy = Math.round(dst.top - cur.top);
      return {
        transform: `translate3d(${dx}px, ${dy}px, 0)`,
        transition: "transform 180ms cubic-bezier(0.2, 0.9, 0.25, 1)",
      };
    },
    [dragState],
  );

  return {
    containerRef,
    dragState,
    settledIdx,
    isDragging: dragState !== null,
    startDrag,
    getItemStyle,
  };
}
