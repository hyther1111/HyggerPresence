## What’s new

- Capture dialogue with on-demand LunaHook, save per-game history, copy multiple lines, and track reading progress. Optional vn-wordcount scans provide reading targets for supported games.
- Turn on **Merge Line Breaks (合併換行)** and **Remove Spaces (移除空白)** independently under **Text Hook → Text Cleaning & Clipboard**. Both default to off. They join wrapped Japanese text and preserve spaces between English words. Changing a toggle refreshes the preview without rewriting history or recounting characters.
- Manage Hygger Presence, LunaHook, and vn-wordcount in **Settings → Updates**. Open it from the update banner or the LunaHook version badge beside **Ready / Idle** in Text Hook. The badge highlights available updates and shows a focus ring when you tab to it.
- Choose startup checks and automatic installation separately for each component. Automatic installation defaults to off and includes a startup check. Install optional tools manually the first time.
- **Dismiss** skips that release, including automatic installation. **Clear skipped version** restores reminders. **Check now** bypasses the eight-hour cooldown for optional tools.
- Automatic app updates download when no game is tracked and Text Hook is detached. They install on exit. LunaHook waits until detached and vn-wordcount waits for scans to finish. Both tools update without restarting the app.
- Update controls and status messages are available in English, Traditional Chinese, and Simplified Chinese.
- This release uses GPL-3.0-or-later. Optional tools download separately.

## Windows x64

Choose the standalone `hygger-presence.exe`, the MSI, or the setup ZIP. Extract the ZIP before running the installer. If you already have an earlier 2.4.5 build, replace it manually because the version number is unchanged.

## SHA-256

```text
0FF7F147849B4E38172A1C18DEF92345A4AEB08F37850201BF0920BFD89B66B8  hygger-presence.exe
6CF337466E29C7A1B5FF93361161B3EA7893CF11BCB4FCDA0D23C7BBDE1B380B  Hygger-Presence_2.4.5_x64_en-US.msi
3F53FD5007E19FED6C9AAA121A88BB993C857ED1810B049770C5FCE509E6F28A  Hygger-Presence_2.4.5_x64-setup.zip
```

The extracted `Hygger Presence_2.4.5_x64-setup.exe` has SHA-256 `11BC3D1EFC7FD027D5215916CF2281521402866FA535E64A181B6227C53D614F`.
