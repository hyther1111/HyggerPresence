# Changelog

## 2.4.15 - 2027-01-02

- **Fixed random `0xC0000005` (`ntdll.dll`) crash caused by Windows legacy `DINPUT.DLL` heap corruption**:
  - Pinpointed via Windows Page Heap + native crash dump (`DINPUT.DLL+0xFB52`): polling non-XInput controllers via legacy `winmm.dll!joyGetPosEx` in `winapi.rs` caused Windows' legacy DirectInput DLL (`DINPUT.DLL`) to read/write past the end of its own heap buffer during active game sessions, corrupting the process heap and triggering random `ntdll.dll` (`RtlFreeHeap` / `RtlAllocateHeap`) crashes hours later.
  - Removed `winmm.dll!joyGetPosEx` completely and replaced non-XInput gamepad idle detection with modern Windows Raw Input (`WM_INPUT` + `hid.dll` `HidP_*` with coarse deadzone quantization and hot-plug cleanup) alongside `XInputGetState`, so `DINPUT.DLL` is never loaded into `HyggerPresence.exe`.

Windows x64 `HyggerPresence.exe` SHA-256 is `7B3F0A133866114AB132C177A28B648A8990EE950F47CE8C011BD7E983737796`.

## 2.4.14 - 2027-01-02

- **Hardened Windows stability (native heap safety, tray responsiveness & crash diagnostics)**:
  - Fixed Windows overlapped named-pipe `WriteFile` / `ReadFile` calls in the Discord IPC client (`discord_rpc.rs`) to pass `NULL` (`None`) for `lpNumberOfBytesWritten` / `lpNumberOfBytesRead` and always collect transferred bytes (and drain cancelled I/O) via `GetOverlappedResult`, strictly following Win32 overlapped I/O rules.
  - Replaced full locale `HashMap` cloning on every `I18n::tr()` call (`i18n.rs`) with `Arc`-cached tables, eliminating thousands of redundant string heap allocations and frees per tray refresh.
  - Deduplicated system tray icon & tooltip updates (`tray.rs`) so Win32 `CreateIcon` and synchronous `Shell_NotifyIconW` calls on the UI thread only run when the badge state, tooltip text, or tray registration actually changes, preventing long-session UI hangs (`AppHangB1`).
  - Added a zero-heap-allocation Windows `SetUnhandledExceptionFilter` crash logger (`core.rs`) that appends native exception codes, thread IDs, and basename-only `module+0xoffset` entries to `%APPDATA%\HyggerPresence\crash.log` even if the process heap is damaged.
- **Statistics UI cleanup**: Removed the duplicate **All time** chip button next to the **Range** dropdown in **Statistics** (the dropdown already includes **All time**).

Windows x64 `HyggerPresence.exe` SHA-256 is `069B6CAF92D757BF0D7517ACF36277A61D0E035D8B4C412662A9A7556B3B555D`.

## 2.4.13 - 2026-12-26

- **Fixed custom Screenshot folder not saving reliably (`Settings → Screenshots`)**:
  - Removed the forced default-folder snap-back effect so clearing or editing the Screenshot folder path (including paths with spaces, Unicode/CJK characters, or Windows Explorer `"Copy as path"` quotes) works cleanly without reverting to `Pictures\HyggerPresence`, and added a **Reset** button alongside **Browse…** and **Open folder** with the default path shown as a placeholder.
  - Prevented premature Settings hydration on partial startup config updates and serialized Screenshot option persistence with a synchronous draft snapshot so rapid edits (e.g., typing a custom folder then toggling **Hide cursor** / **Copy to clipboard** / **Trim black bars**, clicking **Save** from any Settings tab, or clicking **Open folder**) can no longer clobber the custom folder or sibling Screenshot settings.
  - Synchronized `eng.config` with the normalized persisted `config.json` on save, retargeted `ScreenshotWatcher` live to the resolved custom directory (creating it on demand and emitting `screenshots://changed`), and cleared stale gallery search queries when switching folders so **Screenshots** and **Open folder** reflect the new directory immediately without restarting.

Windows x64 `HyggerPresence.exe` SHA-256 is `2BACF5CEE5919CDA5A400D1509A7DEB66D519CC43C44230CF157029309761B88`.

## 2.4.12 - 2026-12-24

- **Optional Bangumi Personal Access Token & stricter rating matching**: Add an optional read-only Bangumi access token (`read:user`) in **Settings → VNDB & Ratings** (with live account verification via `api.bgm.tv/v0/me` and smart backfill of previously `N/A` R18 titles) to unlock R18/NSFW visual novel ratings directly through `api.bgm.tv/v0`. Bangumi matching now strictly enforces game subjects (`type == 4`), rejects music CDs/OSTs/append discs and low-similarity 1-vote mismatches, and self-heals stale non-game IDs cleanly instead of keeping bogus `10.0 / 1 votes` entries.
- **VNDB release-aware ErogameScape edition & R18 matching**: Enriches single and bulk lookups with VNDB complete Japanese PC/R18 release dates and edition aliases (`/kana/release`), applies identical edition/append (`-55`), non-R18/console-port (`-35`), and vote-confidence scoring across both Rust and WebView2 scrapers (while still matching genuine all-ages VNs cleanly), and bumps `egs_cache.json` to `matcher_version: 2` so previously mis-cached append or non-R18 entries refresh automatically.
- **Upgraded VNDB & Bangumi token guide dialogs**: Replaced the plain token help popup with structured numbered step guides for both **VNDB** and **Bangumi**, featuring inline scope chips (`listread`, `listwrite`, `read:user`) and clickable links opening in your default browser.
- **Long-session responsiveness** stays consistent after hours of continuous Text Hook reading across every tab. Dialogue history renders a bounded live window with a **Jump to latest** button while `.jsonl` paging, search, copy and export remain lossless. Hidden tabs skip unnecessary React reconciliations and timer ticks, backend thread tracking is bounded, and redundant 1-second IPC state broadcasts are eliminated.
- **Stop counting time for Finished games** (optional, off by default in Settings → General) skips playtime accumulation, 60-second checkpoints and reading-speed timing while the running game is marked **Finished**. Discord Rich Presence remains controlled solely by the Detection Presence toggle, Text Hook capture continues working, a subtle hint appears on Detection and the status bar, and toggling the setting or Finished status takes effect live mid-session.
- **Visual-only session merging** (optional, off by default in Settings → General; configurable `1–60` minute max gap, default `3` min) visually chains adjacent sessions of the same game separated by less than the configured gap—summing only actual reading seconds and excluding AFK gaps—without modifying `stats.db` or raw playtime. The Statistics **Sessions** card and Sessions dialog show both merged and raw counts, a `×N` badge with a constituent hover breakdown, post-merge pagination, and atomic deletion of all underlying raw rows when deleting a merged entry.
- **Text Hook** now keeps longer narration that contains familiar names or short replies, including on WillPlus / AdvHD. The backlog filter requires at least two distinct recent lines of eight or more countable characters each, covering at least 60% of the incoming text without overlap. Hook Log shows the thread, match count and coverage for each suppressed replay.
- **Live preview and history** keep new dialogue when an earlier page load or tab refresh finishes late.
- **Text Hook** keeps the window and tray responsive during bursts from engines such as BGI/Ethornell. Preview and history updates arrive in batches, and the burst limiter no longer discards selected dialogue.
- **Playtime** saves confirmed reading time every 60 seconds while recording. Your session timer and Discord start time continue uninterrupted. Time since the last input stays pending so idle time can still be rolled back.
- **Hang diagnostics** now work with debug logging off. If the window or tracking loop stops responding for 15 seconds, Hygger Presence records a short entry in `crash.log`, at most once per minute, while cleanly ignoring Windows Sleep/Hibernate resume jumps.

Windows x64 `HyggerPresence.exe` SHA-256 is `B1F69EF57A7942BE56B526286F651DE74C7C971F719F43EB3AD26EE3917BE2C0`.

## 2.4.11 - 2026-12-20

- **Choose a local font** in Settings → General. Preview Japanese, Traditional Chinese, Simplified Chinese, English and numbers before saving. Keep Segoe UI for English and numbers, or apply your font to the whole interface.
- **Auto** now prefers Japanese fonts for titles like 終のステラ in the English interface. Traditional and Simplified Chinese interfaces keep their respective Chinese fonts first for CJK text.
- **Text Hook** matches dialogue history and thread previews to the game’s Japanese, Traditional Chinese or Simplified Chinese codepage in Auto mode. UTF-8 follows the interface font, and a custom font takes precedence.

## 2.4.10 - 2026-12-20

- **Folder import** keeps your results open while you add unsure games one by one. Cancel or press Escape to return to the same tab. Saving moves the game to Imported with a Manual badge and updates both counts.
- **Windows shortcuts and batch files** can now be selected in Add Game and Game Details. Shortcuts preserve launch arguments and working directories, including AlphaROMdiE and Locale Emulator setups. Detection follows the game when it switches executables in the same folder. Word Count can find the game from a shortcut stored elsewhere.
- **Reading speed** in Text Hook now has matching **Session** and **Average** cards. Compare your current session with the game’s all-time average in characters per hour. Both cards show **No symbols** and **With symbols**, with a dash (—) for unavailable rates. Detection, Statistics, and Word Count use the same labels and aligned numbers. Word Count estimates speed from the full script and playtime.

Standalone `HyggerPresence.exe` SHA-256

`46CD48A602CA28FBF300CD501DAC80766DAD3A240A0F75E3CCD063BDABE4D0CF`

## 2.4.9 - 2026-12-20

**In short:** Major **Library & Visual Backlog Shelf** upgrade across two steps — customizable responsive cover grid width, visual-only multi-mode sorting with drag-to-reorder protection, and expanded Library filters (Step 1), plus clean folder-only (`is_dir()`) entry support and a strictly read-only **Folder-Title VN Auto-Import** workflow with high-confidence VNDB matching (Step 2).

