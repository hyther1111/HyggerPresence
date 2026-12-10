"""Hygger Presence - Emulator detection helpers (Vita3K, Ryujinx, & Eden).

Design principles to prevent false detections:
  1. Never match an emulator just because its .exe is running.
  2. Never fall back to a "single game in library" guess on menu screens.
  3. Match each emulator strictly by an unambiguous per-game Title ID:
     - Vita3K: 9-char PS Vita Title ID (e.g. PCSG00181) in a visible game window title.
     - Ryujinx: 16-hex Switch Title ID (e.g. 0100CA7025EB0000) via Ryujinx's
       active log lifecycle (falling back to open ROM / cache handles).
     - Eden (nightly & master): 16-hex Switch Title ID via Eden's active
       `eden_log.txt` lifecycle (`Booting game:` / `Core ... Load: Loading`),
       never triggering on main menu or patch/config reads.
"""
from pathlib import Path
import os
import re

# Known emulator executables (lowercased) -> canonical emulator key.
# Keeping this registry prevents plain PC entries pointing at an emulator .exe
# from ever triggering bare-exe false positives.
EMULATOR_EXES = {
    "vita3k.exe": "vita3k",
    "ryujinx.exe": "ryujinx",
    "ryujinx.console.exe": "ryujinx",
    "ryujinx-canary.exe": "ryujinx",
    "ryujinx.canary.exe": "ryujinx",
    "ryubing.exe": "ryujinx",
    "eden.exe": "eden",
    "eden-cli.exe": "eden",
}

EMULATOR_LABELS = {
    "vita3k": "Vita3K",
    "ryujinx": "Ryujinx",
    "eden": "Eden",
}

# PS Vita Title ID: 4 ASCII uppercase letters followed by 5 digits
# (e.g. PCSG00181, PCSE00400, PCSH00001, VLJM35001, NPJB00001).
_VITA_TITLE_ID_RE = re.compile(r"^[A-Z]{4}\d{5}$")
_VITA_WINDOW_ID_RE = re.compile(r"\(\s*([A-Z]{4}\d{5})\s*\)")

# Nintendo Switch Title ID: 16 hex chars (usually starting with 0100, e.g. 0100CA7025EB0000).
_SWITCH_TITLE_ID_RE = re.compile(r"^[0-9A-F]{16}$")
_SWITCH_ANY_ID_RE = re.compile(r"(?<![0-9A-Fa-f])(01[0-9A-Fa-f]{14})(?![0-9A-Fa-f])")
_RYU_CACHE_ID_RE = re.compile(r"[/\\]games[/\\]([0-9A-Fa-f]{16})[/\\]", re.I)
_RYU_LOG_LOADED_RE = re.compile(
    r"Application Loaded:\s*(.+?)\s+v[^\s\[]+\s+\[([0-9A-Fa-f]{16})\]",
    re.I,
)
_RYU_LOG_IDENTITY_RE = re.compile(
    r"Process identity:.*\bapplication=([0-9A-Fa-f]{16})\b",
    re.I,
)
_RYU_LOG_STOP_MARKERS = (
    "application reloadconfig:",
    "servicenv close: closing channel",
    "gpu : flushing threaded commands",
    "unhandled exception caught:",
)
_RYU_LOG_PAUSE_MARKER = "emulation was paused."
_RYU_LOG_RESUME_MARKER = "emulation was resumed."

RYUJINX_ROM_EXTENSIONS = frozenset((".nsp", ".xci", ".nsz", ".xcz", ".nro"))

# Internal/chrome window titles that must never be treated as a running game.
_IGNORED_WINDOW_PARTS = (
    "__wgldummywindowfodder",
    "_q_titlebar",
    "qtrayiconmessagewindow",
    "msctfime",
    "default ime",
    "gdi+ window",
    ".net-broadcasteventwindow",
    "temp window",
)


