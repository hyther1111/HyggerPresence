#!/usr/bin/env python3
"""Hygger Presence 2.4.0 - Qt UI.

    python main.py

Needs: PySide6, pypresence, psutil, requests, Pillow (the engine reuses the
detection code from the 1.x package, which lives next to this folder).
"""
import faulthandler
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

_CRASH_LOG_HANDLE = None


def _enable_crash_log():
    """Write native C/Qt crash tracebacks to %APPDATA%\\HyggerPresence\\crash.log."""
    global _CRASH_LOG_HANDLE
    try:
        from hp2.core import APP_DIR
        APP_DIR.mkdir(parents=True, exist_ok=True)
        _CRASH_LOG_HANDLE = open(APP_DIR / "crash.log", "a", encoding="utf-8", errors="replace")
        faulthandler.enable(file=_CRASH_LOG_HANDLE, all_threads=True)
    except Exception:
        pass


_enable_crash_log()

from PySide6.QtWidgets import QApplication          # noqa: E402

from hp2 import i18n                                # noqa: E402
from hp2.ui import Application, MainWindow          # noqa: E402


def _claim_single_instance():
    """Only one copy of the app may run. Returns a handle that must stay alive."""
    if os.name != "nt":
        return None
    import ctypes
    from ctypes import wintypes
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateMutexW.restype = wintypes.HANDLE
    kernel32.CreateMutexW.argtypes = [wintypes.LPVOID, wintypes.BOOL, wintypes.LPCWSTR]
    kernel32.CloseHandle.restype = wintypes.BOOL
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel32.CreateMutexW(None, False, "Local\\HyggerPresence_SingleInstance")
    if not handle:
        return None
    if ctypes.get_last_error() == 183:          # ERROR_ALREADY_EXISTS
        kernel32.CloseHandle(handle)
        return "exists"
    return handle


def _wake_running_copy():
    """Ask the running copy to show its window. -> True when it was told.

    Restoring the window from the outside (ShowWindow on a window that Qt has
    hidden) left an empty dark frame on screen, so the running process is asked
    to restore itself instead.
    """
    if os.name != "nt":
        return False
    try:
        from hp2 import winframe
        if winframe.notify_running_copy():
            return True
    except Exception:
        pass
    try:
        import ctypes
        from ctypes import wintypes
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        user32.FindWindowW.restype = wintypes.HWND
        user32.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
        user32.ShowWindow.restype = wintypes.BOOL
        user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
        user32.SetForegroundWindow.restype = wintypes.BOOL
        user32.SetForegroundWindow.argtypes = [wintypes.HWND]
        hwnd = user32.FindWindowW(None, "Hygger Presence")
        if hwnd:
            user32.ShowWindow(hwnd, 9)      # SW_RESTORE
            user32.SetForegroundWindow(hwnd)
            return True
    except Exception:
        pass
    return False


def main():
    instance = _claim_single_instance()
    if instance == "exists":
        # another copy owns the mutex: bring it to the front and quit quietly
        _wake_running_copy()
        return 0
    app = QApplication(sys.argv)
    app.setApplicationName("Hygger Presence")
    application = Application()
    i18n.install(app)
    window = MainWindow(application)
    application.window = window
    i18n.apply_language(application.config.get("language") or "en", root=window)
    window.settings_page._retranslate_tabs()
    window.refresh_language()
    app.aboutToQuit.connect(application.shutdown)
    window.show()
    if "--tray" in sys.argv or "--minimized" in sys.argv:
        window.hide()
    global _INSTANCE
    _INSTANCE = instance
    code = app.exec()
    # a stuck Discord call must never keep the process alive
    os._exit(code if isinstance(code, int) else 0)


if __name__ == "__main__":
    sys.exit(main())
