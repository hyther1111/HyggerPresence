# Hygger Presence 2.4.2

**Stability hotfix (`0xc0000005` / `0xc0000374` + `crash.log`), Material 3 Expressive themes, customizable chart colors, and Eden (Nintendo Switch) emulator support.**

## What's New
- **Material 3 Expressive themes & Accent color picker:** Moved theme selection to **Settings → General → Theme** (`Dark`, `Light`, `Material 3 Expressive (Dark)`, `Material 3 Expressive (Light)`) with dynamic accent seed presets and a custom color picker, while keeping Classic Dark/Light intact.
- **Customizable Statistics chart colors:** Added a **Colors** selector (`Fixed per game` vs `By date order`) and per-game custom chart colors (clickable from the chart legend or inside per-game **Sessions**) with a modern themed color picker dialog.
- **Eden (Nintendo Switch) emulator support:** Added zero-false-positive detection and 1-click **Detect** / **Start** (`eden.exe -g <rom>`) for both **Eden Nightly** and **Eden Master** (portable `user/log/eden_log.txt` and `%APPDATA%\eden\log\eden_log.txt`).
- **Native crash logging:** Enabled `faulthandler` writing to `%APPDATA%\HyggerPresence\crash.log` so any unexpected native crash leaves a full thread traceback.

## What's Fixed
- **Thread-safe focus hook bridge:** Replaced the Win32 focus hook's `Signal(object)` with a zero-argument `Signal()` + `queue.SimpleQueue`, eliminating rare `shiboken6.abi3.dll` (`0xc0000005`) crashes.
- **Complete 64-bit Win32 `ctypes` prototypes:** Declared explicit 64-bit `argtypes` / `restype` across Win32 hook, process, window-frame, DWM, and hotkey calls, preventing rare `ntdll.dll` (`0xc0000374`) heap corruption.
- **UI & window polish:** Removed dotted white focus outlines, fixed 1 px fractional-DPI ghost lines in the sidebar and cover grid, fixed `Idle after` spinbox left text margin, tightened M3E toolbar buttons to prevent clipping, tucked the resize grip into the status bar, and widened window edge/corner resize hit zones.