def emulator_key_from_exe(exe_path_or_name):
    """Return canonical emulator key ('vita3k' / 'ryujinx') for an exe path/name, or ''."""
    raw = (str(exe_path_or_name or "")).strip()
    if not raw:
        return ""
    name = Path(raw).name.lower()
    if name in EMULATOR_EXES:
        return EMULATOR_EXES[name]
    # Handle versioned Ryujinx / Ryubing builds (e.g. Ryujinx_1.4.4.exe, Ryubing-Canary.exe)
    if (name.startswith("ryujinx") or name.startswith("ryubing")) and name.endswith(".exe"):
        return "ryujinx"
    # Handle versioned Eden nightly/master builds (e.g. eden-nightly.exe, eden-master.exe)
    # while ignoring helper tools like eden-updater.exe / eden-room.exe.
    if name.startswith("eden") and name.endswith(".exe"):
        if "updater" not in name and "room" not in name:
            return "eden"
    return ""


def emulator_label(key):
    """Human-readable emulator name (e.g. 'Vita3K', 'Ryujinx'), or ''."""
    return EMULATOR_LABELS.get((key or "").strip().lower(), "")


def is_known_emulator_exe(exe_path_or_name):
    """True when the exe path/name is a supported emulator executable."""
    return bool(emulator_key_from_exe(exe_path_or_name))


def normalize_vita3k_title_id(raw):
    """Normalize a PS Vita Title ID (e.g. 'pcsg00181' -> 'PCSG00181'), or '' if invalid."""
    text = (str(raw or "")).strip().upper()
    if not text:
        return ""
    if _VITA_TITLE_ID_RE.match(text):
        return text
    m = _VITA_WINDOW_ID_RE.search(text)
    if m:
        return m.group(1)
    return ""


def normalize_ryujinx_title_id(raw):
    """Normalize a 16-hex Switch Title ID (e.g. '0100ca7025eb0000' -> '0100CA7025EB0000'), or ''."""
    text = (str(raw or "")).strip().upper()
    if not text:
        return ""
    if _SWITCH_TITLE_ID_RE.match(text):
        return text
    m = _SWITCH_ANY_ID_RE.search(text)
    if m:
        return m.group(1).upper()
    return ""


def normalize_title_id(emu_key, raw):
    """Normalize a Title ID for the given emulator key ('vita3k', 'ryujinx', or 'eden')."""
    key = (emu_key or "").strip().lower()
    if key == "vita3k":
        return normalize_vita3k_title_id(raw)
    if key in ("ryujinx", "eden"):
        return normalize_ryujinx_title_id(raw)
    return ""


def is_valid_vita3k_title_id(raw):
    return bool(normalize_vita3k_title_id(raw))


def is_emulator_entry(game):
    """True when `game` is explicitly configured as an emulator entry."""
    if not isinstance(game, dict):
        return False
    if (game.get("emulator") or "").strip():
        return True
    if (game.get("emulator_title_id") or "").strip():
        return True
    return False


def entry_emulator_key(game):
    """Canonical emulator key for a library entry (from explicit field or exe)."""
    if not isinstance(game, dict):
        return ""
    explicit = (game.get("emulator") or "").strip().lower()
    if explicit:
        return explicit
    return emulator_key_from_exe(game.get("exe") or "")


# ---------------- Vita3K ----------------
def parse_vita3k_window_title(window_title):
    """Parse a Vita3K top-level window title.

    When a game is running, Vita3K titles the game window:
        神次元アイドル ネプテューヌPP (PCSG00181) | Vulkan | 61 FPS (17 ms) | 960x544 | Bilinear
    or (without perf overlay):
        神次元アイドル ネプテューヌPP (PCSG00181)

    Menu / launcher / loading windows do NOT contain a '(XXXX00000)' Title ID and return None.
    Returns {"title_id": "PCSG00181", "game_title": "..."} or None.
    """
    raw = (window_title or "").strip()
    if not raw:
        return None
    low = raw.casefold()
    if any(part in low for part in _IGNORED_WINDOW_PARTS):
        return None

    m = _VITA_WINDOW_ID_RE.search(raw)
    if not m:
        return None

    title_id = m.group(1).upper()
    before = raw[:m.start()].strip()
    if "|" in before:
        parts = [p.strip() for p in before.split("|") if p.strip()]
        if parts and parts[0].casefold().startswith("vita3k"):
            parts = parts[1:]
        before = parts[-1] if parts else ""

    return {
        "title_id": title_id,
        "game_title": before,
    }