### Added
- **Customizable Cover Grid Width, Visual-Only Sorting & Expanded Filters (Step 1 + UI/UX Polish):**
  - Added a compact **Sliders icon button** in the Library pagination bar immediately to the left of **Per page:** (visible in **Grid view**, hidden in List view, with subtle accent highlight while open or customized and localized `Cover width: %dpx` tooltip) opening a floating **Cover width** popover anchored above the footer (`110px–300px`, default `168px`, real-time `1px`-step slider persisting cleanly on release, direct typed numeric input with `px` suffix and `110–300` clamping on blur/Enter, plus a **Reset (168px)** button) persisted in `config.json` (`ui.cover_width`), driving a live responsive `auto-fill` cover grid that preserves the `168:262` portrait aspect ratio with compact overlay typography at narrow widths.
  - Added a compact **`⇅` Sort icon button** on the classic single-row Library header opening a custom themed menu with all 8 visual-only sort modes (`Default (Add order)`, `Title`, `Release year`, `Playtime`, `Last read`, `VNDB rating`, `Bangumi rating`, `ErogameScape rating`), a separator, and **Ascending (`↑`) / Descending (`↓`)** checkmarks, with subtle accent highlighting when a non-default sort or descending order is active and persisted in `config.json` (`ui.sort_by`, `ui.sort_dir`) without mutating `games.json`. Missing sort values always stay at the bottom, and manual drag-to-reorder works cleanly in both **All** and **Manual** views (preserving non-manual entries undisturbed in `Manual` view) while remaining guarded under other filters, non-default sorts, descending order, or active search.
  - Expanded the Library filter dropdown with **Played**, **Never played**, **Missing cover**, **Has custom cover**, **Missing VNDB ID**, and **Missing ratings** alongside all existing filters.
