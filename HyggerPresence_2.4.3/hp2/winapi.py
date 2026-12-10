"""Hygger Presence 1.0.4 - Windows API layer (no UI, no app state).

ctypes prototypes, the foreground window, idle time, one Toolhelp process
snapshot per scan, parent/ancestor lookups and the "what .exe files live in this
folder" scan. Everything here is process-wide and thread-safe enough for the
app's polling model (values are read/assigned atomically).
"""
import ctypes
import os
import threading
import time
from ctypes import wintypes

from .core import PROCESS_SNAPSHOT_MAX_AGE

# caches shared with the app (imported explicitly by name where needed)
_proc_cache = {"time": 0.0, "rows": [], "parents": {}, "names": {}}
_resolve_cache = {}
_folder_exe_cache = {}
_window_cache = {"time": 0.0, "rows": ()}
_open_files_cache = {}

__all__ = [
    "user32", "kernel32", "LASTINPUTINFO", "PROCESSENTRY32W",
    "foreground_window", "get_foreground_pid", "get_window_pid",
    "window_title", "window_class", "enum_windows",
    "windows_for_pid", "visible_window_titles_for_pid", "process_open_files",
    "get_idle_seconds", "gamepad_idle_seconds", "effective_idle_seconds",
    "snapshot_processes",
    "expire_process_snapshot", "get_parent_map", "get_ancestor_pids", "is_under",
    "folder_exe_names", "wait_for_process_exit",
    "_proc_cache", "_resolve_cache", "_folder_exe_cache", "_window_cache",
]


# ---------- Windows helpers ----------
user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32

class LASTINPUTINFO(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.UINT), ("dwTime", wintypes.DWORD)]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


# 1.0.3: declare prototypes instead of relying on ctypes defaults. With defaults
# every HWND comes back as a signed 32-bit int and DWORD as a signed int, which is
# undefined behaviour on 64-bit Windows: a truncated HWND made
# GetWindowThreadProcessId return pid 0 (= "no foreground window" = Paused), and
# GetTickCount() went negative after ~24.8 days of uptime (Idle never fired).
user32.GetForegroundWindow.restype = wintypes.HWND
user32.GetForegroundWindow.argtypes = []
user32.GetWindowThreadProcessId.restype = wintypes.DWORD
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetLastInputInfo.restype = wintypes.BOOL
user32.GetLastInputInfo.argtypes = [ctypes.POINTER(LASTINPUTINFO)]
kernel32.GetTickCount.restype = wintypes.DWORD
kernel32.GetTickCount.argtypes = []
kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel32.Process32FirstW.restype = wintypes.BOOL
kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32NextW.restype = wintypes.BOOL
kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.CloseHandle.restype = wintypes.BOOL
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel32.WaitForSingleObject.restype = wintypes.DWORD
kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
kernel32.CreateEventW.restype = wintypes.HANDLE
kernel32.CreateEventW.argtypes = [wintypes.LPVOID, wintypes.BOOL, wintypes.BOOL, wintypes.LPCWSTR]
kernel32.SetEvent.restype = wintypes.BOOL
kernel32.SetEvent.argtypes = [wintypes.HANDLE]
kernel32.WaitForMultipleObjects.restype = wintypes.DWORD
kernel32.WaitForMultipleObjects.argtypes = [
    wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE), wintypes.BOOL, wintypes.DWORD,
]

WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.GetWindowTextLengthW.restype = ctypes.c_int
user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
user32.GetWindowTextW.restype = ctypes.c_int
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetClassNameW.restype = ctypes.c_int
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.IsWindowVisible.restype = wintypes.BOOL
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.EnumWindows.restype = wintypes.BOOL
user32.EnumWindows.argtypes = [WNDENUMPROC, wintypes.LPARAM]


def foreground_window():
    """HWND of the current foreground window, or None."""
    try:
        return user32.GetForegroundWindow() or None
    except Exception:
        return None


def window_title(hwnd):
    """Top-level window title string, or '' when empty/unreadable."""
    if not hwnd:
        return ""
    try:
        length = user32.GetWindowTextLengthW(hwnd)
        if length <= 0:
            return ""
        buf = ctypes.create_unicode_buffer(length + 1)
        copied = user32.GetWindowTextW(hwnd, buf, length + 1)
        return buf.value[:copied] if copied > 0 else ""
    except Exception:
        return ""


