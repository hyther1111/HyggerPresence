import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ContextMenu, type ContextMenuEntry } from "../components/ContextMenu";
import { MessageDialog, type MessageDialogState } from "../components/Dialogs";
import { coverImgUrl, shotImgUrl, thumbImgUrl } from "../lib/media";
import { fmtTr } from "../lib/format";
import { selectItems } from "../lib/statistics";
import { useI18n } from "../i18n";
import type { AppConfig, GameEntry } from "../types";

type Folder = { folder: string; count: number };
type Shot = { path: string; name: string; mtime: number; thumb: string };
type Props = { active: boolean; config: AppConfig; games: GameEntry[]; flash: (s: string) => void };
function folderName(g: GameEntry) {
  return (
    Array.from(
      (g.original || g.title || "")
        .trim()
        .replace(/[<>:"/\\|?*]/g, "_")
        .replace(/\s+/g, " ")
        .replace(/^[ .]+|[ .]+$/g, ""),
    )
      .slice(0, 80)
      .join("") || "Unknown game"
  );
}
export function ScreenshotsPage({ active, config, games, flash }: Props) {
  const { tr } = useI18n();
  const [folder, enter] = useState(""),
    [current, view] = useState("");
  const [folders, setFolders] = useState<Folder[]>([]),
    [shots, setShots] = useState<Shot[]>([]);
  const [limit, show] = useState(60),
    [query, search] = useState("");
  const [rev, bump] = useState(0),
    [selected, choose] = useState<string[]>([]);
  const [menu, popup] = useState<{ x: number; y: number; items: ContextMenuEntry[] } | null>(null);
  const [dialog, ask] = useState<MessageDialogState | null>(null);
  const [zoom, setZoom] = useState(0),
    [dimensions, measure] = useState("");
  const [band, setBand] = useState<React.CSSProperties | null>(null);
  const origin = useRef<{ x: number; y: number } | null>(null),
    anchor = useRef<string>(undefined);
  const grid = useRef<HTMLDivElement>(null);
  const path = config.screenshot?.path;
  const index = shots.findIndex((s) => s.path === current),
    shot = shots[index];
  const library = useMemo(() => new Map(games.map((g) => [folderName(g), g])), [games]);
  const name = (f: string) => {
    const g = library.get(f);
    return (
      (config.library_title_mode === "romanized" ? g?.romanized || g?.title : g?.original) ||
      g?.title ||
      f
    );
  };
  const filtered = folders.filter(({ folder: f }) => {
    const g = library.get(f);
    return [f, g?.original, g?.title, g?.romanized, g?.developer, g?.year, g?.vndb_id, g?.exe]
      .join(" ")
      .toLowerCase()
      .includes(query.trim().toLowerCase());
  });
  const shown = shots.slice(0, limit);
  const ids = folder ? shown.map((s) => s.path) : filtered.map((f) => f.folder);
  const refresh = () => bump((i) => i + 1);
  const reset = () => {
    choose([]);
    anchor.current = undefined;
    popup(null);
  };
  const open = (f: string) => {
    enter(f);
    setShots([]);
    show(60);
    view("");
    reset();
    grid.current?.scrollTo(0, 0);
  };
  const see = (s: string) => {
    view(s);
    reset();
    measure("");
    setZoom(0);
  };
  const back = () => (current ? see("") : open(""));
  const error = (e: unknown) => ask({ title: tr("Screenshots"), message: String(e) });
  useEffect(() => {
    open("");
    search("");
  }, [path]);
  useEffect(() => {
    if (!active) return;
    let timer = 0,
      valid = true;
    const update = () => {
      if (valid) {
        clearTimeout(timer);
        timer = window.setTimeout(refresh, 300);
      }
    };
    const listeners = ["screenshots://captured", "screenshots://changed"].map((k) => listen(k, update));
    return () => {
      valid = false;
      clearTimeout(timer);
      listeners.forEach((p) => void p.then((fn) => fn()).catch(() => undefined));
    };
  }, [active]);
  useEffect(() => {
    if (!active) return;
    let valid = true;
    void (async () => {
      try {
        const all = await invoke<Folder[]>("screenshot_games_cmd");
        if (!valid) return;
        setFolders(all);
        if (folder) {
          const result = await invoke<Shot[]>("screenshot_list_cmd", { folder });
          if (!valid) return;
          setShots(result);
          view((old) => (result.some((s) => s.path === old) ? old : ""));
          choose((old) => old.filter((p) => result.slice(0, limit).some((s) => s.path === p)));
        } else choose((old) => old.filter((p) => all.some((f) => f.folder === p)));
      } catch (e) {
        if (valid && "__TAURI_INTERNALS__" in window) error(e);
      }
    })();
    return () => {
      valid = false;
    };
  }, [active, path, folder, rev, limit]);
  const command = (cmd: string, args: Record<string, unknown>) =>
    void invoke<boolean>(cmd, args)
      .then((ok) => {
        if (!ok) error(tr("Could not open file or folder."));
      })
      .catch(error);
  const openFolder = (f: string) => command("screenshot_open_folder_cmd", { folder: f || null });
  const copy = (paths: string[]) => {
    if (!paths.length) return;
    void invoke("screenshot_copy_files_cmd", { paths })
      .then(() =>
        flash(
          paths.length === 1
            ? tr("Copied image to clipboard.")
            : fmtTr(tr("%d screenshot(s)"), paths.length),
        ),
      )
      .catch(error);
  };
  const remove = (paths: string[]) => {
    if (!paths.length) return;
    ask({
      title: tr("Delete screenshots"),
      kind: "confirm",
      danger: true,
      confirmLabel: tr("Delete"),
      message: fmtTr(tr("Delete %d screenshots?"), paths.length),
      detail: paths.length === 1 ? paths[0] : "",
      onConfirm: async () => {
        try {
          const count = await invoke<number>("screenshot_delete_cmd", { paths });
          if (count !== paths.length)
            error(fmtTr(tr("Could not delete %d screenshot(s)."), paths.length - count));
          if (shot && count) see(shots[index + 1]?.path || shots[index - 1]?.path || "");
          reset();
          refresh();
        } catch (e) {
          error(e);
        }
      },
    });
  };
  function actions(paths: string[]): ContextMenuEntry[] {
    return [
      {
        type: "item",
        id: "copy",
        label: tr(paths.length === 1 ? "Copy image" : "Copy"),
        onClick: () => copy(paths),
      },
      {
        type: "item",
        id: "open",
        label: tr("Open"),
        disabled: paths.length !== 1,
        onClick: () => command("screenshot_open_file_cmd", { path: paths[0] }),
      },
      {
        type: "item",
        id: "reveal",
        label: tr("Reveal in Explorer"),
        disabled: paths.length !== 1,
        onClick: () => command("screenshot_reveal_cmd", { path: paths[0] }),
      },
      { type: "separator" },
      {
        type: "item",
        id: "delete",
        label: tr("Delete") + (paths.length > 1 ? " (" + paths.length + ")" : ""),
        onClick: () => remove(paths),
      },
    ];
  }
  function card(id: string) {
    return {
      "data-selected": selected.includes(id),
      "data-path": id,
      onClick: (e: React.MouseEvent) => {
        choose(selectItems(ids, selected, id, anchor.current, e));
        if (!e.shiftKey) anchor.current = id;
      },
      onDoubleClick: () => (folder ? see(id) : open(id)),
      onKeyDown: (e: React.KeyboardEvent) => {
        if (e.key === "Enter") folder ? see(id) : open(id);
      },
      onContextMenu: (e: React.MouseEvent) => {
        e.preventDefault();
        const paths = selected.includes(id) ? selected : [id];
        choose(paths);
        popup({
          x: e.clientX,
          y: e.clientY,
          items: folder
            ? actions(paths)
            : [{ type: "item", id: "folder", label: tr("Open folder"), onClick: () => openFolder(id) }],
        });
      },
    };
  }
  useEffect(() => {
    if (!active || menu || dialog) return;
    const handle = (e: KeyboardEvent) => {
      // A deferred refresh may still be winding down after a tab switch.
      if (!document.querySelector('.shots-page[data-active="true"]')) return;
      if (e.defaultPrevented || e.target instanceof HTMLInputElement) return;
      const paths = shot ? [shot.path] : selected;
      if (e.key === "Escape" && folder) back();
      else if (!folder) return;
      else if (e.ctrlKey && e.key.toLowerCase() === "a" && !shot) choose(ids);
      else if (e.ctrlKey && e.key.toLowerCase() === "c") copy(paths);
      else if (e.key === "Delete" && !e.repeat) remove(paths);
      else if (shot && e.key === "ArrowLeft" && index > 0) see(shots[index - 1].path);
      else if (shot && e.key === "ArrowRight" && shots[index + 1]) see(shots[index + 1].path);
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", handle);
    return () => window.removeEventListener("keydown", handle);
  });
  const count = folder ? shots.length : filtered.reduce((n, f) => n + f.count, 0);
  const cancel = () => {
    origin.current = null;
    setBand(null);
  };
  return (
    <>
      <div className="row shots-head">
        {folder && (
          <button className="btn" onClick={back}>
            {tr("Back")}
          </button>
        )}
        <h1 className="h1">{shot ? shot.name : folder ? name(folder) : tr("Screenshots")}</h1>
        <span className="sub" aria-live="polite">
          {shot ? index + 1 + " / " + shots.length : fmtTr(tr("%d screenshot(s)"), count)}
        </span>
        {!folder && (
          <input
            className="input"
            placeholder={tr("Search title…")}
            value={query}
            onChange={(e) => {
              search(e.target.value);
              reset();
            }}
          />
        )}
        <button
          className="btn"
          title={tr("Re-read the screenshot folder")}
          onClick={() => {
            reset();
            refresh();
          }}
        >
          {tr("Refresh")}
        </button>
        <button className="btn" onClick={() => openFolder(folder)}>
          {tr("Open folder")}
        </button>
      </div>
      {shot ? (
        <div className="col lightbox">
          <div
            className="shot-stage"
            onDoubleClick={() => setZoom(zoom ? 0 : 1)}
            onContextMenu={(e) => {
              e.preventDefault();
              popup({ x: e.clientX, y: e.clientY, items: actions([shot.path]) });
            }}
          >
            <img
              key={shot.thumb}
              alt={shot.name}
              src={shotImgUrl(shot.path) + "&v=" + shot.thumb}
              onLoad={(e) =>
                measure(e.currentTarget.naturalWidth + " × " + e.currentTarget.naturalHeight)
              }
              style={
                zoom
                  ? { width: "auto", height: "auto", maxWidth: "none", maxHeight: "none", zoom }
                  : undefined
              }
            />
          </div>
          <div className="sub">
            {shot.name}　•　{dimensions}　•　{new Date(shot.mtime * 1000).toLocaleString()}
          </div>
          <div className="row">
            <button className="btn" disabled={!index} onClick={() => see(shots[index - 1].path)}>
              ‹ {tr("Prev")}
            </button>
            <button
              className="btn"
              disabled={!shots[index + 1]}
              onClick={() => see(shots[index + 1].path)}
            >
              {tr("Next")} ›
            </button>
            <select className="select" value={zoom} onChange={(e) => setZoom(Number(e.target.value))}>
              {[0, 0.5, 1, 1.5, 2, 3, 4].map((n) => (
                <option key={n} value={n}>
                  {n ? n * 100 + "%" : tr("Fit")}
                </option>
              ))}
            </select>
            {actions([shot.path]).map(
              (a) =>
                a.type === "item" && (
                  <button
                    key={a.id}
                    className={a.id === "delete" ? "btn-danger" : "btn"}
                    onClick={a.onClick}
                  >
                    {a.label}
                  </button>
                ),
            )}
          </div>
        </div>
      ) : (
        <div
          className="shots-scroll"
          ref={grid}
          onPointerDown={(e) => {
            if (e.button !== 0 || (e.target as Element).closest("button")) return;
            reset();
            if (!folder) return;
            origin.current = { x: e.clientX, y: e.clientY };
            e.currentTarget.setPointerCapture(e.pointerId);
          }}
          onPointerMove={(e) => {
            const start = origin.current;
            if (!start) return;
            const left = Math.min(start.x, e.clientX),
              top = Math.min(start.y, e.clientY),
              right = Math.max(start.x, e.clientX),
              bottom = Math.max(start.y, e.clientY);
            setBand({ left, top, width: right - left, height: bottom - top });
            const hits = Array.from(
              e.currentTarget.querySelectorAll<HTMLElement>("[data-path]"),
            ).filter((el) => {
              const r = el.getBoundingClientRect();
              return r.right >= left && r.left <= right && r.bottom >= top && r.top <= bottom;
            });
            choose(hits.map((el) => el.dataset.path!));
          }}
          onPointerUp={cancel}
          onPointerCancel={cancel}
        >
          <div className={"shots-grid" + (folder ? " gallery" : "")}>
            {folder
              ? shown.map((s) => (
                  <button className="media-card shot-thumb" key={s.path} {...card(s.path)}>
                    <img
                      loading="lazy"
                      decoding="async"
                      alt={s.name}
                      src={thumbImgUrl(s.thumb, s.path, 300, 170)}
                    />
                    <span className="sub">{s.name}</span>
                  </button>
                ))
              : filtered.map(({ folder: f, count }) => {
                  const url = library.get(f)?.image;
                  return (
                    <button key={f} className="media-card shot-folder" {...card(f)}>
                      <div className="shot-cover">
                        {url && <img src={coverImgUrl(url)} loading="lazy" alt="" />}
                      </div>
                      <div className="h3" title={name(f)}>
                        <span className="two-lines">{name(f)}</span>
                      </div>
                      <span className="sub">{fmtTr(tr("%d Screenshot(s)"), count)}</span>
                    </button>
                  );
                })}
          </div>
          {!ids.length && <div className="sub shots-empty">{tr("No screenshots")}</div>}
          {folder && shots.length > limit && (
            <button className="btn" style={{ width: "100%" }} onClick={() => show(limit + 120)}>
              {fmtTr(tr("Load more (%d left)"), shots.length - limit)}
            </button>
          )}
          {band && <div className="shot-band" style={band} />}
        </div>
      )}
      {menu && <ContextMenu {...menu} onClose={() => popup(null)} />}
      {dialog && <MessageDialog dialog={dialog} onClose={() => ask(null)} />}
    </>
  );
}
