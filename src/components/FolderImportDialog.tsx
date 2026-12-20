import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useI18n } from "../i18n";
import { fmtTr } from "../lib/format";
import { AddGameDialog } from "./GameDialogs";
import type { AppConfig, GameEntry, FolderImportReport, UnsureFolderItem } from "../types";
import { ModalShell } from "./Dialogs";

interface FolderImportProgressPayload {
  current: number;
  total: number;
  folder_name: string;
}

type ResultTab = "imported" | "unsure" | "duplicates";

function formatUnsureReason(item: UnsureFolderItem, tr: (s: string) => string): string {
  const detail = (item.reason_detail || "").trim();
  switch (item.reason_code) {
    case "no_results":
      return tr("No matching VN found on VNDB.");
    case "low_confidence":
      return detail
        ? fmtTr(tr("Low match confidence (closest: %s)."), detail)
        : tr("Low match confidence.");
    case "ambiguous":
      return detail
        ? fmtTr(tr("Multiple close VNDB matches (%s)."), detail)
        : tr("Multiple close VNDB matches.");
    case "empty_title":
      return tr("Folder name is empty after cleaning.");
    case "network_error":
      return fmtTr(tr("VNDB lookup failed (%s)."), detail || "error");
    default:
      return detail || tr("Low match confidence.");
  }
}