def match_vita3k_game(game, visible_titles):
    """Check whether `game` matches any visible Vita3K game window title.

    Returns (score, matched_info_dict) or (0, None).
    Only matches by exact normalized PS Vita Title ID (score=100).
    """
    wanted_id = normalize_vita3k_title_id(game.get("emulator_title_id") or "")
    if not wanted_id:
        return 0, None
    for title in visible_titles or ():
        parsed = parse_vita3k_window_title(title)
        if parsed and parsed["title_id"] == wanted_id:
            return 100, parsed
    return 0, None


# ---------------- Ryujinx / Ryubing ----------------
_ryu_log_cache = {}  # pid -> {"create_time": float, "log_path": str, "offset": int, "state": dict}


def _new_ryu_state():
    return {"running": False, "paused": False, "title_id": "", "game_title": ""}


def update_ryujinx_log_state(state, log_text):
    """Incrementally advance a Ryujinx/Ryubing lifecycle state dict with new log lines."""
    if not log_text:
        return state
    for line in log_text.splitlines():
        m = _RYU_LOG_LOADED_RE.search(line)
        if m:
            name = (m.group(1) or "").strip()
            if name.casefold() == "<unknown name>":
                name = ""
            state["running"] = True
            state["paused"] = False
            state["title_id"] = m.group(2).upper()
            state["game_title"] = name
            continue
        m2 = _RYU_LOG_IDENTITY_RE.search(line)
        if m2:
            tid = m2.group(1).upper()
            state["running"] = True
            state["paused"] = False
            if tid != state["title_id"]:
                state["title_id"] = tid
                state["game_title"] = ""
            continue
        low = line.casefold()
        if any(marker in low for marker in _RYU_LOG_STOP_MARKERS):
            state["running"] = False
            state["paused"] = False
            state["title_id"] = ""
            state["game_title"] = ""
            continue
        if state["running"]:
            if _RYU_LOG_PAUSE_MARKER in low:
                state["paused"] = True
            elif _RYU_LOG_RESUME_MARKER in low:
                state["paused"] = False
    return state


def parse_ryujinx_log_state(log_text):
    """Parse full emulation lifecycle state from a Ryujinx/Ryubing log file."""
    return update_ryujinx_log_state(_new_ryu_state(), log_text)


def _find_ryujinx_log_path(exe_path, create_time):
    """Locate the active Ryujinx/Ryubing log file via os.scandir (~0.05 ms, no open_files())."""
    dirs = []
    if exe_path:
        try:
            exe_dir = Path(exe_path).parent
            dirs.append(exe_dir / "portable" / "Logs")
            dirs.append(exe_dir / "Logs")
        except Exception:
            pass
    appdata = os.environ.get("APPDATA")
    if appdata:
        dirs.append(Path(appdata) / "Ryujinx" / "Logs")

    best_path = ""
    best_mtime = -1.0
    min_mtime = float(create_time or 0.0) - 5.0
    for d in dirs:
        try:
            if not d.is_dir():
                continue
            with os.scandir(str(d)) as it:
                for entry in it:
                    if not entry.is_file() or not entry.name.lower().endswith(".log"):
                        continue
                    try:
                        mt = entry.stat().st_mtime
                    except OSError:
                        continue
                    if mt >= min_mtime and mt > best_mtime:
                        best_mtime = mt
                        best_path = entry.path
        except OSError:
            continue
    return best_path


