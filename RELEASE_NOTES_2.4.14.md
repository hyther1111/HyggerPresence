## What’s new in 2.4.14

- **Hardened Windows stability & crash diagnostics**:
  - Fixed Windows overlapped named-pipe `WriteFile` / `ReadFile` calls in Discord Rich Presence IPC to strictly follow Win32 overlapped I/O rules (`lpNumberOfBytes* = NULL` + `GetOverlappedResult` for both completion and cancellation draining).
  - Eliminated heavy heap allocation churn during translation lookups by sharing cached locale tables via `Arc` instead of cloning the full ~1,350-entry dictionary on every `tr()` call.
  - Deduplicated system tray icon and tooltip refreshes so Win32 `CreateIcon` and synchronous `Shell_NotifyIconW` calls only run when the badge or tooltip actually changes, preventing long-session tray/UI hangs.
  - Added a zero-heap-allocation Windows native exception filter (`SetUnhandledExceptionFilter`) so native crashes (`0xC0000005`, etc.) now also record the exception code and `module+offset` in `%APPDATA%\HyggerPresence\crash.log`.
- **Statistics UI cleanup**: Removed the duplicate **All time** button next to the **Range** dropdown (which already contains **All time**).

## Windows x64

Download the standalone `HyggerPresence.exe`.

## SHA-256

```text
069B6CAF92D757BF0D7517ACF36277A61D0E035D8B4C412662A9A7556B3B555D  HyggerPresence.exe
```