def window_class(hwnd):
    """Win32 window class name, or '' when unreadable."""
    if not hwnd:
        return ""
    try:
        buf = ctypes.create_unicode_buffer(256)
        copied = user32.GetClassNameW(hwnd, buf, 256)
        return buf.value[:copied] if copied > 0 else ""
    except Exception:
        return ""


def enum_windows(max_age=0.4):
    """[(hwnd, pid, title, class_name, visible)] for titled top-level windows."""
    now = time.monotonic()
    if max_age > 0 and _window_cache["rows"] and (now - _window_cache["time"]) < max_age:
        return _window_cache["rows"]

    rows = []

    def _cb(hwnd, _lparam):
        try:
            title = window_title(hwnd)
            if not title:
                return True
            pid = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            if not pid.value:
                return True
            visible = bool(user32.IsWindowVisible(hwnd))
            klass = window_class(hwnd)
            rows.append((int(hwnd), int(pid.value), title, klass, visible))
        except Exception:
            pass
        return True

    try:
        user32.EnumWindows(WNDENUMPROC(_cb), 0)
    except Exception:
        pass
    frozen = tuple(rows)
    _window_cache["time"] = now
    _window_cache["rows"] = frozen
    return frozen


def windows_for_pid(pid, max_age=0.4):
    """[(hwnd, title, class_name, visible)] for one process."""
    if not pid:
        return []
    target = int(pid)
    return [
        (hwnd, title, klass, visible)
        for hwnd, wpid, title, klass, visible in enum_windows(max_age=max_age)
        if wpid == target
    ]


def visible_window_titles_for_pid(pid, max_age=0.4):
    """[title, ...] for visible top-level windows belonging to `pid`."""
    if not pid:
        return []
    target = int(pid)
    return [
        title
        for _hwnd, wpid, title, _klass, visible in enum_windows(max_age=max_age)
        if wpid == target and visible
    ]


def process_open_files(pid, max_age=0.5):
    """Tuple of open file paths held by `pid`, briefly cached to avoid handle spam."""
    if not pid:
        return ()
    key = int(pid)
    now = time.monotonic()
    hit = _open_files_cache.get(key)
    if max_age > 0 and hit and (now - hit[0]) < max_age:
        return hit[1]
    paths = []
    try:
        import psutil
        for entry in psutil.Process(key).open_files():
            p = getattr(entry, "path", None)
            if p:
                paths.append(p)
    except Exception:
        pass
    frozen = tuple(paths)
    if len(_open_files_cache) > 64:
        _open_files_cache.clear()
    _open_files_cache[key] = (now, frozen)
    return frozen


# ---------- XInput gamepad activity (so controller play is not marked Idle) ----------
class _XINPUT_GAMEPAD(ctypes.Structure):
    _fields_ = [
        ("wButtons", wintypes.WORD),
        ("bLeftTrigger", ctypes.c_ubyte),
        ("bRightTrigger", ctypes.c_ubyte),
        ("sThumbLX", ctypes.c_short),
        ("sThumbLY", ctypes.c_short),
        ("sThumbRX", ctypes.c_short),
        ("sThumbRY", ctypes.c_short),
    ]


class _XINPUT_STATE(ctypes.Structure):
    _fields_ = [
        ("dwPacketNumber", wintypes.DWORD),
        ("Gamepad", _XINPUT_GAMEPAD),
    ]


_XINPUT_STICK_DEADZONE = 3000
_XINPUT_TRIGGER_DEADZONE = 30
_xinput_dll = None
_xinput_loaded = False
_xinput_packets = {}
_xinput_last_activity = None

# Also support DirectInput / HID gamepads via built-in winmm.dll joyGetPosEx
class _JOYINFOEX(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("dwXpos", wintypes.DWORD),
        ("dwYpos", wintypes.DWORD),
        ("dwZpos", wintypes.DWORD),
        ("dwRpos", wintypes.DWORD),
        ("dwUpos", wintypes.DWORD),
        ("dwVpos", wintypes.DWORD),
        ("dwButtons", wintypes.DWORD),
        ("dwButtonNumber", wintypes.DWORD),
        ("dwPOV", wintypes.DWORD),
        ("dwReserved1", wintypes.DWORD),
        ("dwReserved2", wintypes.DWORD),
    ]


_winmm_dll = None
_winmm_loaded = False
_winmm_prev = {}
_winmm_last_probe = 0.0
_winmm_has_device = False
_JOY_RETURNALL = 0xFF
_JOY_AXIS_DEADZONE = 4000


