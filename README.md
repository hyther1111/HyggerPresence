# Hygger Presence

Automatic Discord Rich Presence, playtime tracking, multi-platform VN ratings, route timing, and screenshot management for visual novels on Windows.

---

## Quick Start

1. Download and run `HyggerPresence.exe` (keep the Discord desktop client running if you want Rich Presence).
2. *(Optional)* To show your status on Discord:
   - Open [Discord Developer Portal](https://discord.com/developers/applications) → **New Application**.
   - Copy the **Application ID** from **General Information**.
   - Paste it in **Settings → General → Discord Application ID** and click **Save**.
   *(Playtime tracking, statistics, routes, and screenshots all work even without a Discord ID.)*
3. Add a game in **Library → Add game**:
   - Pick the game's `.exe`, Windows shortcut (`.lnk`), or batch file (`.bat`).
   - Search for the title directly using **Search VNDB** (or paste a VNDB link/ID like `v2002`), then click **Add**.
4. Launch the game — Hygger Presence detects it automatically, tracks your active reading time, and updates your Discord profile.

---

## Key Features

### Automatic Detection & Smart Clock
- **Reading / Paused / Idle:**
  - **Reading:** The game window is focused and you are active.
  - **Paused:** Another window is in front of the game (or emulation is paused).
  - **Idle:** No keyboard, mouse, or controller (XInput / DirectInput) input for a configurable duration (*Settings → General → Idle after*, 5 minutes by default). Idle time is excluded from session time, total playtime, and statistics.
- **Record Time toggle:** On the **Detection** page, you can pause all timers at any time without losing recorded progress.
- **Process Tree Aware:** Automatically handles Locale Emulator, GalFC, launcher handovers, and executables inside the game's folder.
- **Console Emulators (Vita3K, Ryujinx / Ryubing & Eden):** Match console visual novels by exact **Title ID** (`PCSG00181` for PS Vita, `0100CA7025EB0000` for Nintendo Switch) with zero false positives on emulator menus or loading screens. Select the emulator in **Add game** / **Game Details** and click **Detect running…** while a game is running to auto-fill everything.

### Library & Optional VNDB Integration
- **List & Cover Grid Views + Pagination:** Switch between a detailed table and a visual cover wall from the top-right toggle, with configurable page sizes (`25 / 50 / 100 / 200 / All`, default `50`) and persistent filter selection.
- **Manual + VNDB Dual Source Tracking:** Games can carry both `Manual` and `On VNDB List` flags, so turning VNDB sync off keeps your manual titles (including manual entries that are also on your VNDB list).
- **VNDB Search:** Search visual novels by title (English, Japanese, or romaji) directly inside **Add game** and **Game Details**.
- **VNDB API Token *(Optional)*:** Link a personal token from [vndb.org/u/tokens](https://vndb.org/u/tokens) under **Settings → VNDB & Ratings** to unlock optional, individually toggleable features:
  - **VNDB Library Sync:** Import your entire VNDB list (Playing, Finished, Stalled, Dropped, Wishlist) into your Library with a **Stop** button for long jobs. Unlinked entries can be linked to a local `.exe`, `.lnk`, or `.bat` anytime.
  - **Inline VNDB List Management:** Edit your VNDB list entry directly inside **Game Details** — change labels, cast integer votes (`1`–`10`), pick start/finish dates via calendar popups, edit personal notes, attach releases, or open VNDB to vote playtime.
  - **Auto-Mark "Playing":** Automatically set a game's status to *Playing* on VNDB when launched (requires `listwrite` permission; never overwrites *Finished* titles).

### Multi-Platform Ratings & Rankings
Fetch scores and rankings across major visual novel databases concurrently (individually toggleable in **Settings → VNDB & Ratings**, with a **Stop** button on bulk fetches):
- **VNDB:** Bayesian weighted score, raw average, rating rank, popularity rank, and vote count.
- **Bangumi (bgm.tv):** Score, rank, and vote count.
- **ErogameScape (批評空間):** Median, average, and rank *(best-effort; displays `N/A` when region-blocked outside Japan)*.

### Game Details
Double-click any game (or click **Edit**) to open **Game Details** in one clean view:
- **Start** button with normal launch and configured launcher presets right in the header.
- Dedicated platform rating cards for **VNDB (Weighted / Average)**, **Bangumi**, and **ErogameScape (Median / Average)**.
- Original & romanized titles, game path, collapsible advanced fields (extra process names, Bangumi/EGS IDs), total playtime, and cover picker.
- Embedded **VNDB List** card and inline **Routes** editor with read-order tracking, categories, drag-and-drop reordering, and cumulative totals.

When using a shortcut, select the shortcut itself to preserve its launch arguments. For a batch file, keep it in the game folder. **Open in folder** selects the file you picked. **Word Count** scans the resolved game folder.

**Reading speed** shows characters per hour both without and with punctuation. Text Hook and Statistics use active hooked reading time. Word Count divides the full script by playtime, so its estimate is most useful after finishing a game. A missing punctuation count leaves only the available rate visible.

### Discord Rich Presence & Variables
Customize **Reading**, **Paused**, and **Idle** templates independently under **Settings → Presence**, with live previews on the **Detection** page.

| Variable | Output |
|---|---|
| `{title}` / `{romanized_title}` | Original or romanized title |
| `{developer}` / `{year}` | Developer and release year |
| `{status}` | `Reading`, `Paused`, or `Idle` |
| `{session_time}` / `{total_time}` | Formatted session or total playtime |
| `{rating_average}` / `{rating_weighted}` | VNDB raw average / Bayesian rating |
| `{vndb_rank}` / `{vndb_popularity}` | VNDB rating rank / popularity rank |
| `{bangumi_rating}` / `{bangumi_rank}` | Bangumi score and rank |
| `{egs_median}` / `{egs_average}` / `{egs_rank}` | ErogameScape median, average, and rank |
| `{vndb_user_vote}` / `{vndb_label}` | Your VNDB personal vote and list status |
| `{vndb}` | VNDB ID (useful for the button URL) |

**Time format tokens:** `{h}` `{m}` `{s}` (no leading zero), `{hh}` `{mm}` `{ss}` (zero-padded), `{h:}` (hour + colon when > 0), and conditional blocks `{h?}…{/h}` (`hours > 0`) / `{!h}…{/!h}` (`hours == 0`).

### Statistics & Screenshots
- **Statistics & Share Canvas:** SQLite-backed playtime history with daily/monthly charts, preset & custom calendar ranges, per-game session logs, and **Share…** — an interactive canvas creator where you can drag and resize blocks, apply presets, toggle Dark/Light matching themes, copy/save PNGs, or export CSV.
- **Screenshots:** Capture the active game window (or Magpie upscaled output) with a game-only hotkey, optional **Hide cursor** mode, auto-trim black bars, optional clipboard copy, and a built-in gallery organized by game.

### Text Hook (On-Demand LunaHook Runtime)
- **Zero Bundled Injector DLLs:** `HyggerPresence.exe` ships clean without bundled injector DLLs. Official signed `LunaHook` runtime binaries (`LunaHost64.dll`, `LunaHook32.dll`, `LunaHook64.dll`, `LunaSubprocess32.exe`, `LunaSubprocess64.exe`) are downloaded on demand from official [`HIllya51/LunaTranslator`](https://github.com/HIllya51/LunaTranslator) releases into `%APPDATA%\HyggerPresence\hook\` when you enable Text Hook or install LunaHook in **Settings → Updates**.
- **32-bit & 64-bit Support:** Automatically detects target visual novel architecture (`IsWow64Process2` / `IsWow64Process`) and routes injection to the matching 32-bit or 64-bit helper.
- **Text cleanup in v2.4.6** — Under **Text Cleaning & Clipboard**, **Collapse repeated-character artifacts** can repair a duplicated part of a line even when a hook occasionally sends a character three times instead of twice. **Merge Line Breaks** and **Remove Spaces** work independently and default to off. Changing these settings refreshes the preview and leaves earlier history intact.
- **Reading history** — Capture cleaned dialogue in per-game history, copy several lines at a time, and track reading progress. Repeated-character filtering and duplicate suppression help reduce redraw noise.
- **Per-Game Remembered Hooks:** Automatically re-selects your preferred dialogue thread signature and re-applies custom H-codes next session.

### Optional tools and updates
- Install [vn-wordcount](https://github.com/hyther1111/vn-wordcount) in **Settings → Updates** to scan supported games for a reading progress target. You can change the language or rescan from Game Details.
- **Settings → Updates** has separate startup checks and automatic installation for Hygger Presence, LunaHook, and vn-wordcount. Automatic installation is off by default. Enabling it also enables startup checks for that component. Optional tools require a first manual installation.
- **Check now** bypasses the eight-hour startup cooldown for optional tools. **Dismiss** skips that release, including automatic installation. Choose **Clear skipped version** to restore reminders.
- App updates are staged when no game is tracked and Text Hook is detached, then applied on exit. LunaHook waits for Text Hook to detach. vn-wordcount waits for scans to finish. If an update is deferred, use **Update now** when ready or wait for the next startup.

### Launchers, Themes & Languages
- **Launchers:** Start games via Locale Emulator (auto-reads `LEConfig.xml`), GalFC, or custom commands.
- **Themes & Languages:** Classic Dark/Light and Material 3 Expressive (Dark/Light with dynamic accent color) themes, plus instant switching between English, Traditional Chinese (`繁體中文`), and Simplified Chinese (`简体中文`).

---

## Data Storage & Backup

All user data is stored locally in `%APPDATA%\HyggerPresence`:
- `games.json` — Library entries, metadata, ratings, and routes
- `config.json` — Settings, presence templates, launchers, and VNDB preferences
- `stats.db` — SQLite playtime session history

Nothing is bundled inside the executable, so upgrading `.exe` releases preserves all your data.

---

## Running from Source & Building

Requirements: Windows 10/11, [Node.js](https://nodejs.org/) 20+, and [Rust](https://rustup.rs/) (stable).

```bash
git clone https://github.com/hyther1111/HyggerPresence.git
cd HyggerPresence
npm install
npm run tauri dev
```

To build the standalone single-file executable (`outputs/v2.4.13/HyggerPresence.exe`):

```bash
npm run build:release
```

---

## Troubleshooting

| Issue | Fix |
|---|---|
| **Discord card does not appear** | Ensure the Discord desktop app is running and your Application ID is saved in **Settings → General**. |
| **Discord card stops updating briefly** | Discord rate-limits activity updates to 5 per 20 seconds; it recovers automatically within ~20 seconds. |
| **Game is not detected** | Use the **Detect** dropdown on the Detection page to pin it, or add its process name under **Edit → Extra process names**. For **Vita3K / Ryujinx**, make sure **Emulator** and **Title ID** are set in **Game Details** (and for Ryujinx, keep file logging enabled). |
| **ErogameScape shows `N/A`** | ErogameScape restricts connections from many non-Japanese IP ranges; `N/A` is shown automatically when unreachable. |
| **Wrong Bangumi / EGS match** | Open **Edit** on the game, enter the exact Bangumi or ErogameScape ID, and click **Fetch metadata & ratings**. |

---

## License & Attribution

Hygger Presence is licensed under the **GNU General Public License v3.0 or later (GPL-3.0-or-later)** — see [LICENSE](LICENSE).

### Third-Party Attributions
- **[LunaHook / LunaTranslator](https://github.com/HIllya51/LunaTranslator)** by **HIllya51** (GPL-3.0): Official on-demand native text-hooking host and injector binaries (`LunaHost64.dll`, `LunaHook32.dll`, `LunaHook64.dll`, `LunaSubprocess32.exe`, `LunaSubprocess64.exe`).
- **[Textractor](https://github.com/Artikash/Textractor)** by **Artikash** (GPL-3.0): Upstream visual novel hooking engine, hook-code format, and thread architecture upon which LunaHook is built.