def inspect_ryujinx_pid(pid, exe_path="", create_time=None):
    """Fast (~0.02 ms) incremental log-based inspection of a running Ryujinx/Ryubing pid.

    Avoids psutil.Process.open_files() (~76 ms on Windows) completely during polling.
    Returns {"title_id", "game_title", "paused"} when a game is running, or None.
    """
    if not pid:
        return None
    key = int(pid)
    if create_time is None:
        try:
            import psutil
            proc = psutil.Process(key)
            create_time = proc.create_time()
            if not exe_path:
                exe_path = proc.exe()
        except Exception:
            return None

    cached = _ryu_log_cache.get(key)
    if cached is None or abs(cached["create_time"] - create_time) > 1.0:
        log_path = _find_ryujinx_log_path(exe_path, create_time)
        cached = {
            "create_time": create_time,
            "log_path": log_path,
            "offset": 0,
            "state": _new_ryu_state(),
        }
        if len(_ryu_log_cache) > 16:
            _ryu_log_cache.clear()
        _ryu_log_cache[key] = cached
    elif not cached["log_path"]:
        cached["log_path"] = _find_ryujinx_log_path(exe_path, create_time)

    log_path = cached["log_path"]
    if not log_path:
        return None

    try:
        size = os.stat(log_path).st_size
    except OSError:
        cached["log_path"] = ""
        cached["offset"] = 0
        cached["state"] = _new_ryu_state()
        return None

    if size < cached["offset"]:
        cached["offset"] = 0
        cached["state"] = _new_ryu_state()

    if size > cached["offset"]:
        try:
            with open(log_path, "rb") as fh:
                # Cap initial read to last 512 KB if jumping into a huge pre-existing log
                if cached["offset"] == 0 and size > 524288:
                    fh.seek(size - 524288)
                else:
                    fh.seek(cached["offset"])
                chunk = fh.read()
                cached["offset"] = fh.tell()
            if chunk:
                update_ryujinx_log_state(cached["state"], chunk.decode("utf-8", errors="replace"))
        except OSError:
            pass

    st = cached["state"]
    if not st["running"] or not st["title_id"]:
        return None
    return {
        "title_id": st["title_id"],
        "game_title": st["game_title"],
        "paused": bool(st["paused"]),
    }


def match_ryujinx_pid(game, pid, exe_path="", create_time=None):
    """Match a Ryujinx/Ryubing library entry against a running pid using the fast log reader."""
    wanted_id = normalize_ryujinx_title_id(game.get("emulator_title_id") or "")
    if not wanted_id:
        return 0, None
    info = inspect_ryujinx_pid(pid, exe_path=exe_path, create_time=create_time)
    if info and info["title_id"] == wanted_id:
        return 100, info
    return 0, None


def parse_ryujinx_log_text(log_text):
    """Extract the currently running game's Title ID and name from Ryujinx log text, or None."""
    st = parse_ryujinx_log_state(log_text)
    if not st["running"] or not st["title_id"]:
        return None
    return {
        "title_id": st["title_id"],
        "game_title": st["game_title"],
        "paused": st["paused"],
    }


def _read_ryujinx_log(log_path):
    """Read a Ryujinx log file safely (even while Ryujinx is actively writing it)."""
    try:
        # Read at most the last 512 KB to stay fast on long sessions
        size = Path(log_path).stat().st_size
        with open(log_path, "rb") as fh:
            if size > 524288:
                fh.seek(size - 524288)
            raw = fh.read()
        return raw.decode("utf-8", errors="replace")
    except Exception:
        return ""


def _clean_rom_title(rom_path):
    """Best-effort clean game title from a Switch ROM filename."""
    stem = Path(rom_path).stem
    # Strip bracketed tags like [0100F3B01A76C000][1.0.0][0][15.0.1] and (USA)
    cleaned = re.sub(r"\s*[\[\(][^\]\)]*[\]\)]\s*", " ", stem).strip(" -_.")
    # If filename was just the Title ID (e.g. 0100ca7025eb0000.nsp), return ""
    if _SWITCH_TITLE_ID_RE.match(cleaned.upper()):
        return ""
    return cleaned


