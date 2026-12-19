## What’s new in 2.4.9

- **Library Cover Width, Visual-Only Sorting & Expanded Filters (Step 1):**
  - Live **Cover width** slider (`110px–300px`, default `168px`, click readout or double-click to reset) persisted in `config.json` (`ui.cover_width`), powering a responsive `auto-fill` grid with preserved `168:262` cover aspect ratio and compact hover overlay styling at narrow widths.
  - Visual-only **Sort by** (`Default (Add order)`, `Title`, `Release year`, `Playtime`, `Last read`, `VNDB rating`, `Bangumi rating`, `ErogameScape rating`) with an **Ascending / Descending** (`↑` / `↓`) toggle persisted in `config.json` (`ui.sort_by`, `ui.sort_dir`) without mutating `games.json`. Missing values always sort to the bottom, and manual drag-to-reorder is cleanly disabled outside `Default (Add order)` ascending view.
  - Expanded Library filter options adding **Played**, **Never played**, **Missing cover**, **Has custom cover**, **Missing VNDB ID**, and **Missing ratings**.
- **Folder-Title VN Auto-Import (Visual Backlog Shelf) (Step 2):**
  - New **Import folder…** button in the Library toolbar scans immediate child subfolders (strictly read-only on disk, ignoring hidden/system folders), cleans release/archive tags (`[date]`, `[JP]`, `(CHS)`, `【汉化】`, `+全CG`, `+OST`, `v1.0`, `硬盘版`, `免安装`, etc.), and matches against VNDB using strict high-confidence rules (`title`, `alttitle`, official `titles`, and `aliases` with exact-match + high Dice/token similarity and clear #2 margin checks).
  - Optional **"Auto-select `.exe` when folder contains only 1 game `.exe`"** toggle (checked by default, filtering out non-game helpers/redist/uninstallers); multi-`.exe` and 0-`.exe` folders are still imported cleanly as **Folder only** shelf entries so you can browse covers/ratings now and pick the `.exe` when ready to play.
  - Live cancellable progress (`Scanning X / Y…` + **Stop**), zero-duplicate checks by both folder path and `vndb_id`, safe append-only batch saving preserving existing playtime and add order, and a tabbed **Imported / Unsure / Already in Library** results popup with one-click **Add manually…** pre-filling `Add game`.
- **Clean Folder-Only (`is_dir()`) Path Support (Step 2):**
  - **Open in folder** opens directly inside the directory for folder-only entries (preserving `/select` for `.exe` files).
  - **Word Count Scan** resolves `game_dir` to the directory itself instead of `.parent()`.
  - **Game Details `Browse…`** defaults the Windows file dialog directly into the game's directory and shows a clear **Folder only** hint with an **Open in folder** button.
  - **Detector & Start Safety**: folder-only entries stay cleanly idle without calling `.parent()` or matching sibling `.exe`s (existing 5-tier `.exe` scoring is untouched), and **Start** prompts cleanly to open Game Details to pick the `.exe`.
- **Full i18n Parity:** Complete `en`, `zh_TW`, and `zh_CN` translations across all Step 1 and Step 2 features (1,285 keys per locale).

## Windows x64

Download and run the standalone `HyggerPresence.exe`.

## SHA-256

```text
70B57D5C89227697DFC94970214B0CF8F7C57D79B195327BFFEAED28DB95B315  HyggerPresence.exe
```