- **Folder-Title VN Auto-Import (Visual Backlog Shelf) (Step 2):**
  - Added an **Import folder…** button in the Library toolbar opening a dedicated read-only scanner (`src-tauri/src/folder_import.rs` + `FolderImportDialog`) that inspects immediate subfolders (ignoring hidden/system folders), cleans release/archive tags (`[date]`, `[JP]`, `(CHS)`, `【汉化】`, `+全CG`, `+OST`, `v1.0`, `硬盘版`, `免安装`, etc.), and performs strict high-confidence VNDB matching (using `title`, `alttitle`, official `titles`, and `aliases` with exact-match + high Dice/token similarity and clear #2 margin guards).
  - Added an optional **"Auto-select `.exe` when folder contains only 1 game `.exe`"** toggle (checked by default, filtering out obvious helper/redist/uninstaller executables); folders with multiple or no `.exe` files are still imported cleanly as **Folder only** shelf entries so you can browse covers/ratings now and pick the `.exe` when ready to play.
  - Added live cancellable progress (`Scanning X / Y…` + **Stop**), zero-duplicate prevention (by both normalized folder path and `vndb_id`), safe append-only batch saving preserving existing playtime and add order, and a tabbed **Imported / Unsure / Already in Library** results summary with one-click **Add manually…** pre-filling `Add game`.
- **Clean Folder-Only (`is_dir()`) Path Support (Step 2):**
  - **Open in folder** opens directly inside the directory when a game's path is a folder (preserving `/select` for `.exe` files).
  - **Word Count Scan** resolves `game_dir` to the directory itself instead of `.parent()`, preventing accidental scans of the parent library folder.
  - **Game Details `Browse…`** defaults the native Windows file picker directly into the game's directory and shows a clear **Folder only** hint with an **Open in folder** shortcut.
  - **Detector & Start Safety**: `Detector` never calls `.parent()` on folder-only entries (so they stay safely idle as backlog items and never match sibling `.exe`s, while leaving existing 5-tier `.exe` scoring untouched), and **Start** returns a friendly localized prompt offering to open Game Details to pick the `.exe`.
- **Translations:** Added full `en`, `zh_TW`, and `zh_CN` translations across all Step 1 and Step 2 features (100% key and format-argument parity, 1,286 keys per locale).

## 2.4.8 - 2026-12-19

**In short:** Full non-translation **LunaTranslator HOOK parity** across two milestones — multi-thread selection with isolated buffers & all 7 LunaTranslator host settings (Step 1), plus an ordered, toggleable 18-filter Rust text-processing chain covering all 5 HOOK deduplicators and all 13 general text filters (Step 2), with global defaults + per-game overrides and 100% `en` / `zh_TW` / `zh_CN` i18n parity.

### Added
- **Multi-thread HOOK selection & ASLR-resilient persistence (Step 1):**
  - Replaced single-thread selection with checkbox multi-thread selection, hex `ctx` / `ctx2` and `Embed` badges, a one-click **Select all with same hookcode** action (`match_any_ctx`), and an **Auto-select new contexts matching saved hookcodes** toggle.
  - Added ASLR-resilient `SavedThreadMatcher` (low-16-bit `ctx`/`ctx2` matching across restarts), per-thread isolated debounce buffers (no chunk interleaving across selected threads), and multiple remembered custom hook codes (`H/B`, `E`, `R`, `:JIT:`) per game with seamless migration of legacy `v2.4.7` profiles.
- **All 7 LunaTranslator HOOK host settings with per-game overrides (Step 1):**
  - Added collapsible **Advanced HOOK Settings** (collapsed by default) exposing **Codepage** (presets + custom numeric), **Flush delay (ms)**, **Max buffer size (chars)**, **Max cache length (chars)**, **Max output length (chars, 0 = unlimited)** (enforced after cleanup/dedup with a pre-cleanup OOM cap), cancellable **Inject delay (ms)**, and **Win32 generic hooks (`Luna_InsertPCHooks`)**, wired through verified `Luna_Settings` ABI propagation with global defaults + per-game custom overrides and **Reset to Global Defaults**.
- **Ordered 18-filter Rust text-processing pipeline (Step 2):**
  - **All 5 HOOK deduplicators**: `dedup_char_repeat` (Auto preserving `v2.4.6` `EmbedKrkrZ` partial-line 2×/3× jitter collapsing & all JP/EN false-positive guards + explicit `2×–10×`), `dedup_line_repeat` (`ABCDABCDABCD -> ABCD`, Auto & explicit `N`), `dedup_sentence_repeat` (`S1×3 + S2×1 + S3×2 -> S1S2S3` with short Japanese reduplication guards), `dedup_suffix_shrink` (`ABCDBCDCDD -> ABCD`), and `dedup_prefix_grow` (`AABABCABCD -> ABCD`).
  - **All 13 general text filters**: `filter_line_breaks` (with optional non-CJK space replacement), `remove_spaces`, `filter_control_chars`, `filter_non_shift_jis` (`encoding_rs::SHIFT_JIS` round-trip), `strip_ruby_braces` (`{漢字/注音}` & `{漢字:注音}` + remaining `{...}`), `strip_html_tags`, `unicode_normalize` (NFKC), `extract_brackets_only` (preserves narration without `「...」`), `filter_ascii_punct`, `filter_digits`, `filter_latin_letters`, `truncate_lines` (from start or end), and `string_replace` (literal, `\n`/`\r`/`\t`/`\\` escape, and linear-time `regex` with zero-panic runtime safety + live UI validation).
  - Added a collapsible **Text Processing Filter Chain** UI (collapsed by default) with per-filter enable toggles, Move Up (`↑`) / Move Down (`↓`) reordering, **Reset Default Order**, inline parameter editors, seamless bidirectional sync with the quick top toggles, and full global vs per-game override integration.
- **Translations:** Added full `en`, `zh_TW`, and `zh_CN` translations for all Step 1 and Step 2 HOOK parity controls and filter names (100% key and format-argument parity).

## 2.4.7 - 2026-12-18

- Wired `--vndb-id <ID>` into `vn-wordcount` `scan` and `vfs-scan` invocations (with automatic fallback for older `vn-wordcount` binaries) so encrypted or unsupported visual novels can use verified multi-language counts from `known_wordcounts.json`.
- Updated the `vn-wordcount` archive installer to accept and publish optional `known_wordcounts.json` data alongside the scanner executable and VFS probes.
- Added a subtle **Known DB** (`參考資料庫` / `参考数据库`) reference badge with tooltip in Game Details when a word count comes from `known_wordcounts.json`, keeping full multi-language switching and **Rescan** intact.

## 2.4.6 - 2026-12-18

- Fixed partial-line character duplication in Text Hook, including intermittent triple characters from EmbedKrkrZ in *D.C.5 Plus Happiness*. The filter works across spaces and line breaks with either cleanup setting on or off.

## 2.4.5 - 2026-12-18

- Added on-demand LunaHook text capture, per-game hook profiles, persistent history, multi-line clipboard copying and reading statistics.
- Added independent **Merge Line Breaks** and **Remove Spaces** controls. Both are off by default. Live previews refresh without changing earlier history or statistics.
- Added optional vn-wordcount scans, language selection and reading progress targets.
- Moved all three updaters to Settings → Updates, with independent startup checks, opt-in automatic installation, version skips, and localized status messages.
- Changed the project license to GPL-3.0-or-later.

## 2.4.4 - 2026-12-15

**In short:** Full native **Rust + Tauri v2 + React** rewrite of Hygger Presence with 100% feature and data-format parity with `v2.4.3`, dramatically smaller standalone `.exe` footprint and lower memory usage, a 1:1 Discord cover cropper, and improved Bangumi / ErogameScape / VNDB rating sync. **Note:** Because this is a complete rewrite, this version might have tons of bugs — consider backing up `%APPDATA%\HyggerPresence` before upgrading.

### Added
- **Rust / Tauri v2 Standalone Architecture:**
  - Replaced the Python + PySide6 runtime with a native Rust backend (`src-tauri/`) and React + TypeScript + Vite frontend (`src/`), preserving 100% compatibility with existing `%APPDATA%\HyggerPresence` data (`config.json`, `games.json`, `stats.db`, `covers/`, `thumbs/`).
  - Native Win32 process/focus/idle hooks, XInput/DirectInput gamepad idle detection, Discord IPC Rich Presence, SQLite playtime storage, global screenshot hotkey, tray icon & custom tray menu, and in-app auto-updater.
  - Custom `hygger-img` local image protocol for fast cover, thumbnail, and screenshot rendering without base64 JSON bloat.
- **Uncropped App Cover + 1:1 Discord Cover Cropper:**
  - Keep full uncropped covers in the app Library while framing an optional 1:1 square crop specifically for Discord Rich Presence (`Frame for Discord (1:1)…`), with automatic public image hosting fallback (`kappalol.com` → `i.nuuls.com` → `pomf2.lain.la`) or optional runtime-configured private upload endpoint.

### Improved & Fixed
- **Bangumi & ErogameScape Rating Accuracy:**
  - Improved Bangumi candidate scoring for native titles and subtitle separators, with automatic live subject verification and self-healing of mismatched cached subject IDs.
  - Added WebView2-assisted ErogameScape lookup fallback alongside the on-disk EGS cache.
- **Release Hygiene & Security:**
  - Zero hardcoded tokens or secrets in tracked sources or compiled binaries; optional private upload tokens are resolved strictly at runtime (`cover_upload_token` in `config.json` or `HYGGER_COVER_UPLOAD_TOKEN`).

## 2.4.3 - 2026-12-11

**In short:** Crash hotfix eliminating the `proc-exit-wait` thread leak & background-thread heap corruption (`0xc0000374`), cross-thread Qt `eventFilter` access violations (`0xc0000005`), and the 1 px fractional-DPI cover-grid scroll sliver.

### Fixed
- **Fixed `proc-exit-wait` thread leak & `0xc0000374` heap corruption on game close (`hp2/winapi.py`, `hp2/engine.py`):**
  - Replaced `WaitForSingleObject(..., INFINITE)` with `WaitForMultipleObjects` against a manual-reset `CreateEventW` cancel handle so `cancel()` wakes and terminates replaced waiters immediately with zero leaked threads or handles.
  - Deduplicated `_arm_exit_watch` by `watch_pid = min(pids)` so child-process churn never spawns duplicate waiter threads for the same game.
  - Stopped calling SQLite (`_flush` / `_expire_sessions`) or `running_games()` from the background `proc-exit-wait` thread; `_on_exit()` now only invalidates the scan cache and wakes the GUI thread safely through `_FocusBridge`.
- **Fixed cross-thread `eventFilter` access violation & 64-bit DWM call (`hp2/ui.py`, `hp2/i18n.py`):**
  - Guarded both `DarkDialogFilter.eventFilter` and `i18n._ShowFilter.eventFilter` to return immediately on non-main threads so Qt background threads (e.g. cover downloads) never enter Python `eventFilter` handlers.
  - Declared explicit 64-bit `argtypes` / `restype` for `dwmapi.DwmSetWindowAttribute` in `apply_dark_title` and stopped forcing `winId()` creation during `QEvent.Polish`.
- **Fixed 1 px fractional-DPI cover-grid scroll sliver (`hp2/ui.py`):**
  - Subclassed `QScrollArea` (`_CleanScrollArea`) for the Library cover grid to repaint the 2 px outer viewport seam on `scrollContentsBy`, eliminating the 1-physical-pixel stale bit-blit line at 125% / 150% DPI scaling.

## 2.4.2 - 2026-12-07

**In short:** Stability hotfix for rare silent crashes (`crash.log`), **Material 3 Expressive** themes with dynamic accent color selection, customizable Statistics chart colors, **Eden (Nintendo Switch)** emulator support (nightly & master), and UI polish fixes.

### Added
- **Material 3 Expressive themes & Theme selector (`Settings → General`):**
  - Moved theme switching out of the title bar into **Settings → General → Theme** (`Dark`, `Light`, `Material 3 Expressive (Dark)`, `Material 3 Expressive (Light)`) while preserving Classic Dark and Light modes intact.
  - Added a dynamic **Accent color** seed selector (presets + custom color picker) for Material 3 Expressive, generating full tonal surfaces, rounded tonal navigation drawer with vector icons, pill controls, and 3-tone KPI cards.
- **Customizable Statistics chart colors (`hp2/ui.py`):**
  - Added a **Colors** mode selector on the Statistics page (`Fixed per game` default so each game keeps a consistent color across date ranges, or `By date order`).
  - Added per-game custom chart colors (clickable directly from the chart legend or via the **Chart color** button inside per-game **Sessions**), powered by a new themed `ColorPickerDialog` replacing the legacy system color picker.
- **Eden (Nintendo Switch) emulator support (`hp2/emulators.py`, `hp2/detector.py`, `hp2/ui.py`):**
  - Added zero-false-positive support for **Eden** (`eden.exe`, `eden-cli.exe`, and nightly/master builds; both portable `user/log/eden_log.txt` and `%APPDATA%\eden\log\eden_log.txt`), matching strictly by 16-char Switch Title ID via a ~0.04 ms incremental log reader.
  - Added `Eden (Nintendo Switch)` to the Add/Edit Game emulator dropdown with 1-click **Detect** (capturing `.exe`, Title ID, title, and ROM path) and direct **Start** launching (`eden.exe -g <rom>`).
- **Native crash logging (`main.py`):** Enabled `faulthandler` at startup writing to `%APPDATA%\HyggerPresence\crash.log` so any future native crash leaves an exact thread & Python stack trace.

### Fixed
- **Eliminated cross-thread `shiboken6` Python object marshalling in the focus hook (`hp2/ui.py`):** Replaced `Signal(object)` on `_FocusBridge` with a zero-argument `Signal()` backed by a thread-safe `queue.SimpleQueue`, preventing rare `shiboken6.abi3.dll` (`0xc0000005`) crashes.
- **Fixed unprototyped 64-bit Win32 `ctypes` calls (`hp2/engine.py`, `hp2/winapi.py`, `hp2/winframe.py`, `hp2/hotkey.py`, `main.py`):** Declared explicit 64-bit `argtypes` / `restype` across all Win32 hook, process, window-frame, DWM, and hotkey calls, preventing rare `ntdll.dll` (`0xc0000374`) heap corruption.
- **UI & window polish (`hp2/ui.py`, `hp2/winframe.py`):**
  - Removed dotted white focus rectangles globally (`NoFocusRectStyle`) and eliminated 1 px fractional-DPI ghost lines in the sidebar and Library cover grid.
  - Fixed `QSpinBox` (`Idle after`) left text padding inside rounded pills, tightened M3E toolbar buttons & sidebar width so no button text clips, tucked `QSizeGrip` into the status bar, and widened window edge/corner resize hit zones.

## 2.4.1 - 2026-12-06

**In short:** Zero-false-positive console emulator support for **Vita3K** and **Ryujinx / Ryubing**, controller-aware idle detection (XInput + DirectInput/HID), non-blocking **Add game** metadata fetching, and instant left-click focus switching.

### Added
- **Console emulator detection (`hp2/emulators.py`):**
  - **Vita3K (PS Vita):** Matches running games strictly by the exact 9-character PS Vita Title ID (e.g. `PCSG00181`, `PCSE00400`) in visible Vita3K game windows. Menu screens (`Vita3K v…`), loading screens (`Please wait, loading…`), and hidden/internal windows are ignored. Focusing Vita3K's launcher/settings window while a game is open cleanly pauses the timer without flickering through *Waiting for a game*.
  - **Ryujinx / Ryubing (Nintendo Switch):** Matches running games strictly by the exact 16-character Switch Title ID (e.g. `0100CA7025EB0000`) via an incremental, ~0.03 ms log-file state reader (`inspect_ryujinx_pid`) that tracks `Application Loaded`, `Emulation Pause` / `Resume`, and `Action → Stop Emulation` (`ReloadConfig` / `ServiceNv Close` / GPU flush) with ~0% idle CPU usage and zero false positives on the game list.
  - **Emulator dropdown & 1-click detection (`Add game` & `Game Details`):** Added a scalable **Emulator** dropdown (`None (PC game)`, `Vita3K (PS Vita)`, `Ryujinx (Nintendo Switch)`) with a **Title ID** field and **Detect running…** button. Selecting `Vita3K.exe` or `Ryujinx.exe` / `Ryubing.exe` auto-selects the matching emulator; **Detect running…** auto-fills the `.exe`, Title ID, VNDB search query, and (for Ryujinx) ROM path.
  - **Direct emulator launching:** Library **Start** launches Vita3K entries with `Vita3K.exe -r <TitleID>` and Ryujinx entries with `Ryujinx.exe "<rom_path>"` (when captured). Library **Executable** column displays `Vita3K · PCSG00181` / `Ryujinx · 0100…`.
  - **Plain-exe false-positive guard:** Library entries pointing directly at a known emulator `.exe` without an emulator Title ID are blocked from bare-exe matching so opening an emulator's game list never counts playtime.
- **Controller-aware idle detection (`hp2/winapi.py`):**
  - Added `gamepad_idle_seconds()` and `effective_idle_seconds()` using Windows **XInput** (`XInputGetState` with `dwPacketNumber` tracking) plus a low-overhead **DirectInput/HID** fallback (`winmm.joyGetPosEx`), preventing false `Idle` states when playing with a controller.
- **Translations:** Added full `en`, `zh_TW`, and `zh_CN` translations for all emulator UI strings and dialogs.

### Changed
- **Non-blocking Add game dialog:** Fetching VNDB/Bangumi/ErogameScape metadata & ratings when clicking **Add** now runs on a background thread with `Adding…` / `Fetching metadata & ratings…` progress feedback and working **Cancel** instead of freezing the UI.
- **Faster emulator close detection:** `Engine.scan()` re-verifies active emulator matches instead of serving a stale 3 s scan cache, and emulator entries use `EMULATOR_MISSING_GRACE = 0.5 s` so closing a game clears within ~1 s instead of ~5 s.
- **Session isolation for shared emulators:** Emulator entries sharing one `.exe` folder never merge sessions (`_same_game`), and `running_games()` / focus switching use per-game PID resolution (`pids_for_game`).

### Fixed
- **Fixed slower `Reading → Paused` transition when left-clicking Hygger Presence:** Removed `WINEVENT_SKIPOWNPROCESS` from `EVENT_SYSTEM_FOREGROUND` (keeping it only on `EVENT_OBJECT_SHOW`) and tightened `_focus_timer` from `120 ms` to `60 ms`, so clicking directly onto Hygger Presence updates status as instantly as Alt-Tabbing.

## 2.4.0 - 2026-11-19

**In short:** Optional VNDB API token integration (title search, full list sync, inline VNDB list editing, and auto-"Playing" status), multi-platform ratings & rankings (VNDB, Bangumi, ErogameScape), a redesigned **Game Details** dialog, Library pagination & dual-source labels, an interactive **Share Statistics** canvas creator, screenshot cursor control, and major theme-switching & resource optimizations.

### Added
- **Optional VNDB API token (`Settings → VNDB & Ratings`):**
  - Link a personal token from `vndb.org/u/tokens` with `Verify` and `How to get token?` guidance. Every feature is optional and independently toggleable:
  - **VNDB title search:** Search visual novels by title directly inside *Add game* and *Game Details* instead of copying URLs manually.
  - **VNDB library sync:** Import and sync games from your VNDB list (with label filters and optional auto-sync on startup). Unlinked entries appear in the Library with `Not linked` until you attach a local `.exe`.
  - **Inline VNDB List block in Game Details:** Edit your VNDB list entry directly without opening a popup — toggle assignable labels (excluding virtual read-only tags like *Voted* / *No label*), cast integer votes (`1`–`10`), pick start/finish dates with calendar popups, edit personal notes, manage releases, and jump directly to VNDB to vote playtime.
  - **Auto-mark "Playing" on VNDB:** Optionally mark a game as *Playing* when launched (requires `listwrite`; never overwrites *Finished* titles).
- **Multi-platform ratings & rankings (`hp2/ratings.py`):**
  - Concurrently fetches VNDB weighted/average ratings, rating rank, popularity rank & vote count, Bangumi score/rank/votes, and ErogameScape median/average/rank/votes (fails fast to `N/A` if region-blocked).
  - Displays a compact ratings summary on **Detection**, dedicated rating cards in **Game Details**, and new Presence variables (`{vndb_user_vote}`, `{vndb_label}`, `{vndb_rank}`, `{vndb_popularity}`, `{bangumi_rating}`, `{egs_median}`, etc.).
- **Dual-source Library labels & pagination:**
  - Games support independent `Manual` and `On VNDB List` flags (allowing `Manual + VNDB`), so turning off VNDB sync hides synced-only titles while keeping manual entries.
  - Added Library pagination (`25 / 50 / 100 / 200 / All`, default `50`) and persisted filter selection (`All`, `Manual`, `VNDB List`, `Manual + VNDB`, `VNDB only`, `Linked (.exe)`, `Not linked`, and list labels).
  - Added a **Stop** button for bulk VNDB sync and metadata/ratings refresh jobs.
- **Interactive Share Statistics Canvas (`Statistics → Share…`):**
  - Drag and resize **Title & date range**, **Summary cards**, **Activity chart**, and **Most read visual novels** directly on a live WYSIWYG canvas with grid snap, alignment guides, Undo (`Ctrl+Z`), 1-click presets (*Stacked*, *2-Column*, *Wide Banner*), custom canvas dimensions, Light/Dark theme selection, **Copy image**, **Save image…**, and **Export CSV…**.
- **Screenshot cursor toggle (`Settings → Screenshots → Hide cursor`):**
  - Unchecked: composites the Windows OS cursor onto unscaled captures via `DrawIconEx` (while letting Magpie's own cursor render once when upscaling).
  - Checked: hides the OS cursor and temporarily parks the pointer outside windowed frames (or at the bottom-right corner in fullscreen) during capture.

### Changed
- **Redesigned Game Details dialog:** Replaced the old multi-tab editor with a unified scrollable **Game Details** window featuring header **Start** launcher menu, 3 platform rating cards (`VNDB (Weighted / Average)` with `Rank` & `Popularity` on one line, `Bangumi`, `ErogameScape (Median / Average)`), fixed-width `Browse…` button, collapsible advanced fields (`extra_processes`, Bangumi/EGS IDs), embedded **VNDB List** block, and inline **Routes** editor.
- **Faster & lighter UI:**
  - Lazy theme switching in `MainWindow.apply_theme()` defers rebuilding hidden tabs (`Screenshots`, `Statistics`, `Settings`) until opened, eliminating multi-second Light/Dark switch freezes.
  - Bounded `Application.cover_cache` in RAM (`MAX_COVER_RAM = 80`), reduced idle/hidden polling (`StatsPage` timer `500 ms` → `2000 ms`, skipped hidden Library live refreshes), and sped up bulk metadata/VNDB list loading with `requests.Session` + `ThreadPoolExecutor` + cached auth/labels.
- **Updated `APP_VERSION` to `2.4.0`** across `hp2/core.py` and `hp2/ui.py`, and updated `README.md` and `en` / `zh_TW` / `zh_CN` translations.

### Fixed
- **Fixed detection dropping when double-clicking or editing a game:** `i18n._ShowFilter` / `apply_to()` now translates only the newly opened dialog instead of re-applying the global `_registry` over `MainWindow` (which had been resetting active `NowPage` title/status labels back to `"No game yet"` / `"Waiting for a game…"` and leaking dialog widget references).
- **Fixed unescaped `&` mnemonics** turning `"VNDB & Ratings"` and `"Refresh metadata & ratings when a game starts"` into `_Ratings` / `_ratings` underlines via `i18n._escape_amp()`.
- **Fixed Activity chart blank in Share Statistics:** Updated `draw_share_canvas` to read `self.chart.days` and `self.chart.colours`.
- **Fixed 0.1s light window flash** when opening dialogs via `QApplication.setPalette` + pre-Show `DarkDialogFilter` / DWM dark titlebar application.
- **Fixed long VN title clipping/overflow** in Statistics cards and guarded `detector.py` `_resolved("")` for unlinked VNDB entries.
- **Fixed `MainWindow.goto_launchers()`** opening Screenshots instead of **Settings → Launchers**.

## 2.3.5 - 2026-11-04

**In short:** Detection and Statistics now print the same second, and this time
the fix is in the numbers rather than in the timers. 2.3.4 made both cards paint
in one pass but left two ledgers behind them: `stats.db` and the game's stored
total were already a fraction of a second apart, and the pass still sampled the
clock twice. The three causes below are all fixed, and totals that 2.3.4 damaged
are folded back to the figure `stats.db` holds.

**The routes card was rebuilt as well.** It is no longer a table that renumbers
itself: every route carries the read order *you* give it, routes group into
categories with their own subtotals, a tick takes one route out of the
accumulated time without losing it, and a route is moved by dragging it. The
numbers you see are now the numbers that are stored.

### Added
- **The read order is the player's number.** Every route carries an *order*
  number: `+` gives the new row the highest number in the card plus one, the
  field can be typed over, and nothing renumbers on its own — adding a route at
  the top does not shift the others, and deleting a row leaves the numbers of the
  rest alone. Two routes may share a number: both are drawn with a red outline
  and a note says what happened, because two branches that are read at the same
  time are one step of the read order, not a typo the app should "fix". The rule
  behind it is in `commit_order()`: "the numbers belong to the player".
- **Categories.** Each row has a *Category* box holding the categories already in
  use plus *New category…* (it asks for a name, then files the route there). The
  card groups itself under a heading per category, in the order the categories
  first appear in the list, with that category's time next to its name; routes
  without a category are collected under *No category*.
- **A tick per route.** The checkbox on the right takes that route out of the
  *Accumulative* column and out of the total, and keeps its own time: it is for
  the route that is not finished yet, or one replayed out of order that must not
  be counted twice. The bottom line is called *Total counted* for that reason.
- **Drag to move.** The grip on the left of a route moves that route; it follows
  the list while dragging and takes the category of the row it lands on. A
  category heading is a grip too: dragging it moves the whole group.

### Changed
- **Renumbering is gone.** 2.3.4 renumbered every row below an edit ("rows below
  are renumbered, so a change in the middle never leaves a broken total"), which
  made the number you typed different from the number you saw afterwards. The
  stored order is now exactly what is on screen, and a route is moved by dragging
  it, not by renaming a number.
- **Accumulative follows the read order, not the row order.** A route's
  *Accumulative* is the sum of the counted routes up to it **in number order**,
  so a route numbered 3 that ends a chapter shows the total up to 3 even when it
  sits further down the list. Two routes with the same number keep the order in
  which they appear (`_sequence()` sorts on `(order, position)`). *Route time*
  still fills *Accumulative* in, and typing an accumulative time still sets the
  route time to the difference to the route before it in read order.
- **The card no longer rebuilds itself on every edit.** Typing a name, a time, a
  number or a category repaints the row in place; the focused field keeps its
  focus and the card no longer flashes white while it happens.
- **The `+` joins the category of the last row** instead of always appending an
  uncategorised route at the bottom.
- **The card is a scrollable page in the game editor**, so a game with thirty
  routes no longer stretches *Library → Edit* past the screen.

### Fixed
- **Clicking a second row duplicated the first one.** Every refresh used to
  destroy and recreate the row widgets, so a click that arrived between the two
  halves landed on a widget that was about to be deleted and left a duplicate
  behind (it disappeared on restart because nothing on disk had changed). Rows
  are now reused and only their fields are updated, so there is no window in
  which a click can land on a dead row.
- **A category could be changed by scrolling over its box.** The box now ignores
  the wheel (`_RouteCombo.wheelEvent` calls `event.ignore()`), so scrolling the
  card never rewrites a category by accident.
- **Dropping a route at the end of a category put it in the next one.** The drop
  test only looked at route rows, so a pointer just below the last row of a group
  was past every row and fell into the following group; the bands now include the
  category headings, and a drop at the tail stays in its category.
- **Editing one route could reset the read order of the others**, the flip side
  of the renumbering above: 2.3.4's pass rewrote every number after an edit, so
  fixing a typo in the middle of the list shuffled the numbers below it.
- **The two cards were computed from two ledgers that had drifted apart.**
  `engine.flush_open_segment()` — the "write the running stretch now" path the
  Statistics page uses when you press Refresh while reading — inserted the whole
  open stretch into `stats.db` and added it to the session, but never added it to
  `game["total_seconds"]`. Statistics was therefore ahead by that stretch *for
  good*, and no timer work could ever close the gap. Measured in this library:
  `てんぷれっ!!` 23232.002 s in `stats.db` against 23231.247 s in `games.json` —
  0.756 s, which is exactly what turned `6h 27m 11s` into `6h 27m 12s` on the
  screenshot. `DESIRE` carried 0.231 s and `Cinderella` 0.174 s of the same
  debt. `flush_open_segment()` now banks the seconds into the total as well, and
  saves.
- **Detection counted the unbanked buffer twice.** `game["total_seconds"]` already
  contains the seconds sitting in `_stat_buffer` (they go into both at the same
  moment, in `_apply_clock`), but the Detection total added the buffer on top of
  it again while `stats.db` had not been written yet — up to five seconds in the
  other direction, which is the other half of the "sometimes ahead, sometimes
  behind" reports. The total is now `game["total_seconds"]` plus the open
  stretch only; the buffer is added on the `stats.db` side, where it belongs.
- **One sample per second, not three.** 2.3.4 merged the two *timers* but not the
  two *samplings*: the tick stamped the total from its own `time.time()`, the
  clock timer sampled again, and `pending_seconds()` sampled a third time. Two
  numbers a few milliseconds apart are still the same number until
  `format_time()` truncates them, and whichever sample came first lost a second.
  - `engine.sample_clock(now)` stamps the session and the total from one sample,
    and `_open_seconds()` is the single place that computes the unbanked stretch,
    so the tick, the Detection card and the Statistics card cannot disagree.
  - `MainWindow._paint_live()` is the only painter: the detection tick and the
    clock timer both call it, a per-second stamp decides which one does the work,
    and the sample is passed down through `StatsPage.refresh_now(now)` →
    `_live_segment(..., now)` → `pending_seconds(now)`.
  - Switching to the Statistics page paints it in that same pass instead of
    taking a sample of its own.
- **Quitting no longer leaves seconds behind.** The last stretch of a session
  waits in `_stat_buffer` until it holds 5 s, and `Engine.close()` used to tear
  the process down without writing it: those seconds stayed in the total and
  never reached `stats.db`, so every quit with less than 5 s pending widened the
  gap by that tail. In the live library a 1.23 s tail was sitting there, which
  is what put `6h 27m 30s` next to `6h 27m 29s` after the first repair.
  `close()` now flushes the running stretch and the buffer before it stops.
- **Damage in either direction is repaired once, on startup.**
  `engine.repair_leaked_totals()` compares each game with `stats.db` and fixes
  gaps of one buffer's size, never deleting time: `stats.db` ahead
  (`0 < gap <= 5 s`) is folded back into the total, and a total ahead by up to
  5 s is completed by writing the missing row. Anything bigger is a real
  disagreement between the two ledgers — a game renamed after its rows were
  written, or a hand-edited total — and is deliberately left to
  *Library → Sync totals*, so nothing is invented. A total far above `stats.db`
  is the normal shape for time played before the Statistics page existed: those
  hours were never in the database and are never taken away (two titles in this
  library have them), and a title with no rows at all is never touched.
- **Editing a game no longer shaves its total.** *Library → Edit game* rewrote
  `total_seconds` through `parse_time_input()` on every OK, and that parser only
  understands whole seconds: opening the dialog to fix a title and pressing OK
  cut up to a second off a total that `stats.db` still held to the millisecond,
  which put the two displays a second apart again. It is what happened to
  `てんぷれっ!!` at 05:27 — `games.json` fell back to `34637` while `stats.db`
  stayed at `34637.900`. The field is now written only when its text changed.
- **A leftover gap is folded while idle, not only at startup.** A card handover
  races: the old process writes its last second *after* the new one has already
  repaired, so up to a second can appear after the startup pass and stay for the
  rest of the session. `engine._maybe_heal()` repeats the same repair every five
  minutes while nothing is being tracked, so the gap closes in minutes.
- **The status bar could keep an older number than the Statistics card.** The
  Detection card and the status bar were only repainted through the clock timer
  while the Detection page was the visible one. The single pass now repaints them
  whether or not that page is on screen.

A headless test (`_devtools/_test_clock_235.py`) drives the real engine and the
real `stats.db` over every millisecond of a second and fails if the two cards
differ, if a flush moves them, if a quit drops the pending tail, or if the
repair touches a real disagreement or a title played before Statistics existed.

## 2.3.4 - 2026-10-30

**In short:** route times can be typed two ways. Every route shows the time spent
in it and the playtime reached when it ends; typing either one fills the other
in, a total strip repeats the last number, and one button copies the playtime the
app has recorded into the last route. A second switch, *Record Time*, stops every
clock, the routes card is no longer hidden when a game has no route yet, and the
Discord preview now matches the card Discord draws.

### Added
- **Record Time (ON/OFF).** A button next to *Presence* turns the clock off
  everywhere at once: the session, the total playtime, the rows written to
  `stats.db` and the timer on the Discord card. Switching it off banks the
  stretch that is still running first, so no time is lost; after that the session
  and the total stay exactly where they were, and the card publishes without its
  elapsed timer. Switching it back on lets the session continue from the second
  it stopped at. The choice is remembered in `config.json`, so the app starts
  with the clock off if it was left off.
- **Route time and accumulative time.** The Routes editor (on Detection and in
  the game editor) has two columns: the time spent in that route and the total
  playtime when the route ends. Type either one and the other follows — the
  route time is the difference to the route above, the accumulative time is the
  running total. Rows below are renumbered, so a change in the middle never
  leaves a broken total.
- **A total strip under the routes.** It repeats the accumulative time of the
  last route, right-aligned under its column, so the number you care about is
  not buried in the last row.
- **Set current time.** One button fills the last route with the playtime the
  app has recorded so far. It asks first, because it overwrites a typed value.
- **Fetch all from VNDB.** A button in the library header refreshes title,
  developer, year and rating for every game that has a VNDB id, with a
  progress bar under the header. It runs in the background, so the window stays
  usable, and it saves once at the end.
- **Refresh VNDB data when a game starts.** An optional switch in Settings →
  General re-fetches that game's VNDB data each time it starts. Off by default
  and silent: a failed fetch leaves the stored data alone.
- **Session paging.** The session list shows 50, 100, 250, 500 or 1000 rows
  at a time, chosen in a box above the table, with *Previous* / *Next* and a
  "Page 2 of 3" label. One page is fetched at a time, so a range with
  thousands of launches opens as fast as a short one.
- **Sync totals.** The library toolbar has a per-game button that raises its
  total to the play time `stats.db` recorded. It asks first and only ever
  raises, so a hand-typed total is never lowered.

### Changed
- **The Routes card is always visible on Detection.** With no route yet it shows
  the *ROUTES* caption, the `+` and the hint; the *Route time* and *Accumulative*
  captions (and the total number) only appear once the first route is there.
- **The `+` sits on the total line.** One row fewer: the total strip carries the
  add button on its left, so the card no longer ends in an empty band.
- **Set current time is the card's blue action.** It wears the same blue as the
  *Start* button in the library instead of a green of its own, and it only
  appears once a route exists — with an empty list there is nothing to fill in.
- **Totals are no longer raised on startup.** The old build quietly caught
  `games.json` up with `stats.db` when the app opened, which made Detection's
  total jump on its own. That only happens now when *Sync totals* is pressed.
- **Shorter button labels.** *Add game*, *Edit* and *Change cover* lost their
  ellipsis in the library toolbar, and the library hint follows.
- **Messages stay on the action row.** "The recorded total is not larger than the
  route above" and the other hints share the line with the button, so an error
  never pushes the card taller.
- *Record Time: OFF* is red, like *Presence: OFF*, and both switches print white
  in either theme, so the pair reads the same in the dark and the light palette.
- **The Discord preview looks like the real card.** The big image is rounded on
  all four corners and the small one is a 34 px circle that hangs off its corner.
  The thumbnail is cropped from the full cover at the screen's pixel ratio, so it
  is no longer stretched up from a fitted image. The elapsed time reads `2:58:34`
  once it passes an hour and wears Discord's little gamepad; *Paused* and *Idle*
  restart it from `0:00` the way Discord does, while the *Session* line keeps its
  hours. None of this touches the presence that is actually sent.
- **The translations cover the whole window again.** Tooltips, the window
  buttons (minimise / maximise / close) and labels that carry a value, such as
  the version line or Record Time: ON/OFF, used to stay English; they follow
  the chosen language now, and switching language updates them straight away.
- **The preview's hover texts come back on hover.** Hovering the large or the
  small image shows the text Discord would show; it now appears the moment
  the mouse is over the image instead of after Qt's tooltip delay.
- **Save says Saved.** Saving the settings no longer opens a window to dismiss: a
  green *Saved* appears next to the button and fades on its own. The save itself
  is unchanged.
- Route lists saved by older versions only had one number per route. That value
  is read as the route time and the accumulative column is rebuilt from it, so
  nothing is lost and no `games.json` has to be edited.
- 2.3.3 was a separate compact build; this release continues from 2.3.2.

### Fixed
- **A game's session list could be empty while its card showed hours.** The
  dialog used to pull the 500 newest sessions of the whole range and keep the
  ones whose title matched, so a game played earlier in the range matched none
  of them. The title and VNDB id are part of the query now, and *Delete whole
  range* matches the same way — it used to miss rows whose stored title had
  changed.
- **No more odd-coloured square behind a cover.** The preview's thumbnail box and
  the cover of a screenshot card painted the window colour behind the image,
  which showed as a darker square around the art (and as bars beside a cover that
  was not exactly square). The art now fills the whole box, so only the card's own
  background shows around it.
- **Only one rounded corner on the preview thumbnail.** The clip path and the
  image were built in different coordinate systems whenever the screen scaled by
  125 % or 150 %, which rounded the top left corner and left the other three
  square.
- A routes card with no rows could hide the whole section, which left the
  Detection page looking like the feature was missing.
- **Detection and Statistics could read a second apart.** The two cards were
  repainted by separate timers and each rounded its own value, so a tick landing
  between them left one ahead of the other — and a total that had fallen behind
  `stats.db` after a crash stayed behind for good. Both are now painted in the
  same pass from the same number, and a stored total is raised back to what the
  session log recorded when the app starts.

## 2.3.2 - 2026-10-28

**In short:** a bug-fix release. VNDB ratings come back on the 0–10 scale,
`{title}`-style variables work in every text the card shows, and the Detection
preview draws the small image with its hover text. The exe is built from a clean
environment, so it is about 32 MB instead of 54 MB.

### Fixed
- **VNDB rating shown ten times too big.** VNDB's API has always answered on a
  0–100 scale (`rating` is the Bayesian one, `average` the raw one): 7.61 on the
  site arrives as 76.1. 1.x divided both by ten; 2.x kept only `rating` and
  dropped the division, so the first re-fetch showed 76.10 and left
  `{rating_weighted}` at N/A. `average` now feeds `{rating_average}` and
  `rating` feeds `{rating_weighted}`, both back on the 0–10 scale. Values already
  stored in `games.json` are kept as they are, so no library is rewritten.
- **`{rating_weighted}` said N/A for newer titles.** VNDB only publishes the
  Bayesian number once a title has enough votes; below that `rating` is null
  while `average` already exists. Both the fetch and the card now fall back to
  the average, so a single-vote title shows 9.70 instead of N/A.
- **A cover could stay blank until Refresh.** When the last cards of a large
  library were built while their pictures were still being decoded, their
  callback could be dropped and the card painted "VN" for the rest of the
  session. One late sweep now retries any card that is still empty, and a cover
  that failed to decode is retried once instead of being remembered as broken.
- **The preview cover stayed blank when the grid already had it.** Cover
  callbacks were stored one per URL, so when the library card and the Detection
  preview asked for the same picture the later caller replaced the earlier one
  and only one of them was ever painted. Every waiting widget is now called; this
  is why the preview showed a cover only after the card had been paged in
  first.
- **Custom small images from imgur answered 429.** The HTTP client sent the
  stock `python-requests` user agent, which imgur rate-limits; it now sends
  `HyggerPresence/2.3.2`, so the same URL loads.
- **Variables stayed literal in some texts.** `{title}`, `{session_time}`,
  `{rating_average}` and the rest worked in the first and second line, but the
  large image text, the small image text and the button label showed the braces
  as typed (the user's card read `{title}`). All of them now run through the
  same substitution.
- **No small image in the Detection preview.** The preview drew only the large
  image, so a configured small image could not be checked before saving.
- **A setting could not be reset to its default.** `save_config()` removed every
  value that matched a default *before* merging the rest into `config.json`, so
  the previous value stayed in the file and came back on the next load. Emptying
  the custom large image or putting `large_text` back to `{title}` therefore did
  nothing, while any other text saved fine. The merge now happens first and keys
  that are at their default are dropped afterwards, so "back to default" sticks.
  Only top-level keys are dropped: nested sections such as `templates` are
  written whole, and `load_config()` fills any missing nested key from the
  defaults, so a config written by the broken build does not come back empty.
- **The light theme never survived a restart.** The window always started in the
  dark palette and the theme button never wrote its choice back to
  `config.json`, so the file stayed on `"theme": "dark"`. The choice is read at
  startup and saved when it changes.
- **An older copy of the app could overwrite newer settings.** When a second
  instance (for example an old version still sitting in the tray) closed, it
  wrote its own stale `config.json`, undoing a Save made in the other window.
  Exit now writes the config only when the file was not touched while the app
  was running.

### Added
- The Detection preview now draws the small image in the corner, and resting the
  pointer on the big or the small image shows the hover text that Discord would
  show (`small_text`, or the image reference when it is empty).
- Both preview pictures have slightly rounded corners, like the card Discord
  draws.
- Settings → Presence says that variables work in the hover texts too.

### Changed
- `build.bat` builds from a `buildenv\` virtual environment with its own pip
  cache, and `HyggerPresence.spec` drops binaries the application never loads
  (`opengl32sw.dll`, `qdirect2d.dll`, `qtiff.dll`, Qt's own OpenSSL DLLs). A
  fresh build is about 32 MB instead of 54 MB; `HP_KEEP_SOFTGL=1` keeps the
  software OpenGL and `USE_UPX=1` additionally runs UPX.

## 2.3.1 - 2026-10-27

**In short:** screenshots of a game upscaled by Magpie come out whole. There is
one capture hotkey again, and it works the same with or without Magpie.

### Changed
- **One screenshot hotkey.** *Capture the game* grabs Magpie's upscaled picture
  while Magpie scales the game (fullscreen and windowed scaling) and the game's
  window otherwise. Magpie leaves the game window at its own size and draws the
  scaled image in a window of its own, so the old window grab only caught a piece
  of it. Magpie's scaling window is owned by the game window, which is how the
  two are matched; in windowed mode the `Magpie_Renderer` child is used so the
  border is left out. Lossless Scaling is matched by its process name.
- *Capture the whole screen* is gone from Settings → Screenshots. A config that
  only had that hotkey keeps its key as the main hotkey.
- The grab copies real screen pixels with `BitBlt` at Win32 coordinates instead
  of cropping a Qt grab of the primary screen, so captures are right on a second
  monitor and at 150 % / 200 % display scaling. The Qt crop stays as a fallback.

### Fixed
- A screenshot folder that cannot be created on this PC (for example a
  `config.json` copied from another computer, pointing at another user's
  `%USERPROFILE%\…`) falls back to `Pictures\HyggerPresence`; before, every capture
  was dropped without a word. Failed saves are now written to the debug log.

## 2.3.0 - 2026-10-24

**In short:** the Library can show your covers instead of a list, it remembers
where the window was, it shows when you last read a game, and the clock stops
when you walk away. Covers are sharp now, every table can be re-ordered and
trimmed to the columns you want, and the game menu has a *Start ▸* sub-menu with
your launchers.

### Added
- **Cover view.** A new button next to the search field switches the Library
  between the list and a wall of posters. Each card fills its box with the cover
  and, on hover, writes the title, the total time, the last read date and the .exe
  name over the bottom of the picture, the way VNDB cards look. The title follows
  the *Title* setting (original or romanized). Click selects, double-click edits,
  right-click opens the game menu. The clicked game stays in sync with the list
  view and with the *Start* button.
- **Last read column** in the Library, between *Total time* and *Executable*: the
  date of the newest session recorded for that game, `—` when there is none. It
  is looked up by VNDB id first, then by title, then by .exe name, because the
  stats file and games.json do not always use the same spelling.
- **Column tools** in the Library and in both session dialogs: drag a header to
  move the column, right-click the header to show or hide columns, and *Show all
  columns* to bring them back. The row menu mirrors the button row left to right
  and carries no second *Columns* sub-menu (the header menu still does). The last
  visible column can never be hidden. Order, widths and visibility are stored per
  table in `ui.header_<table>` and survive a restart; a size saved by an older
  build is accepted and the missing column simply gets its default width.
- **Idle status.** Settings → General → *Idle after* sets how many seconds
  without keyboard or mouse input may pass before the status becomes *Idle*
  (10 seconds to 4 hours, 5 minutes by default). While idle the clock stops at
  the last real input, so the time away is never added to the session, to the
  total time or to the statistics; the counted seconds are the ones that actually
  reach `stats.db`.
- **Start ▸ in the game menu.** Right-clicking a row or a poster opens the game
  menu; *Start ▸* lists every configured launcher (LE, GALFC and plain command)
  plus *Manage launchers…*, so a game can be launched without hunting for a row
  button first.
- **Window memory.** Size, position and the maximised state are restored; a
  position is only reused when enough of the saved window still lands on a
  screen, so unplugging the second monitor cannot hide the window.

### Changed
- Covers are drawn with the screen's pixel ratio instead of being squeezed into
  the widget's logical size, so the *Now playing* cover, the *Discord preview*
  thumbnail and the screenshot thumbnails are no longer blurry.
- Downloaded covers are downscaled once to 320×440 before they are cached,
  instead of keeping a full resolution image per game in memory.
- The Library table has four columns by default, and the last column stretches
  with the window, so a wider window no longer leaves an empty strip on the right.
- *Library title* is now two buttons (*Original title* / *Romanised title*) instead
  of a drop-down — a wheel scrolled over the old combo silently changed it. The
  remaining combo boxes and the *Idle after* field ignore the wheel until they
  have keyboard focus, so scrolling a settings page can no longer edit anything.
  The two buttons are wide enough for their labels at any display scaling.
- The image pickers in *Presence → Advanced* size themselves to their longest
  entry, so *VNDB cover*, *Custom* and *None* are never clipped, whatever the
  display scaling.
- The game menu follows the order of the button row above it, *Change cover…*
  included, so *Open in folder* now comes last. Its sub-menu arrow is the small
  chevron the rest of the app uses, and the numeric fields and menus now carry
  the same rounded style as the rest of the UI instead of the plain Windows look.
  Combo dropdowns highlight the entry under the mouse in the selected blue.
- The list/grid switch was redrawn: filled rows for the list, four tiles for the
  grid, both on the same 20 px grid as the other toolbar icons.
- The cover wall is laid out by `FlowPanel`, which sizes itself from the scroll
  area width, so the height no longer flips back and forth while the scrollbar
  appears and disappears.

### Performance
- Covers are cached on disk (`covers\cache\<hash>.img`, capped at 400 files) and
  fetched by four worker threads sharing one keep-alive `requests.Session`,
  instead of one new thread and one new TLS handshake per cover on every start.
- Decoded covers are dropped from the byte cache once they reach the pixmap, so
  the raw download is no longer kept next to the image.
- A process scan is only forced every two seconds while nothing is detected,
  instead of on every tick.
- The *Discord preview* panel rebuilds its labels and restyles the presence
  button only when the state really changed. Doing that once a second was most of
  the idle cost: measured with the app's own timer loop, idle CPU fell from 10.5 %
  (2.2.2) / 7.8 % (this build before the change) to **3.9 %**, and playing from
  10.0 % to 6.2 %, with the same ~100 MB resident memory.

### Fixed
- Three dead duplicate methods that had shadowed their identical or newer copies
  since long before 2.3.0 (`TitleBar.paintEvent`, `ScreenshotPage.keyPressEvent`,
  `MainWindow._caption_buttons`) are gone, together with an unused `_short_time`
  helper. Nothing that is still called was removed.
- The cover wall could come up empty after *Refresh* or after switching list →
  cover grid → list, and only a window resize painted it again: the panel was
  cleared to zero height and nothing recomputed it. Cards are shown as they are
  added and the panel now refits itself after a rebuild.
- The Discord card could stay on *Reading* with a running timer while the app was
  already *Idle*: a status that flaps between *Reading* and *Paused* burnt all five
  updates Discord accepts per 20 seconds, and one stalled call was seen holding
  the socket for 58 seconds. A new status must now hold for one second before it is
  pushed, and a Discord call that stalls longer than 8 seconds drops the connection
  so the next push reconnects instead of leaving the card frozen.
- The Library layout setting lives in one place (`ui.library_view`); a value left
  by an earlier build at the top level of the config is migrated on load.
- Table headers were the one piece of text the language switch never touched
  (*Title*, *Total time*, *Last read*, *Executable* stayed English in the Chinese
  UI). They are part of the translation pass now, and the strings of the new
  features — cover wall, column menu, idle field — are translated in both Chinese
  files.

## 2.2.2 - 2026-10-23

**In short:** the play time in the Library counts up every second again instead of
every few seconds, the Chinese UI no longer shows English column titles, the
statistics chart keeps every game visible on long ranges, and the window is
slightly smaller.


### Changed
- The window opens at **1120×780** (minimum 940×640) instead of 1200×880, so it
  fits next to a game on a 1080p screen without covering half of it.

### Fixed
- The **Library** and **Launcher** tables stayed English in the Chinese UI: the
  column captions (*Title*, *Total time*, *Executable*, *Launcher*) were built
  without the translation helper. They now follow the selected language.
- The two message boxes of **Settings → Updates** (“this release has no .exe
  asset”, “this build runs from source”) were English only; both are translated
  now, including their window titles.
- **CPU while reading.** The live play time of the Library row rebuilt the whole
  table once per second — every row got new items and the list repainted from
  scratch — and every theme change added another one-second timer doing the same
  work, so the cost grew with each press of the light/dark button. The timer is
  created once now, and a tick rewrites only the one cell whose number changed
  (0.44 ms → 0.013 ms per tick here, and no full repaint).
- **CPU while idle.** That same timer also ran whenever the Library was on screen,
  even with no game running, so an idle window woke the process once a second for
  nothing. It now starts and stops with the game.
- **Statistics chart, wide ranges.** Past 60 days the chart switched to one
  `Total` bar per month, which threw away the per-game split. It still groups per
  month, but each bar keeps the games stacked (same colours and legend as the daily
  view); the `Total` pseudo-entry is gone. The switch-over point moved from 62 to
  60 days.
- **Live play time updated late.** The one-second refresh of the Library row was
  restarted by the main tick every second, so its deadline never came due — the
  number only moved when a tick happened to be late, which looked like a 2-3 s
  update. It is now refreshed on the same clock as the engine tick, so it steps
  once per second.

## 2.2.1 - 2026-10-23

**In short:** every game can carry a list of routes whose times you type in by
hand, the screenshot page gained a Refresh button and a second hotkey for the whole
screen, “Open in folder” was added to the library, the Chinese UI is translated
everywhere, and a statistics card keeps its selection after a double click.

### Added
- **Routes.** A game can keep a list of routes (chapters, character routes,
  endings) with the time spent in each. The times are **typed by hand**: the
  Detection page has its own **Routes** card that works like a small list editor —
  press **+**, type the name and the time, press the red bin to drop a route — and
  Library → Edit → **Routes** shows the same list. A route is just a name plus
  hours/minutes/seconds. Nothing is guessed from the game, no route time is taken
  from the session clock, nothing is sent to Discord and statistics are
  unaffected.
- **Open in folder** in the Library toolbar and in a game's right-click menu,
  which selects the game's executable in Explorer. In the toolbar it sits between
  **Change cover…** and the empty space before **Clear presence**.
- **Refresh** button on the Screenshots page, left of **Open folder**, so a folder
  that changed while the window was in the tray can be re-read on demand. It is a
  small drawn circular arrow next to the search field, in the text colour of the
  current theme.
- **Full screen capture.** Settings → Screenshots has a second hotkey,
  **Capture the whole screen**, unbound by default. Use it for games that another
  program upscales (Magpie and friends): those draw outside the game's own window,
  so a window grab would come out wrong. Both hotkeys are polled, so neither is
  registered with Windows and neither steals a key from another program.
- **Delete whole range** on the right click menu of a Statistics card, next to
  **Sessions…**: it removes that one visual novel's sessions inside the range on
  screen, after the same confirmation the Sessions dialog asks.

### Fixed
- Binding the screen hotkey also replaced the window hotkey (both dialogs wrote
  the same config key), so pressing the new key kept taking a **window** shot.
  Each **Set…** now writes its own field, and binding a combo that is already
  used by the other capture clears that one instead of leaving two meanings on
  one key.
- The **PER DAY** / **PER MONTH** caption of the Statistics chart and the
  **ROUTES** caption of the Detection card stayed English in the Chinese UI: they
  were built without the translation helper (and the chart caption was re-set on
  every redraw). Both now follow the selected language, like the other captions.
- The **Sessions** and **All sessions** dialogs stayed English: the window title,
  the line above the table and the `Date` / `Visual novel` / `Length` / `Started`
  columns are translated now, so the whole dialog follows the selected language.
- **The selection ring on a Statistics card disappeared** as soon as a card was
  double clicked to open its sessions: the second press of the double click
  toggled the selection off. A card now stays selected until another card is
  clicked.
- The Statistics card drew a **second, asymmetric ring** of its own on top of the
  stylesheet border (thicker on the right and bottom, with a tinted background),
  which is why it never looked like the selected card in the Screenshots gallery.
  Statistics cards now use exactly the same rule as the screenshot cards: a 2 px
  accent border and nothing else, in both themes.
- Screenshots: after **Back** from a folder the selection could not be made again
  until another folder was clicked — the page remembered what it had painted for
  the old cards, so re-selecting the same key looked like "nothing changed". A
  rebuilt gallery now resets that memory, and changing view drops the selection.
- **Set… for the screenshot hotkey did nothing** in the previous build: the
  dialog was created without a usable parent window, so clicking the button never
  opened anything. The dialog now centres on the window that asked for it and the
  open/close is written to the debug log.
- The Screenshots page could keep showing an outdated gallery after a capture
  taken while the page was hidden: the deferred refresh cleared its dirty flag
  without rebuilding the page, so the new game folder only appeared after
  switching pages or restarting.

### Changed
- Every page that can overflow — Detection, Statistics, Settings, Screenshots —
  scrolls, so no card or button is cut off on a small screen or a
  maximised-at-720p laptop.
- The window now always opens at a fixed **1200×880** (shrunk only when the
  display is smaller than that) instead of a percentage of the screen. The minimum
  size is 1000×700.
- **Statistics** scrolls as one page — the header, the range picker, the totals,
  the per-day chart and the cover cards move together instead of only the cards
  scrolling. The cover cards **wrap into as many rows as they need** instead of
  running off sideways behind a horizontal scrollbar.
- **Library** follows the play time live, like the other pages: the row of the
  game in progress counts up once a second, and the list is only rebuilt when a
  visible number actually changed.
- **Refresh list** moved out of the toolbar into a small flat icon (a drawn
  circular arrow, in the text colour of the current theme) on the right of the
  search field, freeing a button in a row that was getting crowded.
- Route rows are drawn like the rest of the app: a **+** and a red bin drawn from
  the palette (the native grey buttons stood out in both themes), and the row
  itself is transparent so the card shows through with no darker band between the
  fields.
- The Detection card has breathing room under its buttons instead of sitting
  flush on the card border.
- The screenshot hotkey is no longer registered with Windows. It is polled only
  while a tracked game is running, so it no longer swallows that key in every
  other program and it takes effect the moment it is changed. The field in
  Settings → Screenshots is read-only; **Set…** opens a small dialog that always
  starts empty and shows the combination as you press it. **Escape sets no
  hotkey** (the old combination is dropped), Cancel keeps the old one, and the
  dialog warns when the combination has no Ctrl, Alt or Shift.
- Library toolbar order: Add game… comes before Edit…. Edit… is disabled when no
  row is selected.

## 2.2.0 - 2026-10-22

**In short:** the app is now almost idle when nothing is running (about 5 % → about
1 % of one core here) and a game that starts is noticed in a fraction of a second
instead of up to three seconds. The Discord card also stopped disappearing at
random.

### Changed
- **Idle CPU is now a fraction of what it was.** The app used to wake up about
  eight times a second even with no game running: a 1 second detection tick, a
  250 ms clock redraw, a 300 ms cover decoder, a 5 second Discord keepalive check
  and a 6 second rebuild of the running-game dropdown. Detection is now event
  driven:
  - A window-show hook was added next to the existing foreground hook, so a game
    that starts (focused or not) triggers a scan within ~120 ms.
  - The 1 second tick only does real work while a game is tracked. When idle a
    single probe still runs every second — the cadence 2.1.2 already had, so
    detection is never slower than before — but it costs 0.11 ms instead of
    28 ms, and a window that appears fires the hook for an immediate scan.
  - The clock redraw is 1 second instead of 250 ms; it counts whole seconds, so
    three of those four redraws never changed a pixel.
  - The cover decoder stops as soon as there is nothing left to decode (and a
    cover that failed to download no longer keeps it polling forever).
  - The Discord keepalive check runs every 20 seconds instead of 5.
- **The running-game scan is 180x cheaper.** `running_games()` used to walk
  `psutil.process_iter()` once per library entry and resolve `process.exe()` for
  every process on the machine: measured at 112 ms with 12 games, called every
  6 seconds, i.e. ~1.9% of a core on its own. It now uses one Toolhelp snapshot
  plus a name filter and takes 0.61 ms. `pids_for_game()` drops from 10 ms to
  0.44 ms the same way.
- The running-game dropdown is only rebuilt when its contents actually change,
  so an open dropdown no longer loses its highlight every six seconds.

### Fixed
- **A missing `icon.ico` crashed the app at startup.** The fallback used
  `QStyle.SP_ApplicationIcon`, which PySide6 6 removed (the enums are scoped now)
  and raised `AttributeError` before the window appeared.
- **The app could crash at startup with
  `'MainWindow' object has no attribute 'cover_timer'`.** The screenshot page
  asks for cover art from its constructor, which runs before the cover timer is
  created; 2.2.0 started that timer from `request_cover()`, so a screenshot
  folder whose game had an uncached cover (for example right after "Change
  cover…") raised before any window was shown. The request now tolerates the
  timer not existing yet, and any cover asked for that early is picked up as
  soon as the timer is created.
- **Statistics no longer splits one game into two cards.** Playtime was grouped
  by title + VNDB id + exe name, so the same visual novel played through two
  exes (a patched build, a voice-fixed build) showed up as two entries with the
  time divided between them. It is grouped by title + VNDB id now, so every exe
  of the same game counts towards one card.
- **Closing a game no longer blanks the card when another game is running.**
  The exit watcher used to clear the presence for *any* game that exited, so
  closing game A while playing game B wiped B's card (and the watcher also fired
  for the old exe of a handover, which made the card blink right after launching).
  Now the card is only cleared when the game on the profile exits *and* nothing
  else from the library is running; otherwise the presence switches straight to
  the game that is still running, without passing through the empty state.
- **A cleared card comes back immediately.** `clear()` left the "already pushed"
  state behind, so the next push waited for the keepalive and the profile stayed
  empty; clearing now resets that state and any later tick re-sends.
- **The card no longer vanishes while a game is open.** One process snapshot that
  missed the game (a game renaming its own exe, or a slow Toolhelp snapshot) was
  treated as "the game closed" and cleared the card; the engine now waits two
  seconds before it believes that. The keepalive also runs every 20 s instead of
  40 s, a closed Discord pipe is detected and reconnected on the next push
  (`pypresence` has no health check of its own), and a failed connection resets
  the pushed state so the card is re-sent instead of waiting for the keepalive.
- **A game that swaps its own exe no longer makes the card blink.** Games that
  hand their window over to a shared engine exe (`sayagatari_chs.exe` ->
  `SiglusEngine.exe`) closed the old process, and the exit watcher cleared the
  card on the spot; Discord showed the activity drop and come back within a
  second. The watcher now keeps the card for the same two second window and only
  clears when nothing came back.
- **Session time now follows the rules it was supposed to follow.** A session
  belongs to a running game instead of to "whatever is focused right now":
  - switching between two open games no longer restarts either session, and the
    time played before the switch is banked into that game's total and into
    `stats.db` (it used to be dropped: the previous game was looked up by exe
    string while the session key is a tuple, so the lookup never matched);
  - a closed game keeps its session for 8 seconds, so a restart inside that
    window continues it while a later restart starts from zero;
  - a game that renames its own exe, or a launcher handing over to the engine,
    continues the same session because the previous exe is gone and the new one
    is the same game;
  - `Paused` stays with the last focused game while the foreground belongs to a
    non-game window.

## 2.1.2 - 2026-10-21

**In short:** the updater no longer freezes the window while it downloads — there
is a progress bar now — and it can restart the app for you when the download is
done.

### Added
- **"Restart now" or "Later".** When the download finishes the app asks what to
  do. "Later" keeps the app running and installs the update on the next normal
  exit, so nothing restarts under you in the middle of a game.
- **Tray badge for a waiting update.** While a downloaded update waits for the
  next exit, the tray icon carries a red dot, the tooltip names the version, and
  the tray menu gains "Restart to install the update".

### Fixed
- **"Update now" no longer freezes the window.** The release .exe was downloaded
  on the GUI thread, so the window stopped repainting (Windows showed "not
  responding") for as long as the download took, with no sign that anything was
  happening. The download now runs on a background thread: the Updates tab shows
  a progress bar and "Downloading the new version… 42%", the rest of the app stays
  usable, and the swap starts from the shutdown path once you pick "Restart now".
- **A failed swap is no longer silent.** The helper .bat that replaces the exe ran
  without a console, so if Windows still had the file locked it printed
  `Update failed.` into a hidden window, waited on `pause` forever and the app
  never came back. It now retries for up to 20 seconds, then writes
  `%TEMP%\hygger_update_error.txt` with the reason and where the new exe is.
- The wait loop uses `ping` instead of `timeout`, which fails immediately when its
  input is redirected.
- A download is rejected before the swap if the size differs from the release
  asset or the file does not start with `MZ`.
- **Launching the exe again while it sat in the tray opened an empty window.**
  The second copy restored the window from the outside with `ShowWindow`, and a
  window that Qt had hidden repainted as a blank dark frame. The second copy now
  asks the running one (a registered window message) to show itself, so the
  window comes back fully drawn and focused.
- The update tab's progress bar is themed (accent fill, rounded, no native
  green block) and matches both the light and the dark theme. The percentage is
  no longer drawn inside the bar - grey on accent was unreadable in both themes -
  it stays in the label above, which also shows the downloaded size while the
  total is unknown.
- **The Updates tab follows the language setting.** "Current version", "Skipped
  version: none", "Version x.y.z is available.", the release notes and the
  "Update now?" prompt were built once at start-up, so they stayed English (or
  mixed) until something else happened to refresh them. They are re-rendered
  whenever the language changes, and the missing strings were translated
  ("Update now?", "Version %s is available.", "none", "Presence: OFF",
  "Could not check for updates.").
- **"Start with Windows" now says what it points at, and repairs itself.** The
  checkbox only tested whether the Startup shortcut existed, so a shortcut left
  over from an older folder (or a deleted exe) looked fine while Windows started
  something else - or nothing. The tab now shows the shortcut target and marks it
  when the file is gone, and a launch whose shortcut points at a missing file
  rewrites it to the running exe. The check costs one `stat()` per launch; the
  target is recorded in `config.json` (`startup_exe`) so COM is not queried every
  time. Nothing outside the Startup folder is ever touched, and a copy running
  from `%TEMP%` never adopts the shortcut.

## 2.1.1 - 2026-10-19

**In short:** screenshots can drop the black bars an upscaler adds, and every
capture can be copied to the clipboard automatically.

### Added
- **Trim black bars.** Captures drop uniform black borders (left/right and
  top/bottom), which is what upscalers such as Magpie add when the game keeps
  its original aspect ratio. On by default; a dark scene is left untouched
  because both sides have to be solid black before anything is cropped.
- **Copy to clipboard.** A switch in Settings -> Screenshots puts every capture
  on the clipboard, ready to paste into Discord or an image editor. Off by
  default.

### Fixed
- The self updater no longer passes the PyInstaller `_MEIPASS2` environment to
  the relaunched executable. That variable pointed at the temporary folder the
  old process deletes on exit, so an updated build could fail with
  "Failed to load Python DLL ... python311.dll". The update itself always
  succeeded; only the automatic restart was affected.
- Gallery refreshes and clipboard copies run on the GUI thread through a signal
  instead of `QTimer.singleShot` from a worker thread, which never fired.

## 2.1.0 - 2026-10-19

**In short:** a new Screenshots page saves the running game's window into one
folder per game when you press a hotkey, and the gallery, search and session log
work like a small file browser.

### Screenshots (new)
- New page between Statistics and Settings. Cards behave like folders: one card
  per game with its cover, title and screenshot count, double click to open the
  game, double click a screenshot to view it full size in the same page.
- Search by title, romanised title, developer, year or executable, exactly like
  the library. `Esc` goes one level up, `Ctrl+A` selects everything, `Ctrl+C`
  copies the selection and `Delete` removes it.
- Right click menu: Copy, Open, Show in folder (single selection) and Delete.
  Deleting more than one file asks for confirmation.
- Window capture only, title bar excluded. A capture is refused unless the game
  owns the foreground window, so switching windows cannot produce stray images.
- Global hotkey, unbound by default; click the field, press the combination, or
  press Escape to clear it. A shutter sound plays after each capture and can be
  replaced with any WAV or MCI supported file.
- Files are stored in `Pictures\\HyggerPresence\\<game title>\\yyyy-mm-dd-hh-mm-ss.png`
  (`_2`, `_3` when two shots land in the same second). The folder can be moved in
  Settings -> Screenshots.
- Thumbnails are decoded at display size and cached in
  `%LOCALAPPDATA%\\HyggerPresence\\thumbs`, so large folders open instantly and
  fill in as you watch.

### Fixed
- Saving the settings no longer drops keys the page does not own: `client_id`,
  `launchers`, `presence_opts`, `last_le_path` and `ui` survive every save.
- The Discord card no longer disappears every ~30 seconds. The presence watchdog
  used to close a healthy connection and reconnect; it now only republishes.
- Status changes reach Discord in about a second again (150 ms debounce, token
  bucket instead of a flat 4.2 s gate, so 5 updates per 20 s is still respected).
- Two pushes in the same second are skipped, which previously made Discord redraw
  the card twice and look like a disconnect.
- Captures are refused unless the game is in the foreground, and no window is
  hidden while capturing, so stray screenshots are gone.
- Session bookkeeping is keyed by the game instead of the raw executable string.
- PNG encoding dropped from ~270 ms to ~30 ms per 1080p frame; the gallery is
  rebuilt once after a burst of captures instead of after every shot.
- A data file that cannot be read is quarantined instead of being replaced, and
  a library is never overwritten by an empty list.

### Changed
- User data (games.json, config.json, stats.db, presence_debug.log) moved to
  `%APPDATA%\\HyggerPresence`. Existing files next to the executable are copied
  there on first start.
- The screenshot hotkey replaces the old behaviour of capturing whatever window
  had focus.

## 2.0.0 — 2026-10-19

**In short:** the interface was rebuilt in Qt. Detection, the Discord connection and
the playtime database are the same as 1.0.3, but everything you see is new: dark
and light themes, a window that snaps like a real Windows app, a searchable
library, and a statistics page with ranges, charts and a session log.

The interface was rewritten in Qt (PySide6). Detection, the Discord connection
and the playtime database were carried over from 1.0.3 and then revised.

### New interface
- Frameless window with a native frame underneath: Aero Snap (drag to the top to
  maximise, drag to a side to snap, double-click the title bar), native resize
  borders and the system maximise/restore animation.
- Dark and light theme, both fully styled by the application.
- Sidebar navigation: Library, Detection, Statistics, Settings.
- Settings split into General / Presence / Launchers / Updates; the Presence
  tab has Reading, Paused, Idle, Advanced and a Variables reference.

### Library
- Search across title, romanised title, developer and executable.
- Display the title in its original script or romanised.
- Start (directly or through a launcher), Edit, Add game, Remove, View on VNDB,
  Refresh list, Change cover, Clear presence.

### Detection
- Same matching rules as 1.0.3: executable path, then name + folder, then
  configured process names, then other executables in the game folder.
- Foreground tracking through the process tree, so a launcher handing over to
  the engine executable stays one session.
- A game that blinks (its process restarts) keeps its session; closing it resets
  the session.

### Discord Rich Presence
- Separate templates for Reading / Paused / Idle, with two optional extra lines
  and a placeholder reference page.
- Cover image from VNDB or a custom asset key / URL, hover texts, optional
  elapsed timer, optional single button with configurable label and URL.
- Status changes are debounced by 0.5 s so switching windows cannot exhaust
  Discord's limit of five updates per 20 seconds.
- Discord calls run synchronously on the RPC thread (1.0.3 behaviour). A failed
  call retries after 3 seconds instead of leaving a broken socket behind, which
  previously required restarting the application.

### Statistics
- Quick ranges (7 / 30 / 90 days, this and last week, month, year, all time) and
  a custom range.
- Per-VN cards, bar chart and a session log per VN; CSV export.
- Idle time is excluded, so session time, total time and statistics agree.

### Other
- English, Traditional Chinese and Simplified Chinese. One JSON file per
  language; switching is immediate and edited files can be reloaded from the
  Settings page.
- Launchers: Locale Emulator profiles, GalFC and custom commands.
- Tray icon, start with Windows, import of 1.x data files, self-updater.

## 1.0.3 — 2026-10-17

**In short:** the update loop was made much cheaper (CPU dropped to roughly
0–0.1 %, about a hundred times less than before) and status changes reach Discord in
about a millisecond instead of ~60 ms.

- Added library search, including romanised titles.
- Detect processes spawned by the selected executable.
- Rebuilt the update loop: CPU usage dropped to roughly 0–0.1 % (previously
  about 100× higher on the author's machine).
- Status update latency reduced from about 60 ms to 1–2 ms.
- Added a debug mode that writes `presence_debug.log` (foreground window,
  matched processes, status decisions).
- Minor fixes.

## 1.0.2 — 2026-10-14

**In short:** maintenance — internal fixes, no new features.

- Internal maintenance and bug fixes.

## 1.0.1 — 2026-10-06

**In short:** maintenance — internal fixes, no new features.

- Internal maintenance and bug fixes.

## 1.0.0 — 2026-10-05

**In short:** first release — a Discord card for whichever visual novel is running,
with a library, automatic detection, VNDB lookups, launchers, statistics and a
self-updater.

First release.

- Discord Rich Presence for visual novels.
- Separate presence templates for Reading, Paused and Idle, each with a title
  line and two optional extra lines.
- Library of games with per-game total playtime stored in `games.json`.
- Executable detection: game path, executable name, and additional process
  names per game.
- Automatic detection of a running game, plus foreground-window tracking so the
  status changes between Reading and Paused.
- Idle detection (no input for a while) with its own status.
- VNDB integration: look up a visual novel by link or id, fetch developer, year,
  ratings, cover image and romanised title.
- Launchers: Locale Emulator profiles read from `LEConfig.xml`, GalFC, or a
  custom command; a game can be started through them from the library.
- Dark and light theme.
- System tray icon and minimise-to-tray.
- Start with Windows.
- Discord presence options: cover image, large/small image hover texts, elapsed
  timer and one optional button.
- Configurable time formats for session and total time.
- Import and export of the data files.
- Self-updater that checks GitHub releases and replaces the executable in place.