def _load_winmm():
    global _winmm_dll, _winmm_loaded
    if _winmm_loaded:
        return _winmm_dll
    _winmm_loaded = True
    try:
        dll = ctypes.windll.winmm
        dll.joyGetPosEx.restype = wintypes.UINT
        dll.joyGetPosEx.argtypes = [wintypes.UINT, ctypes.POINTER(_JOYINFOEX)]
        _winmm_dll = dll
        return dll
    except Exception:
        return None


def _poll_winmm_active():
    """Return (connected, active_now) for DirectInput/HID controllers via winmm.

    Only probes disconnected slots every 10 s to avoid winmm's ~2 ms/slot HID cost.
    """
    global _winmm_last_probe, _winmm_has_device
    now = time.monotonic()
    if not _winmm_has_device and (now - _winmm_last_probe) < 10.0:
        return False, False
    dll = _load_winmm()
    if dll is None:
        return False, False
    _winmm_last_probe = now
    connected = False
    active = False
    info = _JOYINFOEX()
    info.dwSize = ctypes.sizeof(_JOYINFOEX)
    info.dwFlags = _JOY_RETURNALL
    slots = tuple(_winmm_prev.keys()) if _winmm_has_device else (0, 1, 2, 3)
    for slot in slots:
        try:
            res = dll.joyGetPosEx(slot, ctypes.byref(info))
        except Exception:
            continue
        if res != 0:
            _winmm_prev.pop(slot, None)
            continue
        connected = True
        sig = (
            int(info.dwButtons),
            int(info.dwPOV),
            int(info.dwXpos) // _JOY_AXIS_DEADZONE,
            int(info.dwYpos) // _JOY_AXIS_DEADZONE,
            int(info.dwZpos) // _JOY_AXIS_DEADZONE,
            int(info.dwRpos) // _JOY_AXIS_DEADZONE,
        )
        prev = _winmm_prev.get(slot)
        _winmm_prev[slot] = sig
        if info.dwButtons or (prev is not None and prev != sig):
            active = True
    _winmm_has_device = connected
    return connected, active


def _load_xinput():
    global _xinput_dll, _xinput_loaded
    if _xinput_loaded:
        return _xinput_dll
    _xinput_loaded = True
    for dll_name in ("xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"):
        try:
            dll = ctypes.windll.LoadLibrary(dll_name)
            dll.XInputGetState.restype = wintypes.DWORD
            dll.XInputGetState.argtypes = [wintypes.DWORD, ctypes.POINTER(_XINPUT_STATE)]
            _xinput_dll = dll
            return dll
        except Exception:
            continue
    return None


def _gamepad_is_active(gp):
    if gp.wButtons:
        return True
    if gp.bLeftTrigger > _XINPUT_TRIGGER_DEADZONE or gp.bRightTrigger > _XINPUT_TRIGGER_DEADZONE:
        return True
    if (abs(gp.sThumbLX) > _XINPUT_STICK_DEADZONE
            or abs(gp.sThumbLY) > _XINPUT_STICK_DEADZONE
            or abs(gp.sThumbRX) > _XINPUT_STICK_DEADZONE
            or abs(gp.sThumbRY) > _XINPUT_STICK_DEADZONE):
        return True
    return False


def gamepad_idle_seconds():
    """Seconds since last XInput or DirectInput/HID controller activity, or None if none connected."""
    global _xinput_last_activity
    dll = _load_xinput()
    now = time.monotonic()
    connected = False
    active_now = False
    if dll is not None:
        state = _XINPUT_STATE()
        for slot in range(4):
            try:
                res = dll.XInputGetState(slot, ctypes.byref(state))
            except Exception:
                continue
            if res != 0:
                _xinput_packets.pop(slot, None)
                continue
            connected = True
            pkt = int(state.dwPacketNumber)
            prev = _xinput_packets.get(slot)
            _xinput_packets[slot] = pkt
            if _gamepad_is_active(state.Gamepad) or (prev is not None and prev != pkt):
                active_now = True
    if not connected:
        w_conn, w_act = _poll_winmm_active()
        connected = connected or w_conn
        active_now = active_now or w_act
    if not connected:
        return None
    if active_now:
        _xinput_last_activity = now
        return 0.0
    if _xinput_last_activity is None:
        return 3600.0
    return max(0.0, now - _xinput_last_activity)


