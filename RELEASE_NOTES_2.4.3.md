# Hygger Presence 2.4.3

**Stability & UI polish hotfix addressing the crash on game close (`0xc0000374`), cross-thread `eventFilter` access violation, and the 1 px fractional-DPI cover-grid scroll sliver.**

## What's Fixed
- **Eliminated `proc-exit-wait` thread leak & game-close crash (`0xc0000374`):**
  - Upgraded `wait_for_process_exit()` to use `WaitForMultipleObjects` with a Win32 `CreateEventW` cancel handle so cancelled waiters exit immediately instead of accumulating zombie threads.
  - Deduplicated `_arm_exit_watch()` by `min(pids)` and moved all exit-handling work off the background waiter thread onto the main GUI thread via `_FocusBridge`.
- **Eliminated cross-thread `eventFilter` crash (`0xc0000005`):**
  - Guarded `DarkDialogFilter` and `i18n._ShowFilter` so Qt background threads never run Python `eventFilter` code.
  - Added explicit 64-bit ctypes prototypes for `DwmSetWindowAttribute` and avoided triggering `winId()` during `QEvent.Polish`.
- **Fixed 1 px fractional-DPI sliver below Library cover cards:**
  - Added `_CleanScrollArea` to repaint the 2 px outer viewport seam on scroll, preventing 1-physical-pixel stale bit-blit lines at 125% / 150% Windows scaling.