def inspect_ryujinx_open_files(open_paths):
    """Inspect open file handles of a running Ryujinx / Ryubing process.

    When Ryujinx has its active log file open (default in Ryujinx & Ryubing),
    the log state machine is authoritative:
      - At the main menu (before launch): running=False -> returns None.
      - After Action > Stop Emulation: ReloadConfig / ServiceNv Close sets
        running=False -> returns None immediately, even if .NET GC hasn't
        released the .nsp or cache file handle yet!
      - While a game is running: returns {"title_id", "game_title", "rom_path", "paused"}.

    If file logging is disabled (no open .log handle), falls back to checking
    open per-game cache (`games/<title_id>/`) or ROM (`.nsp`/`.xci`) handles.
    """
    cache_title_id = ""
    rom_path = ""
    rom_title_id = ""
    log_path = ""

    for raw in open_paths or ():
        path = str(raw or "").strip()
        if not path:
            continue
        low = path.lower()
        if low.endswith(".log") and ("\\logs\\" in low or "/logs/" in low):
            log_path = path
            continue
        m_cache = _RYU_CACHE_ID_RE.search(path)
        if m_cache:
            tid = m_cache.group(1).upper()
            # Ignore system applet IDs (010000000000xxxx)
            if not tid.startswith("010000000000"):
                cache_title_id = tid
            continue
        ext = Path(path).suffix.lower()
        if ext in RYUJINX_ROM_EXTENSIONS:
            if "\\registered\\" in low or "/registered/" in low:
                continue
            rom_path = path
            m_rom = _SWITCH_ANY_ID_RE.search(Path(path).name)
            if m_rom:
                rom_title_id = m_rom.group(1).upper()

    if log_path:
        log_state = parse_ryujinx_log_state(_read_ryujinx_log(log_path))
        if not log_state["running"] or not log_state["title_id"]:
            return None
        title_id = log_state["title_id"]
        game_title = log_state["game_title"] or (_clean_rom_title(rom_path) if rom_path else "")
        return {
            "title_id": title_id,
            "game_title": game_title,
            "rom_path": rom_path,
            "paused": bool(log_state["paused"]),
        }

    # Fallback when file logging is disabled: require an open game cache or ROM handle.
    if not cache_title_id and not rom_path:
        return None

    title_id = cache_title_id or rom_title_id
    if not title_id:
        return None

    return {
        "title_id": title_id,
        "game_title": _clean_rom_title(rom_path) if rom_path else "",
        "rom_path": rom_path,
        "paused": False,
    }


def match_ryujinx_game(game, open_paths):
    """Check whether `game` matches a running Ryujinx process's open handles.

    Returns (score, matched_info_dict) or (0, None).
    Only matches by exact normalized 16-hex Switch Title ID (score=100).
    """
    wanted_id = normalize_ryujinx_title_id(game.get("emulator_title_id") or "")
    if not wanted_id:
        return 0, None
    info = inspect_ryujinx_open_files(open_paths)
    if info and info["title_id"] == wanted_id:
        return 100, info
    return 0, None


# ---------------- Eden (Nintendo Switch — nightly & master) ----------------
_EDEN_LOG_BOOT_RE = re.compile(
    r"Booting game:\s*([0-9A-Fa-f]{16})\s*\|\s*(.+?)(?:\s*\|\s*[^|]+)?\s*$",
    re.I,
)
_EDEN_LOG_LOAD_RE = re.compile(
    r"\bCore\s+<Info>.*\bLoad:\s*Loading\s+(.+?)\s+\(([0-9A-Fa-f]{16})\)",
    re.I,
)
_EDEN_ARCH_SUFFIX_RE = re.compile(r"\s*\((?:64|32)-bit\)\s*$", re.I)
_EDEN_CACHE_ID_RE = re.compile(r"[/\\](?:shader|cache|custom|load)[/\\]([0-9A-Fa-f]{16})(?:[/\\]|\.ini$)", re.I)
_EDEN_LOG_STOP_MARKERS = (
    "shutting down emulation",
    "force stopping emuthread",
    "shutdown complete",
    "emulationstopped",
    "emulationstopping",
)
_EDEN_LOG_PAUSE_MARKERS = (
    "emulation paused",
    "emulation was paused",
)
_EDEN_LOG_RESUME_MARKERS = (
    "emulation resumed",
    "emulation was resumed",
)

