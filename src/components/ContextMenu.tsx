import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

export type ContextMenuEntry =
  | { type: "separator"; id?: string }
  | {
      type: "item";
      id: string;
      label: string;
      tooltip?: string;
      disabled?: boolean;
      checked?: boolean;
      checkable?: boolean;
      onClick?: () => void;
      submenu?: ContextMenuEntry[];
    };

interface ContextMenuProps {
  x: number;
  y: number;
  items: ContextMenuEntry[];
  onClose: () => void;
}

export function ContextMenu({ x, y, items, onClose }: ContextMenuProps) {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: x, top: y });
  const [openSubId, setOpenSubId] = useState<string | null>(null);

  useLayoutEffect(() => {
    const el = menuRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let left = x;
    let top = y;
    if (left + rect.width > vw - 8) {
      left = Math.max(8, vw - rect.width - 8);
    }
    if (top + rect.height > vh - 8) {
      top = Math.max(8, vh - rect.height - 8);
    }
    setPos({ left, top });
  }, [x, y, items]);

  useEffect(() => {
    const onPointerDown = (e: PointerEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        onClose();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    // The opening click has already passed pointerdown. Only a new press can dismiss it.
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("blur", onClose);
    window.addEventListener("resize", onClose);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("blur", onClose);
      window.removeEventListener("resize", onClose);
    };
  }, [onClose]);

  // Viewport coordinates must escape the transformed, overflow-clipped modal.
  return createPortal(
    <div
      ref={menuRef}
      className="context-menu context-menu-floating"
      style={{ left: pos.left, top: pos.top }}
      role="menu"
      onMouseDown={(e) => e.stopPropagation()}
      onClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.preventDefault()}
    >
      {items.map((entry, idx) => {
        if (entry.type === "separator") {
          return <div key={entry.id ?? `sep-${idx}`} className="context-menu-sep" />;
        }
        const hasSub = Boolean(entry.submenu && entry.submenu.length > 0);
        return (
          <div
            key={entry.id}
            className="context-menu-item-wrap"
            onMouseEnter={() => setOpenSubId(hasSub ? entry.id : null)}
          >
            <button
              type="button"
              className="context-menu-item"
              disabled={entry.disabled}
              title={entry.tooltip}
              role="menuitem"
              data-checked={entry.checkable ? (entry.checked ? "true" : "false") : undefined}
              onClick={(e) => {
                e.stopPropagation();
                if (hasSub) {
                  setOpenSubId((cur) => (cur === entry.id ? null : entry.id));
                  return;
                }
                if (entry.onClick) {
                  entry.onClick();
                }
                onClose();
              }}
            >
              <span className="context-menu-item-label">
                {entry.checkable && (
                  <span className="context-menu-check" aria-hidden="true">
                    {entry.checked ? "\u2713" : ""}
                  </span>
                )}
                <span>{entry.label}</span>
              </span>
              {hasSub && <span className="context-menu-arrow">&#9656;</span>}
            </button>
            {hasSub && openSubId === entry.id && (
              <SubMenu items={entry.submenu!} onClose={onClose} />
            )}
          </div>
        );
      })}
    </div>,
    document.body,
  );
}

function SubMenu({
  items,
  onClose,
}: {
  items: ContextMenuEntry[];
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement | null>(null);
  const [flipLeft, setFlipLeft] = useState(false);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    if (rect.right > window.innerWidth - 8) {
      setFlipLeft(true);
    }
  }, []);

  return (
    <div
      ref={ref}
      className="context-menu context-submenu"
      data-flip-left={flipLeft ? "true" : "false"}
      role="menu"
    >
      {items.map((entry, idx) => {
        if (entry.type === "separator") {
          return <div key={entry.id ?? `ssep-${idx}`} className="context-menu-sep" />;
        }
        return (
          <button
            key={entry.id}
            type="button"
            className="context-menu-item"
            disabled={entry.disabled}
            title={entry.tooltip}
            role="menuitem"
            onClick={(e) => {
              e.stopPropagation();
              if (entry.onClick) {
                entry.onClick();
              }
              onClose();
            }}
          >
            <span className="context-menu-item-label">{entry.label}</span>
          </button>
        );
      })}
    </div>
  );
}
