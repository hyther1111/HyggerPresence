import { memo } from "react";
import { useI18n } from "../i18n";
import type { NavIndex } from "../types";
import { NavIcon as Icon, type NavIconKind } from "./Icons";

const NavIcon = memo(Icon);

interface SidebarProps {
  activeTab: NavIndex;
  toolCount: number;
  collapsed: boolean;
  expressive: boolean;
  updateHint: string;
  onSelectTab: (index: NavIndex) => void;
  onClickUpdateHint: () => void;
}

export const NAV_ITEMS: ReadonlyArray<{ index: NavIndex; kind: NavIconKind; label: string }> = [
  { index: 0, kind: "library", label: "Library" },
  { index: 1, kind: "detection", label: "Detection" },
  { index: 2, kind: "statistics", label: "Statistics" },
  { index: 3, kind: "screenshots", label: "Screenshots" },
  { index: 4, kind: "texthook", label: "Text Hook" },
  { index: 5, kind: "settings", label: "Settings" },
];

export function Sidebar({
  activeTab,
  toolCount,
  collapsed,
  expressive,
  updateHint,
  onSelectTab,
  onClickUpdateHint,
}: SidebarProps) {
  const { tr } = useI18n();

  if (collapsed) {
    return null;
  }

  return (
    <aside className="sidebar" aria-label={tr("Navigation")}>
      {NAV_ITEMS.map((item) => {
        const checked = activeTab === item.index;
        return (
          <button
            key={item.kind}
            type="button"
            className="btn-nav"
            data-checked={checked ? "true" : "false"}
            aria-current={checked ? "page" : undefined}
            onClick={() => onSelectTab(item.index)}
          >
            {expressive && (
              <NavIcon
                kind={item.kind}
                size={18}
                color={checked ? "var(--on-primary-container)" : "var(--subtext)"}
              />
            )}
            <span>{tr(item.label)}</span>
            {item.kind === "settings" && toolCount > 0 &&
              <span className="tool-count" title={tr("Tool updates")} aria-hidden="true">{toolCount}</span>}
          </button>
        );
      })}

      <div className="sidebar-spacer" />

      {updateHint && (
        <button
          type="button"
          className="sidebar-update-hint"
          onClick={onClickUpdateHint}
        >
          {updateHint}
        </button>
      )}
    </aside>
  );
}