export function FolderImportDialog({
  onImported,
  config,
  onAdd,
  onClose,
}: {
  onImported: () => Promise<void>;
  config: AppConfig;
  onAdd: (game: GameEntry) => Promise<void>;
  onClose: () => void;
}) {
  const { tr } = useI18n();
  const [rootDir, setRootDir] = useState("");
  const [autoSelectSingleExe, setAutoSelectSingleExe] = useState(true);
  const [scanning, setScanning] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [progress, setProgress] = useState<FolderImportProgressPayload>({
    current: 0,
    total: 0,
    folder_name: "",
  });
  const [report, setReport] = useState<FolderImportReport | null>(null);
  const [manual, setManual] = useState<UnsureFolderItem | null>(null);
  const [activeTab, setActiveTab] = useState<ResultTab>("imported");
  const [error, setError] = useState("");

  useEffect(() => {
    let alive = true;
    const unlistenP = listen<FolderImportProgressPayload>(
      "folder-import://progress",
      (ev) => {
        if (!alive || !ev.payload) return;
        setProgress({
          current: ev.payload.current ?? 0,
          total: ev.payload.total ?? 0,
          folder_name: ev.payload.folder_name ?? "",
        });
      },
    );
    return () => {
      alive = false;
      void unlistenP.then((u) => u()).catch(() => {});
    };
  }, []);

  const pickFolder = async () => {
    const picked = await invoke<string | null>("pick_folder_cmd", {
      title: tr("Select a parent folder containing visual novel subfolders"),
      initialDir: rootDir.trim() || null,
    }).catch(() => null);
    if (picked) {
      setRootDir(picked);
      setError("");
    }
  };

  const startImport = async () => {
    const target = rootDir.trim();
    if (!target || scanning) return;
    setError("");
    setReport(null);
    setScanning(true);
    setStopping(false);
    setProgress({ current: 0, total: 0, folder_name: "" });

    try {
      const res = await invoke<FolderImportReport>("folder_import_scan_cmd", {
        rootDir: target,
        autoSelectSingleExe,
      });
      setReport(res);
      if (res.imported.length > 0) {
        setActiveTab("imported");
        await onImported();
      } else if (res.unsure.length > 0) {
        setActiveTab("unsure");
      } else if (res.already_in_library.length > 0) {
        setActiveTab("duplicates");
      } else {
        setActiveTab("imported");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setScanning(false);
      setStopping(false);
    }
  };

  const stopScan = () => {
    setStopping(true);
    void invoke("folder_import_cancel_cmd").catch(() => {});
  };

  const handleClose = () => {
    if (manual) return;
    if (scanning) {
      stopScan();
      return;
    }
    onClose();
  };

  const progressPct =
    progress.total > 0
      ? Math.min(100, Math.round((progress.current / progress.total) * 100))
      : 0;

  return (
    <>
    <ModalShell title={tr("Import from folder")} width={680} onClose={handleClose}>
      <div inert={!!manual} className="col folder-import-modal" style={{ gap: 12 }}>
        {!report && (
          <>
            <div className="sub" style={{ lineHeight: 1.45 }}>
              {tr(
                "Immediate subfolders are matched strictly against VNDB by title. Your game folders are never modified.",
              )}
            </div>

            <div className="form-grid">
              <label className="form-label">{tr("Parent folder")}</label>
              <input
                type="text"
                className="input"
                value={rootDir}
                disabled={scanning}
                placeholder={tr("Select a parent folder containing visual novel subfolders")}
                onChange={(e) => setRootDir(e.target.value)}
              />
              <button
                type="button"
                className="btn"
                disabled={scanning}
                onClick={() => void pickFolder()}
              >
                {tr("Choose folder\u2026")}
              </button>
            </div>

            <div className="col" style={{ gap: 4 }}>
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  className="checkbox"
                  checked={autoSelectSingleExe}
                  disabled={scanning}
                  onChange={(e) => setAutoSelectSingleExe(e.target.checked)}
                />
                <span>{tr("Auto-select .exe when folder contains only 1 game .exe")}</span>
              </label>
              <div className="help" style={{ paddingLeft: 24 }}>
                {tr(
                  "Folders with multiple or no .exe files are still imported as folder-only shelf entries so you can pick the .exe later.",
                )}
              </div>
            </div>

            {scanning && (
              <div className="card col folder-import-progress" style={{ gap: 8 }}>
                <div className="row" style={{ justifyContent: "space-between", gap: 8 }}>
                  <span style={{ fontWeight: 600 }}>
                    {progress.total > 0
                      ? fmtTr(tr("Scanning %d / %d\u2026"), progress.current, progress.total)
                      : tr("Scanning subfolders\u2026")}
                  </span>
                  <button
                    type="button"
                    className="btn"
                    disabled={stopping}
                    onClick={stopScan}
                  >
                    {stopping ? tr("Stopping\u2026") : tr("Stop")}
                  </button>
                </div>
                <div className="progress" style={{ height: 14 }}>
                  {progress.total > 0 ? (
                    <div className="progress-chunk" style={{ width: `${progressPct}%` }} />
                  ) : (
                    <div className="progress-chunk progress-indeterminate" />
                  )}
                </div>
                {progress.folder_name && (
                  <div className="help folder-import-current" title={progress.folder_name}>
                    {progress.folder_name}
                  </div>
                )}
              </div>
            )}

            {error && (
              <div className="help selectable-text" role="alert">
                {error}
              </div>
            )}

            <div className="row" style={{ justifyContent: "flex-end", gap: 8, marginTop: 4 }}>
              <button
                type="button"
                className="btn"
                disabled={scanning}
                onClick={onClose}
              >
                {tr("Cancel")}
              </button>
              <button
                type="button"
                className="btn-primary"
                disabled={scanning || !rootDir.trim()}
                onClick={() => void startImport()}
              >
                {tr("Start import")}
              </button>
            </div>
          </>
        )}

        {report && (
          <>
            {report.cancelled && (
              <div className="help">
                {fmtTr(
                  tr("Import stopped early (%d / %d scanned)."),
                  report.scanned,
                  report.total_folders,
                )}
              </div>
            )}

            {report.total_folders === 0 ? (
              <div className="card sub" style={{ textAlign: "center", padding: 20 }}>
                {tr("No subfolders found in the selected folder.")}
              </div>
            ) : (
              <>
                <div className="folder-import-tabs" role="tablist">
                  <button
                    type="button"
                    role="tab"
                    className="folder-import-tab"
                    aria-selected={activeTab === "imported"}
                    data-active={activeTab === "imported" ? "true" : "false"}
                    onClick={() => setActiveTab("imported")}
                  >
                    {fmtTr(tr("Imported (%d)"), report.imported.length)}
                  </button>
                  <button
                    type="button"
                    role="tab"
                    className="folder-import-tab"
                    aria-selected={activeTab === "unsure"}
                    data-active={activeTab === "unsure" ? "true" : "false"}
                    onClick={() => setActiveTab("unsure")}
                  >
                    {fmtTr(tr("Unsure / Skipped (%d)"), report.unsure.length)}
                  </button>
                  <button
                    type="button"
                    role="tab"
                    className="folder-import-tab"
                    aria-selected={activeTab === "duplicates"}
                    data-active={activeTab === "duplicates" ? "true" : "false"}
                    onClick={() => setActiveTab("duplicates")}
                  >
                    {fmtTr(tr("Already in Library (%d)"), report.already_in_library.length)}
                  </button>
                </div>

                <div className="folder-import-list">
                  {activeTab === "imported" &&
                    (report.imported.length === 0 ? (
                      <div className="folder-import-empty sub">
                        {tr("No items in this category.")}
                      </div>
                    ) : (
                      report.imported.map((item) => (
                        <div
                          key={`${item.vndb_id}:${item.folder_path}`}
                          className="folder-import-row"
                          data-path-kind={item.path_kind}
                        >
                          <div className="folder-import-row-main">
                            <div className="folder-import-folder" title={item.folder_path}>
                              {item.folder_name}
                            </div>
                            <div className="folder-import-match">
                              <span>{item.title}</span>
                              {item.vndb_id && <span className="sub"> ({item.vndb_id})</span>}
                            </div>
                          </div>
                          <span
                            className="pill folder-import-badge"
                            data-kind={item.path_kind}
                            title={item.assigned_path}
                          >
                            {item.path_kind === "manual" ? tr("Manual") : item.path_kind === "auto_exe"
                              ? tr("Auto .exe")
                              : tr("Folder only")}
                          </span>
                        </div>
                      ))
                    ))}

                  {activeTab === "unsure" &&
                    (report.unsure.length === 0 ? (
                      <div className="folder-import-empty sub">
                        {tr("No items in this category.")}
                      </div>
                    ) : (
                      report.unsure.map((item) => (
                        <div
                          key={item.folder_path}
                          className="folder-import-row"
                          data-reason={item.reason_code}
                        >
                          <div className="folder-import-row-main">
                            <div className="folder-import-folder" title={item.folder_path}>
                              {item.folder_name}
                            </div>
                            <div className="help">{formatUnsureReason(item, tr)}</div>
                          </div>
                          <button
                            type="button"
                            className="btn folder-import-manual-btn"
                            onClick={() => setManual(item)}
                          >
                            {tr("Add manually\u2026")}
                          </button>
                        </div>
                      ))
                    ))}

                  {activeTab === "duplicates" &&
                    (report.already_in_library.length === 0 ? (
                      <div className="folder-import-empty sub">
                        {tr("No items in this category.")}
                      </div>
                    ) : (
                      report.already_in_library.map((item) => (
                        <div key={item.folder_path} className="folder-import-row">
                          <div className="folder-import-row-main">
                            <div className="folder-import-folder" title={item.folder_path}>
                              {item.folder_name}
                            </div>
                            <div className="folder-import-match">
                              <span>{item.existing_title || item.vndb_id}</span>
                              {item.vndb_id ? (
                                <span className="sub"> ({item.vndb_id})</span>
                              ) : null}
                            </div>
                          </div>
                          <span className="pill folder-import-badge" data-kind="duplicate">
                            {item.matched_by === "vndb_id"
                              ? tr("Matched by VNDB ID")
                              : tr("Matched by folder")}
                          </span>
                        </div>
                      ))
                    ))}
                </div>
              </>
            )}

            <div className="row" style={{ justifyContent: "space-between", gap: 8, marginTop: 4 }}>
              <button
                type="button"
                className="btn"
                onClick={() => {
                  setReport(null);
                  setError("");
                }}
              >
                {tr("Scan another folder")}
              </button>
              <button type="button" className="btn-primary" onClick={onClose}>
                {tr("Done")}
              </button>
            </div>
          </>
        )}
      </div>
    </ModalShell>
    {manual && (
      <AddGameDialog
        config={config}
        initialExe={manual.folder_path}
        initialSearchQuery={manual.cleaned_query || manual.folder_name}
        onClose={() => setManual(null)}
        onAdd={async (game) => {
          await onAdd(game);
          setReport(prev => prev && ({
            ...prev,
            unsure: prev.unsure.filter(item => item.folder_path !== manual.folder_path),
            imported: [...prev.imported, {
              folder_name: manual.folder_name,
              folder_path: manual.folder_path,
              assigned_path: game.exe || "",
              path_kind: "manual",
              vndb_id: game.vndb_id || "",
              title: game.title || game.original || manual.folder_name,
              exe_count: 0,
            }],
          }));
        }}
      />
    )}
    </>
  );
}
