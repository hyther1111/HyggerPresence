import { useEffect, useId, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../i18n";
import { localDay } from "../lib/statistics";
import { formatTime, fmtTr } from "../lib/format";
import type { GameEntry, VndbVote } from "../types";
import { formatVote, parseVote } from "../lib/vndbVote";
import { DatePicker } from "./DatePicker";
import { ModalShell, MessageDialog } from "./Dialogs";
type Label = { id: number; label: string };
type Release = {
  id: string;
  title: string;
  alttitle?: string;
  list_status?: number;
  released?: string;
  platforms?: string[];
  languages?: { lang: string }[];
};
type Entry = {
  labels: Label[];
  releases: Release[];
  vote?: VndbVote;
  started?: string;
  finished?: string;
  notes?: string;
};
type Result = { error: string; entry: Entry | null; labels: Label[]; releases: Release[] };
const choices = [
  "Quick pick",
  "1 (worst)",
  "2 (awful)",
  "3 (bad)",
  "4 (weak)",
  "5 (so-so)",
  "6 (decent)",
  "7 (good)",
  "8 (very good)",
  "9 (excellent)",
  "10 (masterpiece)",
];
const statuses = ["Unknown", "Pending", "Obtained", "On loan"];
const fallback = ["", "Playing", "Finished", "Stalled", "Dropped", "Wishlist", "", "Private"]
  .map((label, id) => ({ label, id }))
  .filter((x) => x.label);
const describe = (r: Release) =>
  [
    r.released || "????",
    r.alttitle || r.title,
    r.id,
    r.platforms?.join(","),
    r.languages?.map((l) => l.lang).join(","),
  ]
    .filter(Boolean)
    .join(" · ");

export function VndbListBlock({
  game,
  token,
  onUpdate,
}: {
  game: GameEntry;
  token: string;
  onUpdate: (patch: GameEntry) => void;
}) {
  const { tr } = useI18n();
  const vndbId = game.vndb_id?.match(/\bv\d+\b/i)?.[0].toLowerCase() || "";
  const [version, reload] = useState(0),
    [ready, setReady] = useState(false),
    [exists, sync] = useState(false),
    [saving, busy] = useState(false);
  const [message, setMessage] = useState(""),
    [confirm, ask] = useState(false);
  const [labels, setLabels] = useState<Label[]>(fallback),
    [checked, check] = useState<number[]>([]);
  const [voteText, rate] = useState(""),
    [savedVote, setSavedVote] = useState<VndbVote>(null),
    [notes, note] = useState("");
  const vote = parseVote(voteText);
  const voteErrorId = useId();
  const [dates, date] = useState({ started: "", finished: "" });
  const [items, setItems] = useState<Release[]>([]),
    [updates, update] = useState<Record<string, number>>({});
  const [rid, pick] = useState(""),
    [status, select] = useState(2);
  const mins = Number(game.length_minutes || 0);
  useEffect(() => {
    let valid = true;
    setReady(false);
    sync(false);
    setMessage("");
    pick("");
    update({});
    setItems([]);
    if (!vndbId || !token) return;
    const timer = setTimeout(
      () =>
        void invoke<Result>("vndb_fetch_user_entry_cmd", { vndbId, token })
          .then(({ entry, labels, releases, error }) => {
            if (!valid) return;
            if (error) {
              setMessage(error);
              return;
            }
            const all = labels?.length ? labels : fallback;
            setLabels(all);
            sync(!!entry);
            check(
              entry
                ? entry.labels?.map((l) => Number(l.id)) || []
                : all.filter((l) => game.vndb_labels?.includes(l.label)).map((l) => l.id),
            );
            setSavedVote(entry?.vote ?? null);
            rate(entry ? formatVote(entry.vote ?? null) : game.vndb_vote || "");
            date({
              started: (entry ? entry.started : game.vndb_started) || "",
              finished: (entry ? entry.finished : game.vndb_finished) || "",
            });
            note((entry ? entry.notes : game.vndb_notes) || "");
            const rels = entry?.releases || [];
            setItems([...new Map([...(releases || []), ...rels].map((r) => [r.id, r])).values()]);
            update(Object.fromEntries(rels.map((r) => [r.id, r.list_status ?? 2])));
            setReady(true);
          })
          .catch((e) => {
            if (valid) setMessage(String(e));
          }),
      250,
    );
    return () => {
      valid = false;
      clearTimeout(timer);
    };
  }, [vndbId, token, version]);
  const save = async (remove = false) => {
    if (!remove && vote === undefined) return;
    const nextVote = remove ? null : vote ?? null;
    busy(true);
    setMessage("");
    try {
      const args = { vndbId, token };
      const [ok, err] = await invoke<[boolean, string]>(
        remove ? "vndb_delete_user_entry_cmd" : "vndb_update_user_entry_cmd",
        remove ? args : {
          ...args, labelIds: checked, ...dates, notes,
          ...(nextVote === savedVote ? {} : { vote: nextVote, clearVote: nextVote === null }),
        },
      );
      if (!ok) throw Error(err || tr("Failed to update VNDB list."));
      const errors: string[] = [];
      if (!remove)
        for (const [releaseId, value] of Object.entries(updates)) {
          try {
            const [done, problem] = await invoke<[boolean, string]>("vndb_update_release_status_cmd", {
              token,
              releaseId,
              status: value,
            });
            if (!done) errors.push(releaseId + " " + problem);
          } catch (e) {
            errors.push(String(e));
          }
        }
      onUpdate({
        vndb_synced: !remove,
        vndb_labels: remove
          ? []
          : labels.filter((l) => l.id !== 7 && checked.includes(l.id)).map((l) => l.label),
        vndb_vote: formatVote(nextVote),
        vndb_notes: remove ? "" : notes,
        vndb_started: remove ? "" : dates.started,
        vndb_finished: remove ? "" : dates.finished,
      });
      sync(!remove);
      setSavedVote(nextVote);
      rate(formatVote(nextVote));
      if (remove) {
        check([]);
        note("");
        date({ started: "", finished: "" });
        update({});
      } else if (!errors.length)
        update(Object.fromEntries(Object.entries(updates).filter(([, v]) => v >= 0)));
      setMessage(
        errors.length
          ? errors.join(" · ")
          : tr(remove ? "Removed from VNDB list." : "Saved to VNDB list."),
      );
    } catch (e) {
      setMessage(String(e));
    } finally {
      busy(false);
    }
  };
  const statusBox = (value: number, set: (v: number) => void, remove = false) => (
    <select className="select" value={value} onChange={(e) => set(Number(e.target.value))}>
      {[2, 1, 3, 0, ...(remove ? [-1] : [])].map((n) => (
        <option key={n} value={n}>
          {tr(statuses[n] || "Remove")}
        </option>
      ))}
    </select>
  );
  return (
    <section className="card col">
      <div className="row">
        <span className="caps">{tr("VNDB LIST")}</span>
        <span className="sub" style={{ flex: 1 }}>
          {!vndbId
            ? tr("Set a VNDB ID above to manage your VNDB list.")
            : !token
              ? tr("Add a VNDB API token in Settings to edit your list here.")
              : message ||
                (!ready
                  ? tr("Loading VNDB list entry…")
                  : exists
                    ? fmtTr(tr("Synced (%s)"), vndbId)
                    : tr("Not on your VNDB list yet — click Save to VNDB to add it."))}
        </span>
        {vndbId && token && (
          <button className="btn" disabled={saving} onClick={() => reload((n) => n + 1)}>
            {tr("Reload")}
          </button>
        )}
      </div>
      {ready && (
        <fieldset disabled={saving} className="vndb-list">
          <span>{tr("Labels")}</span>
          <div className="row">
            {labels.map((l) => (
              <label key={l.id} className="checkbox-label">
                <input
                  type="checkbox"
                  className="checkbox"
                  checked={checked.includes(l.id)}
                  onChange={(e) =>
                    check(e.target.checked ? [...checked, l.id] : checked.filter((id) => id !== l.id))
                  }
                />
                <span>{tr(l.label)}</span>
              </label>
            ))}
          </div>
          <span>{tr("Vote")}</span>
          <div className="vndb-vote">
            <input
              className="input"
              inputMode="decimal"
              aria-label={tr("Vote")}
              placeholder="1.0–10.0"
              value={voteText}
              onChange={(e) => rate(e.target.value)}
              aria-invalid={vote === undefined}
              aria-describedby={vote === undefined ? voteErrorId : undefined}
            />
            <select
              className="select"
              aria-label={tr("Quick pick")}
              value={vote && vote % 10 === 0 ? vote / 10 : 0}
              onChange={(e) => rate(e.target.value)}
            >
              {choices.map((label, n) => (
                <option key={n} value={n} disabled={!n}>{tr(label)}</option>
              ))}
            </select>
            <button type="button" className="btn" disabled={!voteText} onClick={() => rate("")}>
              {tr("Clear")}
            </button>
            {vote === undefined && (
              <span id={voteErrorId} role="alert">
                {tr("Enter 1 to 10 with at most one decimal place, or leave blank.")}
              </span>
            )}
          </div>
          {(["started", "finished"] as const).map((k) => (
            <div className="row" style={{ gridColumn: "1/-1" }} key={k}>
              <span style={{ width: 120 }}>{tr(k === "started" ? "Start date" : "Finish date")}</span>
              <DatePicker
                variant="input"
                ariaLabel={tr(k === "started" ? "Start date" : "Finish date")}
                value={dates[k]}
                placeholder={tr("YYYY-MM-DD")}
                onChange={(next) => date({ ...dates, [k]: next })}
              />
              <button type="button" className="btn" onClick={() => date({ ...dates, [k]: localDay() })}>
                {tr("Today")}
              </button>
              <button type="button" className="btn" onClick={() => date({ ...dates, [k]: "" })}>
                {tr("Clear")}
              </button>
            </div>
          ))}
          <div className="row sub" style={{ gridColumn: "1/-1" }}>
            {fmtTr(
              tr("Tracked: %s  ·  VNDB Avg Length: %s"),
              formatTime(game.total_seconds || 0),
              mins
                ? Math.floor(mins / 60) +
                    "h " +
                    String(mins % 60).padStart(2, "0") +
                    "m (" +
                    (game.length_votes || 0) +
                    " " +
                    tr("votes") +
                    ")"
                : "N/A",
            )}
            <button
              className="btn"
              onClick={() =>
                void invoke("open_url_cmd", { url: "https://vndb.org/" + vndbId }).catch((e) =>
                  setMessage(String(e)),
                )
              }
            >
              {tr("Vote play time on VNDB ↗")}
            </button>
          </div>
          <span>{tr("Notes")}</span>
          <textarea
            className="input"
            rows={4}
            maxLength={2000}
            placeholder={tr("Personal notes (synced to your VNDB list, max 2000 characters)…")}
            value={notes}
            onChange={(e) => note(e.target.value)}
          />
          <span>{tr("Releases")}</span>
          <div className="col">
            {items
              .filter((r) => r.id in updates)
              .map((r) => (
                <div key={r.id} className="row">
                  {statusBox(updates[r.id], (n) => update({ ...updates, [r.id]: n }), true)}
                  <span style={{ flex: 1 }}>{describe(r)}</span>
                </div>
              ))}
            <div className="row">
              <select
                className="select"
                style={{ minWidth: 0, flex: 1 }}
                value={rid}
                onChange={(e) => pick(e.target.value)}
              >
                <option value="">{tr("— add release —")}</option>
                {items
                  .filter((r) => !(r.id in updates))
                  .map((r) => (
                    <option key={r.id} value={r.id}>
                      {describe(r)}
                    </option>
                  ))}
              </select>
              {statusBox(status, select)}
              <button
                className="btn"
                disabled={!rid}
                onClick={() => {
                  update({ ...updates, [rid]: status });
                  pick("");
                }}
              >
                {tr("Add")}
              </button>
            </div>
          </div>
          <div className="row" style={{ gridColumn: "1/-1", justifyContent: "space-between" }}>
            <button className="btn-danger" disabled={!exists} onClick={() => ask(true)}>
              {tr("Remove from VNDB List")}
            </button>
            <button className="btn-primary" disabled={vote === undefined} onClick={() => void save()}>
              {tr(saving ? "Saving…" : "Save to VNDB")}
            </button>
          </div>
        </fieldset>
      )}
      {confirm && (
        <MessageDialog
          dialog={{
            title: "VNDB",
            kind: "confirm",
            danger: true,
            message: tr("Remove this visual novel (and its releases) from your VNDB list?"),
            onConfirm: () => void save(true),
          }}
          onClose={() => ask(false)}
        />
      )}
    </section>
  );
}

export function VndbSearchDialog({
  initial,
  token,
  choose,
  close,
}: {
  initial: string;
  token: string;
  choose: (g: GameEntry) => void;
  close: () => void;
}) {
  const { tr } = useI18n();
  const [q, query] = useState(initial),
    [results, found] = useState<GameEntry[]>([]),
    [row, pick] = useState(0),
    [status, show] = useState(tr("Type a visual novel title and press Search."));
  const request = useRef(0);
  const search = async () => {
    if (!q.trim()) return;
    const id = ++request.current;
    found([]);
    show(tr("Searching VNDB…"));
    try {
      const items = await invoke<GameEntry[]>("vndb_search_cmd", {
        query: q,
        token: token || null,
        limit: 15,
      });
      if (request.current !== id) return;
      found(items);
      pick(0);
      show(
        items.length
          ? fmtTr(tr("%d result(s) — double-click or click Use selected"), items.length)
          : tr("No matching visual novels found."),
      );
    } catch (e) {
      if (request.current === id) show(String(e));
    }
  };
  useEffect(() => {
    void search();
    return () => {
      request.current++;
    };
  }, []);
  return (
    <ModalShell width={620} onClose={close} title={tr("Search VNDB")}>
      <div className="col">
        <div className="row">
          <input
            autoFocus
            className="input"
            style={{ flex: 1 }}
            value={q}
            onChange={(e) => query(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void search();
            }}
          />
          <button className="btn-primary" onClick={() => void search()}>
            {tr("Search")}
          </button>
        </div>
        <div className="sub">{status}</div>
        <select
          className="input"
          size={12}
          value={row}
          onDoubleClick={() => {
            if (results[row]) choose(results[row]);
          }}
          onChange={(e) => pick(Number(e.target.value))}
        >
          {results.map((g, i) => (
            <option value={i} key={i}>
              {["[" + g.id + "]", g.original || g.title, g.romanized, g.year, g.developer]
                .filter(Boolean)
                .join(" · ")}
            </option>
          ))}
        </select>
        <div className="row">
          <button className="btn" onClick={close}>
            {tr("Cancel")}
          </button>
          <button className="btn-primary" disabled={!results[row]} onClick={() => choose(results[row])}>
            {tr("Use selected")}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}