def effective_idle_seconds():
    """Minimum of keyboard/mouse idle and XInput gamepad idle."""
    kb = float(get_idle_seconds())
    pad = gamepad_idle_seconds()
    if pad is None:
        return kb
    return min(kb, float(pad))


def get_foreground_pid(retries=3, delay=0.01):
    """PID owning the foreground window, or None.

    Games report "no foreground window" for a moment while switching in/out of
    fullscreen (and while UAC / the lock screen / another virtual desktop owns
    the input), so sample a few times before giving up. 1.0.2 treated a single
    failed sample as "Paused", which is how a game could look permanently paused.
    """
    for attempt in range(max(1, retries)):
        try:
            hwnd = user32.GetForegroundWindow()
        except Exception:
            hwnd = None
        if hwnd:
            pid = wintypes.DWORD()
            try:
                user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            except Exception:
                pid.value = 0
            if pid.value:
                return pid.value
        if attempt + 1 < retries:
            time.sleep(delay)
    return None


def get_window_pid(hwnd):
    """PID that owns a window handle, or None.

    The window-show hook hands us an HWND; this turns it into the process that
    created it so the engine can tell a game window from any other popup.
    """
    if not hwnd:
        return None
    pid = wintypes.DWORD()
    try:
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    except Exception:
        return None
    return pid.value or None


def get_idle_seconds():
    """Seconds since last keyboard/mouse input (OS API — no input hooks)."""
    lii = LASTINPUTINFO()
    lii.cbSize = ctypes.sizeof(LASTINPUTINFO)
    try:
        if not user32.GetLastInputInfo(ctypes.byref(lii)):
            return 0.0
        # Both are 32-bit tick counters: mask to unsigned and use the wrap-around
        # difference, so a tick value with bit 31 set never yields a negative
        # (which would silently disable the Idle state).
        tick = kernel32.GetTickCount() & 0xFFFFFFFF
        last = lii.dwTime & 0xFFFFFFFF
        return ((tick - last) & 0xFFFFFFFF) / 1000.0
    except Exception:
        return 0.0





def snapshot_processes(max_age=PROCESS_SNAPSHOT_MAX_AGE):
    """[(pid, ppid, name_lower)] for every process, from ONE Toolhelp pass.

    This is the CPU fix. psutil.process_iter(["pid","name","exe"]) opens a handle
    for *every* process (≈300 OpenProcess + 2 queries each) and the old code then
    ran Path.resolve() on each result, every 3 s — that burst is what showed up as
    a 1–2 % spike. Toolhelp returns pid/ppid/name for the whole system in a single
    call, needs no handles, and also works for elevated games where psutil gets
    AccessDenied. Exe paths (the only expensive lookup left) are now fetched only
    for processes whose name could belong to the library.

    Cached for `max_age` seconds; focus events shorten it (see the hook).
    """
    now = time.monotonic()
    if _proc_cache["rows"] and (now - _proc_cache["time"]) < max_age:
        return _proc_cache["rows"]

    rows, parents, names = [], {}, {}
    TH32CS_SNAPPROCESS = 0x00000002
    INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if not snap or snap == INVALID_HANDLE_VALUE:
        return _proc_cache["rows"]
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        ok = kernel32.Process32FirstW(snap, ctypes.byref(entry))
        while ok:
            pid = int(entry.th32ProcessID)
            if pid:
                ppid = int(entry.th32ParentProcessID)
                name = (entry.szExeFile or "").lower()
                rows.append((pid, ppid, name))
                parents[pid] = ppid
                names[pid] = name
            ok = kernel32.Process32NextW(snap, ctypes.byref(entry))
    except Exception:
        pass
    finally:
        try:
            kernel32.CloseHandle(snap)
        except Exception:
            pass

    if rows:
        _proc_cache.update({"time": now, "rows": rows, "parents": parents, "names": names})
    return _proc_cache["rows"]


def expire_process_snapshot(min_age=2.0):
    """Force the next snapshot to re-enumerate (used by callers that need fresh
    data right now). NOT called on every focus event: a Toolhelp pass over ~300
    processes costs several ms, and pids + parent map already come from the same
    snapshot, so a focus-only refresh buys nothing but a CPU spike.
    """
    if (time.monotonic() - _proc_cache["time"]) >= min_age:
        _proc_cache["time"] = 0.0


