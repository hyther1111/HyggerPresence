## What’s new

- Capture dialogue with on-demand LunaHook, save per-game history, copy multiple lines, and track reading progress. Optional vn-wordcount scans provide reading targets for supported games.
- Turn on **Merge Line Breaks (合併換行)** and **Remove Spaces (移除空白)** independently under **Text Hook → Text Cleaning & Clipboard**. Both default to off. They join wrapped Japanese text and preserve spaces between English words. Changing a toggle refreshes the preview without rewriting history or recounting characters.
- Manage Hygger Presence, LunaHook, and vn-wordcount in **Settings → Updates**. Open it from the update banner or the LunaHook version badge beside **Ready / Idle** in Text Hook. The badge highlights available updates and shows a focus ring when you tab to it.
- Choose startup checks and automatic installation separately for each component. Automatic installation defaults to off and includes a startup check. Install optional tools manually the first time.
- **Dismiss** skips that release, including automatic installation. **Clear skipped version** restores reminders. **Check now** bypasses the eight-hour cooldown for optional tools.
- Automatic app updates download when no game is tracked and Text Hook is detached. They install on exit. LunaHook waits until detached and vn-wordcount waits for scans to finish. Both tools update without restarting the app.
- Hardened the app self-updater and LunaHook installer with HTTPS-only GitHub Release host allowlisting, native GitHub API SHA-256 digest verification, server-side verified download/install state, ZIP size caps, and a static UTF-8 PowerShell swap launcher supporting non-ASCII (CJK) and special-character Windows paths.
- Update controls and status messages are available in English, Traditional Chinese, and Simplified Chinese.
- This release uses GPL-3.0-or-later. Optional tools download separately.

## Windows x64

Download and run the standalone `HyggerPresence.exe`. If you already have an earlier 2.4.5 build (such as `hygger-presence.exe`), replace it manually because the version number is unchanged; future self-updates replace your currently running executable in place.

## SHA-256

```text
89D38882F37E772C5185CAD6794DA51B742B1616F906D418FCB654E97854784C  HyggerPresence.exe
```
