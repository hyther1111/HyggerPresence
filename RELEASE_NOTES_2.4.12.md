## What’s new in 2.4.12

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
D1AA36F53DF136C90771519F0E1B4C0D6D06373962A9732146CEF5E823294F10  HyggerPresence.exe
```