def get_parent_map(max_age=PROCESS_SNAPSHOT_MAX_AGE):
    """{pid: ppid} — same snapshot data, no extra syscall."""
    snapshot_processes(max_age)
    return _proc_cache["parents"]


def get_ancestor_pids(pid, max_depth=12):
    """[parent, grandparent, ...] of pid — the task-manager tree, upwards."""
    parents = get_parent_map()
    out = []
    seen = {pid}
    cur = pid
    for _ in range(max_depth):
        nxt = parents.get(cur)
        if not nxt or nxt == cur or nxt in seen:
            break
        out.append(nxt)
        seen.add(nxt)
        cur = nxt
    return out


def is_under(path, folder, max_depth=2):
    """True when `path` is inside `folder` (0 = same folder, 1 = bin\\, ...)."""
    if not path or not folder:
        return False
    try:
        p = str(path).lower().rstrip("\\/")
        f = str(folder).lower().rstrip("\\/")
    except Exception:
        return False
    if not f or not p.startswith(f + os.sep):
        return False
    return p[len(f) + 1:].count(os.sep) <= max_depth





def folder_exe_names(folder, max_depth=2, limit=400, max_age=600.0):
    """Lowercased names of the .exe files inside `folder` (and a couple of subdirs).

    1.0.3: this is what lets the app work without the user knowing about
    "process_names". A game very often starts a *differently named* executable
    from its own directory (patched exe, bundled engine, SiglusEngine.exe...);
    that is exactly when detection used to fail and people blamed the app.

    Cached per folder, invalidated by the folder's mtime or after `max_age`.
    """
    if not folder:
        return frozenset()
    key = str(folder).lower()
    now = time.monotonic()
    try:
        mtime = os.stat(folder).st_mtime
    except Exception:
        return frozenset()
    hit = _folder_exe_cache.get(key)
    if hit and hit[0] == mtime and (now - hit[1]) < max_age:
        return hit[2]

    names = set()

    def scan(directory, depth):
        if depth > max_depth or len(names) >= limit:
            return
        try:
            with os.scandir(directory) as entries:
                for entry in entries:
                    try:
                        if entry.is_file():
                            if entry.name.lower().endswith(".exe"):
                                names.add(entry.name.lower())
                        elif entry.is_dir() and depth < max_depth:
                            scan(entry.path, depth + 1)
                    except Exception:
                        continue
        except Exception:
            pass

    scan(str(folder), 0)
    result = frozenset(names)
    _folder_exe_cache[key] = (mtime, now, result)
    return result

def wait_for_process_exit(pid, callback, timeout=None):
    """Call `callback()` the moment `pid` exits - no polling, no CPU.

    Opening with SYNCHRONIZE and blocking in WaitForMultipleObjects (against
    the process handle + a manual-reset cancel event) costs one sleeping thread
    and lets `cancel()` wake and terminate the waiter immediately with zero
    leaked threads or handles.
    """
    SYNCHRONIZE = 0x00100000
    INFINITE = 0xFFFFFFFF
    WAIT_OBJECT_0 = 0x00000000
    handle = kernel32.OpenProcess(SYNCHRONIZE, False, int(pid))
    if not handle:
        return None
    cancel_event = kernel32.CreateEventW(None, True, False, None)
    if not cancel_event:
        try:
            kernel32.CloseHandle(handle)
        except Exception:
            pass
        return None
    ms = INFINITE if timeout is None else int(timeout * 1000)
    lock = threading.Lock()
    state = {"cancelled": False, "closed": False}

    def waiter():
        wait_res = None
        try:
            handles = (wintypes.HANDLE * 2)(handle, cancel_event)
            wait_res = kernel32.WaitForMultipleObjects(2, handles, False, ms)
        except Exception:
            pass
        finally:
            with lock:
                state["closed"] = True
                try:
                    kernel32.CloseHandle(handle)
                except Exception:
                    pass
                try:
                    kernel32.CloseHandle(cancel_event)
                except Exception:
                    pass
        if state["cancelled"] or wait_res != WAIT_OBJECT_0:
            return
        try:
            callback()
        except Exception:
            pass

    def cancel():
        with lock:
            state["cancelled"] = True
            if not state["closed"]:
                try:
                    kernel32.SetEvent(cancel_event)
                except Exception:
                    pass

    thread = threading.Thread(target=waiter, daemon=True, name="proc-exit-wait")
    thread.cancel = cancel
    thread.start()
    return thread