_eden_log_cache = {}  # pid -> {"create_time": float, "log_path": str, "offset": int, "state": dict}


def _new_eden_state():
    return {"running": False, "paused": False, "title_id": "", "game_title": ""}


def _clean_eden_title(raw_title):
    text = _EDEN_ARCH_SUFFIX_RE.sub("", (raw_title or "").strip()).strip()
    if text.casefold() in ("<unknown name>", "unknown"):
        return ""
    return text


def update_eden_log_state(state, log_text):
    """Incrementally advance an Eden (nightly/master) lifecycle state dict with new log lines."""
    if not log_text:
        return state
    for line in log_text.splitlines():
        m = _EDEN_LOG_BOOT_RE.search(line)
        if m:
            tid = m.group(1).upper()
            if not tid.startswith("010000000000"):
                state["running"] = True
                state["paused"] = False
                state["title_id"] = tid
                state["game_title"] = _clean_eden_title(m.group(2))
            continue
        m2 = _EDEN_LOG_LOAD_RE.search(line)
        if m2:
            tid = m2.group(2).upper()
            if not tid.startswith("010000000000"):
                state["running"] = True
                state["paused"] = False
                state["title_id"] = tid
                name = _clean_eden_title(m2.group(1))
                if name:
                    state["game_title"] = name
            continue
        low = line.casefold()
        if any(marker in low for marker in _EDEN_LOG_STOP_MARKERS):
            state["running"] = False
            state["paused"] = False
            state["title_id"] = ""
            state["game_title"] = ""
            continue
        if state["running"]:
            if any(marker in low for marker in _EDEN_LOG_PAUSE_MARKERS):
                state["paused"] = True
            elif any(marker in low for marker in _EDEN_LOG_RESUME_MARKERS):
                state["paused"] = False
    return state


def parse_eden_log_state(log_text):
    """Parse full emulation lifecycle state from an Eden log file."""
    return update_eden_log_state(_new_eden_state(), log_text)


def _find_eden_log_path(exe_path, create_time):
    """Locate the active Eden `eden_log.txt` (portable `user/log` or `%APPDATA%/eden/log`)."""
    candidates = []
    if exe_path:
        try:
            exe_dir = Path(exe_path).parent
            candidates.append(exe_dir / "user" / "log" / "eden_log.txt")
            candidates.append(exe_dir / "log" / "eden_log.txt")
        except Exception:
            pass
    appdata = os.environ.get("APPDATA")
    if appdata:
        candidates.append(Path(appdata) / "eden" / "log" / "eden_log.txt")

    best_path = ""
    best_mtime = -1.0
    min_mtime = float(create_time or 0.0) - 5.0
    for p in candidates:
        try:
            st = p.stat()
        except OSError:
            continue
        if st.st_mtime >= min_mtime and st.st_mtime > best_mtime:
            best_mtime = st.st_mtime
            best_path = str(p)
    return best_path


