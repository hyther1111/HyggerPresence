## What’s new in 2.4.12

- **Optional Bangumi Personal Access Token & stricter rating matching**: Add an optional read-only Bangumi access token (`read:user`) in **Settings → VNDB & Ratings** (with live account verification and smart backfill of previously `N/A` R18 titles) to unlock R18/NSFW visual novel ratings via `api.bgm.tv/v0`. Bangumi matching strictly enforces game subjects (`type == 4`), rejects music CDs/OSTs/append discs and low-similarity 1-vote mismatches, and self-heals stale non-game IDs cleanly instead of keeping bogus `10.0 / 1 votes` entries.
- **VNDB release-aware ErogameScape edition & R18 matching**: Uses VNDB complete Japanese PC/R18 release dates and edition aliases (`/kana/release`), applies identical append/trial (`-55`), non-R18/console-port (`-35`), and vote-confidence scoring across both Rust and WebView2 scrapers (while still matching genuine all-ages VNs cleanly), and bumps `egs_cache.json` to `matcher_version: 2` to auto-refresh mis-cached entries.
- **Upgraded VNDB & Bangumi token guide dialogs**: Structured numbered step guides for both **VNDB** and **Bangumi** with inline scope chips (`listread`, `listwrite`, `read:user`) and clickable links opening directly in your default browser.
- **Long-session responsiveness** stays consistent after hours of continuous Text Hook reading across every tab. Dialogue history renders a bounded live window with a **Jump to latest** button while `.jsonl` paging, search, copy and export remain lossless. Hidden tabs skip unnecessary React reconciliations and timer ticks, backend thread tracking is bounded, and redundant 1-second IPC state broadcasts are eliminated.
- **Stop counting time for Finished games** (optional, off by default in Settings → General) skips playtime accumulation, 60-second checkpoints and reading-speed timing while the running game is marked **Finished**. Discord Rich Presence remains controlled solely by the Detection Presence toggle, Text Hook capture continues working, a subtle hint appears on Detection and the status bar, and toggling the setting or Finished status takes effect live mid-session.
- **Visual-only session merging** (optional, off by default in Settings → General; configurable `1–60` minute max gap, default `3` min) visually chains adjacent sessions of the same game separated by less than the configured gap—summing only actual reading seconds and excluding AFK gaps—without modifying `stats.db` or raw playtime. The Statistics **Sessions** card and Sessions dialog show both merged and raw counts, a `×N` badge with a constituent hover breakdown, post-merge pagination, and atomic deletion of all underlying raw rows when deleting a merged entry.
- **Text Hook** now keeps longer narration that contains familiar names or short replies, including on WillPlus / AdvHD. The backlog filter requires at least two distinct recent lines of eight or more countable characters each, covering at least 60% of the incoming text without overlap. Hook Log shows the thread, match count and coverage for each suppressed replay.
- **Live preview and history** keep new dialogue when an earlier page load or tab refresh finishes late.
- **Text Hook** keeps the window and tray responsive during bursts from engines such as BGI/Ethornell. Preview and history updates arrive in batches, and the burst limiter no longer discards selected dialogue.
- **Playtime** saves confirmed reading time every 60 seconds while recording. Your session timer and Discord start time continue uninterrupted. Time since the last input stays pending so idle time can still be rolled back.
- **Hang diagnostics** now work with debug logging off. If the window or tracking loop stops responding for 15 seconds, Hygger Presence records a short entry in `crash.log`, at most once per minute, while cleanly ignoring Windows Sleep/Hibernate resume jumps.

## Windows x64

Download the standalone `HyggerPresence.exe`.

## SHA-256

```text
B1F69EF57A7942BE56B526286F651DE74C7C971F719F43EB3AD26EE3917BE2C0  HyggerPresence.exe
```
