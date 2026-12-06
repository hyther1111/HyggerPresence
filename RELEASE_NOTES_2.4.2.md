# Hygger Presence 2.4.2

**Stability hotfix for rare, silent crashes (`0xc0000005` / `0xc0000374`) plus native crash logging.**

## What's Fixed
- **Thread-safe focus hook bridge:** Replaced the Win32 focus hook's `Signal(object)` with a zero-argument `Signal()` + `queue.SimpleQueue` so Python objects are never marshalled across threads through `shiboken6` from a Win32 ctypes callback (eliminating rare `shiboken6.abi3.dll` `0xc0000005` crashes).
- **Complete 64-bit Win32 `ctypes` prototypes:** Declared explicit 64-bit `argtypes` / `restype` for `SetWinEventHook`, `UnhookWinEvent`, `PeekMessageW`, `TranslateMessage`, `DispatchMessageW`, `CreateMutexW`, `SetWindowPos`, `DwmExtendFrameIntoClientArea`, `RegisterHotKey`, and `OpenProcess` (and stopped mutating global `ctypes.windll` prototypes from worker threads), preventing rare `ntdll.dll` (`0xc0000374`) heap corruption.
- **Native crash logging:** Enabled `faulthandler` writing to `%APPDATA%\HyggerPresence\crash.log` so any unexpected native crash leaves a full thread traceback instead of closing silently.