def inspect_eden_pid(pid, exe_path="", create_time=None):
    """Fast (~0.02 ms) incremental log-based inspection of a running Eden process.

    Works identically for Eden Nightly, Eden Master, and eden-cli.exe (both
    portable `user/log/eden_log.txt` and `%APPDATA%/eden/log/eden_log.txt`).
    Returns {"title_id", "game_title", "paused"} when a game is running, or None.
    """
    if not pid:
        return None
    key = int(pid)
    if create_time is None:
        try:
            import psutil
            proc = psutil.Process(key)
            create_time = proc.create_time()
            if not exe_path:
                exe_path = proc.exe()
        except Exception:
            return None

    cached = _eden_log_cache.get(key)
    if cached is None or abs(cached["create_time"] - create_time) > 1.0:
        log_path = _find_eden_log_path(exe_path, create_time)
        cached = {
            "create_time": create_time,
            "log_path": log_path,
            "offset": 0,
            "state": _new_eden_state(),
        }
        if len(_eden_log_cache) > 16:
            _eden_log_cache.clear()
        _eden_log_cache[key] = cached
    elif not cached["log_path"]:
        cached["log_path"] = _find_eden_log_path(exe_path, create_time)

    log_path = cached["log_path"]
    if not log_path:
        return None

    try:
        size = os.stat(log_path).st_size
    except OSError:
        cached["log_path"] = ""
        cached["offset"] = 0
        cached["state"] = _new_eden_state()
        return None

    if size < cached["offset"]:
        cached["offset"] = 0
        cached["state"] = _new_eden_state()

    if size > cached["offset"]:
        try:
            with open(log_path, "rb") as fh:
                if cached["offset"] == 0 and size > 524288:
                    fh.seek(size - 524288)
                else:
                    fh.seek(cached["offset"])
                chunk = fh.read()
                cached["offset"] = fh.tell()
            if chunk:
                update_eden_log_state(cached["state"], chunk.decode("utf-8", errors="replace"))
        except OSError:
            pass

    st = cached["state"]
    if not st["running"] or not st["title_id"]:
        return None
    return {
        "title_id": st["title_id"],
        "game_title": st["game_title"],
        "paused": bool(st["paused"]),
    }


def inspect_eden_open_files(open_paths):
    """One-shot handle inspection for Eden (captures ROM path for Start, or fallback if logging off)."""
    cache_title_id = ""
    rom_path = ""
    rom_title_id = ""
    log_path = ""

    for raw in open_paths or ():
        path = str(raw or "").strip()
        if not path:
            continue
        low = path.lower()
        if low.endswith("eden_log.txt"):
            log_path = path
            continue
        m_cache = _EDEN_CACHE_ID_RE.search(path)
        if m_cache:
            tid = m_cache.group(1).upper()
            if not tid.startswith("010000000000"):
                cache_title_id = tid
            continue
        ext = Path(path).suffix.lower()
        if ext in RYUJINX_ROM_EXTENSIONS:
            if "\\registered\\" in low or "/registered/" in low:
                continue
            rom_path = path
            m_rom = _SWITCH_ANY_ID_RE.search(Path(path).name)
            if m_rom:
                rom_title_id = m_rom.group(1).upper()

    if log_path:
        log_state = parse_eden_log_state(_read_ryujinx_log(log_path))
        if not log_state["running"] or not log_state["title_id"]:
            return None
        return {
            "title_id": log_state["title_id"],
            "game_title": log_state["game_title"] or (_clean_rom_title(rom_path) if rom_path else ""),
            "rom_path": rom_path,
            "paused": bool(log_state["paused"]),
        }

    if not cache_title_id and not rom_path:
        return None
    title_id = cache_title_id or rom_title_id
    if not title_id:
        return None
    return {
        "title_id": title_id,
        "game_title": _clean_rom_title(rom_path) if rom_path else "",
        "rom_path": rom_path,
        "paused": False,
    }


def match_eden_pid(game, pid, exe_path="", create_time=None):
    """Match an Eden library entry against a running pid using the fast log reader."""
    wanted_id = normalize_ryujinx_title_id(game.get("emulator_title_id") or "")
    if not wanted_id:
        return 0, None
    info = inspect_eden_pid(pid, exe_path=exe_path, create_time=create_time)
    if info and info["title_id"] == wanted_id:
        return 100, info
    return 0, None
