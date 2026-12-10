"""Hygger Presence 2.0 (Qt) - user interface.

Frameless window with a self-drawn title bar (identical in dark and light mode),
a left sidebar and four pages: Library, Now reading, Statistics, Settings.
The engine does all detection/presence work; this file only renders + forwards
clicks.

Icons are painted with QPainter (sun / moon / window buttons) so they look the
same on every machine and never change the layout when the theme flips.
"""
from collections import OrderedDict
import hashlib
import os
import queue
import re
import subprocess
import threading
import time
from pathlib import Path

from PySide6.QtCore import (QDate, QEasingCurve, QEvent, QObject,
                            QPoint, QPointF, QPropertyAnimation, QRect, QRectF,
                            QSize, QSizeF, Qt, QTimer, QStringListModel, Signal)
from PySide6.QtGui import (QColor, QIcon, QImage, QIntValidator,
                           QLinearGradient, QPainter, QPainterPath, QPalette,
                           QPen, QPixmap)
from PySide6.QtWidgets import (QAbstractItemView, QApplication, QCheckBox,
                               QScrollArea,
                               QButtonGroup, QComboBox, QDialog, QFrame,
                               QCompleter, QGridLayout,
                               QHBoxLayout, QHeaderView, QLabel, QLayout,
                               QInputDialog, QLineEdit, QListWidget,
                               QListWidgetItem, QMenu,
                               QMainWindow, QMessageBox, QProgressBar,
                               QProxyStyle, QPushButton, QSizeGrip, QSizePolicy, QSpinBox,
                               QStackedWidget, QStyle, QTableWidget,
                               QTableWidgetItem, QTabWidget, QToolButton,
                               QVBoxLayout, QWidget)

from .engine import (Engine, DEFAULT_TEMPLATES, IDLE_SECONDS_DEFAULT,
                     IDLE_SECONDS_MAX, IDLE_SECONDS_MIN)
from . import updater
from . import winframe
from . import i18n
from .i18n import LANGUAGES, set_language, tr
from .core import debug_log
from . import screenshot as shots
from .hotkey import describe, from_qt
from . import hotkey as hotkey_mod
from .stats import StatsStore
from . import store
from .emulators import (
    emulator_key_from_exe,
    emulator_label,
    entry_emulator_key,
    inspect_eden_open_files,
    inspect_eden_pid,
    inspect_ryujinx_open_files,
    inspect_ryujinx_pid,
    is_emulator_entry,
    is_known_emulator_exe,
    normalize_title_id,
    normalize_vita3k_title_id,
    parse_vita3k_window_title,
)

EMULATOR_CHOICES = (
    ("", "None (PC game)"),
    ("vita3k", "Vita3K (PS Vita)"),
    ("ryujinx", "Ryujinx (Nintendo Switch)"),
    ("eden", "Eden (Nintendo Switch)"),
)


def executable_cell_text(game):
    """Display text for the Library 'Executable' column."""
    if is_emulator_entry(game):
        label = emulator_label(entry_emulator_key(game)) or tr("Emulator")
        tid = (game.get("emulator_title_id") or "").strip()
        return f"{label} \u00b7 {tid}" if tid else label
    raw_exe = (game.get("exe") or "").strip()
    return Path(raw_exe).name if raw_exe else tr("Not linked")


def detect_running_vita3k():
    """Scan currently running Vita3K processes and visible game windows.

    Returns (games, vita3k_exes):
      games: [{"pid", "exe", "title_id", "game_title", "window_title"}, ...]
      vita3k_exes: [exe_path, ...] for running Vita3K processes
    """
    import psutil
    from .winapi import enum_windows

    vita_procs = {}
    for proc in psutil.process_iter(["pid", "name"]):
        try:
            name = (proc.info.get("name") or "").lower()
            if emulator_key_from_exe(name) != "vita3k":
                continue
            pid = int(proc.info["pid"])
            try:
                exe = str(Path(proc.exe()).resolve())
            except Exception:
                exe = ""
            vita_procs[pid] = exe
        except Exception:
            continue

    games = []
    seen_ids = set()
    if vita_procs:
        for _hwnd, pid, title, _klass, visible in enum_windows(max_age=0):
            if not visible or pid not in vita_procs:
                continue
            parsed = parse_vita3k_window_title(title)
            if not parsed:
                continue
            tid = parsed["title_id"]
            if tid in seen_ids:
                continue
            seen_ids.add(tid)
            games.append({
                "pid": pid,
                "exe": vita_procs[pid],
                "title_id": tid,
                "game_title": parsed.get("game_title") or "",
                "window_title": title,
            })
    exes = [e for e in vita_procs.values() if e]
    return games, exes


def detect_running_ryujinx():
    """Scan currently running Ryujinx processes and active game handles.

    Returns (games, ryujinx_exes):
      games: [{"pid", "exe", "title_id", "game_title", "rom_path"}, ...]
      ryujinx_exes: [exe_path, ...] for running Ryujinx processes
    """
    import psutil
    from .winapi import process_open_files

    ryu_procs = {}
    for proc in psutil.process_iter(["pid", "name"]):
        try:
            name = (proc.info.get("name") or "").lower()
            if emulator_key_from_exe(name) != "ryujinx":
                continue
            pid = int(proc.info["pid"])
            try:
                exe = str(Path(proc.exe()).resolve())
            except Exception:
                exe = ""
            ryu_procs[pid] = exe
        except Exception:
            continue

    games = []
    seen_ids = set()
    for pid, exe in ryu_procs.items():
        info = inspect_ryujinx_pid(pid, exe_path=exe)
        rom_path = ""
        if info is None:
            # Fallback if file logging is disabled in Ryujinx
            opened = process_open_files(pid, max_age=0)
            info = inspect_ryujinx_open_files(opened)
            if info:
                rom_path = info.get("rom_path") or ""
        else:
            # One-shot check on user click to capture .nsp/.xci path for Start button
            opened = process_open_files(pid, max_age=0)
            open_info = inspect_ryujinx_open_files(opened)
            if open_info:
                rom_path = open_info.get("rom_path") or ""
        if not info:
            continue
        tid = info["title_id"]
        if tid in seen_ids:
            continue
        seen_ids.add(tid)
        games.append({
            "pid": pid,
            "exe": exe,
            "title_id": tid,
            "game_title": info.get("game_title") or "",
            "rom_path": rom_path,
        })
    exes = [e for e in ryu_procs.values() if e]
    return games, exes


def detect_running_eden():
    """Scan currently running Eden (nightly/master) processes and active games.

    Returns (games, eden_exes):
      games: [{"pid", "exe", "title_id", "game_title", "rom_path"}, ...]
      eden_exes: [exe_path, ...] for running Eden processes
    """
    import psutil
    from .winapi import process_open_files

    eden_procs = {}
    for proc in psutil.process_iter(["pid", "name"]):
        try:
            name = (proc.info.get("name") or "").lower()
            if emulator_key_from_exe(name) != "eden":
                continue
            pid = int(proc.info["pid"])
            try:
                exe = str(Path(proc.exe()).resolve())
            except Exception:
                exe = ""
            eden_procs[pid] = exe
        except Exception:
            continue

    games = []
    seen_ids = set()
    for pid, exe in eden_procs.items():
        info = inspect_eden_pid(pid, exe_path=exe)
        rom_path = ""
        if info is None:
            opened = process_open_files(pid, max_age=0)
            info = inspect_eden_open_files(opened)
            if info:
                rom_path = info.get("rom_path") or ""
        else:
            opened = process_open_files(pid, max_age=0)
            open_info = inspect_eden_open_files(opened)
            if open_info:
                rom_path = open_info.get("rom_path") or ""
        if not info:
            continue
        tid = info["title_id"]
        if tid in seen_ids:
            continue
        seen_ids.add(tid)
        games.append({
            "pid": pid,
            "exe": exe,
            "title_id": tid,
            "game_title": info.get("game_title") or "",
            "rom_path": rom_path,
        })
    exes = [e for e in eden_procs.values() if e]
    return games, exes


def detect_running_emulator(emu_key):
    """Dispatch running-game detection for the selected emulator."""
    key = (emu_key or "").strip().lower()
    if key == "vita3k":
        return detect_running_vita3k()
    if key == "ryujinx":
        return detect_running_ryujinx()
    if key == "eden":
        return detect_running_eden()
    return [], []


def _emulator_tid_placeholder(emu_key):
    if emu_key in ("ryujinx", "eden"):
        return "0100CA7025EB0000"
    return "PCSG00181"


def _emulator_tid_hint(emu_key):
    if emu_key in ("ryujinx", "eden"):
        return tr(
            "Matches the exact 16-character Switch Title ID (e.g. 0100CA7025EB0000) "
            "while the game is running. Menu screens are ignored."
        )
    return tr(
        "Matches the exact PS Vita Title ID (e.g. PCSG00181) while the game is running. "
        "Menu and loading screens are ignored."
    )

def _as_point(value):
    """Qt gives QPointF; accept a plain QPoint too (tests / other wrappers)."""
    return value.toPoint() if hasattr(value, "toPoint") else value

def paint_burger(size=18):
    """Three rounded lines (no border) for the sidebar toggle."""
    pixmap = QPixmap(size, size)
    pixmap.fill(Qt.transparent)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing)
    painter.setPen(QPen(QColor("#8b95a5"), 1.8, Qt.SolidLine, Qt.RoundCap))
    step = size / 4.0
    for index in range(3):
        y = step * (index + 1)
        painter.drawLine(int(size * 0.18), int(y), int(size * 0.82), int(y))
    painter.end()
    return QIcon(pixmap)


def paint_caption(kind, size=13, colour="#9aa4b2"):
    """Minimise / maximise / restore / close drawn as icons instead of glyphs."""
    pixmap = QPixmap(size, size)
    pixmap.fill(Qt.transparent)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing)
    pen = QPen(QColor(colour), 1.3, Qt.SolidLine, Qt.RoundCap, Qt.RoundJoin)
    painter.setPen(pen)
    margin = 2.5
    if kind == "min":
        y = size - margin - 1
        painter.drawLine(int(margin), int(y), int(size - margin), int(y))
    elif kind == "max":
        painter.drawRoundedRect(QRectF(margin, margin, size - 2 * margin,
                                       size - 2 * margin), 1.5, 1.5)
    elif kind == "restore":
        painter.drawRoundedRect(QRectF(margin, margin + 2, size - 2 * margin - 2,
                                       size - 2 * margin - 2), 1.5, 1.5)
        painter.drawLine(int(margin + 2), int(margin + 2), int(size - margin),
                         int(margin + 2))
        painter.drawLine(int(size - margin), int(margin + 2), int(size - margin),
                         int(size - margin - 1))
    elif kind == "close":
        painter.drawLine(int(margin), int(margin), int(size - margin),
                         int(size - margin))
        painter.drawLine(int(size - margin), int(margin), int(margin),
                         int(size - margin))
    painter.end()
    return QIcon(pixmap)


_DWM_SET_ATTR = None


def apply_dark_title(widget, dark=True):
    """Ask DWM for a dark title bar (dialogs, message boxes) using 64-bit ctypes."""
    global _DWM_SET_ATTR
    try:
        import ctypes
        from ctypes import wintypes
        if _DWM_SET_ATTR is None:
            dwmapi = ctypes.WinDLL("dwmapi")
            fn = dwmapi.DwmSetWindowAttribute
            fn.restype = ctypes.c_long
            fn.argtypes = [wintypes.HWND, wintypes.DWORD, wintypes.LPCVOID, wintypes.DWORD]
            _DWM_SET_ATTR = fn
        hwnd = int(widget.winId())
        if not hwnd:
            return
        value = ctypes.c_int(1 if dark else 0)
        for attribute in (20, 19):
            _DWM_SET_ATTR(hwnd, attribute, ctypes.byref(value), ctypes.sizeof(value))
    except Exception:
        pass


class DarkDialogFilter(QObject):
    """Ensure every QDialog inherits dark/light Win32 palette & titlebar before Show."""

    def __init__(self, get_dark, get_palette=None):
        super().__init__()
        self._get_dark = get_dark
        self._get_palette = get_palette

    def eventFilter(self, obj, event):
        if threading.current_thread() is not threading.main_thread():
            return False
        if obj is None or event is None:
            return False
        try:
            etype = event.type()
            if etype in (QEvent.Show, QEvent.WinIdChange) and isinstance(obj, QDialog):
                apply_dark_title(obj, bool(self._get_dark()))
            elif etype == QEvent.Polish and self._get_palette is not None and isinstance(obj, QDialog):
                pal = self._get_palette()
                if pal is not None:
                    obj.setPalette(pal)
        except Exception:
            pass
        return False


def _build_qpalette(theme):
    """Build a QPalette matching `theme` so unstyled native dialogs never flash white."""
    from PySide6.QtGui import QPalette
    p = QPalette()
    bg = QColor(theme["bg"])
    surf = QColor(theme["surface"])
    txt = QColor(theme["text"])
    sub = QColor(theme["subtext"])
    acc = QColor(theme["accent"])
    p.setColor(QPalette.Window, bg)
    p.setColor(QPalette.WindowText, txt)
    p.setColor(QPalette.Base, surf)
    p.setColor(QPalette.AlternateBase, QColor(theme["surface2"]))
    p.setColor(QPalette.Text, txt)
    p.setColor(QPalette.Button, QColor(theme["surface2"]))
    p.setColor(QPalette.ButtonText, txt)
    p.setColor(QPalette.PlaceholderText, sub)
    p.setColor(QPalette.Highlight, acc)
    p.setColor(QPalette.HighlightedText, QColor("#ffffff"))
    return p


# --------------------------------------------------------------------------- themes
class NoFocusRectStyle(QProxyStyle):
    """Strip Qt's dotted Windows focus rectangle (PE_FrameFocusRect) globally."""

    def drawPrimitive(self, element, option, painter, widget=None):
        if element == QStyle.PE_FrameFocusRect:
            return
        super().drawPrimitive(element, option, painter, widget)


DARK = {
    "bg": "#121212", "sidebar_bg": "#121212", "surface": "#1c1c1e",
    "surface2": "#26262a", "border": "#2f2f34",
    "text": "#e8e8ea", "subtext": "#9aa0aa", "accent": "#5b8def",
    "green": "#4ade80", "red": "#ef4444", "yellow": "#facc15",
    "dark": True, "expressive": False,
}
LIGHT = {
    "bg": "#f4f5f7", "sidebar_bg": "#f4f5f7", "surface": "#ffffff",
    "surface2": "#e9ebef", "border": "#d5d8de",
    "text": "#17181a", "subtext": "#5d626b", "accent": "#2f6fed",
    "green": "#16a34a", "red": "#dc2626", "yellow": "#d97706",
    "dark": False, "expressive": False,
}
# Material 3 Expressive (tonal surface hierarchy, pill shapes, expressive violet seed)
M3E_DARK = {
    "bg": "#141218", "sidebar_bg": "#1c1923", "surface": "#211e29",
    "surface2": "#2c2838", "border": "#3f3850",
    "text": "#ece6f5", "subtext": "#b8aec9", "accent": "#b69df8",
    "on_accent": "#21005d",
    "primary_container": "#4f378b", "on_primary_container": "#eaddff",
    "tertiary": "#f2b8d8",
    "green": "#6ee7a8", "red": "#f28b82", "yellow": "#fdd663",
    "dark": True, "expressive": True,
}
M3E_LIGHT = {
    "bg": "#fef7ff", "sidebar_bg": "#f3edf7", "surface": "#ffffff",
    "surface2": "#ece6f0", "border": "#d6cde0",
    "text": "#1d1b20", "subtext": "#5c5569", "accent": "#6750a4",
    "on_accent": "#ffffff",
    "primary_container": "#eaddff", "on_primary_container": "#21005d",
    "tertiary": "#7d5260",
    "green": "#1e8e3e", "red": "#b3261e", "yellow": "#d97706",
    "dark": False, "expressive": True,
}

THEMES = {
    "dark": DARK,
    "light": LIGHT,
    "m3e_dark": M3E_DARK,
    "m3e_light": M3E_LIGHT,
}
THEME_CHOICES = (
    ("dark", "Dark"),
    ("light", "Light"),
    ("m3e_dark", "Material 3 Expressive (Dark)"),
    ("m3e_light", "Material 3 Expressive (Light)"),
)


M3E_SEED_DEFAULT = "#6750a4"
M3E_SEED_PRESETS = (
    ("#6750a4", "Violet"),
    ("#d81b60", "Rose"),
    ("#1976d2", "Ocean"),
    ("#0f9d58", "Emerald"),
    ("#ef6c00", "Amber"),
    ("#00838f", "Teal"),
)


def _hsl_hex(h, s, l):
    """Convert h in [0,360), s in [0,1], l in [0,1] to '#rrggbb'."""
    c = QColor.fromHslF((h % 360.0) / 360.0, max(0.0, min(1.0, s)), max(0.0, min(1.0, l)))
    return c.name()


def build_m3e_palette(seed_hex=M3E_SEED_DEFAULT, dark=True):
    """Generate a cohesive Material 3 Expressive tonal palette from any seed color."""
    col = QColor(seed_hex or M3E_SEED_DEFAULT)
    if not col.isValid():
        col = QColor(M3E_SEED_DEFAULT)
    h = col.hslHueF()
    h_deg = (h * 360.0) if h >= 0 else 260.0
    sat = max(0.28, min(0.85, col.hslSaturationF() if h >= 0 else 0.45))

    if dark:
        return {
            "bg": _hsl_hex(h_deg, min(0.18, sat * 0.25), 0.075),
            "sidebar_bg": _hsl_hex(h_deg, min(0.22, sat * 0.30), 0.11),
            "surface": _hsl_hex(h_deg, min(0.22, sat * 0.30), 0.135),
            "surface2": _hsl_hex(h_deg, min(0.24, sat * 0.34), 0.185),
            "surface3": _hsl_hex(h_deg, min(0.26, sat * 0.36), 0.23),
            "border": _hsl_hex(h_deg, min(0.22, sat * 0.30), 0.27),
            "text": _hsl_hex(h_deg, 0.22, 0.94),
            "subtext": _hsl_hex(h_deg, 0.16, 0.72),
            "accent": _hsl_hex(h_deg, min(0.85, sat * 1.1), 0.78),
            "on_accent": _hsl_hex(h_deg, min(0.9, sat * 1.1), 0.15),
            "primary_container": _hsl_hex(h_deg, min(0.55, sat * 0.85), 0.30),
            "on_primary_container": _hsl_hex(h_deg, 0.78, 0.94),
            "secondary_container": _hsl_hex((h_deg + 28.0) % 360.0, min(0.38, sat * 0.55), 0.23),
            "on_secondary_container": _hsl_hex((h_deg + 28.0) % 360.0, 0.55, 0.92),
            "tertiary_container": _hsl_hex((h_deg + 62.0) % 360.0, min(0.45, sat * 0.65), 0.25),
            "on_tertiary_container": _hsl_hex((h_deg + 62.0) % 360.0, 0.72, 0.93),
            "tertiary": _hsl_hex((h_deg + 62.0) % 360.0, 0.65, 0.82),
            "titlebar": _hsl_hex(h_deg, min(0.18, sat * 0.25), 0.075),
            "green": "#6ee7a8", "red": "#f28b82", "yellow": "#fdd663",
            "dark": True, "expressive": True, "seed": col.name(),
        }
    return {
        "bg": _hsl_hex(h_deg, min(0.45, sat * 0.55), 0.985),
        "sidebar_bg": _hsl_hex(h_deg, min(0.38, sat * 0.48), 0.945),
        "surface": _hsl_hex(h_deg, min(0.28, sat * 0.35), 0.965),
        "surface2": _hsl_hex(h_deg, min(0.32, sat * 0.42), 0.915),
        "surface3": _hsl_hex(h_deg, min(0.35, sat * 0.45), 0.875),
        "border": _hsl_hex(h_deg, min(0.26, sat * 0.35), 0.83),
        "text": _hsl_hex(h_deg, 0.18, 0.12),
        "subtext": _hsl_hex(h_deg, 0.15, 0.38),
        "accent": _hsl_hex(h_deg, min(0.75, sat * 1.0), 0.44),
        "on_accent": "#ffffff",
        "primary_container": _hsl_hex(h_deg, min(0.80, sat * 1.0), 0.90),
        "on_primary_container": _hsl_hex(h_deg, min(0.85, sat * 1.1), 0.18),
        "secondary_container": _hsl_hex((h_deg + 28.0) % 360.0, min(0.50, sat * 0.65), 0.91),
        "on_secondary_container": _hsl_hex((h_deg + 28.0) % 360.0, 0.55, 0.20),
        "tertiary_container": _hsl_hex((h_deg + 62.0) % 360.0, min(0.65, sat * 0.80), 0.91),
        "on_tertiary_container": _hsl_hex((h_deg + 62.0) % 360.0, 0.65, 0.22),
        "tertiary": _hsl_hex((h_deg + 62.0) % 360.0, 0.40, 0.40),
        "titlebar": _hsl_hex(h_deg, min(0.45, sat * 0.55), 0.985),
        "green": "#1e8e3e", "red": "#b3261e", "yellow": "#d97706",
        "dark": False, "expressive": True, "seed": col.name(),
    }


def resolve_theme_palette(theme_key, seed_hex=M3E_SEED_DEFAULT):
    key = (theme_key or "dark").strip().lower()
    if key == "light":
        return LIGHT
    if key == "m3e_dark":
        return build_m3e_palette(seed_hex, dark=True)
    if key == "m3e_light":
        return build_m3e_palette(seed_hex, dark=False)
    return DARK


def is_dark_palette(palette):
    return bool((palette or {}).get("dark", palette is DARK))


def arrow_icon_path():
    """Small chevron used by the combo boxes (no native arrows)."""
    from .store import APP_DIR
    path = Path(APP_DIR) / "_arrow.png"
    if not path.exists():
        pixmap = QPixmap(12, 12)
        pixmap.fill(Qt.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.Antialiasing)
        painter.setPen(QPen(QColor("#8b95a5"), 1.6, Qt.SolidLine, Qt.RoundCap))
        painter.drawPolyline([QPoint(3, 5), QPoint(6, 8), QPoint(9, 5)])
        painter.end()
        try:
            pixmap.save(str(path))
        except Exception:
            pass
    return str(path).replace("\\", "/")


def arrow_up_icon_path():
    """Chevron pointing up, for the spin boxes' increment button."""
    from .store import APP_DIR
    path = Path(APP_DIR) / "_arrow_up.png"
    if not path.exists():
        pixmap = QPixmap(12, 12)
        pixmap.fill(Qt.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.Antialiasing)
        painter.setPen(QPen(QColor("#8b95a5"), 1.6, Qt.SolidLine, Qt.RoundCap))
        painter.drawPolyline([QPoint(3, 8), QPoint(6, 5), QPoint(9, 8)])
        painter.end()
        try:
            pixmap.save(str(path))
        except Exception:
            pass
    return str(path).replace("\\", "/")


def arrow_down_icon_path():
    """Chevron pointing down, for the spin boxes' decrement button."""
    from .store import APP_DIR
    path = Path(APP_DIR) / "_arrow_down.png"
    if not path.exists():
        pixmap = QPixmap(12, 12)
        pixmap.fill(Qt.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.Antialiasing)
        painter.setPen(QPen(QColor("#8b95a5"), 1.6, Qt.SolidLine, Qt.RoundCap))
        painter.drawPolyline([QPoint(3, 4), QPoint(6, 7), QPoint(9, 4)])
        painter.end()
        try:
            pixmap.save(str(path))
        except Exception:
            pass
    return str(path).replace("\\", "/")


def menu_arrow_icon_path():
    """Small chevron for submenu titles (the native one is far too large)."""
    from .store import APP_DIR
    path = Path(APP_DIR) / "_menu_arrow.png"
    if not path.exists():
        pixmap = QPixmap(16, 16)
        pixmap.fill(Qt.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.Antialiasing)
        painter.setPen(QPen(QColor("#8b95a5"), 1.8, Qt.SolidLine, Qt.RoundCap,
                            Qt.RoundJoin))
        painter.drawPolyline([QPoint(6, 4), QPoint(10, 8), QPoint(6, 12)])
        painter.end()
        try:
            pixmap.save(str(path))
        except Exception:
            pass
    return str(path).replace("\\", "/")


def check_icon_path():
    """A tiny white check used by the QSS checkbox indicator (both themes)."""
    if QApplication.instance() is None:
        return ""              # QPixmap needs a QGuiApplication first
    from .store import APP_DIR
    path = Path(APP_DIR) / "_check.png"
    if not path.exists():
        pixmap = QPixmap(14, 14)
        pixmap.fill(Qt.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.Antialiasing)
        painter.setPen(QPen(QColor("#ffffff"), 2.0, Qt.SolidLine, Qt.RoundCap))
        painter.drawPolyline([QPoint(3, 7), QPoint(6, 10), QPoint(11, 4)])
        painter.end()
        try:
            pixmap.save(str(path))
        except Exception:
            pass
    return str(path).replace("\\", "/")


def qss(p):
    p = dict(p)
    if not p.get("check"):
        p["check"] = check_icon_path()
    if not p.get("arrow"):
        p["arrow"] = arrow_icon_path()
    if not p.get("arrowup"):
        p["arrowup"] = arrow_up_icon_path()
    if not p.get("menuarrow"):
        p["menuarrow"] = menu_arrow_icon_path()
    if not p.get("arrowdown"):
        p["arrowdown"] = arrow_down_icon_path()
    # the title bar must be visibly different from the window background
    p.setdefault("titlebar", p["surface2"])
    base = f"""
    QWidget {{ background: {p['bg']}; color: {p['text']};
               font-family: "Segoe UI"; font-size: 9pt; }}
    /* labels/checkboxes must not paint the window colour inside cards
       (that produced a dark band under every line of text) */
    QLabel, QCheckBox, QRadioButton {{ background: transparent; }}
    QScrollBar:vertical {{ background: transparent; width: 10px; margin: 2px; }}
    QScrollBar::handle:vertical {{ background: {p['surface2']};
               border-radius: 5px; min-height: 28px; }}
    QScrollBar::handle:vertical:hover {{ background: {p['accent']}; }}
    QScrollBar:horizontal {{ background: transparent; height: 10px; margin: 2px; }}
    QScrollBar::handle:horizontal {{ background: {p['surface2']};
               border-radius: 5px; min-width: 28px; }}
    QScrollBar::handle:horizontal:hover {{ background: {p['accent']}; }}
    QScrollBar::add-line, QScrollBar::sub-line {{ width: 0; height: 0; }}
    QScrollBar::add-page, QScrollBar::sub-page {{ background: transparent; }}
    QFrame#card, QFrame#panel {{ background: {p['surface']};
               border: 1px solid {p['border']}; border-radius: 10px; }}
    QLabel#h1 {{ font-size: 15pt; font-weight: 600; }}
    QLabel#h2 {{ font-size: 11pt; font-weight: 600; }}
    QLabel#sub {{ color: {p['subtext']}; }}
    QLabel#caps {{ color: {p['subtext']}; font-size: 8pt; letter-spacing: 1px; }}
    QLabel#value {{ font-size: 18pt; font-weight: 600; }}
    QPushButton {{ background: {p['surface2']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 7px;
               padding: 6px 12px; }}
    QPushButton:hover {{ background: {p['accent']}; color: #ffffff; }}
    QPushButton:pressed {{ background: {p['accent']}; color: #ffffff; }}
    QPushButton:disabled {{ color: {p['subtext']}; }}
    QPushButton {{ background: {p['surface2']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 7px;
               padding: 6px 12px; }}
    QPushButton:hover {{ background: {p['border']}; }}
    QPushButton:pressed {{ background: {p['border']}; border-color: {p['accent']}; }}
    QComboBox {{ padding-right: 18px; }}
    QComboBox::drop-down {{ subcontrol-origin: padding; subcontrol-position: top right;
               width: 18px; border: none; background: transparent; }}
    QComboBox::down-arrow {{ image: url({p['arrow']}); width: 9px; height: 9px; }}
    QLabel#pill {{ font-family: Consolas, "Courier New", monospace;
    background: {p['surface2']}; color: {p['text']};
    padding: 2px 8px; border-radius: 4px; }}
QLabel#tick {{ background: transparent; color: {p['green']}; }}
QComboBox QAbstractItemView::item {{ padding: 4px 6px; border: none;
    color: {p['text']}; }}
    /* the mouse must light an entry up exactly like the keyboard selection
       does: without an explicit :hover rule the dropdown had no feedback */
QComboBox QAbstractItemView::item:hover {{ background: {p['accent']};
    color: #ffffff; }}
QComboBox QAbstractItemView::item:selected {{ background: {p['accent']};
    color: #ffffff; }}
    QToolButton#cover {{ background: {p['surface2']}; border: 1px solid {p['border']};
               border-radius: 8px; padding: 0px; }}
    QToolButton#cover:hover {{ border-color: {p['accent']}; }}
    QToolButton#cover:pressed {{ background: {p['surface2']}; border-color: {p['accent']}; }}
    QPushButton#date {{ background: {p['surface']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 7px;
               padding: 5px 10px; font-size: 8pt; text-align: left; }}
    QPushButton#date:hover {{ border-color: {p['accent']}; }}
    QToolButton#step {{ background: {p['surface2']}; color: {p['text']};
               border: none; border-radius: 7px; padding: 4px 9px; }}
    QToolButton#step:hover {{ background: {p['border']}; }}
    QCalendarWidget QWidget#qt_calendar_navigationbar {{ background: {p['surface']}; }}
    QCalendarWidget QToolButton {{ color: {p['text']}; background: transparent;
               border: none; border-radius: 6px; padding: 4px 8px; }}
    QCalendarWidget QToolButton:hover {{ background: {p['surface2']}; }}
    QCalendarWidget QSpinBox {{ background: {p['surface']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 6px;
               selection-background-color: {p['accent']}; }}
    QCalendarWidget QSpinBox::up-button, QCalendarWidget QSpinBox::down-button {{
               width: 0px; border: none; }}
    QCalendarWidget QWidget {{ alternate-background-color: {p['surface']};
               background: {p['surface']}; color: {p['text']}; }}
    QCalendarWidget QTableView {{ background: {p['surface']}; color: {p['text']};
               selection-background-color: {p['accent']}; selection-color: #ffffff; }}
    QCalendarWidget QHeaderView {{ background: {p['surface']}; }}
    QCalendarWidget QHeaderView::section {{ background: {p['surface']};
               color: {p['subtext']}; border: none; padding: 3px; }}
    QCalendarWidget QAbstractItemView:enabled {{ background: {p['surface']};
               color: {p['text']}; selection-background-color: {p['accent']};
               selection-color: #ffffff; outline: 0; }}
    QWidget#popup {{ background: {p['surface']}; border: 1px solid {p['border']};
               border-radius: 10px; }}
    QPushButton#danger {{ background: #b23a3a; color: #ffffff; border: none; }}
    QPushButton#danger:hover {{ background: #c94a4a; }}
    QPushButton#danger:pressed {{ background: #9a3232; }}
    /* small square tool buttons (refresh, +, bin): drawn from the palette, the
       native Windows look was the odd one out in both themes */
    QToolButton#flatbtn {{ background: transparent; border: none; border-radius: 6px; }}
    QToolButton#flatbtn:hover {{ background: {p['surface2']}; }}
    QToolButton#flatbtn:pressed {{ background: {p['border']}; }}
    QToolButton#iconbtn {{ background: {p['surface2']}; border: 1px solid {p['border']};
               border-radius: 7px; }}
    QToolButton#iconbtn:hover {{ border-color: {p['accent']}; }}
    QToolButton#iconbtn:pressed {{ background: {p['border']}; }}
    QToolButton#add {{ background: {p['surface2']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 7px;
               font-size: 15px; font-weight: 600; }}
    QToolButton#add:hover {{ border-color: {p['accent']}; color: {p['accent']}; }}
    QToolButton#add:pressed {{ background: {p['border']}; }}
    QToolButton#add:disabled {{ background: transparent; color: {p['subtext']};
               border: 1px dashed {p['border']}; }}
    QToolButton#bin {{ background: transparent; border: 1px solid {p['border']};
               border-radius: 7px; }}
    QToolButton#bin:hover {{ background: rgba(178, 58, 58, 0.18); border-color: #b23a3a; }}
    QToolButton#bin:pressed {{ background: rgba(178, 58, 58, 0.32); }}
    /* a route row has no surface of its own: it must blend into the card so no
       darker band is left between the fields */
    QFrame#routerow {{ background: transparent; border: none; }}
    /* the row that is being dragged is lifted out of the list */
    QFrame#routerow[dragging="true"] {{ background: rgba(77, 141, 240, 0.16);
               border-radius: 7px; }}
    /* a read order another route already claims: red, so it is not a silent fix */
    QLineEdit#routeorder {{ padding: 0 2px; font-weight: 600; }}
    QLineEdit#routeorder[duplicate="true"] {{ color: #ef4444; border-color: #ef4444; }}
    QComboBox#routecat {{ font-size: 8pt; padding: 2px 10px 2px 6px; }}
    /* the routes page scrolls inside the dialog without drawing a band of its own */
    QScrollArea#routescroll {{ background: transparent; border: none; }}
    QScrollArea#routescroll > QWidget > QWidget {{ background: transparent; }}
    /* the caption line and the total line sit on the card itself, not on a band */
    QWidget#routeshead, QWidget#routestotal, QWidget#routegroup,
    QWidget#routesbody {{ background: transparent; }}
    /* a heading is the handle of its group: it lifts while dragged and shows
       where the group is going to land */
    QWidget#routegroup[dragging="true"] QLabel#caps {{ color: {p['accent']}; }}
    QWidget#routegroup[dropbefore="true"] QLabel#caps {{ color: {p['accent']}; }}
    QWidget#routegroup[dropbefore="true"] {{ border-top: 2px solid {p['accent']}; }}
    QWidget#previewtimer {{ background: transparent; }}
    QWidget#pvthumb {{ background: transparent; }}
    QLabel#totalvalue {{ color: {p['text']}; font-size: 13px; font-weight: 600; }}
    QPushButton#ghost {{ background: transparent; color: {p['subtext']};
               border: 1px solid {p['border']}; border-radius: 7px; padding: 6px 12px; }}
    QPushButton#ghost:hover {{ border-color: {p['accent']}; color: {p['text']}; }}
    QPushButton#ghost:pressed {{ background: {p['border']}; }}
    QPushButton#ghost:disabled {{ color: {p['border']}; border-color: {p['border']}; }}
    QPushButton#segment {{ background: {p['surface2']}; color: {p['subtext']};
        border: 1px solid {p['border']}; border-radius: 8px; padding: 8px 20px; }}
    QPushButton#segment:hover {{ border-color: {p['accent']}; color: {p['text']}; }}
    QPushButton#segment:checked {{ background: {p['accent']}; color: #ffffff;
        border-color: {p['accent']}; font-weight: 600; }}
    QPushButton#primary {{ background: {p['accent']}; color: #ffffff;
               border: none; font-weight: 600; }}
    /* the update progress bar: the native one is bright green and ignores the
       theme, so it is drawn from the palette like everything else */
    QProgressBar {{ background: {p['surface2']}; border: 1px solid {p['border']};
               border-radius: 7px; text-align: center; color: {p['subtext']};
               font-size: 8pt; }}
    QProgressBar::chunk {{ background: {p['accent']}; border-radius: 6px; }}
    QPushButton#nav {{ text-align: left; border: none; border-radius: 8px;
               padding: 9px 12px; background: {p.get('sidebar_bg', p['bg'])};
               color: {p['subtext']}; }}
    QPushButton#nav:hover {{ background: {p['surface2']}; color: {p['text']}; }}
    QPushButton#nav:checked {{ background: {p['accent']}; color: #ffffff; }}
    QLineEdit, QComboBox {{ background: {p['surface']}; border: 1px solid {p['border']};
               border-radius: 7px; padding: 5px 8px; selection-background-color: {p['accent']}; }}
    QLineEdit:focus {{ border-color: {p['accent']}; }}
    /* spin boxes and sliders used to fall back to the native Windows look,
       which is the one thing that did not belong to either theme */
    QSpinBox, QDoubleSpinBox {{ background: {p['surface']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 7px;
               padding: 5px 24px 5px 8px;
               selection-background-color: {p['accent']}; }}
    QSpinBox:focus, QDoubleSpinBox:focus {{ border-color: {p['accent']}; }}
    QSpinBox::up-button, QSpinBox::down-button,
    QDoubleSpinBox::up-button, QDoubleSpinBox::down-button {{
               subcontrol-origin: border; width: 20px; background: {p['surface2']};
               border: none; }}
    QSpinBox::up-button, QDoubleSpinBox::up-button {{
               subcontrol-position: top right; border-top-right-radius: 6px; }}
    QSpinBox::down-button, QDoubleSpinBox::down-button {{
               subcontrol-position: bottom right; border-bottom-right-radius: 6px; }}
    QSpinBox::up-button:hover, QSpinBox::down-button:hover,
    QDoubleSpinBox::up-button:hover, QDoubleSpinBox::down-button:hover {{
               background: {p['border']}; }}
    QSpinBox::up-arrow, QDoubleSpinBox::up-arrow {{
               image: url({p['arrowup']}); width: 7px; height: 7px; }}
    QSpinBox::down-arrow, QDoubleSpinBox::down-arrow {{
               image: url({p['arrowdown']}); width: 7px; height: 7px; }}
    QTableWidget {{ background: {p['surface']}; border: 1px solid {p['border']};
               border-radius: 10px; gridline-color: {p['border']}; }}
    QHeaderView::section {{ background: {p['surface2']}; color: {p['subtext']};
               border: none; padding: 6px; }}
    QTableWidget::item:selected {{ background: {p['accent']}; color: #ffffff; }}
    QCheckBox {{ padding: 2px; }}
    QToolButton#titlebar {{ background: transparent; border: none; border-radius: 6px; }}
    QToolButton#titlebar:hover {{ background: {p['border']}; }}
    QToolButton#winbtn {{ background: transparent; border: none;
               border-radius: 7px; }}
    QToolButton#winbtn:hover {{ background: {p['border']}; }}
    QToolButton#winbtn:pressed {{ background: {p['border']}; }}
    QToolButton#close {{ background: transparent; border: none;
               border-radius: 7px; }}
    QToolButton#close:hover {{ background: #c0392b; }}
    QTabWidget::pane {{ border: 1px solid {p['border']}; border-radius: 10px;
               top: -1px; background: {p['bg']}; }}
    QTabBar::tab {{ background: {p['surface2']}; color: {p['subtext']};
               border: none; padding: 7px 16px; margin-right: 4px;
               border-top-left-radius: 8px; border-top-right-radius: 8px; }}
    QTabBar::tab:selected {{ background: {p['accent']}; color: #ffffff;
               font-weight: 600; }}
    QTabBar::tab:hover:!selected {{ background: {p['border']}; color: {p['text']}; }}
    QDialog, QMessageBox, QInputDialog, QFileDialog {{ background: {p['bg']};
               color: {p['text']}; }}
    QMessageBox QLabel, QInputDialog QLabel {{ color: {p['text']}; }}
    QPushButton:focus, QToolButton:focus, QComboBox:focus, QCheckBox:focus,
    QRadioButton:focus, QSpinBox:focus, QDoubleSpinBox:focus,
    QTabBar:focus, QTabBar::tab, QTabBar::tab:focus,
    QTableWidget:focus, QLineEdit:focus, QListWidget:focus {{ outline: none; }}
    QAbstractItemView {{ outline: 0; }}
    QTableWidget::item {{ border: none; }}
    QTableWidget::item:focus {{ border: none; outline: 0; }}
    QLineEdit, QComboBox, QTextEdit {{ outline: 0; }}
    QMenu {{ background: {p['surface']}; border: 1px solid {p['border']};
               border-radius: 8px; padding: 4px; }}
    QMenu::item {{ padding: 6px 20px; border-radius: 6px; color: {p['text']}; }}
    QMenu::item:selected {{ background: {p['accent']}; color: #ffffff; }}
    QMenu::item:disabled {{ color: {p['subtext']}; }}
    QMenu::right-arrow {{ image: url({p['menuarrow']}); width: 7px; height: 7px;
               margin-right: 4px; }}
    QMenu::separator {{ height: 1px; background: {p['border']}; margin: 4px 8px; }}
    QComboBox QAbstractItemView {{ background: {p['surface']};
               border: 1px solid {p['border']}; border-radius: 8px;
               selection-background-color: {p['accent']}; selection-color: #ffffff;
               outline: 0; }}
    QCheckBox::indicator {{ width: 15px; height: 15px; border-radius: 4px;
               border: 1px solid {p['border']}; background: {p['surface']}; }}
    QCheckBox::indicator:hover {{ border-color: {p['accent']}; }}
    QCheckBox::indicator:checked {{ background: {p['accent']}; border-color: {p['accent']};
               image: url({p['check']}); }}
    QLabel#help {{ color: {p['subtext']}; font-size: 8pt; }}
    QLabel#h3 {{ font-size: 10pt; font-weight: 600; }}
    QLabel#chip {{ border-radius: 7px; padding: 4px 10px; font-size: 8pt; }}
    QPushButton#fakebutton {{ background: {p['surface2']}; color: {p['text']};
               border: 1px solid {p['border']}; border-radius: 6px;
               padding: 5px 12px; font-size: 8pt; }}
    QPushButton#fakebutton:hover {{ background: {p['border']}; }}
    QFrame#card[selected="true"] {{ border: 2px solid {p['accent']}; }}
    QToolButton#range {{ background: {p['surface2']}; color: {p['text']};
               border: none; border-radius: 7px; padding: 6px 12px; font-size: 8pt; }}
    QToolButton#range:hover {{ background: {p['border']}; }}
    QToolButton#range::menu-indicator {{ image: none; width: 0; }}
    TitleBar#titlebar {{ background: {p['titlebar']}; }}
    QToolButton#burger {{ background: transparent; border: none; border-radius: 6px;
               padding: 3px 5px; }}
    QToolButton#burger:hover {{ background: {p['border']}; }}
    QPushButton#chip {{ background: {p['surface2']}; color: {p['subtext']};
               border: none; border-radius: 7px; padding: 5px 12px; font-size: 8pt; }}
    QPushButton#chip:hover {{ background: {p['border']}; color: {p['text']}; }}
    QPushButton#chip:checked {{ background: {p['accent']}; color: #ffffff;
               font-weight: 600; }}
    QPushButton:disabled {{ color: {p['subtext']}; background: {p['surface2']};
               border-color: {p['border']}; opacity: 0.55; }}
    QLineEdit:disabled, QComboBox:disabled, QTableWidget:disabled {{
               color: {p['subtext']}; background: {p['surface']};
               border-color: {p['border']}; }}
    QLabel:disabled, QCheckBox:disabled {{ color: {p['subtext']}; }}
    QListWidget::indicator {{ width: 15px; height: 15px; border-radius: 4px;
               border: 1px solid {p['border']}; background: {p['surface']}; }}
    QListWidget::indicator:hover {{ border-color: {p['accent']}; }}
    QListWidget::indicator:checked {{ background: {p['accent']};
               border-color: {p['accent']}; image: url({p['check']}); }}
    QTabWidget#sub > QTabBar::tab {{ background: transparent; color: {p['subtext']};
               border: none; border-bottom: 2px solid transparent;
               padding: 6px 14px; margin-right: 2px; border-radius: 0; }}
    QTabWidget#sub > QTabBar::tab:selected {{ color: {p['text']}; font-weight: 600;
               border-bottom: 2px solid {p['accent']}; background: transparent; }}
    QTabWidget#sub > QTabBar::tab:hover:!selected {{ color: {p['text']}; }}
    QTabWidget#sub::pane {{ border: none; top: 0; margin-top: 6px; }}
    QToolTip {{ background: {p['surface2']}; color: {p['text']};
               border: 1px solid {p['border']}; }}
    """
    if p.get("expressive"):
        on_acc = p.get("on_accent", "#ffffff")
        p_cont = p.get("primary_container", p["accent"])
        on_p_cont = p.get("on_primary_container", "#ffffff")
        s_cont = p.get("secondary_container", p["surface2"])
        on_s_cont = p.get("on_secondary_container", p["text"])
        t_cont = p.get("tertiary_container", p["surface2"])
        on_t_cont = p.get("on_tertiary_container", p["text"])
        surf3 = p.get("surface3", p["surface2"])
        sb_bg = p.get("sidebar_bg", p["bg"])
        # Note: in Qt QSS, border-radius MUST be <= height/2 or Qt drops rounding
        # completely and draws sharp square corners! Every pill below pairs an
        # explicit min-height with a safe radius (radius <= min-height/2).
        base += f"""
        /* ---- Material 3 Expressive: borderless tonal containers & true pill shapes ---- */
        QFrame#sidebar {{ background: {sb_bg}; border: none;
                          border-top-right-radius: 24px; border-bottom-right-radius: 24px; }}
        QFrame#statusbar {{ background: {sb_bg}; border: none; margin: 0; }}
        QFrame#card, QFrame#panel {{ background: {p['surface']}; border: none;
                                     border-radius: 20px; }}
        QFrame#card[selected="true"] {{ border: 2px solid {p['accent']}; }}
        QFrame#kpi0 {{ background: {p_cont}; border: none; border-radius: 20px; }}
        QFrame#kpi0 QLabel {{ color: {on_p_cont}; }}
        QFrame#kpi1 {{ background: {s_cont}; border: none; border-radius: 20px; }}
        QFrame#kpi1 QLabel {{ color: {on_s_cont}; }}
        QFrame#kpi2 {{ background: {t_cont}; border: none; border-radius: 20px; }}
        QFrame#kpi2 QLabel {{ color: {on_t_cont}; }}
        QLabel#h1 {{ font-size: 22pt; font-weight: 700; }}
        QLabel#h2 {{ font-size: 13pt; font-weight: 700; }}
        QLabel#caps {{ font-size: 8.5pt; font-weight: 700; color: {p['accent']}; }}
        QLabel#metric {{ font-size: 23pt; font-weight: 700; }}
        QPushButton {{ background: {p['surface2']}; color: {p['text']};
                       border: none; border-radius: 14px;
                       min-height: 20px; padding: 6px 12px; font-weight: 600; }}
        QPushButton:hover {{ background: {surf3}; }}
        QPushButton#primary {{ background: {p['accent']}; color: {on_acc};
                               border: none; border-radius: 16px;
                               min-height: 22px; padding: 6px 15px; font-weight: 700; }}
        QPushButton#primary:hover {{ background: {p_cont}; color: {on_p_cont}; }}
        QPushButton#ghost {{ background: transparent; color: {p['subtext']};
                             border: 1px solid {p['border']}; border-radius: 14px;
                             min-height: 20px; padding: 6px 12px; }}
        QPushButton#ghost:hover {{ background: {p['surface2']}; color: {p['text']};
                                   border-color: transparent; }}
        QPushButton#nav {{ text-align: left; border: none; border-radius: 18px;
                           min-height: 24px; padding: 9px 16px; background: {sb_bg};
                           color: {p['subtext']}; font-size: 9.5pt; font-weight: 500; }}
        QPushButton#nav:hover {{ background: {p['surface2']}; color: {p['text']}; }}
        QPushButton#nav:checked {{ background: {p_cont}; color: {on_p_cont};
                                   font-weight: 700; }}
        QPushButton#segment {{ background: {p['surface2']}; color: {p['subtext']};
                               border: none; border-radius: 15px;
                               min-height: 20px; padding: 7px 20px; }}
        QPushButton#segment:checked {{ background: {p_cont}; color: {on_p_cont};
                                       font-weight: 700; }}
        QPushButton#chip {{ background: {p['surface2']}; color: {p['subtext']};
                            border: none; border-radius: 13px;
                            min-height: 18px; padding: 5px 14px; }}
        QPushButton#chip:checked {{ background: {p_cont}; color: {on_p_cont};
                                    font-weight: 700; }}
        QToolButton#range {{ background: {p['surface2']}; border: none;
                             border-radius: 13px; padding: 6px 14px; font-weight: 600; }}
        QToolButton#range:hover {{ background: {surf3}; }}
        QPushButton#date {{ background: {p['surface2']}; border: none;
                            border-radius: 13px; min-height: 18px; padding: 5px 12px; }}
        QPushButton#date:hover {{ background: {surf3}; }}
        QToolButton#step {{ background: {p['surface2']}; border: none;
                            border-radius: 13px; padding: 5px 10px; }}
        QToolButton#step:hover {{ background: {surf3}; }}
        QLineEdit, QComboBox {{
            background: {p['surface2']}; border: 2px solid transparent;
            border-radius: 14px; min-height: 20px; padding: 5px 14px; }}
        QSpinBox, QDoubleSpinBox {{
            background: {p['surface2']}; border: 2px solid transparent;
            border-radius: 12px; min-height: 20px; padding: 5px 26px 5px 12px; }}
        QSpinBox > QLineEdit, QDoubleSpinBox > QLineEdit {{
            background: transparent; border: none; border-radius: 0;
            min-height: 0; padding: 0 4px 0 6px; }}
        QLineEdit:focus, QComboBox:focus, QSpinBox:focus, QDoubleSpinBox:focus {{
            background: {p['surface']}; border: 2px solid {p['accent']}; }}
        QSpinBox::up-button, QSpinBox::down-button,
        QDoubleSpinBox::up-button, QDoubleSpinBox::down-button {{
            subcontrol-origin: border; width: 22px; background: transparent; border: none; }}
        QTableWidget {{ background: {p['surface']}; border: none;
                        border-radius: 18px; gridline-color: transparent; }}
        QHeaderView::section {{ background: {p['surface2']}; color: {p['subtext']};
                                border: none; padding: 8px 10px; font-weight: 600; }}
        QTableWidget::item {{ padding: 6px 8px; }}
        QTableWidget::item:selected {{ background: {p_cont}; color: {on_p_cont}; }}
        QTabWidget::pane {{ border: none; border-radius: 18px;
                            background: transparent; margin-top: 8px; }}
        QTabBar::tab {{ background: {p['surface2']}; color: {p['subtext']};
                        border: none; padding: 8px 18px; margin-right: 6px;
                        border-radius: 15px; font-weight: 600; }}
        QTabBar::tab:hover:!selected {{ background: {surf3}; color: {p['text']}; }}
        QTabBar::tab:selected {{ background: {p_cont}; color: {on_p_cont};
                                 font-weight: 700; }}
        QTabWidget#sub > QTabBar::tab {{ background: {p['surface2']}; border-radius: 13px;
                                         padding: 6px 14px; border-bottom: none;
                                         margin-right: 6px; }}
        QTabWidget#sub > QTabBar::tab:selected {{ background: {p_cont}; color: {on_p_cont};
                                                  border-bottom: none; font-weight: 700; }}
        QMenu {{ background: {p['surface']}; border: 1px solid {p['border']};
                 border-radius: 16px; padding: 6px; }}
        QMenu::item {{ border-radius: 10px; padding: 7px 16px; }}
        QMenu::item:selected {{ background: {p_cont}; color: {on_p_cont}; }}
        QComboBox QAbstractItemView {{ background: {p['surface']}; border: 1px solid {p['border']};
                                       border-radius: 14px; padding: 4px;
                                       selection-background-color: {p_cont};
                                       selection-color: {on_p_cont}; }}
        QCheckBox::indicator {{ width: 17px; height: 17px; border-radius: 6px;
                                border: 2px solid {p['subtext']}; background: transparent; }}
        QCheckBox::indicator:checked {{ background: {p['accent']}; border-color: {p['accent']}; }}
        QProgressBar {{ background: {p['surface2']}; border: none; border-radius: 9px; }}
        QProgressBar::chunk {{ border-radius: 9px; background: {p['accent']}; }}
        """
    return base


def paint_nav_icon(kind, colour="#b8aec9", size=18):
    """Crisp vector navigation icons for Material 3 Expressive navigation drawer."""
    pix = QPixmap(size, size)
    pix.fill(Qt.transparent)
    p = QPainter(pix)
    p.setRenderHint(QPainter.Antialiasing)
    pen = QPen(QColor(colour), 1.7, Qt.SolidLine, Qt.RoundCap, Qt.RoundJoin)
    p.setPen(pen)
    p.setBrush(Qt.NoBrush)
    if kind == "library":
        p.drawRoundedRect(QRectF(2.5, 2.5, 5.5, 5.5), 1.5, 1.5)
        p.drawRoundedRect(QRectF(10.0, 2.5, 5.5, 5.5), 1.5, 1.5)
        p.drawRoundedRect(QRectF(2.5, 10.0, 5.5, 5.5), 1.5, 1.5)
        p.drawRoundedRect(QRectF(10.0, 10.0, 5.5, 5.5), 1.5, 1.5)
    elif kind == "detection":
        p.drawEllipse(QRectF(2.5, 2.5, 13.0, 13.0))
        poly = QPainterPath()
        poly.moveTo(7.4, 6.0)
        poly.lineTo(12.2, 9.0)
        poly.lineTo(7.4, 12.0)
        poly.closeSubpath()
        p.fillPath(poly, QColor(colour))
    elif kind == "statistics":
        p.drawRoundedRect(QRectF(2.5, 10.0, 3.2, 5.5), 1.2, 1.2)
        p.drawRoundedRect(QRectF(7.4, 6.0, 3.2, 9.5), 1.2, 1.2)
        p.drawRoundedRect(QRectF(12.3, 3.0, 3.2, 12.5), 1.2, 1.2)
    elif kind == "screenshots":
        p.drawRoundedRect(QRectF(2.0, 4.5, 14.0, 10.5), 2.5, 2.5)
        p.drawEllipse(QRectF(6.5, 7.2, 5.0, 5.0))
        p.drawLine(QPointF(6.0, 4.5), QPointF(7.2, 2.8))
        p.drawLine(QPointF(7.2, 2.8), QPointF(10.8, 2.8))
        p.drawLine(QPointF(10.8, 2.8), QPointF(12.0, 4.5))
    elif kind == "settings":
        p.drawEllipse(QRectF(6.5, 6.5, 5.0, 5.0))
        p.drawEllipse(QRectF(3.0, 3.0, 12.0, 12.0))
    p.end()
    return QIcon(pix)


def paint_sun(size=18, colour="#f5c451"):
    pixmap = QPixmap(size, size)
    pixmap.fill(Qt.transparent)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing)
    centre = size / 2
    painter.setBrush(QColor(colour))
    painter.setPen(Qt.NoPen)
    painter.drawEllipse(QRectF(centre - 4, centre - 4, 8, 8))
    painter.setPen(QPen(QColor(colour), 1.6, Qt.SolidLine, Qt.RoundCap))
    import math
    for step in range(8):
        angle = math.radians(step * 45)
        painter.drawLine(
            centre + 5.6 * math.cos(angle), centre + 5.6 * math.sin(angle),
            centre + 8.0 * math.cos(angle), centre + 8.0 * math.sin(angle))
    painter.end()
    return QIcon(pixmap)


def paint_moon(size=18, colour="#f2f4f8", hole="#121212"):
    pixmap = QPixmap(size, size)
    pixmap.fill(Qt.transparent)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing)
    path = QPainterPath()
    path.addEllipse(QRectF(3, 3, 12, 12))
    cut = QPainterPath()
    cut.addEllipse(QRectF(7, 1.5, 12, 12))
    painter.setBrush(QColor(colour))
    painter.setPen(Qt.NoPen)
    painter.drawPath(path.subtracted(cut))
    painter.end()
    return QIcon(pixmap)


def gamepad_pixmap(colour="#b5bac1", size=14, ratio=None):
    """The little controller Discord puts in front of "Playing a game"."""
    ratio = ratio or 2.0
    width = int(round(size * 1.20))
    canvas = QPixmap(int(round(width * ratio)), int(round(size * ratio)))
    canvas.setDevicePixelRatio(ratio)
    canvas.fill(Qt.transparent)
    painter = QPainter(canvas)
    painter.setRenderHint(QPainter.Antialiasing, True)
    painter.setPen(Qt.NoPen)
    painter.setBrush(QColor(colour))
    # the two grips first, so the bar joins them into one silhouette
    painter.drawEllipse(QRectF(1.1, 5.1, 4.6, 6.0))
    painter.drawEllipse(QRectF(width - 5.7, 5.1, 4.6, 6.0))
    body = QPainterPath()
    body.addRoundedRect(QRectF(1.5, 2.3, width - 3.0, 7.2), 3.5, 3.5)
    painter.drawPath(body)
    # cut the d-pad and the two buttons out of the solid shape
    painter.setCompositionMode(QPainter.CompositionMode_Clear)
    painter.drawRoundedRect(QRectF(3.6, 3.9, 1.2, 4.6), 0.55, 0.55)
    painter.drawRoundedRect(QRectF(2.3, 5.3, 3.9, 1.2), 0.55, 0.55)
    painter.drawEllipse(QRectF(width - 5.1, 4.4, 1.4, 1.4))
    painter.drawEllipse(QRectF(width - 3.5, 6.2, 1.4, 1.4))
    painter.setCompositionMode(QPainter.CompositionMode_SourceOver)
    painter.end()
    return canvas


def square_pixmap(pixmap, size):
    """Cover-crop a pixmap to a square, so a full-radius clip is a circle."""
    if pixmap is None:
        return pixmap
    if not isinstance(pixmap, QPixmap):
        pixmap = QPixmap.fromImage(pixmap)
    if pixmap.isNull():
        return pixmap
    ratio = pixmap.devicePixelRatio() or 1.0
    pixels = int(round(size * ratio))
    scaled = pixmap.scaled(pixels, pixels, Qt.KeepAspectRatioByExpanding,
                           Qt.SmoothTransformation)
    left = max(0, (scaled.width() - pixels) // 2)
    top = max(0, (scaled.height() - pixels) // 2)
    cropped = scaled.copy(left, top, pixels, pixels)
    cropped.setDevicePixelRatio(ratio)
    return cropped


def fill_pixmap(pixmap, width, height, widget=None):
    """Scale a pixmap so it covers ``width x height``, then crop the middle.

    Discord paints the large image as a square thumbnail and the screenshot
    cards paint their art edge to edge, so a portrait cover that is merely
    fitted leaves strips of the widget's own background down the sides - the
    "off colour box" that showed up around covers.

    ``widget`` gives the pixel ratio to render at. Scaling to the plain logical
    size first and letting the screen stretch the result was what made the
    Discord thumbnail look soft on a 125 % or 150 % display.
    """
    if pixmap is None:
        return pixmap
    if not isinstance(pixmap, QPixmap):
        pixmap = QPixmap.fromImage(pixmap)
    if pixmap.isNull():
        return pixmap
    if widget is not None:
        try:
            ratio = max(1.0, float(widget.devicePixelRatioF()))
        except Exception:
            ratio = 1.0
    else:
        ratio = pixmap.devicePixelRatio() or 1.0
    pixels_w = max(1, int(round(width * ratio)))
    pixels_h = max(1, int(round(height * ratio)))
    scaled = pixmap.scaled(pixels_w, pixels_h, Qt.KeepAspectRatioByExpanding,
                           Qt.SmoothTransformation)
    left = max(0, (scaled.width() - pixels_w) // 2)
    top = max(0, (scaled.height() - pixels_h) // 2)
    cropped = scaled.copy(left, top, pixels_w, pixels_h)
    cropped.setDevicePixelRatio(ratio)
    return cropped


def ink_on(colour):
    """Black or white, whichever is readable on top of `colour`."""
    tint = QColor(colour)
    return "#0b1114" if tint.lightnessF() > 0.55 else "#ffffff"


def elapsed_stamp(seconds):
    """Discord's elapsed time: 2:58:34 once there is an hour, 12:34 below it."""
    seconds = max(0, int(seconds))
    hours, rest = divmod(seconds, 3600)
    if hours:
        return "%d:%02d:%02d" % (hours, rest // 60, rest % 60)
    return "%d:%02d" % (rest // 60, rest % 60)


# --------------------------------------------------------------------------- title bar
class SnapPreview(QWidget):
    """Windows-style "drop here to maximise" hint while dragging the title bar."""

    def __init__(self):
        super().__init__(None, Qt.ToolTip | Qt.FramelessWindowHint
                         | Qt.WindowStaysOnTopHint | Qt.WindowTransparentForInput)
        self.setAttribute(Qt.WA_TranslucentBackground)
        self.setAttribute(Qt.WA_ShowWithoutActivating)
        self._anim = None
        self._target = QRect()

    def show_target(self, target, animate_from=None):
        self._target = QRect(target)
        if animate_from is not None:
            self.setGeometry(QRect(animate_from))
            self._anim = QPropertyAnimation(self, b"geometry", self)
            self._anim.setDuration(130)
            self._anim.setStartValue(QRect(animate_from))
            self._anim.setEndValue(QRect(target))
            self._anim.setEasingCurve(QEasingCurve.OutCubic)
            self._anim.start()
        else:
            self.setGeometry(QRect(target))
        self.show()
        self.raise_()

    def hide_preview(self):
        if self._anim is not None:
            self._anim.stop()
            self._anim = None
        self.hide()

    def paintEvent(self, event):
        from PySide6.QtGui import QColor, QPainter, QPen
        painter = QPainter(self)
        painter.setRenderHint(QPainter.Antialiasing)
        painter.setPen(QPen(QColor(150, 175, 255, 200), 1.5))
        painter.setBrush(QColor(90, 130, 240, 45))
        painter.drawRoundedRect(self.rect().adjusted(1, 1, -1, -1), 10, 10)


class TitleLine(QFrame):
    """2px separator; fills itself so the colour is predictable."""

    def __init__(self):
        super().__init__()
        self.setFixedHeight(2)

    def paintEvent(self, event):
        theme = getattr(self.window(), "palette", DARK)
        if not isinstance(theme, dict):
            theme = DARK
        painter = QPainter(self)
        painter.fillRect(self.rect(), QColor(theme["border"]))
        painter.end()


class TitleStrip(QFrame):
    """Paints the title bar background itself.

    No stylesheet is used here on purpose: a stylesheet set on a parent leaks into
    its children and killed the hover state of the caption buttons.
    """

    def __init__(self):
        super().__init__()
        self.setFixedHeight(38)

    def paintEvent(self, event):
        theme = getattr(self.window(), "palette", DARK)
        if not isinstance(theme, dict):
            theme = DARK
        painter = QPainter(self)
        painter.fillRect(self.rect(), QColor(theme.get("surface2", theme["surface"])))
        painter.setPen(QColor(theme["border"]))
        line_y = max(0, self.height() - 2)
        painter.drawLine(0, line_y, self.width(), line_y)
        painter.end()


class TitleBar(QWidget):
    def __init__(self, window, on_theme):
        super().__init__(window)
        self._window = window
        self._drag = None
        self._was_maximized = False
        self.setObjectName("titlebar")
        self.setAttribute(Qt.WA_StyledBackground, True)
        self.setAutoFillBackground(False)
        self.setFixedHeight(36)

        row = QHBoxLayout(self)
        row.setContentsMargins(EDGE, 0, 8, 0)
        row.setSpacing(6)

        self.icon_label = QLabel()
        self.icon_label.setFixedSize(18, 18)
        self.icon_label.setAttribute(Qt.WA_TransparentForMouseEvents, True)
        row.addWidget(self.icon_label)
        self.title = QLabel("Hygger Presence")
        self.title.setObjectName("h2")
        # the first glyph was clipped: give the label a little breathing room
        self.title.setContentsMargins(3, 0, 0, 0)
        self.title.setIndent(0)
        self.title.setAttribute(Qt.WA_TransparentForMouseEvents, True)
        row.addWidget(self.title)
        row.addStretch(1)

        for name, kind, handler, object_name, tooltip in (
                ("minimise", "min", self._window.showMinimized, "winbtn", tr("Minimise")),
                ("maximise", "max", self._toggle_max, "winbtn", tr("Maximise")),
                ("close", "close", self._window.close, "close", tr("Close"))):
            button = QToolButton()
            button.setObjectName(object_name)
            button.setIcon(paint_caption(kind))
            button.setIconSize(QSize(13, 13))
            button.setFixedSize(32, 26)
            button.setToolTip(tooltip)
            button.setCursor(Qt.PointingHandCursor)
            button.clicked.connect(handler)
            setattr(self, name + "_button", button)
            row.addWidget(button)
        self.refresh_caption_icons()

    def refresh_caption_icons(self):
        maximised = self._window.isMaximized()
        self.maximise_button.setIcon(paint_caption("restore" if maximised else "max"))
        self.maximise_button.setToolTip(tr("Restore") if maximised else tr("Maximise"))

    def set_title_icon(self, icon):
        self.icon_label.setPixmap(icon.pixmap(18, 18))

    def set_theme(self, theme):
        self._theme = theme
        self.update()

    def _toggle_max(self):
        if self._window.isMaximized():
            self._window.showNormal()
        else:
            self._window.showMaximized()
        self.refresh_caption_icons()

    def mousePressEvent(self, event):
        if event.button() == Qt.LeftButton:
            if getattr(self._window, "native_snap", False):
                wh = self._window.windowHandle()
                if wh is not None and wh.startSystemMove():
                    event.accept()
                    return
            self._drag = _as_point(event.globalPosition()) - self._window.frameGeometry().topLeft()
            self._was_maximized = self._window.isMaximized()
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event):
        if self._drag and event.buttons() & Qt.LeftButton:
            if self._was_maximized:
                # restore to the size the window had before it was maximised and
                # keep the pointer on the same spot of the title bar
                position = _as_point(event.globalPosition())
                normal = self._window.normalGeometry()
                width = normal.width() if normal.width() >= 400 else max(
                    900, self._window.width() // 2)
                height = normal.height() if normal.height() >= 300 else max(
                    620, self._window.height() // 2)
                screen = QApplication.screenAt(position) or QApplication.primaryScreen()
                area = screen.availableGeometry() if screen is not None else None
                ratio = position.x() / max(1, self._window.width())
                ratio = min(0.9, max(0.1, ratio))
                self._window.showNormal()
                self._window.resize(int(width), int(height))
                x = int(position.x() - width * ratio)
                y = int(position.y() - 18)
                if area is not None:
                    x = min(max(x, area.left()), max(area.left(), area.right() - width))
                    y = min(max(y, area.top()), max(area.top(), area.bottom() - height))
                self._window.move(x, y)
                self._drag = position - self._window.frameGeometry().topLeft()
                self._was_maximized = False
                self.refresh_caption_icons()
                super().mouseMoveEvent(event)
                return
            position = _as_point(event.globalPosition())
            self._window.move(position - self._drag)
            screen = QApplication.screenAt(position) or QApplication.primaryScreen()
            if screen is not None and position.y() <= screen.geometry().top() + 8 \
                    and not self._window.isMaximized():
                target = screen.availableGeometry()
                start = QRect(position.x() - 90, target.top() + 36, 180, 96)
                self._window.show_snap_preview(target, start)
            else:
                self._window.hide_snap_preview()
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event):
        if self._drag is None:
            super().mouseReleaseEvent(event)
            return
        if self._window.snap_preview_visible():
            self._window.hide_snap_preview()
            self._window.showMaximized()
            self.refresh_caption_icons()
        else:
            self._window.hide_snap_preview()
        self._drag = None
        super().mouseReleaseEvent(event)

    def mouseDoubleClickEvent(self, event):
        if event.button() == Qt.LeftButton:
            self._toggle_max()
            event.accept()
            return
        super().mouseDoubleClickEvent(event)

    def paintEvent(self, event):
        painter = QPainter(self)
        painter.setPen(Qt.NoPen)
        painter.setBrush(QColor(self._window.palette_bg))
        painter.drawRect(self.rect())
        painter.end()


# --------------------------------------------------------------- cover helpers
COVER_MAX = QSize(320, 440)          # biggest cover kept in memory (2x DPR safe)
MAX_COVER_RAM = 80                     # cap decoded QImages in RAM (disk holds 400)
SQUARE_COVER_SIZE = 512              # the Discord crop is square and this big


def scaled_for(image, width, height, widget=None, mode=None):
    """Scale a QImage/QPixmap for display, honouring the screen's pixel ratio.

    Qt paints a pixmap with ``setDevicePixelRatio`` at its logical size. The old
    code scaled to the label size in device pixels and painted that over a
    twice-as-large area on a 150/200 % screen, which is why the covers looked
    blurry.
    """
    if image is None:
        return QPixmap()
    pixmap = image if isinstance(image, QPixmap) else QPixmap.fromImage(image)
    if pixmap.isNull():
        return QPixmap()
    ratio = 1.0
    if widget is not None:
        try:
            ratio = max(1.0, float(widget.devicePixelRatioF()))
        except Exception:
            ratio = 1.0
    mode = Qt.KeepAspectRatio if mode is None else mode
    scaled = pixmap.scaled(int(round(width * ratio)), int(round(height * ratio)),
                           mode, Qt.SmoothTransformation)
    scaled.setDevicePixelRatio(ratio)
    return scaled


def rounded_pixmap(pixmap, radius):
    """Clip a pixmap to a rounded rectangle (the Discord card has round corners)."""
    if pixmap is None:
        return pixmap
    if not isinstance(pixmap, QPixmap):
        pixmap = QPixmap.fromImage(pixmap)
    if pixmap.isNull():
        return pixmap
    radius = max(0.0, float(radius))
    if radius <= 0:
        return pixmap
    ratio = pixmap.devicePixelRatio() or 1.0
    width = pixmap.width()
    height = pixmap.height()
    # Paint in device pixels on a 1:1 painter. A painter that already scales by
    # the pixel ratio put the clip path and the image in different coordinate
    # systems, so only the top left corner came out rounded.
    box = QRectF(0, 0, width, height)
    path = QPainterPath()
    pixels = radius * ratio
    if pixels * 2 >= min(width, height) - 0.01:
        path.addEllipse(box)          # a circle, not a rounded square
    else:
        path.addRoundedRect(box, pixels, pixels)
    # The result needs a real alpha channel: QPixmap.fill(Qt.transparent) on a
    # plain pixmap turns black on Windows instead of transparent.
    result = QImage(width, height, QImage.Format_ARGB32_Premultiplied)
    result.fill(Qt.transparent)
    painter = QPainter(result)
    painter.setRenderHint(QPainter.Antialiasing, True)
    painter.setRenderHint(QPainter.SmoothPixmapTransform, True)
    painter.setClipPath(path)
    painter.drawPixmap(box, pixmap, QRectF(0, 0, width, height))
    painter.end()
    # only now: the ratio is for the screen, not for the painter above
    result.setDevicePixelRatio(ratio)
    return QPixmap.fromImage(result)


COVER_WORKERS = 4                   # parallel cover downloads
COVER_CACHE_FILES = 400             # keep the cover cache from growing for ever


def cover_cache_dir():
    return Path(store.APP_DIR) / "covers" / "cache"


def cover_cache_file(url):
    digest = hashlib.md5(url.encode("utf-8")).hexdigest()
    return cover_cache_dir() / ("%s.img" % digest)


def cover_bytes_from_disk(url):
    """The exact bytes of a cover fetched earlier, or None (2.3.0)."""
    path = cover_cache_file(url)
    try:
        if path.exists():
            return path.read_bytes()
    except OSError:
        pass
    return None


def cover_bytes_to_disk(url, data):
    """Remember a cover between runs: thirteen downloads at every start cost
    more CPU and RAM than drawing the whole window."""
    path = cover_cache_file(url)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    except OSError as error:
        debug_log("cover cache write failed: %s" % error)
        return
    try:
        files = sorted(path.parent.glob("*.img"),
                       key=lambda item: item.stat().st_mtime)
        for old in files[:max(0, len(files) - COVER_CACHE_FILES)]:
            try:
                old.unlink()
            except OSError:
                pass
    except OSError:
        pass


class NoWheelSpinBox(QSpinBox):
    """A spin box that ignores the wheel unless it has keyboard focus."""

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setFocusPolicy(Qt.StrongFocus)
        if self.lineEdit() is not None:
            self.lineEdit().setTextMargins(8, 0, 0, 0)

    def wheelEvent(self, event):            # noqa: N802 - Qt naming
        if self.hasFocus():
            super().wheelEvent(event)
        else:
            event.ignore()


class NoWheelCombo(QComboBox):
    """A combo box that ignores the wheel unless it has keyboard focus.

    Without this, scrolling a page past a combo silently changes the setting; a
    click (or Tab) is needed before the wheel does anything.
    """

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setFocusPolicy(Qt.StrongFocus)

    def wheelEvent(self, event):            # noqa: N802 - Qt naming
        if self.hasFocus():
            super().wheelEvent(event)
        else:
            event.ignore()


def _combo_width(combo, items, extra=52):
    """Minimum width that shows every item without clipping it."""
    metrics = combo.fontMetrics()
    widest = max(metrics.horizontalAdvance(str(item)) for item in items)
    return widest + extra


def view_mode_pixmap(mode, size=20, colour="#9aa0aa"):
    """Drawn icon for the list/grid switch: three rows, or four tiles."""
    ratio = 2
    pixmap = QPixmap(size * ratio, size * ratio)
    pixmap.fill(Qt.transparent)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing)
    painter.scale(ratio, ratio)
    painter.setPen(Qt.NoPen)
    painter.setBrush(QColor(colour))
    if mode == "grid":
        side, gap = 7.0, 2.4
        for row in range(2):
            for column in range(2):
                painter.drawRoundedRect(
                    QRectF(1.8 + column * (side + gap),
                           1.8 + row * (side + gap), side, side), 1.8, 1.8)
    else:
        for row in range(3):
            y = 3.4 + row * 5.6
            painter.drawRoundedRect(QRectF(1.8, y, 3.2, 3.2), 1.0, 1.0)
            painter.drawRoundedRect(QRectF(6.8, y + 0.6, 11.4, 2.0), 1.0, 1.0)
    painter.end()
    pixmap.setDevicePixelRatio(ratio)
    return pixmap


# --------------------------------------------------------------- table headers
def fill_column_menu(menu, table):
    """One checkable entry per column; the last visible column is never hidden."""
    header = table.horizontalHeader()

    def set_visible(index, checked):
        if not checked:
            shown = [i for i in range(table.columnCount())
                     if not header.isSectionHidden(i)]
            if len(shown) <= 1:
                return
        header.setSectionHidden(index, not checked)

    for index in range(table.columnCount()):
        item = table.horizontalHeaderItem(index)
        action = menu.addAction(item.text() if item is not None else str(index))
        action.setCheckable(True)
        action.setChecked(not header.isSectionHidden(index))
        action.triggered.connect(
            lambda checked=False, i=index: set_visible(i, checked))
    menu.addSeparator()
    menu.addAction(tr("Show all columns"),
                   lambda: [header.setSectionHidden(i, False)
                            for i in range(table.columnCount())])
    return menu


def attach_column_tools(table, key, window):
    """Movable + hideable columns, remembered under config ui["header_<key>"].

    Returns the function that writes the state, so a page can flush it on quit.
    """
    header = table.horizontalHeader()
    header.setSectionsMovable(True)
    header.setContextMenuPolicy(Qt.CustomContextMenu)
    ui = window.config.setdefault("ui", {})
    stored = ui.get("header_%s" % key)
    if stored:
        try:
            from PySide6.QtCore import QByteArray
            header.restoreState(QByteArray.fromBase64(stored.encode("ascii")))
        except Exception:
            pass

    def remember(*_args):
        try:
            ui["header_%s" % key] = bytes(header.saveState().toBase64()).decode("ascii")
        except Exception:
            pass

    timer = QTimer(table)
    timer.setSingleShot(True)
    timer.setInterval(500)
    timer.timeout.connect(remember)
    header.sectionResized.connect(lambda *_a: timer.start())
    header.sectionMoved.connect(lambda *_a: timer.start())

    def show_menu(pos):
        menu = QMenu(table)
        fill_column_menu(menu, table)
        menu.exec(header.mapToGlobal(pos))

    header.customContextMenuRequested.connect(show_menu)
    return remember


# ---------------------------------------------------------------- cover widgets
class CoverCard(QFrame):
    """One cover in the grid layout; the details appear while the mouse hovers."""

    WIDTH = 168
    HEIGHT = 262

    def __init__(self, page, game):
        super().__init__(page)
        self.page = page
        self.game = game
        self._cover = None
        self._selected = False
        self._hover = False
        self.setFixedSize(self.WIDTH, self.HEIGHT)
        self.setCursor(Qt.PointingHandCursor)
        self.setAttribute(Qt.WA_Hover, True)
        self.setMouseTracking(True)
        self.setToolTip(page.display_title(game))
        url = game.get("image") or ""
        if url:
            self.page.window.request_cover(url, self._got_cover)

    # ---------- data
    def _got_cover(self, _url, image):
        if image is not None and not image.isNull():
            self._cover = image
            self.update()

    def set_selected(self, selected):
        if bool(selected) != self._selected:
            self._selected = bool(selected)
            self.update()

    def _rows(self):
        from .core import format_time
        page = self.page
        game = self.game
        total = game.get("total_seconds", 0)
        if page.engine.game is game:
            total = page.engine.total_seconds
        exe_text = Path(game["exe"]).name if (game.get("exe") or "").strip() else tr("Not linked")
        return ((tr("Total time"), format_time(total)),
                (tr("Last read"), page.last_read_text(game)),
                (tr("Executable"), exe_text))

    # ---------- painting
    def paintEvent(self, _event):
        theme = self.page.window.palette
        painter = QPainter(self)
        painter.setRenderHints(QPainter.Antialiasing | QPainter.SmoothPixmapTransform)
        rect = QRectF(self.rect()).adjusted(0.6, 0.6, -0.6, -0.6)
        path = QPainterPath()
        path.addRoundedRect(rect, 12, 12)
        painter.setClipPath(path)
        painter.fillPath(path, QColor(theme["surface"]))
        if self._cover is not None:
            pixmap = scaled_for(self._cover, self.width(), self.height(), self,
                                Qt.KeepAspectRatioByExpanding)
            ratio = pixmap.devicePixelRatio() or 1.0
            painter.drawPixmap(
                QPoint(int((self.width() - pixmap.width() / ratio) / 2),
                       int((self.height() - pixmap.height() / ratio) / 2)), pixmap)
        else:
            painter.setPen(QColor(theme["subtext"]))
            painter.drawText(self.rect(), Qt.AlignCenter, "VN")
        if self._hover:
            gradient = QLinearGradient(0, self.height() * 0.18, 0, self.height())
            gradient.setColorAt(0.0, QColor(0, 0, 0, 0))
            gradient.setColorAt(0.55, QColor(0, 0, 0, 175))
            gradient.setColorAt(1.0, QColor(0, 0, 0, 238))
            painter.fillRect(self.rect(), gradient)
            title_font = self.font()
            title_font.setBold(True)
            title_font.setPointSizeF(max(8.0, title_font.pointSizeF()))
            painter.setFont(title_font)
            painter.setPen(QColor("#ffffff"))
            metrics = painter.fontMetrics()
            title = metrics.elidedText(self.page.display_title(self.game),
                                       Qt.ElideRight, self.width() - 24)
            painter.drawText(QRect(12, self.height() - 96, self.width() - 24, 22),
                             Qt.AlignLeft | Qt.AlignVCenter, title)
            row_font = self.font()
            row_font.setPointSizeF(max(7.5, row_font.pointSizeF() - 1.0))
            painter.setFont(row_font)
            y = self.height() - 68
            for label, value in self._rows():
                painter.setPen(QColor("#aeb4c0"))
                painter.drawText(QRect(12, y, self.width() - 24, 18),
                                 Qt.AlignLeft | Qt.AlignVCenter, label)
                painter.setPen(QColor("#ffffff"))
                painter.drawText(QRect(12, y, self.width() - 24, 18),
                                 Qt.AlignRight | Qt.AlignVCenter,
                                 painter.fontMetrics().elidedText(
                                     value, Qt.ElideRight, self.width() - 96))
                y += 20
        painter.setClipping(False)
        colour = theme["accent"] if self._selected else theme["border"]
        painter.setPen(QPen(QColor(colour), 1.8 if self._selected else 1.0))
        painter.drawPath(path)

    # ---------- events
    def enterEvent(self, event):
        self._hover = True
        self.update()
        super().enterEvent(event)

    def leaveEvent(self, event):
        self._hover = False
        self.update()
        super().leaveEvent(event)

    def mousePressEvent(self, event):
        if event.button() == Qt.LeftButton:
            self.page.select_game(self.game)
        super().mousePressEvent(event)

    def mouseDoubleClickEvent(self, event):
        if event.button() == Qt.LeftButton:
            self.page.edit_game(self.game)
            return
        super().mouseDoubleClickEvent(event)

    def contextMenuEvent(self, event):
        self.page.show_game_menu(self.game, event.globalPos())
        event.accept()


# --------------------------------------------------------------------------- pages
class Page(QWidget):
    def __init__(self, window):
        super().__init__()
        self.window = window
        self.app = window.app
        self.engine = window.engine


class LibraryPage(Page):
    """The library: a table, or a wall of covers (2.3.0 layout switch)."""

    COLUMNS = ("Title", "Total time", "Last read", "Executable")
    WIDTHS = (400, 110, 105, 170)
    LIST = "list"
    GRID = "grid"

    def __init__(self, window):
        super().__init__(window)
        self._cards = []
        self._last_read = {}
        self._page = 1
        self._filtered_games = []
        self.view_mode = self.LIST
        outer = QVBoxLayout(self)
        outer.setContentsMargins(20, 16, 20, 16)
        outer.setSpacing(12)

        head = QHBoxLayout()
        self.heading = QLabel(tr("Library"))
        self.heading.setObjectName("h1")
        head.addWidget(self.heading)
        head.addStretch(1)
        self.vndb_sync_button = QPushButton(tr("Sync VNDB"))
        self.vndb_sync_button.setToolTip(
            tr("Import and update games from your VNDB list"))
        self.vndb_sync_button.clicked.connect(lambda: self.sync_vndb_library(silent=False))
        head.addWidget(self.vndb_sync_button)
        self.vndb_all_button = QPushButton(tr("Fetch all info & ratings").replace("&", "&&"))
        self.vndb_all_button.setToolTip(
            tr("Fetch metadata and ratings from VNDB, Bangumi, and ErogameScape for all games"))
        self.vndb_all_button.clicked.connect(self.fetch_all_vndb)
        head.addWidget(self.vndb_all_button)
        head.addSpacing(8)
        self.filter_box = NoWheelCombo()
        for label, key in (
            ("All", "all"),
            ("Manual", "manual"),
            ("VNDB List", "vndb_list"),
            ("Manual + VNDB", "both"),
            ("VNDB only (synced)", "vndb_only"),
            ("Linked (.exe)", "linked"),
            ("Not linked", "unlinked"),
            ("Playing", "Playing"),
            ("Finished", "Finished"),
            ("Stalled", "Stalled"),
            ("Dropped", "Dropped"),
            ("Wishlist", "Wishlist"),
        ):
            self.filter_box.addItem(tr(label), key)
        saved_filter = (self.window.config.get("ui") or {}).get("library_filter", "all")
        sync_on = bool(((self.window.config or {}).get("vndb") or {}).get("enable_list_sync", False))
        fidx = self.filter_box.findData(saved_filter) if sync_on else 0
        self.filter_box.blockSignals(True)
        self.filter_box.setCurrentIndex(fidx if fidx >= 0 else 0)
        self.filter_box.blockSignals(False)
        self.filter_box.setMinimumWidth(136)
        self.filter_box.currentIndexChanged.connect(self._filter_changed)
        head.addWidget(self.filter_box)
        self.search = QLineEdit()
        self.search.setPlaceholderText(tr("Search title, developer, exe…"))
        self.search.setFixedWidth(220)
        self.search.textChanged.connect(self._reset_and_refresh)
        head.addWidget(self.search)
        # list <-> covers, then refresh: both are 28 px icon buttons
        self.view_button = QToolButton()
        self.view_button.setObjectName("flatbtn")
        self.view_button.setCursor(Qt.PointingHandCursor)
        self.view_button.setFixedSize(28, 28)
        self.view_button.setIconSize(QSize(20, 20))
        self.view_button.clicked.connect(self.toggle_view)
        head.addWidget(self.view_button)
        self.refresh_button = QToolButton()
        self.refresh_button.setObjectName("flatbtn")
        self.refresh_button.setToolTip(tr("Refresh list"))
        self.refresh_button.setCursor(Qt.PointingHandCursor)
        self.refresh_button.setFixedSize(28, 28)
        self.refresh_button.setIconSize(QSize(20, 20))
        head.addWidget(self.refresh_button)
        outer.addLayout(head)

        self.progress_row = QWidget()
        prow = QHBoxLayout(self.progress_row)
        prow.setContentsMargins(0, 0, 0, 0)
        prow.setSpacing(8)
        self.vndb_progress = QProgressBar()
        self.vndb_progress.setTextVisible(False)
        self.vndb_progress.setFixedHeight(16)
        prow.addWidget(self.vndb_progress, 1)
        self.stop_job_button = QPushButton(tr("Stop"))
        self.stop_job_button.clicked.connect(self._stop_active_job)
        prow.addWidget(self.stop_job_button)
        self.progress_row.hide()
        outer.addWidget(self.progress_row)
        self.vndb_notes = QLabel("")
        self.vndb_notes.setObjectName("sub")
        self.vndb_notes.hide()
        outer.addWidget(self.vndb_notes)
        self._vndb_thread = None
        self._sync_thread = None
        self._vndb_cancel = None
        self._sync_cancel = None

        self.table = QTableWidget(0, len(self.COLUMNS))
        self.table.setHorizontalHeaderLabels([tr(name) for name in self.COLUMNS])
        self.table.verticalHeader().setVisible(False)
        self.table.setSelectionBehavior(QTableWidget.SelectRows)
        self.table.setSelectionMode(QTableWidget.SingleSelection)
        # no in-place editors: double-click opens the editor dialog instead
        self.table.setEditTriggers(QTableWidget.NoEditTriggers)
        self.table.setVerticalScrollMode(QTableWidget.ScrollPerPixel)
        self.table.setHorizontalScrollMode(QTableWidget.ScrollPerPixel)
        self.table.horizontalHeader().setStretchLastSection(True)
        stored = (self.window.config.get("ui") or {}).get("library_columns")
        for index, width in enumerate(stored or self.WIDTHS):
            if index < self.table.columnCount():
                self.table.setColumnWidth(index, int(width))
        self.table.horizontalHeader().sectionResized.connect(self._remember_columns)
        self.table.doubleClicked.connect(lambda _i: self.edit_selected())
        self.table.itemSelectionChanged.connect(self._sync_card_selection)
        # 2.3.0: movable columns, hideable from the header's right-click menu
        self._remember_header = attach_column_tools(self.table, "library", self.window)

        self.empty_hint = QLabel(
            "No games in your library yet.\n\n"
            "Click “Add game” below to link a visual novel, enable VNDB sync in Settings → VNDB & Ratings,\n"
            "or import an existing 1.x library in Settings → General.")
        self.empty_hint.setObjectName("sub")
        self.empty_hint.setAlignment(Qt.AlignCenter)

        self.grid_host = FlowPanel()
        self.grid_flow = self.grid_host.flow
        self.grid_flow.setContentsMargins(0, 0, 0, 8)
        self.grid_scroll = _CleanScrollArea()
        self.grid_scroll.setWidgetResizable(True)
        self.grid_scroll.setFrameShape(QFrame.NoFrame)
        self.grid_scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        self.grid_scroll.setWidget(self.grid_host)
        self.grid_scroll.hide()

        outer.addWidget(self.empty_hint, 1)
        outer.addWidget(self.table, 1)
        outer.addWidget(self.grid_scroll, 1)

        self.pager_row = QWidget()
        pager = QHBoxLayout(self.pager_row)
        pager.setContentsMargins(0, 0, 0, 0)
        pager.setSpacing(8)
        self.prev_page_btn = QPushButton("\u2039  " + tr("Prev"))
        self.prev_page_btn.clicked.connect(lambda: self._step_page(-1))
        pager.addWidget(self.prev_page_btn)
        self.page_label = QLabel("")
        self.page_label.setObjectName("sub")
        pager.addWidget(self.page_label)
        self.next_page_btn = QPushButton(tr("Next") + "  \u203a")
        self.next_page_btn.clicked.connect(lambda: self._step_page(1))
        pager.addWidget(self.next_page_btn)
        pager.addStretch(1)
        per_lbl = QLabel(tr("Per page:"))
        per_lbl.setObjectName("sub")
        pager.addWidget(per_lbl)
        self.page_size_box = NoWheelCombo()
        saved_size = (self.window.config.get("ui") or {}).get("library_page_size", 50)
        try:
            saved_size = int(saved_size)
        except Exception:
            saved_size = 50
        for label, val in (("25", 25), ("50", 50), ("100", 100), ("200", 200), (tr("All"), 0)):
            self.page_size_box.addItem(label, val)
        pidx = self.page_size_box.findData(saved_size)
        self.page_size_box.setCurrentIndex(pidx if pidx >= 0 else 1)
        self.page_size_box.currentIndexChanged.connect(self._page_size_changed)
        pager.addWidget(self.page_size_box)
        outer.addWidget(self.pager_row)

        toolbar = QHBoxLayout()
        toolbar.setSpacing(6)
        self.start_button = QPushButton(tr("Start"))
        self.start_button.setObjectName("primary")
        self.start_button.setMenu(self._build_start_menu())
        self.add_button = QPushButton(tr("Add game"))
        self.edit_button = QPushButton(tr("Edit"))
        self.remove_button = QPushButton(tr("Remove"))
        self.vndb_button = QPushButton(tr("View on VNDB"))
        self.folder_button = QPushButton(tr("Open in folder"))
        self.folder_button.setToolTip(tr("Show the game's .exe in Explorer"))
        self.cover_button = QPushButton(tr("Change cover"))
        self.cover_button.setToolTip(tr("Pick one of the VN covers from VNDB"))
        self.sync_button = QPushButton(tr("Sync totals"))
        self.sync_button.setToolTip(
            tr("Raise this game's total to the play time stats.db recorded"))
        self.clear_button = QPushButton(tr("Clear presence"))
        self.clear_button.setObjectName("danger")
        self.clear_button.setToolTip(tr("Clear the Discord card now (it comes back on the next tick)"))
        for button in (self.start_button, self.add_button, self.edit_button,
                       self.remove_button, self.vndb_button, self.cover_button,
                       self.folder_button, self.sync_button):
            toolbar.addWidget(button)
        toolbar.addStretch(1)
        toolbar.addWidget(self.clear_button)
        outer.addLayout(toolbar)

        self.add_button.clicked.connect(self.add_game)
        self.edit_button.clicked.connect(self.edit_selected)
        self.sync_button.clicked.connect(self.sync_selected)
        self.remove_button.clicked.connect(self.remove_selected)
        self.vndb_button.clicked.connect(self.open_vndb)
        self.folder_button.clicked.connect(self.open_in_folder)
        self.refresh_button.clicked.connect(self.refresh)
        self.clear_button.clicked.connect(lambda: self.engine.clear_now())
        self.cover_button.clicked.connect(self.change_cover)
        self.table.setContextMenuPolicy(Qt.CustomContextMenu)
        self.table.customContextMenuRequested.connect(self._table_menu)
        # the play time of the row that is running changes every second; the
        # list follows it while it is on screen. Created once here - rebuilding
        # it in update_icons() would leak one timer per theme change.
        self._live_game = None
        self._live_timer = QTimer(self)
        self._live_timer.setInterval(1000)
        self._live_timer.timeout.connect(self._live_refresh)
        self._apply_view(self._stored_view(), rebuild=False)
        self.update_icons()
        self.update_vndb_controls()
        self.refresh()

    # ------------------------------------------------------------ chrome
    def update_icons(self):
        """Repaint the small drawn icons in the current theme's text colour."""
        colour = self.window.palette["subtext"]
        if hasattr(self, "refresh_button"):
            self.refresh_button.setIcon(QIcon(reload_pixmap(20, colour)))
        if hasattr(self, "view_button"):
            target = self.GRID if self.view_mode == self.LIST else self.LIST
            self.view_button.setIcon(QIcon(view_mode_pixmap(target, 20, colour)))
            self.view_button.setToolTip(tr("Show the covers as a grid")
                                        if target == self.GRID else tr("Show the list"))

    def retranslate(self):
        """Header captions: table headers are not part of the label registry."""
        self.heading.setText(tr("Library"))
        self.table.setHorizontalHeaderLabels([tr(name) for name in self.COLUMNS])
        self.update_icons()

    # ------------------------------------------------------------ view mode
    def _stored_view(self):
        config = self.window.config or {}
        ui_config = config.get("ui") or {}
        view = ui_config.get("library_view") or config.get("library_view")
        return self.GRID if view == self.GRID else self.LIST

    def _apply_view(self, mode, rebuild=True):
        self.view_mode = self.GRID if mode == self.GRID else self.LIST
        grid = self.view_mode == self.GRID
        has_games = bool(self.window.visible_games)
        if grid and rebuild:
            # build while the scroll area is still hidden, then show it: a card
            # added to a hidden panel used to stay unpainted until a resize
            self._rebuild_grid(self.window.visible_games)
        self.table.setVisible(not grid and has_games)
        self.grid_scroll.setVisible(grid and has_games)
        self.update_icons()
        if grid:
            # the wrapped height depends on the viewport width, which is only
            # known once the scroll area is on screen
            QTimer.singleShot(0, self.grid_host.relayout)

    def toggle_view(self):
        mode = self.GRID if self.view_mode == self.LIST else self.LIST
        self._apply_view(mode)
        self.window.config.setdefault("ui", {})["library_view"] = mode
        try:
            store.save_config(self.window.config)
        except Exception:
            pass

    def _rebuild_grid(self, games):
        self.grid_host.clear()
        self._cards = []
        for game in games:
            card = CoverCard(self, game)
            self.grid_host.add(card)
            self._cards.append(card)
        # every add() above already refit the height; this settles the width
        # dependent parts once the panel is on screen
        self.grid_host.relayout()
        self._sync_card_selection()

    def _sync_card_selection(self):
        selected = self.selected()
        for card in self._cards:
            card.set_selected(card.game is selected)

    def _read_last_read(self):
        stats = getattr(self.engine, "stats", None)
        if stats is None:
            return {}
        try:
            return stats.last_read() or {}
        except Exception:
            return {}

    def last_read_text(self, game):
        """The newest day this game appears in stats.db, or an em dash."""
        if not self._last_read:
            return "—"
        keys = []
        if game.get("vndb_id"):
            keys.append("vn:%s" % game["vndb_id"])
        keys.append(game.get("original") or game.get("title") or "")
        keys.append(Path(game.get("exe", "")).name)
        for key in keys:
            day = self._last_read.get(key)
            if day:
                return day
        return "—"

    # ------------------------------------------------------------ live ticking
    def sync_live_timer(self, busy):
        """Only wake up once a second while a game is actually running.

        The timer used to stay on whenever the Library was visible, so an idle
        window still woke the process every second for nothing.
        """
        if busy and self.isVisibleTo(self.window):
            # start() on a running timer restarts its countdown, so the main
            # tick (which also runs once a second) used to push the deadline
            # forward every time and the row jumped 2-3 s instead of 1 s
            if not self._live_timer.isActive():
                self._live_timer.start()
        elif self._live_timer.isActive():
            self._live_refresh()        # one last refresh, then go quiet
            self._live_timer.stop()

    def showEvent(self, event):
        super().showEvent(event)
        self.sync_live_timer(self.engine.game is not None)

    def hideEvent(self, event):
        super().hideEvent(event)
        self._live_timer.stop()

    def _live_refresh(self):
        """Keep the running game's play time ticking, nothing else.

        The first version compared every row and called refresh() on any
        difference, which rebuilt the whole table (36 new items for 12 games)
        and repainted every row once per second. Only one cell can change while
        a game runs, so touch that cell and leave the rest alone.
        """
        from .core import format_time
        game = self.engine.game
        if game is None or game is not self._live_game:
            # a game started or stopped: totals and highlight may all differ
            started_or_stopped = game is not None or self._live_game is not None
            self._live_game = game
            if started_or_stopped:
                self.refresh()
            return
        if self.view_mode == self.GRID and self._cards:
            for card in self._cards:
                if card.game is game:
                    card.update()
            return
        if self.table.rowCount() != len(self.window.visible_games):
            self.refresh()
            return
        try:
            row = self.window.visible_games.index(game)
        except ValueError:
            return                      # filtered out by the search box
        item = self.table.item(row, 1)
        text = format_time(self.engine.total_seconds)
        if item is not None and item.text() != text:
            item.setText(text)

    # ------------------------------------------------------------ selection
    def display_title(self, game):
        """Library title: original script or romanised, per the setting."""
        mode = (getattr(self.window, "config", {}) or {}).get("library_title_mode")
        if mode == "romanized":
            romanised = (game.get("romanized") or "").strip()
            if romanised:
                return romanised
        return game.get("original") or game.get("title") or ""

    def select_game(self, game):
        try:
            row = self.window.visible_games.index(game)
        except ValueError:
            row = -1
        if row >= 0:
            self.table.selectRow(row)
        for card in self._cards:
            card.set_selected(card.game is game)

    # ------------------------------------------------------------ start menu
    def build_start_menu_for(self, get_game, parent=None, after_action=None):
        """Reusable Start menu (normal + configured launchers + Manage launchers)."""
        menu = QMenu(parent or self)

        def _launch(launcher=None):
            game = get_game() if callable(get_game) else get_game
            if after_action is not None:
                after_action(game, launcher)
            else:
                self.start_game(game, launcher=launcher)

        menu.addAction(tr("Start (normal)"), lambda: _launch(None))
        launchers = (self.window.config.get("launchers") or [])
        if launchers:
            menu.addSeparator()
            for launcher in launchers:
                menu.addAction(launcher.get("name", "launcher"),
                               lambda item=launcher: _launch(item))
        menu.addSeparator()
        menu.addAction(tr("Manage launchers…"), self.window.goto_launchers)
        return menu

    def _build_start_menu(self):
        return self.build_start_menu_for(self.selected, parent=self)

    def refresh_menu(self):
        self.start_button.setMenu(self._build_start_menu())

    def _remember_columns(self, *_args):
        ui = self.window.config.setdefault("ui", {})
        ui["library_columns"] = [self.table.columnWidth(i)
                                 for i in range(self.table.columnCount())]

    def save_state(self):
        self._remember_columns()
        remember = getattr(self, "_remember_header", None)
        if remember is not None:
            try:
                remember()
            except Exception:
                pass

    def _filter_changed(self, *_args):
        val = self.filter_box.currentData() or "all"
        self.window.config.setdefault("ui", {})["library_filter"] = val
        try:
            store.save_config(self.window.config)
        except Exception:
            pass
        self._page = 1
        self.refresh()

    def _reset_and_refresh(self, *_args):
        self._page = 1
        self.refresh()

    def _step_page(self, delta):
        self._page = max(1, self._page + int(delta))
        self.refresh()

    def _page_size_changed(self, *_args):
        val = self.page_size_box.currentData()
        self.window.config.setdefault("ui", {})["library_page_size"] = val
        try:
            store.save_config(self.window.config)
        except Exception:
            pass
        self._page = 1
        self.refresh()

    def _stop_active_job(self):
        if self._sync_cancel is not None:
            self._sync_cancel.set()
        if self._vndb_cancel is not None:
            self._vndb_cancel.set()
        self.stop_job_button.setEnabled(False)
        self.vndb_notes.setText(tr("Stopping…"))

    # ---------- data ----------
    def update_vndb_controls(self):
        """Show/hide optional VNDB sync controls based on Settings."""
        vndb_cfg = (self.window.config or {}).get("vndb") or {}
        sync_on = bool(vndb_cfg.get("enable_list_sync", False))
        if hasattr(self, "vndb_sync_button"):
            self.vndb_sync_button.setVisible(sync_on)
        if hasattr(self, "filter_box"):
            if not sync_on and self.filter_box.currentData() != "all":
                self.filter_box.blockSignals(True)
                self.filter_box.setCurrentIndex(0)
                self.filter_box.blockSignals(False)
            elif sync_on and not self.filter_box.isVisible():
                saved_filter = ((self.window.config or {}).get("ui") or {}).get("library_filter", "all")
                fidx = self.filter_box.findData(saved_filter)
                if fidx >= 0:
                    self.filter_box.blockSignals(True)
                    self.filter_box.setCurrentIndex(fidx)
                    self.filter_box.blockSignals(False)
            self.filter_box.setVisible(sync_on)

    def sync_vndb_library(self, silent=False):
        """Fetch every game from the user's VNDB list and merge into Library."""
        if getattr(self, "_sync_thread", None) is not None:
            return
        vndb_cfg = (self.window.config or {}).get("vndb") or {}
        if not vndb_cfg.get("enable_list_sync", False):
            if not silent:
                QMessageBox.information(
                    self, tr("VNDB Sync"),
                    tr("VNDB library sync is disabled. Turn it on in Settings → VNDB & Ratings."))
            return
        token = (vndb_cfg.get("api_token") or "").strip()
        if not token:
            if not silent:
                QMessageBox.warning(
                    self, tr("VNDB Sync"),
                    tr("Add your VNDB API token in Settings → VNDB & Ratings first."))
            return
        label_ids = list(vndb_cfg.get("sync_labels") or [])
        self._sync_cancel = threading.Event()
        cancel_ev = self._sync_cancel
        self._sync_signals = VndbSyncSignals(self)
        self._sync_signals.done.connect(
            lambda entries, auth, err: self._on_sync_done(entries, auth, err, silent))
        if hasattr(self, "vndb_sync_button"):
            self.vndb_sync_button.setEnabled(False)
        self.vndb_progress.setRange(0, 0)
        self.stop_job_button.setEnabled(True)
        self.progress_row.show()
        self.vndb_notes.setText(tr("Syncing your VNDB list…"))
        self.vndb_notes.show()
        signals = self._sync_signals

        def worker():
            from .vndb import fetch_user_list
            try:
                entries, auth, err = fetch_user_list(
                    token, label_ids=label_ids, cancel_event=cancel_ev)
            except Exception as exc:
                entries, auth, err = [], {}, str(exc)
            signals.done.emit(entries, auth, err)

        self._sync_thread = threading.Thread(target=worker, daemon=True)
        self._sync_thread.start()

    def _on_sync_done(self, entries, auth, error, silent=False):
        self._sync_thread = None
        self._sync_cancel = None
        if hasattr(self, "vndb_sync_button"):
            self.vndb_sync_button.setEnabled(True)
        if self._vndb_thread is None:
            self.progress_row.hide()
        if error == "cancelled":
            self.vndb_notes.setText(tr("VNDB sync stopped."))
            QTimer.singleShot(5000, self.vndb_notes.hide)
            return
        if error:
            self.vndb_notes.setText(tr("VNDB sync failed: %s") % error)
            QTimer.singleShot(6000, self.vndb_notes.hide)
            if not silent:
                QMessageBox.warning(self, tr("VNDB Sync"), error)
            return
        by_id = {}
        for g in self.engine.games:
            vid = (g.get("vndb_id") or "").strip().lower()
            if vid and vid not in by_id:
                by_id[vid] = g
        added, updated = 0, 0
        for info in entries or []:
            vid = (info.get("id") or "").strip().lower()
            if not vid:
                continue
            existing = by_id.get(vid)
            if existing is not None:
                changed = merge_vndb(existing, info)
                if not existing.get("image") and info.get("image"):
                    existing["image"] = info["image"]
                    changed = True
                if "manual" not in existing:
                    existing["manual"] = True
                    changed = True
                if not existing.get("vndb_synced"):
                    existing["vndb_synced"] = True
                    changed = True
                if changed:
                    updated += 1
            else:
                new_game = {
                    "exe": "",
                    "vndb_id": vid,
                    "title": info.get("title") or vid,
                    "original": info.get("original") or info.get("title") or vid,
                    "romanized": info.get("romanized") or "",
                    "image": info.get("image") or "",
                    "developer": info.get("developer") or "Unknown",
                    "year": info.get("year") or "????",
                    "rating_average": info.get("rating_average") or "N/A",
                    "rating_weighted": info.get("rating_weighted") or "N/A",
                    "vndb_votes": info.get("vndb_votes") or "N/A",
                    "vndb_labels": list(info.get("vndb_labels") or []),
                    "vndb_vote": info.get("vndb_vote") or "",
                    "vndb_started": info.get("vndb_started") or "",
                    "vndb_finished": info.get("vndb_finished") or "",
                    "vndb_notes": info.get("vndb_notes") or "",
                    "vndb_synced": True,
                    "manual": False,
                    "process_names": [],
                    "total_seconds": 0,
                }
                self.engine.games.append(new_game)
                by_id[vid] = new_game
                added += 1
        if added or updated:
            store.save_games(self.engine.games)
            self.refresh()
            self.window.now_page.update_from_engine()
        self.vndb_notes.setText(
            tr("Synced %d game(s) from VNDB (%d added, %d updated).")
            % (len(entries or []), added, updated))
        QTimer.singleShot(6000, self.vndb_notes.hide)

    def fetch_all_vndb(self):
        """Refresh metadata and platform ratings for active library games."""
        if self._vndb_thread is not None:
            return
        sync_on = bool(((self.window.config or {}).get("vndb") or {}).get("enable_list_sync", False))
        games = [g for g in self.engine.games
                 if (sync_on or bool(g.get("manual", True)))
                 and ((g.get("vndb_id") or "").strip()
                      or (g.get("original") or g.get("title") or "").strip())]
        if not games:
            QMessageBox.information(self, tr("VNDB"),
                                    tr("No games in the library yet."))
            return
        self._vndb_cancel = threading.Event()
        cancel_ev = self._vndb_cancel
        self._vndb_signals = VndbSignals(self)
        self._vndb_signals.progress.connect(self._on_vndb_progress)
        self._vndb_signals.finished.connect(self._on_vndb_done)
        self.vndb_all_button.setEnabled(False)
        self.vndb_progress.setRange(0, len(games))
        self.vndb_progress.setValue(0)
        self.stop_job_button.setEnabled(True)
        self.progress_row.show()
        self.vndb_notes.setText(
            tr("Refreshing %d game(s) from VNDB & rating sites…") % len(games))
        self.vndb_notes.show()
        signals = self._vndb_signals
        app = self.window.app
        cfg = self.window.config or {}
        rcfg = cfg.get("ratings") or {}
        token = ((cfg.get("vndb") or {}).get("api_token") or "").strip()

        def worker():
            from .ratings import fetch_bulk_ratings
            results, failed, first_error = fetch_bulk_ratings(
                games,
                token=token,
                fetch_vndb_rank=bool(rcfg.get("fetch_vndb_rank", True)),
                fetch_bangumi_flag=bool(rcfg.get("fetch_bangumi", True)),
                fetch_egs_flag=bool(rcfg.get("fetch_erogamescape", True)),
                cancel_event=cancel_ev,
                progress_cb=lambda done, total: signals.progress.emit(done, total),
                max_workers=6,
            )
            signals.finished.emit(results, failed, first_error)

        self._vndb_thread = threading.Thread(target=worker, daemon=True)
        self._vndb_thread.start()

    def _on_vndb_progress(self, done, total):
        self.vndb_progress.setValue(done)
        self.vndb_notes.setText(
            tr("Refreshing %d of %d game(s)…") % (done, total))

    def _on_vndb_done(self, results, failed, error):
        was_cancelled = (error == "cancelled") or (
            self._vndb_cancel is not None and self._vndb_cancel.is_set()
        )
        self._vndb_thread = None
        self._vndb_cancel = None
        self.vndb_all_button.setEnabled(True)
        if self._sync_thread is None:
            self.progress_row.hide()
        updated = 0
        for game, info in results or []:
            if merge_vndb(game, info):
                updated += 1
        if updated:
            store.save_games(self.engine.games)
            self.refresh()
            self.window.now_page.update_from_engine()
        if was_cancelled:
            self.vndb_notes.setText(
                tr("Stopped (%d game(s) updated).") % updated)
        elif updated:
            self.vndb_notes.setText(
                tr("Updated %d game(s) from VNDB & rating sites.") % updated)
        elif failed:
            self.vndb_notes.setText(
                tr("Could not refresh %d game(s).") % failed)
        else:
            self.vndb_notes.setText(tr("Nothing needed updating."))
        if error and not was_cancelled:
            self.vndb_notes.setToolTip(error)
        QTimer.singleShot(6000, self.vndb_notes.hide)

    def sync_selected(self):
        """Raise one game's total to what stats.db recorded for it."""
        from .core import format_time
        game = self.selected()
        if game is None:
            QMessageBox.information(self, tr("Sync totals"),
                                    tr("Select a game first."))
            return
        stats = getattr(self.window.app, "stats", None)
        try:
            recorded = (stats.seconds_by_game() if stats else {}).get(
                stats_key(game))
        except Exception as error:
            QMessageBox.warning(self, tr("Sync totals"), str(error))
            return
        stored = float(game.get("total_seconds") or 0)
        if recorded is None:
            QMessageBox.information(
                self, tr("Sync totals"),
                tr("stats.db has no session for this game yet."))
            return
        if float(recorded) <= stored + 0.5:
            QMessageBox.information(
                self, tr("Sync totals"),
                tr("Already in sync: %s.") % format_time(stored))
            return
        answer = QMessageBox.question(
            self, tr("Sync totals"),
            tr("stats.db recorded %s, this game shows %s.\n\n"
               "Raise the total to %s?")
            % (format_time(float(recorded)), format_time(stored),
               format_time(float(recorded))))
        if answer != QMessageBox.Yes:
            return
        game["total_seconds"] = float(recorded)
        store.save_games(self.engine.games)
        self.refresh()
        self.window.now_page.update_from_engine()

    def selected(self):
        rows = self.table.selectionModel().selectedRows()
        if not rows:
            return None
        index = rows[0].row()
        if 0 <= index < len(self.window.visible_games):
            return self.window.visible_games[index]
        return None

    def refresh(self):
        from .core import format_time
        self.update_vndb_controls()
        sync_on = bool(((self.window.config or {}).get("vndb") or {}).get("enable_list_sync", False))
        needle = (self.search.text() or "").strip().lower()
        mode = self.filter_box.currentData() if hasattr(self, "filter_box") else "all"
        self._last_read = self._read_last_read()
        games = []
        for game in self.engine.games:
            is_manual = bool(game.get("manual", True))
            is_synced = bool(game.get("vndb_synced", False))
            if not sync_on and not is_manual:
                continue
            has_exe = bool((game.get("exe") or "").strip())
            if mode == "manual" and not is_manual:
                continue
            elif mode == "vndb_list" and not is_synced:
                continue
            elif mode == "both" and not (is_manual and is_synced):
                continue
            elif mode == "vndb_only" and not (is_synced and not is_manual):
                continue
            elif mode == "linked" and not has_exe:
                continue
            elif mode == "unlinked" and has_exe:
                continue
            elif mode in ("Playing", "Finished", "Stalled", "Dropped", "Wishlist"):
                labels = [str(x) for x in (game.get("vndb_labels") or [])]
                if mode not in labels:
                    continue
            blob = " ".join(str(game.get(key, "")) for key in
                            ("original", "title", "romanized", "developer", "year",
                             "vndb_id", "exe", "emulator", "emulator_title_id")).lower()
            if needle and needle not in blob:
                continue
            games.append(game)

        self._filtered_games = games
        total_games = len(games)
        page_size = int(self.page_size_box.currentData() or 0) if hasattr(self, "page_size_box") else 50
        if page_size > 0 and total_games > 0:
            total_pages = max(1, (total_games + page_size - 1) // page_size)
            self._page = max(1, min(self._page, total_pages))
            start_idx = (self._page - 1) * page_size
            page_games = games[start_idx:start_idx + page_size]
        else:
            total_pages = 1
            self._page = 1
            page_games = games

        if hasattr(self, "pager_row"):
            self.pager_row.setVisible(total_games > 0)
            self.page_label.setText(
                tr("Page %d / %d  \u00b7  %d game(s)") % (self._page, total_pages, total_games))
            self.prev_page_btn.setEnabled(self._page > 1)
            self.next_page_btn.setEnabled(self._page < total_pages)

        self.window.visible_games = page_games
        self.table.setRowCount(len(page_games))
        for row, game in enumerate(page_games):
            total = game.get("total_seconds", 0)
            if self.engine.game is game:
                total = self.engine.total_seconds     # includes the open stretch
            raw_exe = (game.get("exe") or "").strip()
            exe_cell = executable_cell_text(game)
            cells = (self.display_title(game), format_time(total),
                     self.last_read_text(game), exe_cell)
            is_manual = bool(game.get("manual", True))
            is_synced = bool(game.get("vndb_synced", False))
            if is_manual and is_synced:
                source_tag = tr("Manual + VNDB List")
            elif is_manual:
                source_tag = tr("Manual")
            else:
                source_tag = tr("Synced from VNDB")
            for column, text in enumerate(cells):
                item = QTableWidgetItem(text)
                if column == 0:
                    ratings = format_ratings_summary(game)
                    tip = "%s\n%s | %s  \u00b7  %s\n%s" % (
                        text, game.get("developer") or "?",
                        game.get("year") or "?", source_tag,
                        raw_exe or tr("Synced from VNDB — edit to link an .exe"))
                    if ratings:
                        tip += "\n" + ratings
                    item.setToolTip(tip)
                self.table.setItem(row, column, item)
        if hasattr(self, "empty_hint"):
            self.empty_hint.setVisible(not page_games)
        self._apply_view(self.view_mode, rebuild=True)

    # ---------- actions ----------
    def add_game(self):
        dialog = AddGameDialog(self.window)
        if dialog.exec():
            self.window.engine.games.append(dialog.game)
            store.save_games(self.window.engine.games)
            self.refresh()
            self.window.now_page.update_from_engine()

    def edit_game(self, game):
        if not game:
            return
        self.select_game(game)
        dialog = GameEditorDialog(self.window, game)
        if dialog.exec():
            store.save_games(self.window.engine.games)
            if hasattr(self.window.engine, "refresh_active_preview"):
                self.window.engine.refresh_active_preview()
            self.window.now_page._stamp = None
            self.refresh()
            self.window.now_page.update_from_engine()

    def edit_selected(self):
        self.edit_game(self.selected())

    def remove_game(self, game):
        if not game:
            return
        if QMessageBox.question(self, "Remove",
                                tr("Remove this game and its saved time?")) \
                != QMessageBox.Yes:
            return
        self.window.engine.games = [g for g in self.window.engine.games if g is not game]
        store.save_games(self.window.engine.games)
        self.refresh()

    def remove_selected(self):
        self.remove_game(self.selected())

    def _exe_ok(self, game):
        raw = (game.get("exe") or "").strip()
        if not raw:
            answer = QMessageBox.question(
                self, tr("Start"),
                tr("This game does not have an executable linked yet.\n\n"
                   "Open the editor to pick its .exe now?"))
            if answer == QMessageBox.Yes:
                self.edit_game(game)
            return None
        exe = Path(raw)
        if not exe.exists():
            QMessageBox.warning(self, "Start", "Executable not found:\n%s" % exe)
            return None
        return exe

    def start_game(self, game, launcher=None):
        if not game:
            return
        exe = self._exe_ok(game)
        if not exe:
            return
        if launcher is None:
            try:
                cmd = [str(exe)]
                if is_emulator_entry(game):
                    emu = entry_emulator_key(game)
                    if emu == "vita3k":
                        tid = normalize_vita3k_title_id(game.get("emulator_title_id") or "")
                        if tid:
                            cmd.extend(["-r", tid])
                    elif emu == "ryujinx":
                        rom = (game.get("emulator_rom_path") or "").strip()
                        if rom and Path(rom).exists():
                            cmd.append(rom)
                    elif emu == "eden":
                        rom = (game.get("emulator_rom_path") or "").strip()
                        if rom and Path(rom).exists():
                            if exe.name.lower() == "eden-cli.exe":
                                cmd.append(rom)
                            else:
                                cmd.extend(["-g", rom])
                subprocess.Popen(cmd, cwd=str(exe.parent))
            except OSError as error:
                QMessageBox.warning(self, "Start", "Failed:\n%s" % error)
            return
        self._start_with(game, launcher, exe)

    def start_selected(self):
        self.start_game(self.selected())

    def start_with_launcher(self, launcher):
        game = self.selected()
        if not game:
            return
        exe = self._exe_ok(game)
        if not exe:
            return
        self._start_with(game, launcher, exe)

    def _start_with(self, game, launcher, exe):
        kind = launcher.get("type")
        try:
            if kind == "le":
                le_path = launcher.get("le_path", "")
                if not Path(le_path).exists():
                    QMessageBox.warning(self, "Launch", "LEProc.exe not found:\n%s" % le_path)
                    return
                subprocess.Popen([le_path, "-runas", launcher.get("guid", ""), str(exe)],
                                 cwd=str(exe.parent))
            elif kind == "galfc":
                path = launcher.get("galfc_path", "")
                if not Path(path).exists():
                    QMessageBox.warning(self, "Launch", "GalFC.exe not found:\n%s" % path)
                    return
                subprocess.Popen([path, str(exe)], cwd=str(exe.parent))
            else:
                command = (launcher.get("command") or "").replace("%1", '"%s"' % exe)
                subprocess.Popen(command, shell=True, cwd=str(exe.parent))
        except Exception as error:
            QMessageBox.warning(self, "Launch", "Failed:\n%s" % error)

    # ---------- covers ----------
    def change_cover(self, game=None):
        game = game or self.selected()
        if not game:
            QMessageBox.information(self, "Cover", "Select a game first.")
            return
        if not game.get("vndb_id"):
            QMessageBox.warning(self, "Cover", "This game has no VNDB id yet.")
            return
        dialog = CoverPickerDialog(self.window, game["vndb_id"])
        if dialog.exec() and dialog.selected is not None:
            if dialog.selected:
                game["image"] = dialog.selected
            store.save_games(self.window.engine.games)
            self.refresh()
            self.window.now_page.update_from_engine()

    def open_vndb_of(self, game):
        if game and game.get("vndb_id"):
            from PySide6.QtGui import QDesktopServices
            from PySide6.QtCore import QUrl
            QDesktopServices.openUrl(QUrl("https://vndb.org/%s" % game["vndb_id"]))

    def open_vndb(self):
        self.open_vndb_of(self.selected())

    def open_in_folder_of(self, game):
        """Reveal one game's .exe in Explorer."""
        if not game:
            return
        raw = (game.get("exe") or "").strip()
        if not raw:
            QMessageBox.information(self, tr("Open in folder"),
                                    tr("No executable linked yet."))
            return
        target = Path(raw)
        if target.is_file():
            try:
                # /select, opens the folder with the file highlighted
                subprocess.Popen(["explorer", "/select,", str(target)])
            except OSError:
                os.startfile(str(target.parent))
            return
        if target.parent.is_dir():
            os.startfile(str(target.parent))
            return
        QMessageBox.information(self, tr("Open in folder"),
                                tr("That file is gone:\n%s") % target)

    def open_in_folder(self):
        self.open_in_folder_of(self.selected())

    # ---------- context menus ----------
    def show_game_menu(self, game, global_pos):
        """Right-click menu, in the order of the buttons under the table.

        The column switch lives in the header's own right-click menu, so this
        menu is only about the game it was opened on.
        """
        menu = QMenu(self)
        start = menu.addMenu(tr("Start"))
        start.addAction(tr("Start (normal)"), lambda: self.start_game(game))
        launchers = list(self.window.config.get("launchers") or [])
        if launchers:
            start.addSeparator()
            for launcher in launchers:
                start.addAction(launcher.get("name") or tr("launcher"),
                                lambda item=launcher: self.start_game(game, item))
        start.addSeparator()
        start.addAction(tr("Manage launchers…"), self.window.goto_launchers)
        menu.addSeparator()
        menu.addAction(tr("Edit…"), lambda: self.edit_game(game))
        menu.addAction(tr("Remove"), lambda: self.remove_game(game))
        menu.addAction(tr("View on VNDB"), lambda: self.open_vndb_of(game))
        # same left-to-right order as the buttons under the table
        menu.addAction(tr("Change cover…"), lambda: self.change_cover(game))
        menu.addAction(tr("Open in folder"), lambda: self.open_in_folder_of(game))
        self._exec_menu(menu, global_pos)

    def _exec_menu(self, menu, global_pos):
        """One place that shows a menu, so a headless run can inspect it."""
        menu.exec(global_pos)

    def _table_menu(self, pos):
        row = self.table.rowAt(pos.y())
        if row < 0:
            return
        self.table.selectRow(row)
        if 0 <= row < len(self.window.visible_games):
            self.show_game_menu(self.window.visible_games[row],
                                self.table.viewport().mapToGlobal(pos))


class HoverLabel(QLabel):
    """A label that shows its tooltip as soon as the mouse comes in.

    Qt waits about 700 ms before a tooltip appears and drops it while the window
    is not active, which made the preview's hover texts look missing on an image
    that is only a thumbnail tall.
    """

    def enterEvent(self, event):
        text = self.toolTip()
        if text and self.isVisible():
            from PySide6.QtWidgets import QToolTip
            QToolTip.showText(self.mapToGlobal(QPoint(self.width() // 2,
                                                      self.height() + 4)),
                              text, self)
        super().enterEvent(event)

    def leaveEvent(self, event):
        from PySide6.QtWidgets import QToolTip
        QToolTip.hideText()
        super().leaveEvent(event)


class NowPage(Page):
    """Info on top, then the Discord preview (what friends see)."""

    def __init__(self, window):
        super().__init__(window)
        # the preview clock restarts on every Paused/Idle switch; these two keep
        # the state it started for
        self._state_key = None
        self._state_at = 0.0
        outer = QVBoxLayout(self)
        outer.setContentsMargins(20, 16, 20, 16)
        outer.setSpacing(12)

        head = QHBoxLayout()
        title = QLabel(tr("Detection"))
        title.setObjectName("h1")
        head.addWidget(title)
        head.addStretch(1)
        self.record_button = QPushButton()
        self.record_button.setToolTip(
            tr("Record Time: count the session, the total and the statistics"))
        self.record_button.clicked.connect(self.toggle_record_time)
        head.addWidget(self.record_button)
        self.presence_button = QPushButton()
        self.presence_button.clicked.connect(self.toggle_presence)
        head.addWidget(self.presence_button)
        outer.addLayout(head)

        # Everything under the title scrolls: on a small window the cards are
        # taller than the page, and a clipped card used to hide its buttons.
        from PySide6.QtWidgets import QScrollArea
        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.scroll.setFrameShape(QFrame.NoFrame)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        host = QWidget()
        body = QVBoxLayout(host)
        body.setContentsMargins(0, 0, 0, 0)
        body.setSpacing(12)
        self.scroll.setWidget(host)
        outer.addWidget(self.scroll, 1)

        # ---------------- info card ----------------
        info = QFrame()
        info.setObjectName("card")
        row = QHBoxLayout(info)
        row.setContentsMargins(16, 16, 16, 16)
        row.setSpacing(18)

        self.cover = QLabel("VN")
        self.cover.setFixedSize(150, 210)
        self.cover.setAlignment(Qt.AlignCenter)
        row.addWidget(self.cover, 0, Qt.AlignTop)

        column = QVBoxLayout()
        column.setSpacing(6)
        caps = QLabel("NOW READING")
        caps.setObjectName("caps")
        column.addWidget(caps)
        self.title_label = QLabel(tr("No game yet"))
        self.title_label.setObjectName("h2")
        self.title_label.setWordWrap(True)
        column.addWidget(self.title_label)
        self.meta_label = QLabel("")
        self.meta_label.setObjectName("sub")
        column.addWidget(self.meta_label)
        self.ratings_label = QLabel("")
        self.ratings_label.setObjectName("sub")
        self.ratings_label.setWordWrap(True)
        self.ratings_label.setVisible(False)
        column.addWidget(self.ratings_label)

        self.status_chip = QLabel("")
        self.status_chip.setObjectName("chip")
        column.addWidget(self.status_chip, 0, Qt.AlignLeft)
        self.total_label = QLabel("")
        self.total_label.setObjectName("sub")
        column.addWidget(self.total_label)
        self.session_label = QLabel("")
        self.session_label.setObjectName("sub")
        column.addWidget(self.session_label)
        self.total_chip = self.total_label
        column.addSpacing(10)
        column.addStretch(1)
        column.addSpacing(10)

        actions = QHBoxLayout()
        actions.setSpacing(8)
        self.cover_button = QPushButton("Change cover")
        self.cover_button.clicked.connect(self.change_cover)
        self.vndb_button = QPushButton(tr("View on VNDB"))
        self.vndb_button.clicked.connect(self.open_vndb)
        actions.addWidget(self.cover_button)
        actions.addWidget(self.vndb_button)
        actions.addStretch(1)
        column.addLayout(actions)
        row.addLayout(column, 1)
        body.addWidget(info)

        # ---------------- discord preview ----------------
        preview_card = QFrame()
        preview_card.setObjectName("card")
        pv = QVBoxLayout(preview_card)
        pv.setContentsMargins(16, 12, 16, 16)
        pv.setSpacing(10)
        pv_head = QHBoxLayout()
        pv_caps = QLabel("DISCORD PREVIEW")
        pv_caps.setObjectName("caps")
        pv_head.addWidget(pv_caps)
        pv_head.addStretch(1)
        pv.addLayout(pv_head)

        pv_body = QHBoxLayout()
        pv_body.setSpacing(14)
        # Discord hangs the small image off the bottom-right corner, so the
        # circle sticks out of the thumbnail's square by a few pixels. A
        # slightly larger parent gives it room to do that.
        self.pv_thumb = QWidget()
        # the global QWidget rule paints the window colour, which left a dark
        # square around the square thumbnail; it must let the card through
        self.pv_thumb.setObjectName("pvthumb")
        self.pv_thumb.setFixedSize(90, 90)
        pv_body.addWidget(self.pv_thumb, 0, Qt.AlignTop)
        self.prev_cover = HoverLabel("VN", self.pv_thumb)
        self.prev_cover.setGeometry(0, 0, 84, 84)
        self.prev_cover.setAlignment(Qt.AlignCenter)
        self.prev_small = HoverLabel(self.pv_thumb)
        self.prev_small.setFixedSize(34, 34)
        self.prev_small.move(90 - 34, 90 - 34)
        self.prev_small.setAlignment(Qt.AlignCenter)
        self.prev_small.hide()

        pv_text = QVBoxLayout()
        pv_text.setSpacing(3)
        self.prev_title = QLabel("")
        self.prev_title.setObjectName("h3")
        self.prev_title.setWordWrap(False)
        self.prev_title.setTextInteractionFlags(Qt.NoTextInteraction)
        self.prev_details = QLabel("")
        self.prev_details.setObjectName("sub")
        self.prev_details.setWordWrap(False)
        self.prev_state = QLabel("")
        self.prev_state.setObjectName("sub")
        self.prev_state.setWordWrap(False)
        self.prev_timer = QLabel("")
        self.prev_timer.setStyleSheet("color:#b5bac1;font-size:8pt;")
        self.prev_timer_icon = QLabel()
        self.prev_timer_icon.setFixedSize(16, 14)
        self.prev_timer_icon.setPixmap(gamepad_pixmap())
        self.prev_timer_row = QWidget()
        self.prev_timer_row.setObjectName("previewtimer")
        timer_line = QHBoxLayout(self.prev_timer_row)
        timer_line.setContentsMargins(0, 0, 0, 0)
        timer_line.setSpacing(5)
        timer_line.addWidget(self.prev_timer_icon, 0, Qt.AlignVCenter)
        timer_line.addWidget(self.prev_timer, 0, Qt.AlignVCenter)
        timer_line.addStretch(1)
        self._style_small_badge()
        self.prev_button = QPushButton(tr("View on VNDB"))
        self.prev_button.setObjectName("fakebutton")
        self.prev_button.setFixedWidth(130)
        self.prev_button.clicked.connect(self.open_vndb)
        for widget in (self.prev_title, self.prev_details, self.prev_state,
                       self.prev_timer_row, self.prev_button):
            pv_text.addWidget(widget, 0, Qt.AlignLeft)
        pv_text.addStretch(1)
        pv_body.addLayout(pv_text, 1)
        pv.addLayout(pv_body)
        self._preview_card = preview_card
        body.addWidget(preview_card)

        pin_row = QHBoxLayout()
        pin_row.setSpacing(8)
        pin_label = QLabel("Detect")
        pin_label.setObjectName("help")
        pin_row.addWidget(pin_label)
        self.pin_box = QComboBox()
        self.pin_box.setFixedWidth(260)
        self.pin_box.setToolTip(tr("Force detection to one running game"))
        self.pin_box.currentIndexChanged.connect(self._pin_changed)
        pin_row.addWidget(self.pin_box)
        pin_row.addStretch(1)
        body.addLayout(pin_row)

        # ---------------- routes ----------------
        routes_card = QFrame()
        routes_card.setObjectName("card")
        rc = QVBoxLayout(routes_card)
        rc.setContentsMargins(16, 12, 16, 16)
        rc.setSpacing(8)
        self.routes_editor = RoutesEditor(self, self.engine, None)
        rc.addWidget(self.routes_editor)
        self._routes_card = routes_card
        body.addWidget(routes_card)

        self.diag_label = QLabel("")
        self.diag_label.setObjectName("help")
        self.diag_label.setWordWrap(True)
        body.addWidget(self.diag_label)

        self.state_value = QLabel("")
        self.state_value.setObjectName("help")
        self.state_value.setWordWrap(True)
        body.addWidget(self.state_value)
        body.addStretch(1)
        self._pin_stamp = 0.0

        self._image_url = ""
        self.update_from_engine()

    # ---------------------------------------------------------- actions
    def toggle_presence(self):
        self.engine.set_presence_enabled(not self.engine.presence_enabled)
        self.update_from_engine()
        try:
            self.window._refresh_tray_menu()
        except Exception:
            pass

    def toggle_record_time(self):
        """Stop or resume every clock; the choice is remembered in config.json."""
        enabled = self.engine.set_record_time(not self.engine.record_time)
        self.window.config["record_time"] = bool(enabled)
        try:
            store.save_config(self.window.config)
        except Exception:
            pass
        self.update_from_engine()
        try:
            self.window._refresh_tray_menu()
        except Exception:
            pass

    def open_vndb(self):
        if self.engine.game and self.engine.game.get("vndb_id"):
            from PySide6.QtGui import QDesktopServices
            from PySide6.QtCore import QUrl
            QDesktopServices.openUrl(
                QUrl("https://vndb.org/%s" % self.engine.game["vndb_id"]))

    def change_cover(self):
        game = self.engine.game
        if not game or not game.get("vndb_id"):
            QMessageBox.information(self, "Cover", "No game is being detected.")
            return
        dialog = CoverPickerDialog(self.window, game["vndb_id"])
        if dialog.exec() and dialog.selected is not None:
            if dialog.selected:
                game["image"] = dialog.selected
                self._image_url = ""
            store.save_games(self.engine.games)
            self.update_from_engine()

    def _refresh_routes(self):
        """Feed the routes table with the game that is being read."""
        editor = getattr(self, "routes_editor", None)
        if editor is None:
            return
        editor.set_game(self.engine.game)

    # ---------------------------------------------------------- render
    def update_from_engine(self):
        engine = self.engine
        # rebuilding every label (and restyling the presence button) once a
        # second was most of the idle CPU cost; nothing to do while the state
        # is identical, and the clock has its own timer.
        ratings_line = format_ratings_summary(engine.game)
        stamp = (engine.status, id(engine.game), getattr(engine, "total_seconds", None),
                 engine.last_error, engine.presence_enabled,
                 getattr(engine, "record_time", True),
                 ratings_line,
                 repr(engine.preview))
        if stamp == getattr(self, "_stamp", None):
            return
        self._stamp = stamp
        theme = self.window.palette
        enabled = self.engine.presence_enabled
        self.presence_button.setText(tr("Presence: ON") if enabled else tr("Presence: OFF"))
        self.presence_button.setStyleSheet(
            "QPushButton{background:%s;color:%s;border:none;border-radius:7px;"
            "padding:7px 14px;font-weight:600;}"
            % (theme["green"] if enabled else theme["red"], "#ffffff"))
        recorded = bool(getattr(self.engine, "record_time", True))
        self.record_button.setText(
            tr("Record Time: ON") if recorded else tr("Record Time: OFF"))
        self.record_button.setStyleSheet(
            "QPushButton{background:%s;color:%s;border:none;border-radius:7px;"
            "padding:7px 14px;font-weight:600;}"
            % (theme["green"] if recorded else theme["red"], "#ffffff"))
        preview = self.engine.preview or {}
        if not preview and self.engine.game is not None:
            try:
                preview = self.engine._build_preview(
                    self.engine.game, self.engine.status or "Paused"
                )
                self.engine.preview = preview
            except Exception:
                preview = {}
        if time.time() - self._pin_stamp > 6:
            self._refresh_pin_box()
        if not preview:
            self.title_label.setText(tr("No game yet"))
            self.meta_label.setText(tr("Start any game in your library and it will appear here automatically."))
            self.ratings_label.setText("")
            self.ratings_label.setVisible(False)
            self.status_chip.setText("")
            self.total_label.setText("")
            self.session_label.setText("")
            self._refresh_routes()
            self.status_chip.setVisible(False)
            self.total_label.setVisible(False)
            self.session_label.setVisible(False)
            self.prev_title.setText("")
            self.prev_details.setText("")
            self.prev_state.setText("")
            self.prev_timer.setText("")
            self.prev_cover.setPixmap(QPixmap())
            self.prev_cover.setText("VN")
            self.prev_cover.setToolTip("")
            self.prev_small.hide()
            self.prev_small.setPixmap(QPixmap())
            self.prev_small.setToolTip("")
            self.cover.setPixmap(QPixmap())
            self.cover.setText("VN")
            self._image_url = ""
            self._show_engine_error()
            self.window.update_status_bar(None)
            return

        game = self.engine.game or {}
        from .core import format_time
        self.title_label.setText(preview.get("title") or "")
        self.meta_label.setText("%s  \u00b7  %s"
                                % (game.get("developer") or "Unknown",
                                   Path(game.get("exe", "")).name if game.get("exe") else tr("Not linked")))
        self.ratings_label.setText(ratings_line)
        self.ratings_label.setVisible(bool(ratings_line))
        status = preview.get("status") or ""
        self.status_chip.setVisible(True)
        self.total_label.setVisible(True)
        self.session_label.setVisible(True)
        self.status_chip.setText(tr(status))
        self.status_chip.setStyleSheet(
            "QLabel#chip{background:%s;color:#fff;border-radius:7px;padding:4px 10px;"
            "font-size:8pt;}" % self.window.STATUS_COLOURS.get(status, theme["subtext"]))
        self.total_label.setText(tr("Total read  %s") % format_time(self.engine.total_seconds))
        self.session_label.setText(tr("Session  %s") % format_time(self.engine.session_seconds))
        self._refresh_routes()
        self._style_small_badge()

        metrics = self.prev_title.fontMetrics()
        width = self._preview_text_width()
        for label, key in ((self.prev_title, "title"),
                           (self.prev_details, "details"),
                           (self.prev_state, "state")):
            text = preview.get(key) or ""
            label.setText(metrics.elidedText(text, Qt.ElideRight, width))
        self.refresh_preview_timer()
        has_vndb = bool(game.get("vndb_id"))
        label = (self.engine.opts or {}).get("button_label") or tr("View on VNDB")
        if self.prev_button.text() != label:
            self.prev_button.setText(label)
        self.prev_button.setVisible(has_vndb)
        self._show_engine_error()
        if time.time() - self._pin_stamp > 6:
            self._refresh_pin_box()
        self.window.update_status_bar(preview)
        try:
            self.diag_label.setText(self.engine.debug_state())
        except Exception:
            self.diag_label.setText("")

        image = preview.get("image") or ""
        if image != self._image_url:
            self._image_url = image
            self.cover.setPixmap(QPixmap())
            self.cover.setText("VN")
            self.prev_cover.setPixmap(QPixmap())
            self.prev_cover.setText("VN")
            if image:
                self.window.request_cover(image, self._apply_cover)
        self._show_hover_texts(preview)

    def _show_hover_texts(self, preview):
        """Preview the Discord hover texts, and the small image when one is set."""
        large_text = preview.get("large_text") or ""
        small_text = preview.get("small_text") or ""
        small_image = preview.get("small_image") or ""
        self.prev_cover.setToolTip(large_text)
        self.prev_small.setToolTip(small_text or small_image)
        if not small_image:
            self.prev_small.hide()
            return
        self.prev_small.show()
        if small_image != getattr(self, "_small_image", None):
            self._small_image = small_image
            self.prev_small.setPixmap(QPixmap())
            url = small_image if small_image.startswith(
                ("http://", "https://")) else ""
            if url:
                self.window.request_cover(url, self._apply_small)
            else:
                # A Discord asset key: the CDN address needs the asset id,
                # which only Discord knows, so the badge stays a marker.
                self.prev_small.setText("\u25cf")
        elif self.prev_small.pixmap().isNull():
            self.prev_small.setText("\u25cf")

    def _style_small_badge(self):
        """Keep the small image transparent and paint the timer Discord green."""
        palette = getattr(self.window, "palette", None) or {}
        surface = QColor(palette.get("surface") or "#191a1c")
        green = "#57f287" if surface.lightnessF() < 0.5 else "#345e2e"
        if getattr(self, "_small_badge_ring", None) == green:
            return
        self._small_badge_ring = green
        self.prev_small.setStyleSheet("background: transparent;")
        self.prev_timer.setStyleSheet("color:%s;font-size:8pt;" % green)
        self.prev_timer_icon.setPixmap(gamepad_pixmap(green))

    def _apply_small(self, url, image):
        if image is None or getattr(self, "_small_image", None) != url:
            return
        self.prev_small.setText("")
        self.prev_small.setPixmap(rounded_pixmap(
            fill_pixmap(image, 34, 34, self.prev_small), 17))

    def retranslate(self):
        """Re-draw the texts that are built from a format, not a fixed label.

        The chips, the VNDB button and the preview lines are written by
        update_from_engine with the language that is current at that moment, so
        a language switch has to force one more pass or they keep the old one.
        """
        self._stamp = None
        try:
            self.update_from_engine()
        except Exception:
            pass

    def refresh_preview_timer(self):
        """The green clock under the Discord card.

        Reading counts from the moment the session started, exactly like the
        presence does. Paused and Idle are different: Discord restarts the
        clock every time the state flips, so the preview starts a fresh count
        at 0:00 on each switch. The session and total lines are untouched -
        this only draws the preview.
        """
        preview = self.engine.preview or {}
        game = self.engine.game
        if not preview or not game or not getattr(self.engine, "record_time", True):
            self._state_key = None
            self.prev_timer.setText("")
            self.prev_timer_row.setVisible(False)
            return
        status = preview.get("status") or ""
        start = preview.get("start")
        if start:
            self._state_key = None
            elapsed = max(0, int(time.time() - start))
        elif status in ("Paused", "Idle"):
            key = (game.get("exe") or game.get("title") or "", status)
            if self._state_key != key or not self._state_at:
                self._state_key = key
                self._state_at = time.time()
            elapsed = max(0, int(time.time() - self._state_at))
        else:
            self._state_key = None
            self.prev_timer.setText("")
            self.prev_timer_row.setVisible(False)
            return
        self.prev_timer.setText(elapsed_stamp(elapsed))
        self.prev_timer_row.setVisible(True)

    def _show_engine_error(self):
        error = (self.engine.last_error or "").strip()
        if error:
            self.state_value.setText("\u26a0  %s" % error[:200])
            self.state_value.setStyleSheet("color:#e05a4a;")
        else:
            self.state_value.setText("")
            self.state_value.setStyleSheet("")

    def _preview_text_width(self):
        """Stable width for the preview lines: the card minus the cover."""
        card = getattr(self, "_preview_card", None)
        if card is None:
            return 240
        width = card.width() - self.prev_cover.width() - 46
        return max(80, width)

    def _refresh_pin_box(self):
        self._pin_stamp = time.time()
        try:
            running = self.engine.running_games()
        except Exception:
            running = []
        rows = [("Auto", "")]
        for entry in running:
            try:
                game, exe_name = entry
            except Exception:
                game, exe_name = entry, ""
            title = game.get("original") or game.get("title") or game.get("exe")
            label = "%s (%s)" % (title[:40], exe_name or Path(game.get("exe", "")).name)
            rows.append((label, game.get("exe", "")))
        # Rebuilding an open dropdown every six seconds steals the highlight
        # from under the mouse, so only touch the widget when the list changed.
        if rows == getattr(self, "_pin_rows", None):
            return
        self._pin_rows = rows
        self.pin_box.blockSignals(True)
        self.pin_box.clear()
        for label, data in rows:
            self.pin_box.addItem(label, data)
        pinned = self.engine.pinned_exe or ""
        index = self.pin_box.findData(pinned)
        self.pin_box.setCurrentIndex(index if index >= 0 else 0)
        self.pin_box.blockSignals(False)

    def _pin_changed(self, _index):
        self.engine.set_pin(self.pin_box.currentData() or "")
        self.update_from_engine()

    def _apply_cover(self, url, image):
        """Both covers, at the screen's pixel ratio, so neither looks blurry."""
        if image is None:
            return
        self.cover.setPixmap(scaled_for(image, 150, 210, self.cover))
        # the Discord thumbnail is a square, so crop the portrait cover into it
        self.prev_cover.setPixmap(rounded_pixmap(
            fill_pixmap(image, 84, 84, self.prev_cover), 6))


EDGE = 16

CARD_QSS = ("QFrame#shotcard{background:%(surface)s;border-radius:8px;border:%(border)s;}"
            "QFrame#shotcard:hover{background:%(surface2)s;}")
# The Statistics cards carry the same look, so a selected card is drawn by the
# very same rule: a 2 px accent border and nothing else (no tint, no extra
# painting) - a second style here is what made the two pages disagree.
STAT_CARD_QSS = CARD_QSS.replace("#shotcard", "#card")

MENU_QSS = ("QMenu{background:%(surface)s;color:%(text)s;border:1px solid %(border)s;}"
            "QMenu::item{background:transparent;padding:6px 22px;border-radius:6px;}"
            "QMenu::item:selected{background:%(accent)s;color:#ffffff;}"
            "QMenu::separator{height:1px;background:%(border)s;margin:4px 8px;}"
            "QMenu::item:disabled{background:transparent;color:%(subtext)s;}"
            "QMenu::item:disabled:selected{background:transparent;color:%(subtext)s;}"
            "QMenu::right-arrow{image:url(%(menuarrow)s);width:7px;height:7px;"
            "margin-right:4px;}")


def menu_qss(window):
    """MENU_QSS needs the drawn submenu chevron on top of the colours."""
    values = dict(getattr(window, "palette", None) or {})
    values.setdefault("menuarrow", menu_arrow_icon_path())
    return MENU_QSS % values
APP_VERSION = "2.4.2"          # shown in Settings -> Updates and used by the update check

CHART_COLOURS = ("#e64980", "#f0a020", "#4d5bf0", "#2fa8f0", "#7ad1c8",
                 "#c9a227", "#ef6b3a", "#e0413a", "#8f6fe8", "#3ba55d",
                 "#d9d24a", "#4aa8d8", "#f06fb5", "#9b8cff")


class _SVSquare(QWidget):
    """2D Saturation-Value color picker square."""
    changed = Signal(float, float)

    def __init__(self, h=0.6, s=0.7, v=0.85, parent=None):
        super().__init__(parent)
        self._h = h
        self._s = s
        self._v = v
        self._dragging = False
        self.setFixedSize(230, 180)
        self.setCursor(Qt.CrossCursor)

    def set_hsv(self, h, s, v):
        self._h = max(0.0, min(1.0, h))
        self._s = max(0.0, min(1.0, s))
        self._v = max(0.0, min(1.0, v))
        self.update()

    def _pick(self, pos):
        pt = _as_point(pos)
        s = max(0.0, min(1.0, pt.x() / max(1, self.width() - 1)))
        v = max(0.0, min(1.0, 1.0 - pt.y() / max(1, self.height() - 1)))
        self._s, self._v = s, v
        self.update()
        self.changed.emit(s, v)

    def mousePressEvent(self, event):
        if event.button() == Qt.LeftButton:
            self._dragging = True
            self._pick(event.position())

    def mouseMoveEvent(self, event):
        if self._dragging:
            self._pick(event.position())

    def mouseReleaseEvent(self, event):
        self._dragging = False

    def paintEvent(self, _event):
        p = QPainter(self)
        p.setRenderHint(QPainter.Antialiasing)
        rect = QRectF(0, 0, self.width(), self.height())
        path = QPainterPath()
        path.addRoundedRect(rect, 10, 10)
        p.setClipPath(path)

        hue_col = QColor.fromHsvF(self._h, 1.0, 1.0)
        p.fillRect(rect, hue_col)
        white_grad = QLinearGradient(0, 0, self.width(), 0)
        white_grad.setColorAt(0.0, QColor(255, 255, 255, 255))
        white_grad.setColorAt(1.0, QColor(255, 255, 255, 0))
        p.fillRect(rect, white_grad)
        black_grad = QLinearGradient(0, 0, 0, self.height())
        black_grad.setColorAt(0.0, QColor(0, 0, 0, 0))
        black_grad.setColorAt(1.0, QColor(0, 0, 0, 255))
        p.fillRect(rect, black_grad)

        cx = self._s * (self.width() - 1)
        cy = (1.0 - self._v) * (self.height() - 1)
        p.setClipping(False)
        p.setPen(QPen(QColor("#000000"), 3.0))
        p.setBrush(Qt.NoBrush)
        p.drawEllipse(QPointF(cx, cy), 6.5, 6.5)
        p.setPen(QPen(QColor("#ffffff"), 2.0))
        p.drawEllipse(QPointF(cx, cy), 6.5, 6.5)
        p.end()


class _HueBar(QWidget):
    """Vertical Hue rainbow slider."""
    changed = Signal(float)

    def __init__(self, h=0.6, parent=None):
        super().__init__(parent)
        self._h = h
        self._dragging = False
        self.setFixedSize(22, 180)
        self.setCursor(Qt.PointingHandCursor)

    def set_hue(self, h):
        self._h = max(0.0, min(1.0, h))
        self.update()

    def _pick(self, pos):
        pt = _as_point(pos)
        h = max(0.0, min(0.999, pt.y() / max(1, self.height() - 1)))
        self._h = h
        self.update()
        self.changed.emit(h)

    def mousePressEvent(self, event):
        if event.button() == Qt.LeftButton:
            self._dragging = True
            self._pick(event.position())

    def mouseMoveEvent(self, event):
        if self._dragging:
            self._pick(event.position())

    def mouseReleaseEvent(self, event):
        self._dragging = False

    def paintEvent(self, _event):
        p = QPainter(self)
        p.setRenderHint(QPainter.Antialiasing)
        rect = QRectF(3, 0, self.width() - 6, self.height())
        path = QPainterPath()
        path.addRoundedRect(rect, 7, 7)
        grad = QLinearGradient(0, 0, 0, self.height())
        for step in range(7):
            grad.setColorAt(step / 6.0, QColor.fromHsvF(min(0.999, step / 6.0), 1.0, 1.0))
        p.fillPath(path, grad)
        cy = self._h * (self.height() - 1)
        p.setPen(QPen(QColor("#ffffff"), 2.0))
        p.setBrush(QColor.fromHsvF(self._h, 1.0, 1.0))
        p.drawRoundedRect(QRectF(1, max(1, min(self.height() - 9, cy - 4)),
                                 self.width() - 2, 8), 4, 4)
        p.end()


class ColorPickerDialog(QDialog):
    """Modern themed color picker replacing Qt's legacy Windows 98 QColorDialog."""

    def __init__(self, parent, initial_hex="#5b8def", title="",
                 swatches=CHART_COLOURS, allow_reset=False):
        super().__init__(parent)
        self.setWindowTitle(title or tr("Pick color"))
        self.setFixedWidth(330)
        self.selected_hex = None
        self.reset_requested = False

        col = QColor(initial_hex or "#5b8def")
        if not col.isValid():
            col = QColor("#5b8def")
        h, s, v, _ = col.getHsvF()
        self._h = h if h >= 0 else 0.6
        self._s = max(0.0, s)
        self._v = max(0.0, v)

        outer = QVBoxLayout(self)
        outer.setContentsMargins(16, 14, 16, 14)
        outer.setSpacing(12)

        picker_row = QHBoxLayout()
        picker_row.setSpacing(12)
        self.sv = _SVSquare(self._h, self._s, self._v, self)
        self.hue = _HueBar(self._h, self)
        self.sv.changed.connect(self._on_sv)
        self.hue.changed.connect(self._on_hue)
        picker_row.addWidget(self.sv)
        picker_row.addWidget(self.hue)
        picker_row.addStretch(1)
        outer.addLayout(picker_row)

        # Curated swatches (2 rows x 7)
        sw_grid = QGridLayout()
        sw_grid.setSpacing(6)
        for i, hex_code in enumerate(swatches[:14]):
            btn = QPushButton("")
            btn.setFixedSize(28, 22)
            btn.setCursor(Qt.PointingHandCursor)
            btn.setAutoDefault(False)
            btn.setStyleSheet(
                f"QPushButton{{background:{hex_code};border:1px solid rgba(255,255,255,0.18);"
                f"border-radius:7px;padding:0;}}"
                f"QPushButton:hover{{border:2px solid #ffffff;}}"
            )
            btn.clicked.connect(lambda _c=False, hx=hex_code: self._set_hex(hx))
            sw_grid.addWidget(btn, i // 7, i % 7)
        outer.addLayout(sw_grid)

        # Live preview + Hex input
        hex_row = QHBoxLayout()
        hex_row.setSpacing(10)
        self.preview = QLabel("")
        self.preview.setFixedSize(44, 30)
        hex_row.addWidget(self.preview)
        self.hex_edit = QLineEdit()
        self.hex_edit.setPlaceholderText("#5b8def")
        self.hex_edit.textEdited.connect(self._on_hex_typed)
        hex_row.addWidget(self.hex_edit, 1)
        outer.addLayout(hex_row)

        # Action buttons
        btns = QHBoxLayout()
        btns.setSpacing(8)
        if allow_reset:
            reset_btn = QPushButton(tr("Reset"))
            reset_btn.setAutoDefault(False)
            reset_btn.clicked.connect(self._do_reset)
            btns.addWidget(reset_btn)
        btns.addStretch(1)
        cancel_btn = QPushButton(tr("Cancel"))
        cancel_btn.setAutoDefault(False)
        cancel_btn.clicked.connect(self.reject)
        ok_btn = QPushButton(tr("Apply"))
        ok_btn.setObjectName("primary")
        ok_btn.setAutoDefault(False)
        ok_btn.clicked.connect(self._do_accept)
        btns.addWidget(cancel_btn)
        btns.addWidget(ok_btn)
        outer.addLayout(btns)

        self._sync_ui()

    def _current_hex(self):
        return QColor.fromHsvF(self._h, self._s, self._v).name()

    def _sync_ui(self, update_edit=True):
        hx = self._current_hex()
        self.preview.setStyleSheet(
            f"background:{hx};border-radius:8px;border:1px solid rgba(255,255,255,0.22);"
        )
        if update_edit:
            self.hex_edit.blockSignals(True)
            self.hex_edit.setText(hx)
            self.hex_edit.blockSignals(False)

    def _on_sv(self, s, v):
        self._s, self._v = s, v
        self._sync_ui()

    def _on_hue(self, h):
        self._h = h
        self.sv.set_hsv(self._h, self._s, self._v)
        self._sync_ui()

    def _set_hex(self, hex_code):
        col = QColor(hex_code)
        if not col.isValid():
            return
        h, s, v, _ = col.getHsvF()
        if h >= 0:
            self._h = h
        self._s, self._v = max(0.0, s), max(0.0, v)
        self.hue.set_hue(self._h)
        self.sv.set_hsv(self._h, self._s, self._v)
        self._sync_ui()

    def _on_hex_typed(self, text):
        raw = text.strip()
        if not raw.startswith("#"):
            raw = "#" + raw
        if len(raw) in (4, 7) and QColor(raw).isValid():
            col = QColor(raw)
            h, s, v, _ = col.getHsvF()
            if h >= 0:
                self._h = h
            self._s, self._v = max(0.0, s), max(0.0, v)
            self.hue.set_hue(self._h)
            self.sv.set_hsv(self._h, self._s, self._v)
            self._sync_ui(update_edit=False)

    def _do_reset(self):
        self.reset_requested = True
        self.accept()

    def _do_accept(self):
        self.selected_hex = self._current_hex()
        self.accept()


class BarChart(QWidget):
    """Stacked reading time per day, one colour per visual novel (ManicTime style)."""

    def __init__(self):
        super().__init__()
        self.days = []          # [(label, [(key, seconds), ...]), ...]
        self.colours = {}       # key -> hex
        self.hover = -1
        self.setMouseTracking(True)
        self.setMinimumHeight(150)
        self.setMaximumHeight(180)

    def set_data(self, days, colours):
        self.days = list(days or [])
        self.colours = dict(colours or {})
        self.hover = -1
        self.update()

    def _metrics(self):
        area = self.rect().adjusted(10, 10, -10, -20)
        count = max(1, len(self.days))
        gap = 6.0 if count < 32 else 2.0
        width = max(2.0, (area.width() - gap * (count - 1)) / count)
        return area, width, gap

    def _peak(self):
        totals = [sum(seconds for _key, seconds in parts) for _label, parts in self.days]
        return max(totals + [1]) or 1

    def mouseMoveEvent(self, event):
        from PySide6.QtWidgets import QToolTip
        from .core import format_time
        area, width, gap = self._metrics()
        x = event.position().x()
        if not self.days or x < area.left() or x > area.right():
            self.hover = -1
            QToolTip.hideText()
            self.update()
            return
        index = int((x - area.left()) // max(1.0, width + gap))
        index = max(0, min(index, len(self.days) - 1))
        self.hover = index
        label, parts = self.days[index]
        engine = getattr(self.window(), "engine", None)
        pattern = ""
        if engine is not None and getattr(engine, "opts", None):
            pattern = engine.opts.get("total_time_format") or ""
        lines = ["<b>%s</b>" % label]
        for key, seconds in sorted(parts, key=lambda item: -item[1]):
            if seconds <= 0:
                continue
            text = format_time(seconds, pattern) if pattern else format_time(seconds)
            lines.append('%s&nbsp;&nbsp;<span style="color:%s;">&#9632;</span> %s'
                         % (text, self.colours.get(key, "#5b8def"), key))
        if len(lines) == 1:
            lines.append("no reading")
        QToolTip.showText(_as_point(event.globalPosition()), "<br>".join(lines), self)
        self.update()

    def leaveEvent(self, event):
        from PySide6.QtWidgets import QToolTip
        self.hover = -1
        QToolTip.hideText()
        self.update()

    def paintEvent(self, event):
        theme = getattr(self.window(), "palette", DARK)
        painter = QPainter(self)
        painter.setRenderHint(QPainter.Antialiasing)
        area, width, gap = self._metrics()
        if area.width() <= 10 or area.height() <= 10:
            return
        if not self.days:
            painter.setPen(QColor(theme["subtext"]))
            painter.drawText(area, Qt.AlignCenter, "No data in this range")
            return
        peak = self._peak()
        base = area.bottom()
        painter.setPen(Qt.NoPen)
        for index, (_label, parts) in enumerate(self.days):
            x = area.left() + index * (width + gap)
            bottom = base
            for key, seconds in parts:
                if seconds <= 0:
                    continue
                height = max(1.0, (seconds / peak) * (area.height() - 6))
                colour = QColor(self.colours.get(key, theme["accent"]))
                if index == self.hover:
                    colour = colour.lighter(118)
                painter.setBrush(colour)
                painter.drawRect(QRectF(x, bottom - height, width, height))
                bottom -= height
        painter.setPen(QPen(QColor(theme["border"]), 1))
        painter.drawLine(area.left(), base, area.right(), base)
        painter.setPen(QColor(theme["subtext"]))
        font = painter.font()
        font.setPointSize(7)
        painter.setFont(font)
        step = max(1, len(self.days) // 9)
        for index in range(0, len(self.days), step):
            label = self.days[index][0]
            x = area.left() + index * (width + gap)
            painter.drawText(QRectF(x - 16, base + 2, width + 32, 16),
                             Qt.AlignCenter, label)


def trash_pixmap(size=16, colour="#c0453f"):
    """A small bin, drawn here so it is red in both themes and on every machine."""
    pixmap = QPixmap(size, size)
    pixmap.fill(Qt.transparent)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing, True)
    pen = QPen(QColor(colour))
    pen.setWidthF(1.5)
    pen.setCapStyle(Qt.RoundCap)
    pen.setJoinStyle(Qt.RoundJoin)
    painter.setPen(pen)
    unit = size / 16.0
    # lid, handle and body
    painter.drawLine(QPointF(3 * unit, 4.5 * unit), QPointF(13 * unit, 4.5 * unit))
    painter.drawLine(QPointF(6.2 * unit, 4.5 * unit), QPointF(6.8 * unit, 2.9 * unit))
    painter.drawLine(QPointF(6.8 * unit, 2.9 * unit), QPointF(9.2 * unit, 2.9 * unit))
    painter.drawLine(QPointF(9.2 * unit, 2.9 * unit), QPointF(9.8 * unit, 4.5 * unit))
    path = QPainterPath()
    path.moveTo(4.6 * unit, 6.2 * unit)
    path.lineTo(5.3 * unit, 13.1 * unit)
    path.quadTo(5.4 * unit, 13.6 * unit, 5.9 * unit, 13.6 * unit)
    path.lineTo(10.1 * unit, 13.6 * unit)
    path.quadTo(10.6 * unit, 13.6 * unit, 10.7 * unit, 13.1 * unit)
    path.lineTo(11.4 * unit, 6.2 * unit)
    painter.drawPath(path)
    # two ribs
    painter.drawLine(QPointF(6.9 * unit, 7.4 * unit), QPointF(7.1 * unit, 12.3 * unit))
    painter.drawLine(QPointF(9.1 * unit, 7.4 * unit), QPointF(8.9 * unit, 12.3 * unit))
    painter.end()
    return pixmap


def reload_pixmap(size=15, colour="#9aa0aa"):
    """A reload mark: an open circle with an arrowhead, drawn by hand.

    A font glyph turned into an empty box when the icon font was missing, and the
    style icon was the colourful Windows one, so the shape is painted here. The
    geometry is in canvas units and then scaled to `size`, which keeps the stroke
    heavy enough to read at 15-18 px.
    """
    import math

    canvas = 64
    pixmap = QPixmap(canvas, canvas)
    pixmap.fill(Qt.transparent)
    colour = QColor(colour)
    painter = QPainter(pixmap)
    painter.setRenderHint(QPainter.Antialiasing, True)
    centre = canvas / 2.0
    radius = canvas * 0.30

    def point(deg):
        rad = math.radians(deg)
        # screen coordinates: y grows downwards, so the point is (cos, -sin)
        return (centre + radius * math.cos(rad),
                centre - radius * math.sin(rad))

    # A polyline instead of drawArc(): Qt measures arcs counter-clockwise in a
    # y-down system, so the direction (and the arrowhead) flipped.
    start_deg, span_deg, steps = 55.0, 300.0, 120
    path = QPainterPath()
    path.moveTo(QPointF(*point(start_deg)))
    for step in range(1, steps + 1):
        path.lineTo(QPointF(*point(start_deg + span_deg * step / steps)))
    pen = QPen(colour)
    pen.setWidthF(canvas * 0.115)
    pen.setCapStyle(Qt.FlatCap)
    painter.setPen(pen)
    painter.setBrush(Qt.NoBrush)
    painter.drawPath(path)

    end_deg = start_deg + span_deg
    tip_x, tip_y = point(end_deg)
    rad = math.radians(end_deg)
    sin_a, cos_a = math.sin(rad), math.cos(rad)
    tan_x, tan_y = -sin_a, -cos_a          # the sweep runs counter-clockwise
    nor_x, nor_y = cos_a, -sin_a
    head_len, head_half = canvas * 0.25, canvas * 0.17
    painter.setPen(Qt.NoPen)
    painter.setBrush(colour)
    head = QPainterPath()
    head.moveTo(tip_x + tan_x * head_len, tip_y + tan_y * head_len)
    head.lineTo(tip_x + nor_x * head_half, tip_y + nor_y * head_half)
    head.lineTo(tip_x - nor_x * head_half, tip_y - nor_y * head_half)
    head.closeSubpath()
    painter.drawPath(head)
    painter.end()
    return pixmap.scaled(size, size, Qt.KeepAspectRatio, Qt.SmoothTransformation)


class _CleanScrollArea(QScrollArea):
    """QScrollArea that repaints its 2px outer seam on scroll.

    At fractional DPI (125% / 150%), QScrollArea's bit-blit scrolling can leave
    a 1-physical-pixel sliver of previously scrolled cover cards just outside
    the viewport's logical bottom edge. Repainting the 2px border on the parent
    wipes that seam cleanly on every scroll step.
    """

    def scrollContentsBy(self, dx, dy):     # noqa: N802 - Qt naming
        super().scrollContentsBy(dx, dy)
        vp = self.viewport()
        if vp is not None:
            vp.update()
        parent = self.parentWidget()
        if parent is not None:
            parent.update(self.geometry().adjusted(-2, -2, 2, 2))


class FlowPanel(QWidget):
    """Host for a FlowLayout inside a scroll area (2.3.0).

    A resizable QScrollArea asks its widget for a height that depends on the
    width, and the scrollbar then changes that width again; the layout is then
    recomputed for ever and the page never idles. This widget keeps the width
    the viewport gives it and fixes its own height once per width, so the grid
    settles on the first pass.
    """

    def __init__(self, parent=None, spacing=12):
        super().__init__(parent)
        self.flow = FlowLayout(self, 0, spacing)
        self.setSizePolicy(QSizePolicy.Preferred, QSizePolicy.Fixed)

    def add(self, widget):
        # A card added to an already visible panel is not painted until its
        # geometry is laid out. `clear()` leaves the panel at height 0, and
        # without this the grid stayed blank until the window was resized.
        self.flow.addWidget(widget)
        widget.show()
        self.relayout()

    def clear(self):
        while self.flow.count():
            item = self.flow.takeAt(0)
            widget = item.widget() if item is not None else None
            if widget is not None:
                widget.setParent(None)
                widget.deleteLater()
        self._fit_height()

    def relayout(self):
        """Recompute the wrapped height and repaint (2.3.0.1)."""
        self.flow.invalidate()
        self.updateGeometry()
        if self.width() > 0:
            self._fit_height()
        else:
            # not laid out yet: one deferred pass once the width is known
            QTimer.singleShot(0, self._fit_height)
        self.update()

    def resizeEvent(self, event):
        super().resizeEvent(event)
        self._fit_height()

    def _fit_height(self):
        width = self.width()
        if width <= 0:
            return
        height = self.flow.heightForWidth(width)
        if height >= 0 and height != self.height():
            self.setFixedHeight(height)


class FlowLayout(QLayout):
    """Left-to-right layout that wraps into as many rows as it needs."""

    def __init__(self, parent=None, margin=0, spacing=12):
        super().__init__(parent)
        self._items = []
        self._spacing = spacing
        self.setContentsMargins(margin, margin, margin, margin)

    def addItem(self, item):
        self._items.append(item)

    def count(self):
        return len(self._items)

    def itemAt(self, index):
        if 0 <= index < len(self._items):
            return self._items[index]
        return None

    def takeAt(self, index):
        if 0 <= index < len(self._items):
            return self._items.pop(index)
        return None

    def expandingDirections(self):
        return Qt.Orientations(Qt.Orientation(0))

    def hasHeightForWidth(self):
        return True

    def heightForWidth(self, width):
        return self._do_layout(QRect(0, 0, width, 0), test_only=True)

    def setGeometry(self, rect):
        super().setGeometry(rect)
        self._do_layout(rect, test_only=False)

    def sizeHint(self):
        return self.minimumSize()

    def minimumSize(self):
        size = QSize()
        for item in self._items:
            size = size.expandedTo(item.minimumSize())
        margins = self.contentsMargins()
        return size + QSize(margins.left() + margins.right(),
                            margins.top() + margins.bottom())

    def _do_layout(self, rect, test_only=False):
        margins = self.contentsMargins()
        left = rect.x() + margins.left()
        top = rect.y() + margins.top()
        right = rect.right() - margins.right()
        x, y = left, top
        line_height = 0
        for item in self._items:
            if item.isEmpty():
                continue
            hint = item.sizeHint()
            if x + hint.width() > right and x > left:
                x = left
                y = y + line_height + self._spacing
                line_height = 0
            if not test_only:
                item.setGeometry(QRect(QPoint(x, y), hint))
            x += hint.width() + self._spacing
            line_height = max(line_height, hint.height())
        return y + line_height - rect.y() + margins.bottom()


class StatsPage(Page):
    """Cards + a cover grid (one cell per VN), refreshed every second while visible."""

    RANGES = (("7d", "7 days"), ("30d", "30 days"), ("90d", "90 days"),
              ("this_week", "This week"), ("last_week", "Last week"),
              ("this_month", "This month"), ("last_month", "Last month"),
              ("this_year", "This year"), ("last_year", "Last year"))

    def __init__(self, window):
        super().__init__(window)
        from .core import format_time
        outer = QVBoxLayout(self)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.setSpacing(0)
        # the whole page scrolls, not just the cover grid
        from PySide6.QtWidgets import QScrollArea
        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.scroll.setFrameShape(QFrame.NoFrame)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        page_host = QWidget()
        content = QVBoxLayout(page_host)
        content.setContentsMargins(20, 16, 20, 16)
        content.setSpacing(12)

        head = QHBoxLayout()
        title = QLabel(tr("Statistics"))
        title.setObjectName("h1")
        head.addWidget(title)
        head.addStretch(1)
        self.range_key = (window.config.get("ui") or {}).get("stats_range", "30d")
        if self.range_key not in [key for key, _label in self.RANGES] \
                and self.range_key != "custom":
            self.range_key = "30d"
        self._custom_range = None
        self._selected_card = None
        self._selected_title = None
        self._cells = {}
        self._cell_titles = []
        self.range_tool = QToolButton()
        self.range_tool.setObjectName("range")
        self.range_tool.setPopupMode(QToolButton.InstantPopup)
        self.range_tool.setCursor(Qt.PointingHandCursor)
        self.all_button = QPushButton("All time")
        self.all_button.setObjectName("chip")
        self.all_button.setCheckable(True)
        self.all_button.setCursor(Qt.PointingHandCursor)
        self.all_button.clicked.connect(lambda: self._set_range("all"))
        self._refresh_range_button()
        self.refresh_button = QPushButton(tr("Refresh"))
        self.refresh_button.clicked.connect(lambda: self.refresh(flush=True))
        head.addWidget(self.refresh_button)
        self.sessions_button = QPushButton(tr("All Sessions\u2026"))
        self.sessions_button.clicked.connect(self.open_sessions)
        head.addWidget(self.sessions_button)
        self.share_button = QPushButton(tr("Share\u2026"))
        self.share_button.setObjectName("primary")
        self.share_button.clicked.connect(self.open_share_dialog)
        head.addWidget(self.share_button)
        content.addLayout(head)

        range_row = QHBoxLayout()
        range_row.setSpacing(6)
        from_label = QLabel("From")
        from_label.setObjectName("help")
        range_row.addWidget(from_label)
        self.from_button = QPushButton("")
        self.from_button.setObjectName("date")
        self.from_button.setCursor(Qt.PointingHandCursor)
        self.from_button.clicked.connect(lambda: self._open_calendar("from"))
        range_row.addWidget(self.from_button)
        to_label = QLabel("To")
        to_label.setObjectName("help")
        range_row.addWidget(to_label)
        self.to_button = QPushButton("")
        self.to_button.setObjectName("date")
        self.to_button.setCursor(Qt.PointingHandCursor)
        self.to_button.clicked.connect(lambda: self._open_calendar("to"))
        range_row.addWidget(self.to_button)
        for text, step, tooltip in (("\u2039", -1, "Previous period"),
                                    ("\u203a", 1, "Next period")):
            button = QToolButton()
            button.setObjectName("step")
            button.setText(text)
            button.setToolTip(tooltip)
            button.setCursor(Qt.PointingHandCursor)
            button.clicked.connect(lambda _c=False, s=step: self._shift_range(s))
            range_row.addWidget(button)
        range_row.addStretch(1)
        range_row.addWidget(self.range_tool)
        range_row.addWidget(self.all_button)
        content.addLayout(range_row)

        cards = QHBoxLayout()
        cards.setSpacing(12)
        self.card_values = {}
        self._kpi_cards = []
        for key, caption in (("read", "TIME READ"), ("novels", "VISUAL NOVELS"),
                             ("sessions", "SESSIONS")):
            card = QFrame()
            card.setObjectName("card")
            layout = QVBoxLayout(card)
            layout.setContentsMargins(16, 14, 16, 14)
            label = QLabel(tr(caption))
            label.setObjectName("caps")
            value = QLabel("0s")
            value.setObjectName("metric")
            layout.addWidget(label)
            layout.addWidget(value)
            cards.addWidget(card, 1)
            self.card_values[key] = value
            self._kpi_cards.append(card)
        content.addLayout(cards)

        chart_card = QFrame()
        chart_card.setObjectName("card")
        chart_layout = QVBoxLayout(chart_card)
        chart_layout.setContentsMargins(14, 10, 14, 6)
        chart_layout.setSpacing(2)
        chart_header = QHBoxLayout()
        chart_header.setContentsMargins(0, 0, 0, 0)
        chart_header.setSpacing(8)
        self.chart_title = QLabel(tr("PER DAY"))
        self.chart_title.setObjectName("caps")
        chart_header.addWidget(self.chart_title)
        chart_header.addStretch(1)
        color_lbl = QLabel(tr("Colors"))
        color_lbl.setObjectName("sub")
        chart_header.addWidget(color_lbl)
        self.color_mode_box = QComboBox()
        self.color_mode_box.addItem(tr("Fixed per game"), "fixed")
        self.color_mode_box.addItem(tr("By date order"), "order")
        saved_mode = ((self.window.config.get("ui") or {}).get("chart_color_mode") or "fixed")
        mode_idx = self.color_mode_box.findData(saved_mode)
        self.color_mode_box.setCurrentIndex(mode_idx if mode_idx >= 0 else 0)
        self.color_mode_box.currentIndexChanged.connect(self._color_mode_changed)
        chart_header.addWidget(self.color_mode_box)
        chart_layout.addLayout(chart_header)
        self.chart = BarChart()
        chart_layout.addWidget(self.chart)
        self.legend = QLabel("")
        self.legend.setObjectName("help")
        self.legend.setTextFormat(Qt.RichText)
        self.legend.setWordWrap(True)
        self.legend.setOpenExternalLinks(False)
        self.legend.setTextInteractionFlags(Qt.LinksAccessibleByMouse)
        self.legend.setToolTip(tr("Click a game to set its chart color"))
        self.legend.linkActivated.connect(self._on_legend_clicked)
        self._legend_keys = []
        chart_layout.addWidget(self.legend)
        content.addWidget(chart_card)

        self.flow_host = QWidget()
        self.flow = FlowLayout(self.flow_host, margin=0, spacing=12)
        content.addWidget(self.flow_host)
        self.empty = QLabel("Nothing recorded in this range yet.")
        self.empty.setObjectName("sub")
        self.empty.setAlignment(Qt.AlignCenter)
        content.addWidget(self.empty)
        self.foot = QLabel("")
        self.foot.setObjectName("sub")
        content.addWidget(self.foot)
        # everything sits at the top of the page; the scroll area only grows
        # once the content is taller than the window
        content.addStretch(1)
        self.scroll.setWidget(page_host)
        outer.addWidget(self.scroll, 1)

        self._auto = QTimer(self)
        self._auto.setInterval(2000)
        self._auto.timeout.connect(self._auto_refresh)
        self._theme_dirty = False
        self.refresh()

    # ---------- range ----------
    def _range_label(self):
        if self.range_key == "custom" and self._custom_range:
            return "%s \u2192 %s" % (self._custom_range[0].isoformat(),
                                      self._custom_range[1].isoformat())
        for key, label in self.RANGES:
            if key == self.range_key:
                return tr(label)
        return tr("All time")

    def _refresh_range_button(self):
        from PySide6.QtWidgets import QMenu
        self.range_tool.setText("%s  \u25be" % self._range_label())
        self.all_button.setText(tr("All time"))
        self.all_button.show()
        menu = QMenu(self)
        for key, label in self.RANGES:
            action = menu.addAction(tr(label))
            action.setCheckable(True)
            action.setChecked(key == self.range_key)
            action.triggered.connect(lambda _c=False, k=key: self._set_range(k))
        menu.addSeparator()
        all_action = menu.addAction(tr("All time"))
        all_action.setCheckable(True)
        all_action.setChecked(self.range_key == "all")
        all_action.triggered.connect(lambda _c=False: self._set_range("all"))
        if self.range_key == "custom":
            entry = menu.addAction(self._range_label())
            entry.setCheckable(True)
            entry.setChecked(True)
        self._range_menu = menu
        self.range_tool.setMenu(menu)
        self.all_button.setChecked(self.range_key == "all")

    def _sync_visibility(self):
        # keep the scroll area itself visible: only the hint toggles, so the cards
        # can never blink out while a refresh is in flight
        has_cards = bool(self._cells)
        self.scroll.setVisible(True)
        self.empty.setVisible(not has_cards)
        self.empty.raise_()

    def _sync_date_buttons(self):
        start, end = self._range()
        self.from_button.setText(start.strftime("%a, %d/%m/%Y"))
        self.to_button.setText(end.strftime("%a, %d/%m/%Y"))

    def _open_calendar(self, which):
        start, end = self._range()
        current = start if which == "from" else end
        popup = CalendarPopup(self, QDate(current.year, current.month, current.day))
        popup.picked.connect(lambda value, side=which: self._set_bound(side, value))
        button = self.from_button if which == "from" else self.to_button
        popup.move(button.mapToGlobal(button.rect().bottomLeft()))
        popup.show()

    def _set_bound(self, which, value):
        start, end = self._range()
        if which == "from":
            start = value
        else:
            end = value
        if end < start:
            start, end = end, start
        self._custom_range = (start, end)
        self._set_range("custom")

    @staticmethod
    def _add_months(value, months):
        import calendar
        from datetime import date
        month = value.month - 1 + months
        year = value.year + month // 12
        month = month % 12 + 1
        day = min(value.day, calendar.monthrange(year, month)[1])
        return date(year, month, day)

    def _shift_range(self, step):
        """Move by the unit of the current range (week / month / year / N days)."""
        from datetime import timedelta
        start, end = self._range()
        key = self.range_key
        if key in ("this_week", "last_week") or key == "7d":
            shift = timedelta(days=7 * step)
            self._custom_range = (start + shift, end + shift)
        elif key in ("this_month", "last_month"):
            self._custom_range = (self._add_months(start, step),
                                  self._add_months(end, step))
        elif key in ("this_year", "last_year"):
            self._custom_range = (self._add_months(start, 12 * step),
                                  self._add_months(end, 12 * step))
        elif key == "30d":
            shift = timedelta(days=30 * step)
            self._custom_range = (start + shift, end + shift)
        elif key == "90d":
            shift = timedelta(days=90 * step)
            self._custom_range = (start + shift, end + shift)
        else:
            span = (end - start) + timedelta(days=1)
            self._custom_range = (start + span * step, end + span * step)
        self._set_range("custom")

    def _set_range(self, key):
        self.range_key = key
        self.window.config.setdefault("ui", {})["stats_range"] = key
        self._refresh_range_button()
        self.refresh()

    def _range(self):
        from datetime import date, timedelta
        today = date.today()
        key = self.range_key
        if key == "this_week":
            return today - timedelta(days=today.weekday()), today
        if key == "last_week":
            end = today - timedelta(days=today.weekday() + 1)
            return end - timedelta(days=6), end
        if key == "this_month":
            return date(today.year, today.month, 1), today
        if key == "last_month":
            end = date(today.year, today.month, 1) - timedelta(days=1)
            return date(end.year, end.month, 1), end
        if key == "all":
            return date(2000, 1, 1), today
        if key == "custom" and self._custom_range:
            return self._custom_range
        if key == "7d":
            return today - timedelta(days=6), today
        if key == "90d":
            return today - timedelta(days=89), today
        if key == "this_year":
            return date(today.year, 1, 1), today
        if key == "last_year":
            return date(today.year - 1, 1, 1), date(today.year - 1, 12, 31)
        return today - timedelta(days=29), today

    # ---------- lifecycle ----------
    def showEvent(self, event):
        super().showEvent(event)
        if getattr(self, "_theme_dirty", False):
            self._theme_dirty = False
            self.refresh()
        self._auto.start(2000)

    def hideEvent(self, event):
        self._auto.stop()
        super().hideEvent(event)

    def _auto_refresh(self):
        if self.isVisible() and self.engine.game is not None and self.engine.status == "Reading":
            self.refresh()

    # ---------- data ----------
    def refresh(self, flush=False):
        if not flush and not self.isVisible():
            return
        engine = self.engine
        if not flush and engine.game is not None and engine.status == "Reading":
            # while a game runs the one-second clock tick repaints this page, so
            # its card and Detection's total are formatted in the same pass from
            # the same value; this timer then only handles charts and ranges
            return
        return self._refresh_body(flush)

    def refresh_now(self, now=None):
        """Paint the page from the clock tick that also paints Detection.

        `now` is that tick's time sample: reusing it is what puts this card and
        Detection's total on the same second (2.3.5).
        """
        if not self.isVisible():
            return
        return self._refresh_body(False, now)

    def _refresh_body(self, flush=False, now=None):
        from .core import format_time
        if flush:
            try:
                # the flush banks everything at one instant: paint from that
                # instant instead of sampling the clock again
                now = self.engine.flush_open_segment()
            except Exception:
                now = None
        start, end = self._range()
        day_from, day_to = start.isoformat(), end.isoformat()
        stats = getattr(self.app, "stats", None)
        seconds, sessions = stats.total(day_from, day_to) if stats else (0, 0)
        rows = stats.by_game(day_from, day_to) if stats else []
        # the segment being read right now is not in the database yet
        live, live_game = self._live_segment(start, end, now)
        seconds += live
        if live and live_game is not None:
            rows = self._add_live(rows, live_game, live)
        days = max(1, (end - start).days + 1)
        self.card_values["read"].setText(format_time(seconds))
        self.card_values["novels"].setText(str(len(rows)))
        self.card_values["sessions"].setText(str(sessions))
        self.foot.setText("%s \u2192 %s \u00b7 %s"
                        % (day_from, day_to, tr("%d days") % days))
        self._sync_date_buttons()
        self._update_chart(stats, start, end, days, live, live_game)
        self._last_stats = (start, end, days, seconds, sessions, self._rows_as_dicts(rows))
        self._render(rows, seconds)

    def _update_chart(self, stats, start, end, days, live=0.0, live_game=None):
        if not stats:
            self.chart.set_data([], {})
            self.legend.setText("")
            return
        if days <= 60:
            from datetime import timedelta
            labels = [(start + timedelta(days=offset)).isoformat()
                      for offset in range(days)]
            buckets = {label: {} for label in labels}
            for row in stats.by_day_game(start.isoformat(), end.isoformat()):
                day, key, seconds = row[0], row[1], (row[2] or 0)
                buckets.setdefault(day, {})
                buckets[day][key] = buckets[day].get(key, 0) + seconds
            if live and live_game is not None:
                today_key = start.__class__.today().isoformat()
                name = live_game.get("original") or live_game.get("title") or ""
                if today_key in buckets and name:
                    buckets[today_key][name] = buckets[today_key].get(name, 0) + live
            keys = []
            for label in labels:
                for key in buckets.get(label, {}):
                    if key not in keys:
                        keys.append(key)
            colours = self._assign_chart_colours(keys)
            self.chart_title.setText(tr("PER DAY"))
            self.chart.set_data(
                [(label[5:], sorted(buckets.get(label, {}).items(),
                                    key=lambda item: -item[1]))
                 for label in labels], colours)
            self._update_legend(colours)
        else:
            # Wider ranges are grouped per month. The per-game split is kept -
            # collapsing everything into one "Total" bar loses the point of the
            # chart - so the same bucket logic is used with a month key.
            from datetime import timedelta
            months = []
            cursor = start.replace(day=1)
            while cursor <= end:
                months.append(cursor.strftime("%Y-%m"))
                cursor = (cursor.replace(day=28) + timedelta(days=7)).replace(day=1)
            buckets = {label: {} for label in months}
            for row in stats.by_day_game(start.isoformat(), end.isoformat()):
                month, key, seconds = row[0][:7], row[1], (row[2] or 0)
                buckets.setdefault(month, {})
                buckets[month][key] = buckets[month].get(key, 0) + seconds
            if live and live_game is not None:
                month_key = start.__class__.today().strftime("%Y-%m")
                name = live_game.get("original") or live_game.get("title") or ""
                if month_key in buckets and name:
                    buckets[month_key][name] = buckets[month_key].get(name, 0) + live
            keys = []
            for label in months:
                for key in buckets.get(label, {}):
                    if key not in keys:
                        keys.append(key)
            colours = self._assign_chart_colours(keys)
            self.chart_title.setText(tr("PER MONTH"))
            self.chart.set_data(
                [(label, sorted(buckets.get(label, {}).items(),
                                key=lambda item: -item[1]))
                 for label in months], colours)
            self._update_legend(colours)

    def _assign_chart_colours(self, keys):
        mode = (self.color_mode_box.currentData()
                if hasattr(self, "color_mode_box") else "fixed")
        custom = (self.window.config.get("ui") or {}).get("game_colors") or {}
        if mode == "order":
            out = {key: CHART_COLOURS[index % len(CHART_COLOURS)]
                   for index, key in enumerate(keys)}
        else:
            out = {}
            n = len(CHART_COLOURS)
            for key in keys:
                digest = hashlib.md5(str(key).encode("utf-8")).digest()
                idx = int.from_bytes(digest[:4], "big") % n
                out[key] = CHART_COLOURS[idx]
        for key in keys:
            picked = custom.get(key)
            if isinstance(picked, str) and picked.startswith("#") and len(picked) in (4, 7):
                out[key] = picked
        return out

    def _color_mode_changed(self, _index):
        mode = self.color_mode_box.currentData() or "fixed"
        ui_cfg = self.window.config.setdefault("ui", {})
        if ui_cfg.get("chart_color_mode") != mode:
            ui_cfg["chart_color_mode"] = mode
            try:
                store.save_config(self.window.config)
            except Exception:
                pass
        self.refresh()

    def _on_legend_clicked(self, href):
        try:
            idx = int(href)
        except (TypeError, ValueError):
            return
        if not (0 <= idx < len(self._legend_keys)):
            return
        key = self._legend_keys[idx]
        self._pick_game_color(key)

    def _pick_game_color(self, key):
        ui_cfg = self.window.config.setdefault("ui", {})
        custom = ui_cfg.setdefault("game_colors", {})
        current_hex = custom.get(key) or self.chart.colours.get(key) or CHART_COLOURS[0]
        dlg = ColorPickerDialog(
            self, initial_hex=current_hex,
            title=tr("Chart color \u2013 %s") % key,
            allow_reset=(key in custom),
        )
        if not dlg.exec():
            return
        if dlg.reset_requested:
            custom.pop(key, None)
        elif dlg.selected_hex:
            custom[key] = dlg.selected_hex
        try:
            store.save_config(self.window.config)
        except Exception:
            pass
        self.refresh()

    def _update_legend(self, colours):
        import html as _html
        items = list(colours.items())[:14]
        self._legend_keys = [key for key, _colour in items]
        text_col = self.window.palette.get("subtext", "#a0a0a0")
        parts = []
        for idx, (key, colour) in enumerate(items):
            safe_name = _html.escape(str(key))
            parts.append(
                '<a href="%d" style="text-decoration:none;color:%s;">'
                '<span style="color:%s;">&#9632;</span>&nbsp;%s</a>'
                % (idx, text_col, colour, safe_name)
            )
        self.legend.setText("&nbsp;&nbsp;&nbsp;".join(parts))

    def export_csv(self):
        from PySide6.QtWidgets import QFileDialog
        import csv
        import time
        start, end = self._range()
        stats = getattr(self.app, "stats", None)
        rows = stats.sessions(start.isoformat(), end.isoformat(), limit=100000) \
            if stats else []
        if not rows:
            QMessageBox.information(self, "Export CSV",
                                    tr("Nothing recorded in this range."))
            return
        default = str(Path(store.APP_DIR) / ("hygger-stats-%s.csv" % end.isoformat()))
        path, _ = QFileDialog.getSaveFileName(self, "Export CSV", default, "CSV (*.csv)")
        if not path:
            return
        with open(path, "w", encoding="utf-8-sig", newline="") as handle:
            writer = csv.writer(handle)
            writer.writerow(["date", "visual_novel", "seconds", "started_at"])
            for row in rows:
                day, title, seconds, started = row[1], row[2], row[3], row[4]
                writer.writerow([day, title or "",
                                 int(round(seconds or 0)),
                                 time.strftime("%Y-%m-%d %H:%M:%S",
                                               time.localtime(started)) if started else ""])
        QMessageBox.information(self, "Export CSV",
                                "Exported %d session(s) to:\n%s" % (len(rows), path))

    def _live_segment(self, start, end, now=None):
        """Pending seconds (buffer + open segment) so the total never drops."""
        engine = self.engine
        if not hasattr(engine, "pending_seconds"):
            return 0.0, None
        pending, game = engine.pending_seconds(now)
        if pending <= 0.0 or game is None:
            return 0.0, None
        from datetime import date
        if not (start <= date.today() <= end):
            return 0.0, None
        return pending, game

    @staticmethod
    def _add_live(rows, game, live):
        out = []
        found = False
        for row in rows:
            if isinstance(row, dict):
                entry = dict(row)
            else:
                entry = {"title": row[0], "vndb_id": row[1] if len(row) > 1 else "",
                         "seconds": row[2] if len(row) > 2 else 0,
                         "sessions": row[4] if len(row) > 4 else 0}
            if (entry.get("vndb_id") and entry.get("vndb_id") == game.get("vndb_id")) \
                    or (not entry.get("vndb_id")
                        and entry.get("title") == (game.get("original")
                                                   or game.get("title"))):
                entry["seconds"] = (entry.get("seconds") or 0) + live
                found = True
            out.append(entry)
        if not found:
            out.append({"title": game.get("original") or game.get("title") or "",
                        "vndb_id": game.get("vndb_id") or "", "seconds": live,
                        "sessions": 0})
        return out

    def _rows_as_dicts(self, rows):
        out = []
        for row in rows:
            if isinstance(row, dict):
                out.append({"vndb_id": row.get("vndb_id", ""),
                            "title": row.get("title") or "",
                            "seconds": row.get("seconds") or 0})
            elif len(row) >= 3:
                # by_game(): (title, vndb_id, seconds, last_day, session_count)
                out.append({"title": row[0] or "", "vndb_id": row[1] or "",
                            "seconds": row[2] or 0, "sessions": row[4] if len(row) > 4 else 0})
            else:
                out.append({"title": row[0] if row else "", "vndb_id": "",
                            "seconds": 0})
        return out

    def _render(self, rows, total_seconds):
        from .core import format_time
        games = self._rows_as_dicts(rows)
        titles = [game["title"] or game["vndb_id"] for game in games]
        palette = dict(self.window.palette)
        if getattr(self, "_card_palette", None) != palette:
            # the cards carry their colours in an inline stylesheet, so a theme
            # switch has to rebuild them instead of taking the fast path
            self._card_palette = palette
            self._cell_titles = None
        if titles == self._cell_titles and self._cells:
            for game in games:
                entry = self._cells.get(game["title"] or game["vndb_id"])
                if entry is None:
                    continue
                _cell, read, share = entry
                read.setText(format_time(game["seconds"]))
                share.setText("%.1f%%" % (100.0 * game["seconds"] / total_seconds
                                          if total_seconds else 0.0))
            self._sync_visibility()
            return

        # rebuild the cells in one go: no half-empty state, no flicker, no stale
        # widgets. FlowLayout wraps them into rows at the current width.
        while self.flow.count():
            item = self.flow.takeAt(0)
            widget = item.widget()
            if widget is not None:
                widget.setParent(None)
                widget.deleteLater()
        cells = {}
        for index, game in enumerate(games):
            cell = CardFrame(palette)
            layout = QVBoxLayout(cell)
            layout.setContentsMargins(12, 12, 12, 12)
            layout.setSpacing(6)
            cell.setFixedWidth(150)
            cover = QLabel("VN")
            cover.setFixedSize(90, 120)
            cover.setAlignment(Qt.AlignCenter)
            layout.addWidget(cover, 0, Qt.AlignHCenter)
            full_title = game["title"] or game["vndb_id"]
            name = QLabel("")
            name.setWordWrap(False)
            name.setAlignment(Qt.AlignTop | Qt.AlignLeft)
            name.setText(self._fit_two_lines(name.fontMetrics(), full_title, 124))
            name.setToolTip(full_title)
            name.setFixedHeight(38)
            layout.addWidget(name)
            read = QLabel(format_time(game["seconds"]))
            read.setObjectName("h3")
            layout.addWidget(read)
            share = QLabel("%.1f%%" % (100.0 * game["seconds"] / total_seconds
                                       if total_seconds else 0.0))
            share.setObjectName("help")
            layout.addWidget(share)
            title = game["title"] or game["vndb_id"]
            cell.setProperty("vn_title", title)
            cell.setProperty("vn_vndb", game["vndb_id"] or "")
            cell.clicked.connect(lambda card=cell: self._select_card(card))
            cell.double.connect(
                lambda name=title, vid=(game.get("vndb_id") or ""):
                self.open_sessions_for(name, vid))
            cell.setContextMenuPolicy(Qt.CustomContextMenu)
            cell.customContextMenuRequested.connect(
                lambda pos, card=cell: self._card_menu(card, pos))
            if self._selected_title == title:
                cell.set_selected(True)
                self._selected_card = cell
            layout.addStretch(1)
            self.flow.addWidget(cell)
            url = self._cover_for(game["vndb_id"])
            if url:
                self.window.request_cover(
                    url, lambda u, image, label=cover: self._apply_cover(label, image))
            cells[title] = (cell, read, share)
        self._cells = cells
        self._cell_titles = titles
        self._sync_visibility()

    def _select_card(self, card):
        # Clicking the card that is already selected keeps it selected: the
        # second press of a double click used to clear the ring, so the card
        # looked unselected as soon as you opened its sessions and came back.
        if self._selected_card is card:
            return
        if self._selected_card is not None:
            self._selected_card.set_selected(False)
        card.set_selected(True)
        self._selected_card = card
        self._selected_title = card.property("vn_title")

    def _title_vndb(self, title):
        for game in self.engine.games:
            if (game.get("title") or "") == title:
                return game.get("vndb_id") or ""
        return ""

    def open_sessions_for(self, title, vndb_id=None):
        start, end = self._range()
        dialog = SessionsDialog(self, start.isoformat(), end.isoformat(),
                                only_title=title,
                                only_vndb=vndb_id or self._title_vndb(title))
        dialog.exec()
        self.refresh()

    def _card_actions(self, title, vndb_id=""):
        """What the right click menu on a game card offers."""
        return [(tr("Sessions\u2026"),
                 lambda: self.open_sessions_for(title, vndb_id)),
                None,
                (tr("Delete whole range"),
                 lambda: self.delete_range_for(title, vndb_id))]

    def _card_menu(self, card, pos):
        """Right click a game card: its sessions, or drop them for this range."""
        title = card.property("vn_title") or ""
        if not title:
            return
        if self._selected_card is not card:
            self._select_card(card)
        menu = QMenu(self)
        for entry in self._card_actions(title, card.property("vn_vndb") or ""):
            if entry is None:
                menu.addSeparator()
                continue
            text, slot = entry
            menu.addAction(text, slot)
        menu.exec(card.mapToGlobal(pos))

    def delete_range_for(self, title, vndb_id=None):
        """Delete every session of one game inside the range on screen."""
        stats = getattr(self.app, "stats", None)
        if stats is None:
            return
        start, end = self._range()
        who = "\u201c%s\u201d" % title
        if QMessageBox.question(
                self, tr("Delete range"),
                tr("Delete every session of %s between %s and %s?")
                % (who, start.isoformat(), end.isoformat())) != QMessageBox.Yes:
            return
        stats.delete_range_for(start.isoformat(), end.isoformat(), title,
                               vndb_id or self._title_vndb(title))
        self._selected_card = None
        self._selected_title = None
        self.refresh()

    def _cover_for(self, vndb_id):
        for game in self.engine.games:
            if game.get("vndb_id") == vndb_id and game.get("image"):
                return game["image"]
        return ""

    def _apply_cover(self, label, image):
        if image is None:
            return
        label.setPixmap(scaled_for(image, 90, 120, label))

    @staticmethod
    def _fit_two_lines(metrics, text, max_width):
        """Wrap `text` into at most two lines with right ellipsis on the second."""
        s = str(text or "").strip()
        if not s:
            return ""
        if metrics.horizontalAdvance(s) <= max_width:
            return s
        # Walk characters greedily for line 1; break on space when convenient.
        cut = len(s)
        for i in range(1, len(s) + 1):
            if metrics.horizontalAdvance(s[:i]) > max_width:
                cut = max(1, i - 1)
                break
        space_pos = s.rfind(" ", 1, cut)
        if space_pos > cut // 2:
            cut = space_pos
        line1 = s[:cut].rstrip()
        rest = s[cut:].lstrip()
        if not rest:
            return line1
        line2 = metrics.elidedText(rest, Qt.ElideRight, max_width)
        return f"{line1}\n{line2}"

    def _cached_cover_image(self, url):
        if not url:
            return None
        cached = self.app.cover_cache.get(url)
        if cached is not None and not cached.isNull():
            return cached
        raw = cover_bytes_from_disk(url)
        if raw:
            from PySide6.QtGui import QImage
            img = QImage()
            if img.loadFromData(raw):
                return img
        return None

    def _share_palette(self, theme_mode="auto"):
        mode = str(theme_mode or "auto").lower()
        if mode == "dark":
            return dict(DARK)
        if mode == "light":
            return dict(LIGHT)
        return dict(self.window.palette)

    @staticmethod
    def _share_preset_layout(preset="stacked", top_n=8):
        """Return default (canvas_w, canvas_h, blocks) for a named preset."""
        top_n = max(1, min(12, int(top_n or 8)))
        if preset == "two_col":
            cw = 1040
            list_h = max(360, top_n * 54 + 54)
            ch = max(560, 108 + list_h + 24)
            left_w = 432
            right_x = 28 + left_w + 20
            right_w = cw - right_x - 28
            chart_h = max(210, ch - 232)
            return cw, ch, {
                "header": {"x": 28, "y": 24, "w": cw - 56, "h": 62, "visible": True},
                "metrics": {"x": 28, "y": 100, "w": left_w, "h": 92, "visible": True},
                "chart": {"x": 28, "y": 208, "w": left_w, "h": chart_h, "visible": True},
                "list": {"x": right_x, "y": 100, "w": right_w, "h": ch - 124, "visible": True},
            }
        if preset == "banner":
            cw, ch = 1120, 520
            return cw, ch, {
                "header": {"x": 28, "y": 22, "w": 520, "h": 62, "visible": True},
                "metrics": {"x": 564, "y": 20, "w": 528, "h": 84, "visible": True},
                "chart": {"x": 28, "y": 116, "w": 520, "h": 376, "visible": True},
                "list": {"x": 564, "y": 116, "w": 528, "h": 376, "visible": True},
            }
        # Default: classic stacked vertical layout
        cw = 880
        list_h = max(180, top_n * 60 + 52)
        ch = 24 + 60 + 16 + 88 + 16 + 164 + 16 + list_h + 28
        return cw, ch, {
            "header": {"x": 28, "y": 24, "w": cw - 56, "h": 60, "visible": True},
            "metrics": {"x": 28, "y": 100, "w": cw - 56, "h": 88, "visible": True},
            "chart": {"x": 28, "y": 204, "w": cw - 56, "h": 164, "visible": True},
            "list": {"x": 28, "y": 384, "w": cw - 56, "h": list_h, "visible": True},
        }

    def _normalize_share_opts(self, opts=None):
        cfg_opts = ((self.window.config or {}).get("ui") or {}).get("share_options") or {}
        top_n = max(1, min(12, int((opts or {}).get("top_n", cfg_opts.get("top_n", 8)) or 8)))
        def_w, def_h, def_blocks = self._share_preset_layout("stacked", top_n=top_n)
        merged = {
            "canvas_w": int(cfg_opts.get("canvas_w", def_w) or def_w),
            "canvas_h": int(cfg_opts.get("canvas_h", def_h) or def_h),
            "blocks": {},
            "show_covers": bool(cfg_opts.get("show_covers", True)),
            "top_n": top_n,
            "theme": str(cfg_opts.get("theme", "auto") or "auto"),
            "snap": bool(cfg_opts.get("snap", True)),
        }
        src_blocks = cfg_opts.get("blocks") if isinstance(cfg_opts.get("blocks"), dict) else {}
        if opts:
            for k, v in opts.items():
                if k != "blocks":
                    merged[k] = v
            if isinstance(opts.get("blocks"), dict):
                src_blocks = opts["blocks"]
        cw = max(560, min(1400, int(merged.get("canvas_w", def_w) or def_w)))
        ch = max(320, min(1800, int(merged.get("canvas_h", def_h) or def_h)))
        merged["canvas_w"] = cw
        merged["canvas_h"] = ch
        clean_blocks = {}
        for key, dflt in def_blocks.items():
            raw = src_blocks.get(key) if isinstance(src_blocks.get(key), dict) else {}
            bx = int(raw.get("x", dflt["x"]))
            by = int(raw.get("y", dflt["y"]))
            bw = max(160, min(cw - 16, int(raw.get("w", dflt["w"]))))
            bh = max(52, min(ch - 16, int(raw.get("h", dflt["h"]))))
            bx = max(8, min(cw - bw - 8, bx))
            by = max(8, min(ch - bh - 8, by))
            vis_default = dflt["visible"]
            if key == "metrics" and "show_metrics" in (opts or {}):
                vis_default = bool(opts["show_metrics"])
            elif key == "chart" and "show_chart" in (opts or {}):
                vis_default = bool(opts["show_chart"])
            elif key == "list" and "show_list" in (opts or {}):
                vis_default = bool(opts["show_list"])
            clean_blocks[key] = {
                "x": bx, "y": by, "w": bw, "h": bh,
                "visible": bool(raw.get("visible", vis_default)),
            }
        merged["blocks"] = clean_blocks
        return merged

    def draw_share_canvas(self, painter, opt):
        """Draw the entire share layout onto `painter` in canvas coordinates (0..cw, 0..ch)."""
        from .core import format_time
        from PySide6.QtGui import QFont, QPainterPath

        self._refresh_body(flush=False)
        start, end, days, total_secs, sessions, games = getattr(
            self, "_last_stats", (self._range()[0], self._range()[1], 1, 0, 0, [])
        )
        games_sorted = sorted(games or [], key=lambda g: -(g.get("seconds") or 0))
        top_n = max(1, min(12, int(opt.get("top_n", 8) or 8)))
        top_games = games_sorted[:top_n]
        chart_bars = list(getattr(self.chart, "days", []) or [])
        show_covers = bool(opt.get("show_covers", True))

        p = self._share_palette(opt.get("theme", "auto"))
        bg = QColor(p["bg"])
        surface = QColor(p["surface"])
        surface2 = QColor(p["surface2"])
        border = QColor(p["border"])
        text_col = QColor(p["text"])
        sub_col = QColor(p["subtext"])

        cw, ch = int(opt["canvas_w"]), int(opt["canvas_h"])
        painter.fillRect(0, 0, cw, ch, bg)

        f_title = QFont("Segoe UI", 18, QFont.Bold)
        f_sub = QFont("Segoe UI", 10)
        f_caps = QFont("Segoe UI", 8, QFont.Bold)
        f_metric = QFont("Segoe UI", 16, QFont.Bold)
        f_row = QFont("Segoe UI", 10, QFont.DemiBold)

        blocks = opt.get("blocks") or {}

        # 1. Header block
        hb = blocks.get("header") or {}
        if hb.get("visible", True):
            hx, hy, hw, hh = hb["x"], hb["y"], hb["w"], hb["h"]
            painter.save()
            painter.setClipRect(QRectF(hx, hy, hw, hh))
            painter.setFont(f_title)
            painter.setPen(text_col)
            painter.drawText(QRectF(hx, hy, hw, 32), Qt.AlignLeft | Qt.AlignVCenter,
                             tr("Reading Statistics"))
            painter.setFont(f_sub)
            painter.setPen(sub_col)
            range_desc = "%s  ·  %s → %s (%s)" % (
                self._range_label(), start.isoformat(), end.isoformat(), tr("%d days") % days
            )
            elided_r = painter.fontMetrics().elidedText(range_desc, Qt.ElideRight, int(hw))
            painter.drawText(QRectF(hx, hy + 30, hw, 24), Qt.AlignLeft | Qt.AlignVCenter, elided_r)
            painter.restore()

        # 2. Summary metrics block (auto-adapts horizontal 3-col vs stacked vertical!)
        mb = blocks.get("metrics") or {}
        if mb.get("visible", True):
            mx, my, mw, mh = mb["x"], mb["y"], mb["w"], mb["h"]
            metrics_data = (
                (tr("TIME READ"), format_time(total_secs)),
                (tr("VISUAL NOVELS"), str(len(games_sorted))),
                (tr("SESSIONS"), str(sessions)),
            )
            painter.save()
            painter.setClipRect(QRectF(mx, my, mw, mh))
            if mw >= 360 or mw >= mh * 1.4:
                gap = 10
                card_w = (mw - gap * 2) / 3.0
                for idx, (cap, val) in enumerate(metrics_data):
                    cx = mx + idx * (card_w + gap)
                    rect = QRectF(cx, my, card_w, mh)
                    painter.setPen(border)
                    painter.setBrush(surface)
                    painter.drawRoundedRect(rect, 10, 10)
                    painter.setFont(f_caps)
                    painter.setPen(sub_col)
                    painter.drawText(QRectF(cx + 12, my + 10, card_w - 24, 18), Qt.AlignLeft | Qt.AlignVCenter, cap)
                    painter.setFont(f_metric if card_w >= 130 else QFont("Segoe UI", 13, QFont.Bold))
                    painter.setPen(text_col)
                    val_el = painter.fontMetrics().elidedText(val, Qt.ElideRight, int(max(40, card_w - 24)))
                    painter.drawText(QRectF(cx + 12, my + 30, card_w - 24, max(24, mh - 36)),
                                     Qt.AlignLeft | Qt.AlignVCenter, val_el)
            else:
                gap = 8
                card_h = max(36.0, (mh - gap * 2) / 3.0)
                for idx, (cap, val) in enumerate(metrics_data):
                    cy = my + idx * (card_h + gap)
                    rect = QRectF(mx, cy, mw, card_h)
                    painter.setPen(border)
                    painter.setBrush(surface)
                    painter.drawRoundedRect(rect, 10, 10)
                    painter.setFont(f_caps)
                    painter.setPen(sub_col)
                    painter.drawText(QRectF(mx + 12, cy + 6, mw - 24, 16), Qt.AlignLeft | Qt.AlignVCenter, cap)
                    painter.setFont(QFont("Segoe UI", 13, QFont.Bold))
                    painter.setPen(text_col)
                    painter.drawText(QRectF(mx + 12, cy + 20, mw - 24, max(18, card_h - 24)),
                                     Qt.AlignLeft | Qt.AlignVCenter, val)
            painter.restore()

        # 3. Activity chart block
        cb = blocks.get("chart") or {}
        if cb.get("visible", True):
            cx, cy, cw_b, ch_b = cb["x"], cb["y"], cb["w"], cb["h"]
            painter.save()
            painter.setClipRect(QRectF(cx, cy, cw_b, ch_b))
            painter.setPen(border)
            painter.setBrush(surface)
            painter.drawRoundedRect(QRectF(cx, cy, cw_b, ch_b), 10, 10)
            painter.setFont(f_caps)
            painter.setPen(sub_col)
            painter.drawText(QRectF(cx + 14, cy + 10, cw_b - 28, 18),
                             Qt.AlignLeft | Qt.AlignVCenter, self.chart_title.text())
            if chart_bars:
                plot_x, plot_y = cx + 16, cy + 34
                plot_w, plot_h = max(20, cw_b - 32), max(24, ch_b - 58)
                max_day = max((sum(v for _, v in segs) for _, segs in chart_bars), default=1) or 1
                colours = getattr(self.chart, "colours", {}) or {}
                n_bars = max(1, len(chart_bars))
                step = plot_w / n_bars
                bw = max(2.5, min(28.0, step * 0.68))
                for i, (_lbl, segs) in enumerate(chart_bars):
                    bx = plot_x + i * step + (step - bw) / 2.0
                    cur_y = plot_y + plot_h
                    for key, secs in segs:
                        if secs <= 0:
                            continue
                        bh = (secs / max_day) * plot_h
                        cur_y -= bh
                        col = QColor(colours.get(key) or CHART_COLOURS[0])
                        painter.setPen(Qt.NoPen)
                        painter.setBrush(col)
                        painter.drawRoundedRect(QRectF(bx, cur_y, bw, max(1.5, bh)), 2, 2)
                painter.setFont(QFont("Segoe UI", 8))
                painter.setPen(sub_col)
                painter.drawText(QRectF(plot_x, cy + ch_b - 22, 120, 18), Qt.AlignLeft, chart_bars[0][0])
                if len(chart_bars) > 1:
                    painter.drawText(QRectF(plot_x + plot_w - 120, cy + ch_b - 22, 120, 18),
                                     Qt.AlignRight, chart_bars[-1][0])
            else:
                painter.setFont(f_sub)
                painter.drawText(QRectF(cx + 14, cy + 34, cw_b - 28, max(24, ch_b - 44)),
                                 Qt.AlignCenter, tr("Nothing recorded in this range yet."))
            painter.restore()

        # 4. Most Read VNs block
        lb = blocks.get("list") or {}
        if lb.get("visible", True):
            lx, ly, lw, lh = lb["x"], lb["y"], lb["w"], lb["h"]
            painter.save()
            painter.setClipRect(QRectF(lx, ly, lw, lh))
            painter.setPen(border)
            painter.setBrush(surface)
            painter.drawRoundedRect(QRectF(lx, ly, lw, lh), 10, 10)
            painter.setFont(f_caps)
            painter.setPen(sub_col)
            painter.drawText(QRectF(lx + 16, ly + 12, lw - 32, 18),
                             Qt.AlignLeft | Qt.AlignVCenter, tr("MOST READ VISUAL NOVELS"))
            if not top_games:
                painter.setFont(f_sub)
                painter.drawText(QRectF(lx + 16, ly + 38, lw - 32, max(28, lh - 48)),
                                 Qt.AlignCenter, tr("Nothing recorded in this range yet."))
            else:
                avail_h = max(44, lh - 44)
                row_h = min(62.0, max(38.0, avail_h / max(1, len(top_games))))
                ry = ly + 36.0
                max_vn_secs = max((g.get("seconds") or 0) for g in top_games) or 1
                thumb_h = max(26.0, min(46.0, row_h - 12.0))
                thumb_w = thumb_h * 0.75
                for i, g in enumerate(top_games):
                    if ry + row_h * 0.55 > ly + lh - 4:
                        break
                    col_bar = QColor(CHART_COLOURS[i % len(CHART_COLOURS)])
                    if show_covers and lw >= 260:
                        thumb_rect = QRectF(lx + 16, ry + (row_h - thumb_h) / 2.0, thumb_w, thumb_h)
                        url = self._cover_for(g.get("vndb_id"))
                        cimg = self._cached_cover_image(url)
                        if cimg is not None:
                            clip_p = QPainterPath()
                            clip_p.addRoundedRect(thumb_rect, 4, 4)
                            painter.save()
                            painter.setClipPath(clip_p)
                            scaled = cimg.scaled(int(thumb_w), int(thumb_h),
                                                 Qt.KeepAspectRatioByExpanding, Qt.SmoothTransformation)
                            painter.drawImage(thumb_rect, scaled)
                            painter.restore()
                        else:
                            painter.setPen(border)
                            painter.setBrush(surface2)
                            painter.drawRoundedRect(thumb_rect, 4, 4)
                            painter.setFont(f_caps)
                            painter.setPen(sub_col)
                            painter.drawText(thumb_rect, Qt.AlignCenter, f"#{i+1}")
                        tx = lx + 16 + thumb_w + 12
                        tw = max(80.0, lw - (tx - lx) - 16)
                    else:
                        tx = lx + 16
                        tw = max(80.0, lw - 32)

                    title_str = g.get("title") or g.get("vndb_id") or tr("Untitled")
                    time_str = "%s  ·  %.1f%%" % (
                        format_time(g.get("seconds") or 0),
                        100.0 * (g.get("seconds") or 0) / total_secs if total_secs else 0.0,
                    )
                    painter.setFont(f_row if row_h >= 46 else QFont("Segoe UI", 9, QFont.DemiBold))
                    painter.setPen(text_col)
                    fm_t = painter.fontMetrics()
                    time_w = min(155.0, tw * 0.42)
                    elided = fm_t.elidedText(title_str, Qt.ElideRight, int(max(30, tw - time_w - 8)))
                    painter.drawText(QRectF(tx, ry + 4, tw - time_w - 4, 20), Qt.AlignLeft | Qt.AlignVCenter, elided)
                    painter.setPen(sub_col)
                    painter.drawText(QRectF(tx + tw - time_w, ry + 4, time_w, 20), Qt.AlignRight | Qt.AlignVCenter, time_str)

                    bar_y = ry + min(row_h - 12.0, 29.0)
                    painter.setPen(Qt.NoPen)
                    painter.setBrush(surface2)
                    painter.drawRoundedRect(QRectF(tx, bar_y, tw, 7), 3.5, 3.5)
                    fill_w = max(5.0, tw * ((g.get("seconds") or 0) / max_vn_secs))
                    painter.setBrush(col_bar)
                    painter.drawRoundedRect(QRectF(tx, bar_y, fill_w, 7), 3.5, 3.5)
                    ry += row_h
            painter.restore()

    def render_share_image(self, opts=None):
        """Render a clean full-resolution PNG of the share canvas (no editor chrome)."""
        from PySide6.QtGui import QImage
        opt = self._normalize_share_opts(opts)
        img = QImage(int(opt["canvas_w"]), int(opt["canvas_h"]), QImage.Format_ARGB32)
        painter = QPainter(img)
        painter.setRenderHints(QPainter.Antialiasing | QPainter.TextAntialiasing | QPainter.SmoothPixmapTransform)
        self.draw_share_canvas(painter, opt)
        painter.end()
        return img

    def open_share_dialog(self):
        dlg = StatsShareDialog(self)
        dlg.exec()

    # ---------- sessions ----------
    def open_sessions(self):
        start, end = self._range()
        dialog = SessionsDialog(self, start.isoformat(), end.isoformat())
        dialog.exec()
        self.refresh()


class ShareCanvasEditor(QWidget):
    """Interactive WYSIWYG canvas: drag blocks directly, resize handles, snap guides."""

    changed = Signal()
    selection_changed = Signal(str)

    LABELS = {
        "header": "Title & date range",
        "metrics": "Summary cards",
        "chart": "Activity chart",
        "list": "Most read visual novels",
    }
    ORDER = ("header", "metrics", "chart", "list")

    def __init__(self, stats_page, opts):
        super().__init__()
        self.stats_page = stats_page
        self.opts = opts
        self.selected_key = "metrics"
        self._hover_key = ""
        self._mode = None        # "move" | "resize_br" | "resize_r" | "resize_b"
        self._drag_origin = None
        self._orig_rect = None
        self._guides = []        # list of ("v"|"h", coord)
        self._undo_stack = []
        self.setMouseTracking(True)
        self.setFocusPolicy(Qt.StrongFocus)
        self.setMinimumSize(560, 420)

    def _canvas_transform(self):
        cw, ch = float(self.opts["canvas_w"]), float(self.opts["canvas_h"])
        pad = 20.0
        aw = max(100.0, self.width() - pad * 2)
        ah = max(100.0, self.height() - pad * 2)
        scale = min(aw / cw, ah / ch, 1.0)
        ox = (self.width() - cw * scale) / 2.0
        oy = (self.height() - ch * scale) / 2.0
        return scale, ox, oy

    def _to_canvas(self, pos):
        scale, ox, oy = self._canvas_transform()
        return (pos.x() - ox) / scale, (pos.y() - oy) / scale

    def _hit_test(self, cx, cy):
        blocks = self.opts.get("blocks") or {}
        check_order = [self.selected_key] + [k for k in reversed(self.ORDER) if k != self.selected_key]
        for key in check_order:
            b = blocks.get(key)
            if not b or not b.get("visible", True):
                continue
            x, y, w, h = b["x"], b["y"], b["w"], b["h"]
            if key == self.selected_key:
                if abs(cx - (x + w)) <= 12 and abs(cy - (y + h)) <= 12:
                    return key, "resize_br"
                if abs(cx - (x + w)) <= 9 and (y + 8) <= cy <= (y + h - 8):
                    return key, "resize_r"
                if abs(cy - (y + h)) <= 9 and (x + 8) <= cx <= (x + w - 8):
                    return key, "resize_b"
            if x <= cx <= x + w and y <= cy <= y + h:
                return key, "move"
        return "", None

    def _push_undo(self):
        import copy
        self._undo_stack.append(copy.deepcopy(self.opts["blocks"]))
        if len(self._undo_stack) > 30:
            self._undo_stack.pop(0)

    def undo(self):
        if not self._undo_stack:
            return False
        self.opts["blocks"] = self._undo_stack.pop()
        self.update()
        self.changed.emit()
        return True

    def mousePressEvent(self, event):
        if event.button() != Qt.LeftButton:
            return
        self.setFocus()
        cx, cy = self._to_canvas(event.position())
        key, mode = self._hit_test(cx, cy)
        if key != self.selected_key:
            self.selected_key = key
            self.selection_changed.emit(key)
        if key and mode:
            self._push_undo()
            self._mode = mode
            self._drag_origin = (cx, cy)
            b = self.opts["blocks"][key]
            self._orig_rect = (b["x"], b["y"], b["w"], b["h"])
            if mode == "move":
                self.setCursor(Qt.ClosedHandCursor)
        self.update()

    def mouseMoveEvent(self, event):
        cx, cy = self._to_canvas(event.position())
        if not self._mode or not self.selected_key:
            key, mode = self._hit_test(cx, cy)
            self._hover_key = key
            if mode == "resize_br":
                self.setCursor(Qt.SizeFDiagCursor)
            elif mode == "resize_r":
                self.setCursor(Qt.SizeHorCursor)
            elif mode == "resize_b":
                self.setCursor(Qt.SizeVerCursor)
            elif mode == "move":
                self.setCursor(Qt.OpenHandCursor)
            else:
                self.setCursor(Qt.ArrowCursor)
            self.update()
            return

        dx = cx - self._drag_origin[0]
        dy = cy - self._drag_origin[1]
        ox, oy, ow, oh = self._orig_rect
        cw, ch = int(self.opts["canvas_w"]), int(self.opts["canvas_h"])
        snap = bool(self.opts.get("snap", True))
        b = self.opts["blocks"][self.selected_key]
        self._guides = []

        if self._mode == "move":
            nx = ox + dx
            ny = oy + dy
            if snap:
                nx = round(nx / 8.0) * 8
                ny = round(ny / 8.0) * 8
            v_targets = [cw / 2.0, 28.0, cw - 28.0]
            h_targets = [ch / 2.0, 24.0, ch - 24.0]
            for ok, ob in self.opts["blocks"].items():
                if ok == self.selected_key or not ob.get("visible", True):
                    continue
                v_targets.extend([ob["x"], ob["x"] + ob["w"], ob["x"] + ob["w"] / 2.0])
                h_targets.extend([ob["y"], ob["y"] + ob["h"], ob["y"] + ob["h"] / 2.0])
            for edge_off in (0.0, ow / 2.0, float(ow)):
                for tgt in v_targets:
                    if abs((nx + edge_off) - tgt) <= 6.0:
                        nx = tgt - edge_off
                        self._guides.append(("v", tgt))
                        break
                else:
                    continue
                break
            for edge_off in (0.0, oh / 2.0, float(oh)):
                for tgt in h_targets:
                    if abs((ny + edge_off) - tgt) <= 6.0:
                        ny = tgt - edge_off
                        self._guides.append(("h", tgt))
                        break
                else:
                    continue
                break
            b["x"] = int(max(8, min(cw - ow - 8, round(nx))))
            b["y"] = int(max(8, min(ch - oh - 8, round(ny))))
        else:
            nw, nh = ow, oh
            if self._mode in ("resize_br", "resize_r"):
                nw = ow + dx
                if snap:
                    nw = round(nw / 8.0) * 8
            if self._mode in ("resize_br", "resize_b"):
                nh = oh + dy
                if snap:
                    nh = round(nh / 8.0) * 8
            min_w = 180 if self.selected_key != "list" else 240
            min_h = 52 if self.selected_key == "header" else (72 if self.selected_key == "metrics" else 110)
            b["w"] = int(max(min_w, min(cw - ox - 8, round(nw))))
            b["h"] = int(max(min_h, min(ch - oy - 8, round(nh))))
        self.update()

    def mouseReleaseEvent(self, event):
        if self._mode:
            self._mode = None
            self._guides = []
            self.setCursor(Qt.OpenHandCursor if self._hover_key else Qt.ArrowCursor)
            self.update()
            self.changed.emit()

    def keyPressEvent(self, event):
        if event.modifiers() & Qt.ControlModifier and event.key() == Qt.Key_Z:
            self.undo()
            return
        if not self.selected_key:
            super().keyPressEvent(event)
            return
        step = 8 if (event.modifiers() & Qt.ShiftModifier) else 2
        b = self.opts["blocks"].get(self.selected_key)
        if not b:
            return
        cw, ch = int(self.opts["canvas_w"]), int(self.opts["canvas_h"])
        moved = False
        if event.key() == Qt.Key_Left:
            self._push_undo(); b["x"] = max(8, b["x"] - step); moved = True
        elif event.key() == Qt.Key_Right:
            self._push_undo(); b["x"] = min(cw - b["w"] - 8, b["x"] + step); moved = True
        elif event.key() == Qt.Key_Up:
            self._push_undo(); b["y"] = max(8, b["y"] - step); moved = True
        elif event.key() == Qt.Key_Down:
            self._push_undo(); b["y"] = min(ch - b["h"] - 8, b["y"] + step); moved = True
        if moved:
            self.update()
            self.changed.emit()
        else:
            super().keyPressEvent(event)

    def paintEvent(self, _event):
        from PySide6.QtGui import QFont, QPen
        painter = QPainter(self)
        painter.setRenderHints(QPainter.Antialiasing | QPainter.TextAntialiasing | QPainter.SmoothPixmapTransform)
        bg_ws = QColor(self.stats_page.window.palette["surface2"])
        painter.fillRect(self.rect(), bg_ws)

        scale, ox, oy = self._canvas_transform()
        cw, ch = int(self.opts["canvas_w"]), int(self.opts["canvas_h"])
        painter.save()
        painter.translate(ox, oy)
        painter.scale(scale, scale)

        painter.setPen(QPen(QColor(self.stats_page.window.palette["border"]), 2.0 / max(scale, 0.2)))
        painter.drawRect(QRectF(-1, -1, cw + 2, ch + 2))

        self.stats_page.draw_share_canvas(painter, self.opts)

        if self._guides:
            gpen = QPen(QColor("#e879f9"), 1.5 / max(scale, 0.2), Qt.DashLine)
            painter.setPen(gpen)
            for kind, coord in self._guides:
                if kind == "v":
                    painter.drawLine(QPointF(coord, 0), QPointF(coord, ch))
                else:
                    painter.drawLine(QPointF(0, coord), QPointF(cw, coord))

        accent = QColor(self.stats_page.window.palette["accent"])
        blocks = self.opts.get("blocks") or {}
        for key in self.ORDER:
            b = blocks.get(key)
            if not b or not b.get("visible", True):
                continue
            r = QRectF(b["x"], b["y"], b["w"], b["h"])
            if key == self.selected_key:
                pen = QPen(accent, 2.2 / max(scale, 0.2))
                painter.setPen(pen)
                painter.setBrush(Qt.NoBrush)
                painter.drawRoundedRect(r, 8, 8)
                tag = "%s  (%d×%d)" % (tr(self.LABELS.get(key, key)), b["w"], b["h"])
                f_tag = QFont("Segoe UI", max(8, int(9 / max(scale, 0.55))), QFont.DemiBold)
                painter.setFont(f_tag)
                tw = painter.fontMetrics().horizontalAdvance(tag) + 14
                th = 20
                ty = max(4.0, r.top() - th - 4) if r.top() > th + 6 else r.top() + 4
                tag_rect = QRectF(r.left() + 4, ty, tw, th)
                painter.setPen(Qt.NoPen)
                painter.setBrush(accent)
                painter.drawRoundedRect(tag_rect, 5, 5)
                painter.setPen(QColor("#ffffff"))
                painter.drawText(tag_rect, Qt.AlignCenter, tag)
                hs = 10.0 / max(scale, 0.4)
                painter.setPen(QPen(QColor("#ffffff"), 1.5 / max(scale, 0.3)))
                painter.setBrush(accent)
                painter.drawRoundedRect(QRectF(r.right() - hs * 0.55, r.bottom() - hs * 0.55, hs, hs), 3, 3)
                painter.drawRoundedRect(QRectF(r.right() - hs * 0.3, r.center().y() - hs * 0.8, hs * 0.6, hs * 1.6), 2, 2)
                painter.drawRoundedRect(QRectF(r.center().x() - hs * 0.8, r.bottom() - hs * 0.3, hs * 1.6, hs * 0.6), 2, 2)
            elif key == self._hover_key:
                hcol = QColor(accent)
                hcol.setAlpha(150)
                painter.setPen(QPen(hcol, 1.5 / max(scale, 0.2), Qt.DashLine))
                painter.setBrush(Qt.NoBrush)
                painter.drawRoundedRect(r, 8, 8)

        painter.restore()
        painter.end()


class StatsShareDialog(QDialog):
    """Canva-style interactive canvas editor for Statistics share images and CSV export."""

    def __init__(self, stats_page):
        super().__init__(stats_page.window)
        self.stats_page = stats_page
        self.setWindowTitle(tr("Share Statistics"))
        self.setMinimumWidth(940)
        screen = QApplication.primaryScreen()
        max_h = (screen.availableGeometry().height() - 60) if screen else 800
        self.resize(1080, min(780, max_h))

        self.opts = stats_page._normalize_share_opts()

        outer = QVBoxLayout(self)
        outer.setContentsMargins(16, 14, 16, 14)
        outer.setSpacing(10)

        # Top toolbar: 1-click presets, canvas size, theme, undo
        top = QHBoxLayout()
        top.setSpacing(8)
        top.addWidget(QLabel(tr("Preset:")))
        for label, key in (
            ("Stacked", "stacked"),
            ("2-Column", "two_col"),
            ("Wide Banner", "banner"),
        ):
            btn = QPushButton(tr(label))
            btn.clicked.connect(lambda _=False, p=key: self._apply_preset(p))
            top.addWidget(btn)

        top.addSpacing(8)
        top.addWidget(QLabel(tr("Canvas:")))
        self.size_box = NoWheelCombo()
        for label, dims in (
            ("Auto (880)", (880, 0)),
            ("1040 × 620", (1040, 620)),
            ("1120 × 520", (1120, 520)),
            ("1200 × 675 (16:9)", (1200, 675)),
            ("960 × 960 (Square)", (960, 960)),
        ):
            self.size_box.addItem(tr(label), dims)
        self.size_box.currentIndexChanged.connect(self._size_changed)
        top.addWidget(self.size_box)

        self.theme_box = NoWheelCombo()
        for label, tval in ((tr("Match app"), "auto"), (tr("Dark"), "dark"), (tr("Light"), "light")):
            self.theme_box.addItem(label, tval)
        tidx = self.theme_box.findData(self.opts.get("theme", "auto"))
        self.theme_box.setCurrentIndex(tidx if tidx >= 0 else 0)
        self.theme_box.currentIndexChanged.connect(self._on_controls_changed)
        top.addWidget(self.theme_box)

        self.chk_snap = QCheckBox(tr("Snap"))
        self.chk_snap.setChecked(bool(self.opts.get("snap", True)))
        self.chk_snap.toggled.connect(self._on_controls_changed)
        top.addWidget(self.chk_snap)

        top.addStretch(1)
        undo_btn = QPushButton(tr("Undo"))
        undo_btn.setToolTip("Ctrl+Z")
        undo_btn.clicked.connect(lambda: self.canvas.undo())
        top.addWidget(undo_btn)
        fit_btn = QPushButton(tr("Auto-fit height"))
        fit_btn.clicked.connect(self._auto_fit_height)
        top.addWidget(fit_btn)
        outer.addLayout(top)

        # Middle: Interactive canvas + compact right inspector
        mid = QHBoxLayout()
        mid.setSpacing(12)

        self.canvas = ShareCanvasEditor(stats_page, self.opts)
        self.canvas.changed.connect(self._save_opts)
        mid.addWidget(self.canvas, 1)

        inspector = QFrame()
        inspector.setObjectName("card")
        inspector.setFixedWidth(220)
        il = QVBoxLayout(inspector)
        il.setContentsMargins(14, 14, 14, 14)
        il.setSpacing(8)

        tip = QLabel(tr("Drag blocks directly on the canvas. Drag corners or edges to resize."))
        tip.setObjectName("help")
        tip.setWordWrap(True)
        il.addWidget(tip)

        blk_hdr = QLabel(tr("BLOCKS"))
        blk_hdr.setObjectName("caps")
        il.addWidget(blk_hdr)

        self._block_checks = {}
        for key, label in (
            ("header", "Title & date range"),
            ("metrics", "Summary cards"),
            ("chart", "Activity chart"),
            ("list", "Most read visual novels"),
        ):
            cb = QCheckBox(tr(label).replace("&", "&&"))
            cb.setChecked(bool(self.opts["blocks"][key]["visible"]))
            cb.toggled.connect(lambda checked, k=key: self._toggle_block(k, checked))
            il.addWidget(cb)
            self._block_checks[key] = cb

        il.addSpacing(6)
        opt_hdr = QLabel(tr("DISPLAY OPTIONS"))
        opt_hdr.setObjectName("caps")
        il.addWidget(opt_hdr)

        self.chk_covers = QCheckBox(tr("Show covers"))
        self.chk_covers.setChecked(bool(self.opts.get("show_covers", True)))
        self.chk_covers.toggled.connect(self._on_controls_changed)
        il.addWidget(self.chk_covers)

        top_row = QHBoxLayout()
        top_row.addWidget(QLabel(tr("Top VNs")))
        self.top_n_box = NoWheelCombo()
        for cnt in (3, 5, 8, 10, 12):
            self.top_n_box.addItem(tr("Top %d") % cnt, cnt)
        nidx = self.top_n_box.findData(int(self.opts.get("top_n", 8)))
        self.top_n_box.setCurrentIndex(nidx if nidx >= 0 else 2)
        self.top_n_box.currentIndexChanged.connect(self._on_controls_changed)
        top_row.addWidget(self.top_n_box, 1)
        il.addLayout(top_row)
        il.addStretch(1)
        mid.addWidget(inspector)
        outer.addLayout(mid, 1)

        self.feedback = QLabel("")
        self.feedback.setObjectName("sub")
        outer.addWidget(self.feedback)

        row = QHBoxLayout()
        row.setSpacing(8)
        csv_btn = QPushButton(tr("Export CSV…"))
        csv_btn.clicked.connect(self.stats_page.export_csv)
        row.addWidget(csv_btn)

        save_btn = QPushButton(tr("Save image…"))
        save_btn.clicked.connect(self._save_image)
        row.addWidget(save_btn)

        copy_btn = QPushButton(tr("Copy image"))
        copy_btn.setObjectName("primary")
        copy_btn.clicked.connect(self._copy_image)
        row.addWidget(copy_btn)

        row.addStretch(1)
        close_btn = QPushButton(tr("Close"))
        close_btn.clicked.connect(self.accept)
        row.addWidget(close_btn)
        outer.addLayout(row)

    def _apply_preset(self, preset):
        self.canvas._push_undo()
        cw, ch, blocks = self.stats_page._share_preset_layout(preset, top_n=self.opts.get("top_n", 8))
        self.opts["canvas_w"] = cw
        self.opts["canvas_h"] = ch
        self.opts["blocks"] = blocks
        for k, cb in self._block_checks.items():
            cb.blockSignals(True)
            cb.setChecked(bool(blocks[k]["visible"]))
            cb.blockSignals(False)
        self.canvas.update()
        self._save_opts()

    def _size_changed(self, *_args):
        dims = self.size_box.currentData()
        if not dims:
            return
        nw, nh = dims
        if nh == 0:
            self._apply_preset("stacked")
            return
        self.canvas._push_undo()
        self.opts["canvas_w"] = nw
        self.opts["canvas_h"] = nh
        for b in self.opts["blocks"].values():
            b["w"] = min(b["w"], nw - 16)
            b["h"] = min(b["h"], nh - 16)
            b["x"] = max(8, min(nw - b["w"] - 8, b["x"]))
            b["y"] = max(8, min(nh - b["h"] - 8, b["y"]))
        self.canvas.update()
        self._save_opts()

    def _auto_fit_height(self):
        vis = [b for b in self.opts["blocks"].values() if b.get("visible", True)]
        if not vis:
            return
        self.canvas._push_undo()
        bottom = max(b["y"] + b["h"] for b in vis)
        self.opts["canvas_h"] = max(320, min(1800, int(bottom + 24)))
        self.canvas.update()
        self._save_opts()

    def _toggle_block(self, key, checked):
        self.opts["blocks"][key]["visible"] = bool(checked)
        self.chk_covers.setEnabled(bool(self.opts["blocks"]["list"]["visible"]))
        self.top_n_box.setEnabled(bool(self.opts["blocks"]["list"]["visible"]))
        self.canvas.update()
        self._save_opts()

    def _on_controls_changed(self, *_args):
        self.opts["show_covers"] = bool(self.chk_covers.isChecked())
        self.opts["top_n"] = int(self.top_n_box.currentData() or 8)
        self.opts["theme"] = str(self.theme_box.currentData() or "auto")
        self.opts["snap"] = bool(self.chk_snap.isChecked())
        self.canvas.update()
        self._save_opts()

    def _save_opts(self):
        ui_cfg = self.stats_page.window.config.setdefault("ui", {})
        ui_cfg["share_options"] = self.opts
        try:
            store.save_config(self.stats_page.window.config)
        except Exception:
            pass

    def _copy_image(self):
        from PySide6.QtGui import QGuiApplication
        img = self.stats_page.render_share_image(self.opts)
        QGuiApplication.clipboard().setImage(img)
        self.feedback.setText(tr("Copied image to clipboard."))

    def _save_image(self):
        from PySide6.QtWidgets import QFileDialog
        img = self.stats_page.render_share_image(self.opts)
        _start, end = self.stats_page._range()
        default = str(Path(store.APP_DIR) / f"hygger-stats-{end.isoformat()}.png")
        path, _ = QFileDialog.getSaveFileName(self, tr("Save image"), default, "PNG (*.png)")
        if path:
            if img.save(path, "PNG"):
                self.feedback.setText(tr("Saved image to %s") % path)
            else:
                QMessageBox.warning(self, tr("Save image"), tr("Could not save the image."))


# ===================================================================== screenshots
class ScreenshotSettingsMixin:
    def _build_screenshot(self):
        page, layout = self._page()
        opts = self.window.config.setdefault("screenshot", {})
        layout.addWidget(QLabel(tr("Screenshot folder")))
        row = QHBoxLayout()
        self.shot_path = QLineEdit(opts.get("path") or default_pictures())
        row.addWidget(self.shot_path, 1)
        browse = QPushButton(tr("Browse…"))
        browse.clicked.connect(self._pick_shot_folder)
        row.addWidget(browse)
        opener = QPushButton(tr("Open folder"))
        opener.clicked.connect(self.window.open_screenshot_folder)
        row.addWidget(opener)
        layout.addLayout(row)
        self._help(layout, tr("One folder per game, named after the title."))


        layout.addWidget(QLabel(tr("Hotkey")))
        line = QHBoxLayout()
        line.addWidget(QLabel(tr("Capture the game")))
        line.addStretch(1)
        self.shot_hotkey = QLineEdit(opts.get("hotkey") or "")
        self.shot_hotkey.setReadOnly(True)
        self.shot_hotkey.setPlaceholderText(tr("Not set"))
        line.addWidget(self.shot_hotkey, 1)
        setter = QPushButton(tr("Set…"))
        setter.clicked.connect(
            lambda: self.window.edit_hotkey(self.shot_hotkey,
                                            apply=self.window.set_hotkey))
        line.addWidget(setter)
        clear = QPushButton(tr("Clear"))
        clear.clicked.connect(self._clear_hotkey)
        line.addWidget(clear)
        layout.addLayout(line)
        self._help(layout, tr("Click Set\u2026 and press your desired key combination. "
                              "The hotkey only captures while the detected game is in focus, so it will not interfere elsewhere."))
        self._help(layout, tr("If Magpie is upscaling the game, the upscaled window is captured automatically."))

        layout.addSpacing(12)
        layout.addWidget(QLabel(tr("Sound")))
        sound_row = QHBoxLayout()
        self.shot_sound = QLineEdit(opts.get("sound") or "")
        self.shot_sound.setReadOnly(True)
        self.shot_sound.setPlaceholderText(tr("System default"))
        sound_row.addWidget(self.shot_sound, 1)
        pick = QPushButton(tr("Choose…"))
        pick.clicked.connect(self._pick_sound)
        sound_row.addWidget(pick)
        test = QPushButton(tr("Test"))
        test.clicked.connect(lambda: self.window.play_sound())
        sound_row.addWidget(test)
        clear_sound = QPushButton(tr("Clear"))
        clear_sound.clicked.connect(self._clear_sound)
        sound_row.addWidget(clear_sound)
        layout.addLayout(sound_row)
        self._help(layout, tr("WAV file played after each screenshot."))

        layout.addSpacing(12)
        self.shot_trim = QCheckBox(tr("Trim black bars left and right"))
        self.shot_trim.setChecked(bool(opts.get("trim_bars", True)))
        self.shot_trim.toggled.connect(self._trim_changed)
        layout.addWidget(self.shot_trim)
        self._help(layout, tr("Useful for upscalers that add bars to keep the "
                              "original aspect ratio."))

        self.shot_copy = QCheckBox(tr("Copy the screenshot to the clipboard"))
        self.shot_copy.setChecked(bool(opts.get("copy_clipboard", False)))
        self.shot_copy.toggled.connect(self._copy_changed)
        layout.addWidget(self.shot_copy)
        self._help(layout, tr("Paste straight into Discord or an image editor."))

        self.shot_hide_cursor = QCheckBox(tr("Hide cursor when taking screenshots"))
        self.shot_hide_cursor.setChecked(bool(opts.get("hide_cursor", False)))
        self.shot_hide_cursor.toggled.connect(self._hide_cursor_changed)
        layout.addWidget(self.shot_hide_cursor)
        self._help(layout, tr("Parks the pointer at the edge for ~35 ms during capture so software and Magpie cursors stay out of the frame."))
        layout.addStretch(1)
        return page

    def _trim_changed(self, enabled):
        opts = self.window.config.setdefault("screenshot", {})
        opts["trim_bars"] = bool(enabled)
        store.update_config_section("screenshot", {"trim_bars": bool(enabled)})

    def _copy_changed(self, enabled):
        opts = self.window.config.setdefault("screenshot", {})
        opts["copy_clipboard"] = bool(enabled)
        store.update_config_section("screenshot", {"copy_clipboard": bool(enabled)})

    def _hide_cursor_changed(self, enabled):
        opts = self.window.config.setdefault("screenshot", {})
        opts["hide_cursor"] = bool(enabled)
        store.update_config_section("screenshot", {"hide_cursor": bool(enabled)})

    def _pick_sound(self):
        from PySide6.QtWidgets import QFileDialog
        path, _f = QFileDialog.getOpenFileName(self, tr("Choose a sound"), "",
                                               tr("Sound files (*.wav)"))
        if path:
            self.shot_sound.setText(path)
            self.window.set_sound(path)

    def _clear_sound(self):
        self.shot_sound.setText("")
        self.shot_sound.setPlaceholderText(tr("System default"))
        self.window.set_sound("")

    def _clear_hotkey(self):
        self.shot_hotkey.setText("")
        self.shot_hotkey.setPlaceholderText(tr("Not set"))
        self.window.set_hotkey("")

    def _pick_shot_folder(self):
        from PySide6.QtWidgets import QFileDialog
        folder = QFileDialog.getExistingDirectory(self, tr("Screenshot folder"),
                                                  self.shot_path.text() or "")
        if folder:
            self.shot_path.setText(folder)
            self.window.set_screenshot_folder(folder)


def default_pictures():
    """Pictures/HyggerPresence - the same folder the store uses."""
    return str(shots.default_base_dir())


# a fetch refreshes the text and the numbers; the cover is only ever
# changed by "Change cover", so fetching never replaces a chosen image
VNDB_FIELDS = ("title", "original", "romanized", "developer", "year",
               "rating_average", "rating_weighted")
RATING_FIELDS = (
    "vndb_rank", "vndb_popularity", "vndb_votes",
    "bangumi_id", "bangumi_rating", "bangumi_rank", "bangumi_votes",
    "egs_id", "egs_median", "egs_average", "egs_rank", "egs_votes",
    "vndb_vote", "vndb_started", "vndb_finished", "vndb_notes",
    "length_minutes", "length_votes",
)


def merge_vndb(game, info):
    """Copy fetched metadata and platform ratings into a game dict."""
    changed = False
    for key in VNDB_FIELDS:
        value = (info or {}).get(key)
        if value in (None, ""):
            continue
        if value == "N/A" and game.get(key) not in (None, "", "N/A"):
            continue
        if str(game.get(key) or "") != str(value):
            game[key] = value
            changed = True
    for key in RATING_FIELDS:
        value = (info or {}).get(key)
        if value in (None, ""):
            continue
        if value == "N/A" and game.get(key) not in (None, "", "N/A"):
            continue
        if str(game.get(key) or "") != str(value):
            game[key] = str(value)
            changed = True
    labels = (info or {}).get("vndb_labels")
    if isinstance(labels, list) and game.get("vndb_labels") != labels:
        game["vndb_labels"] = list(labels)
        changed = True
    return changed


def format_ratings_summary(game):
    """Compact one-line summary of VNDB, Bangumi, and ErogameScape ratings."""
    if not game:
        return ""
    parts = []
    vn_score = game.get("rating_weighted") or game.get("rating_average") or "N/A"
    vn_rank = game.get("vndb_rank") or "N/A"
    if vn_score != "N/A" or vn_rank != "N/A":
        parts.append("VNDB %s (%s)" % (vn_score, vn_rank) if vn_rank != "N/A"
                     else "VNDB %s" % vn_score)
    bgm_score = game.get("bangumi_rating") or "N/A"
    bgm_rank = game.get("bangumi_rank") or "N/A"
    if bgm_score != "N/A" or bgm_rank != "N/A":
        parts.append("Bangumi %s (%s)" % (bgm_score, bgm_rank) if bgm_rank != "N/A"
                     else "Bangumi %s" % bgm_score)
    egs_med = game.get("egs_median") or "N/A"
    egs_rank = game.get("egs_rank") or "N/A"
    if egs_med != "N/A" or egs_rank != "N/A":
        parts.append("EGS %s (%s)" % (egs_med, egs_rank) if egs_rank != "N/A"
                     else "EGS %s" % egs_med)
    elif game.get("bangumi_rating") or game.get("rating_average"):
        parts.append("EGS N/A")
    return "  ·  ".join(parts)


def stats_key(game):
    """The key stats.db files a game's sessions under: VNDB id, else title."""
    return ((game.get("vndb_id") or "").strip()
            or (game.get("original") or game.get("title") or "").strip())


class ShotSignals(QObject):
    """Carries a finished capture back to the GUI thread."""

    finished = Signal(object)


class UpdateSignals(QObject):
    """Carries download progress / the result back to the GUI thread."""

    progress = Signal(int, int)
    finished = Signal(bool, str, str)      # ok, message, downloaded exe path


class VndbSignals(QObject):
    """Carries fetch-all progress back to the GUI thread."""

    progress = Signal(int, int)             # done, total
    finished = Signal(object, int, str)     # [(game, info)], failed, error


class FetchSignals(QObject):
    """Carries one finished VNDB fetch back to the GUI thread."""

    done = Signal(object, object)           # game, info


class VndbSyncSignals(QObject):
    """Carries VNDB user-list sync results back to the GUI thread."""

    done = Signal(object, object, str)      # entries, auth_info, error


class VndbSearchSignals(QObject):
    """Carries VNDB search results back to the GUI thread."""

    done = Signal(int, object)              # request_id, results


class ScreenshotPage(Page):
    """games -> folder -> one screenshot, all in the same page."""

    COVER = (150, 200)
    THUMB = (300, 170)

    def __init__(self, window):
        super().__init__(window)
        from PySide6.QtWidgets import QScrollArea
        self._view, self._folder, self._shot = "games", "", None
        self._limit = 60
        self._cards = {}
        outer = QVBoxLayout(self)
        outer.setContentsMargins(20, 16, 20, 16)
        outer.setSpacing(10)

        head = QHBoxLayout()
        head.setSpacing(8)
        self.back_button = QPushButton(tr("Back"))
        self.back_button.clicked.connect(self.go_back)
        self.back_button.setVisible(False)
        head.addWidget(self.back_button)
        self.title_label = QLabel(tr("Screenshots"))
        self.title_label.setObjectName("h1")
        head.addWidget(self.title_label)
        self.count_label = QLabel("")
        self.count_label.setObjectName("sub")
        head.addWidget(self.count_label)
        head.addStretch(1)
        self.search = QLineEdit()
        self.search.setPlaceholderText(tr("Search title…"))
        self.search.textChanged.connect(self._fill)
        self.search.setFixedWidth(220)
        head.addWidget(self.search)
        self.refresh_button = QPushButton(tr("Refresh"))
        self.refresh_button.setToolTip(tr("Re-read the screenshot folder"))
        self.refresh_button.clicked.connect(self.refresh_now)
        head.addWidget(self.refresh_button)
        self.open_folder_button = QPushButton(tr("Open folder"))
        self.open_folder_button.setFixedWidth(120)
        self.open_folder_button.clicked.connect(self._open_current_folder)
        head.addWidget(self.open_folder_button)
        outer.addLayout(head)

        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.scroll.setFrameShape(QFrame.NoFrame)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        outer.addWidget(self.scroll, 1)

        # single screenshot view
        self.single = QWidget()
        single_lay = QVBoxLayout(self.single)
        single_lay.setContentsMargins(0, 0, 0, 0)
        single_lay.setSpacing(10)
        self.shot_image = QLabel()
        self.shot_image.setAlignment(Qt.AlignCenter)
        single_lay.addWidget(self.shot_image, 1)
        self.shot_info = QLabel("")
        self.shot_info.setObjectName("sub")
        single_lay.addWidget(self.shot_info)
        row = QHBoxLayout()
        copy = QPushButton(tr("Copy"))
        copy.clicked.connect(self._copy_shot)
        row.addWidget(copy)
        open_it = QPushButton(tr("Open"))
        open_it.clicked.connect(self._open_shot)
        row.addWidget(open_it)
        reveal = QPushButton(tr("Show in folder"))
        reveal.clicked.connect(self._reveal_shot)
        row.addWidget(reveal)
        delete = QPushButton(tr("Delete"))
        delete.setObjectName("danger")
        delete.setStyleSheet("QPushButton{background:#b0392f;color:#ffffff;}"
                             "QPushButton:hover{background:#c9483c;}")
        delete.clicked.connect(self._delete_shot)
        row.addWidget(delete)
        row.addStretch(1)
        single_lay.addLayout(row)
        self.single.setVisible(False)
        outer.addWidget(self.single, 1)

        self.empty = QLabel(tr("No screenshots"))
        self.empty.setObjectName("sub")
        self.empty.setAlignment(Qt.AlignCenter)
        outer.addWidget(self.empty)

        # Escape must work even when the focus sits on a nav button
        from PySide6.QtWidgets import QApplication

        page = self

        class _Escape(QObject):
            def eventFilter(self, obj, event):
                if event.type() != QEvent.KeyPress or not page.isVisible():
                    return False
                if event.key() == Qt.Key_Escape:
                    if page._view == "games":
                        return False
                    page.go_back()
                    return True
                if event.key() == Qt.Key_A and (event.modifiers() & Qt.ControlModifier):
                    page.select_all()
                    return True
                if event.key() == Qt.Key_Delete:
                    page.delete_selection()
                    return True
                if event.key() == Qt.Key_C and (event.modifiers() & Qt.ControlModifier):
                    page.copy_selection()
                    return True
                return False

        self._escape_filter = _Escape(self)
        QApplication.instance().installEventFilter(self._escape_filter)

        self._selection = set()
        self._rubber = None
        self._rubber_origin = None
        from PySide6.QtCore import QFileSystemWatcher
        self._watcher = QFileSystemWatcher(self)
        self._watcher.fileChanged.connect(self._on_files_changed)
        self._watcher.directoryChanged.connect(self._on_files_changed)
        self._refresh_timer = QTimer(self)
        self._refresh_timer.setSingleShot(True)
        self._refresh_timer.setInterval(800)
        self._refresh_timer.timeout.connect(self._fill)

        self._thumb_jobs = []
        self._thumb_timer = QTimer(self)
        self._thumb_timer.setInterval(8)
        self._thumb_timer.timeout.connect(self._load_next_thumbs)

        self.refresh()

    # ------------------------------------------------------------------ helpers
    @staticmethod
    def _thumb_cache_dir():
        root = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA") or str(Path.home())
        return Path(root) / "HyggerPresence" / "thumbs"

    def _cached_thumb(self, path, size):
        """Thumbnails are cached on disk, like Explorer does."""
        import hashlib
        try:
            stat = path.stat()
        except OSError:
            return QPixmap()
        key = hashlib.md5(("%s|%d|%d|%dx%d" % (path, stat.st_mtime_ns, stat.st_size,
                                               size[0], size[1])).encode()).hexdigest()
        cache = self._thumb_cache_dir() / ("%s.png" % key)
        if cache.exists():
            pixmap = QPixmap(str(cache))
            if not pixmap.isNull():
                return pixmap
        pixmap = self._fast_pixmap(path, size)
        if not pixmap.isNull():
            try:
                cache.parent.mkdir(parents=True, exist_ok=True)
                pixmap.save(str(cache), "PNG")
            except Exception:
                pass
        return pixmap

    def _load_next_thumbs(self):
        """Fill placeholders a few at a time so the page never freezes."""
        if not self._thumb_jobs:
            self._thumb_timer.stop()
            return
        for _ in range(6):
            if not self._thumb_jobs:
                self._thumb_timer.stop()
                return
            label, path = self._thumb_jobs.pop(0)
            try:
                pixmap = self._cached_thumb(path, self.THUMB)
                if not pixmap.isNull() and label is not None:
                    label.setPixmap(rounded_pixmap(
                        fill_pixmap(pixmap, *self.THUMB, widget=label), 6))
            except RuntimeError:
                pass

    def _on_files_changed(self, *_args):
        self._watch_paths()
        if not self.isVisible() or getattr(self, "_capturing", False):
            self._dirty = True          # refresh when the page is shown again
            return
        if not self._refresh_timer.isActive():
            self._refresh_timer.start()

    def _watch_paths(self):
        """Watch the root and every game folder, so counts refresh live."""
        wanted = []
        store_ = self._shot_store()
        try:
            root = store_.root
            if root.exists():
                wanted.append(str(root))
                for index, sub in enumerate(sorted(root.iterdir())):
                    if index >= 40:
                        break
                    if sub.is_dir():
                        wanted.append(str(sub))
        except Exception:
            pass
        for path in self._watcher.directories():
            if path not in wanted:
                self._watcher.removePath(path)
        for path in wanted:
            if path not in self._watcher.directories():
                self._watcher.addPath(path)

    def _shot_store(self):
        return getattr(self.window, "shot_store", None) or shots.ScreenshotStore()

    @staticmethod
    def _as_pixmap(cover):
        if cover is None:
            return None
        if isinstance(cover, QPixmap):
            return cover if not cover.isNull() else None
        if isinstance(cover, QImage):
            return QPixmap.fromImage(cover)
        try:
            return QPixmap(cover)
        except Exception:
            return None

    @staticmethod
    def _fast_pixmap(path, size):
        """Decode straight to the thumbnail size: much faster for big PNGs."""
        from PySide6.QtGui import QImageReader
        reader = QImageReader(str(path))
        reader.setAutoTransform(True)
        source = reader.size()
        if source.isValid():
            scaled = source.scaled(QSize(size[0], size[1]), Qt.KeepAspectRatio)
            reader.setScaledSize(scaled)
        image = reader.read()
        return QPixmap.fromImage(image) if not image.isNull() else QPixmap()

    def _search_blob(self, folder):
        parts = [folder]
        for game in getattr(self.window.app, "games", []) or []:
            if shots.sanitise(game.get("original") or game.get("title") or "") != folder:
                continue
            parts.extend(str(game.get(key, "")) for key in
                         ("original", "title", "romanized", "developer", "year",
                          "vndb_id", "exe"))
            break
        return " ".join(parts).lower()

    def _title_mode(self):
        return (self.window.config.get("library_title_mode") or "original")

    def _library_title(self, folder):
        romanise = self._title_mode() == "romanized"
        for game in getattr(self.window.app, "games", []) or []:
            original = game.get("original") or game.get("title") or ""
            if shots.sanitise(original) != folder:
                continue
            return (game.get("title") or original) if romanise else (original or folder)
        return folder

    def _cover_for(self, folder):
        for game in getattr(self.window.app, "games", []) or []:
            if shots.sanitise(game.get("original") or game.get("title") or "") != folder:
                continue
            url = game.get("image") or ""
            cached = self.window.app.cover_cache.get(url) if url else None
            if cached is not None:
                return self._as_pixmap(cached)
            if url:
                self.window.request_cover(url, lambda _u, _i: self._fill())
            return None
        return None

    def _columns(self, width, size):
        return max(1, width // (size[0] + 34))

    # -------------------------------------------------------------------- views
    def show_games(self):
        self._view, self._folder, self._shot = "games", "", None
        self._drop_selection()
        self._fill()

    def open_folder(self, folder):
        self._view, self._folder, self._shot = "folder", folder, None
        self._limit = 60
        self._drop_selection()
        self._fill()

    def open_shot(self, path):
        self._view, self._shot = "shot", Path(path)
        self._drop_selection()
        self._fill()

    def _drop_selection(self):
        """Changing view invalidates both the selection and what was painted."""
        self._selection = set()
        self._painted_selection = set()

    def go_back(self):
        """Escape / Back: one level up."""
        if self._view == "shot":
            self.open_folder(self._folder)
        elif self._view == "folder":
            self.show_games()

    # ---------------------------------------------------------------- selection
    def _card_pressed(self, event, path):
        from PySide6.QtWidgets import QApplication
        if event.button() == Qt.RightButton:
            if str(path) not in self._selection:
                self._selection = {str(path)}
                self._paint_selection()
            self._show_menu(position=event.globalPosition().toPoint())
            return
        if event.button() != Qt.LeftButton:
            return
        key = str(path)
        if QApplication.keyboardModifiers() & Qt.ControlModifier:
            if key in self._selection:
                self._selection.discard(key)
            else:
                self._selection.add(key)
        else:
            self._selection = {key}
        self._paint_selection()

    def _game_pressed(self, event, folder):
        if event.button() == Qt.RightButton:
            from PySide6.QtWidgets import QMenu
            menu = QMenu(self)
            menu.setStyleSheet(menu_qss(self.window))
            action = menu.addAction(tr("Open folder"))
            if menu.exec(event.globalPosition().toPoint()) is action:
                shots.open_folder(self._shot_store().folder_for(folder))
            return
        if event.button() != Qt.LeftButton:
            return
        from PySide6.QtWidgets import QApplication
        if QApplication.keyboardModifiers() & Qt.ControlModifier:
            if folder in self._selection:
                self._selection.discard(folder)
            else:
                self._selection.add(folder)
        else:
            self._selection = {folder}
        self._paint_selection()

    def _paint_selection(self):
        """Restyle only the cards whose selected state changed."""
        accent = self.window.palette.get("accent", "#5b8def")
        painted = getattr(self, "_painted_selection", set())
        changed = painted.symmetric_difference(self._selection)
        if not changed:
            return
        for key in changed:
            card = self._cards.get(key)
            if card is None or not hasattr(card, "setStyleSheet"):
                continue
            border = (("2px solid %s" % accent) if key in self._selection
                      else "2px solid transparent")
            card.setStyleSheet(CARD_QSS % dict(self.window.palette, border=border))
        # only remember keys that really exist: a stale key here made the next
        # click on that card look like "no change" and the ring never came back
        self._painted_selection = {key for key in self._selection
                                   if key in self._cards}

    def select_all(self):
        if self._view != "folder":
            return
        self._selection = set(self._cards.keys())
        self._paint_selection()

    def _show_menu(self, event=None, position=None):
        from PySide6.QtWidgets import QMenu
        from PySide6.QtGui import QCursor
        menu = QMenu(self)
        menu.setStyleSheet(menu_qss(self.window))
        count = len(self._selection)
        single = count == 1
        copy = menu.addAction(tr("Copy"))
        copy.setEnabled(count >= 1)
        open_action = menu.addAction(tr("Open"))
        open_action.setEnabled(single)
        reveal = menu.addAction(tr("Show in folder"))
        reveal.setEnabled(single)
        menu.addSeparator()
        delete = menu.addAction(tr("Delete") + (" (%d)" % count if count else ""))
        delete.setEnabled(count >= 1)
        where = position or (event.globalPosition().toPoint() if event is not None
                             else QCursor.pos())
        action = menu.exec(where)
        if action is None:
            return
        if action is delete:
            self.delete_selection()
        elif action is copy:
            self.copy_selection()
        elif single:
            path = Path(next(iter(self._selection)))
            if action is open_action:
                self._shot = path
                self._open_shot()
            elif action is reveal:
                shots.reveal_in_explorer(path)

    def copy_selection(self):
        """Copy the selected images; more than one goes to the clipboard as files."""
        paths = [Path(p) for p in self._selection if Path(p).exists()]
        if not paths:
            return
        from PySide6.QtCore import QMimeData, QUrl
        from PySide6.QtWidgets import QApplication
        mime = QMimeData()
        mime.setUrls([QUrl.fromLocalFile(str(p)) for p in paths])
        if len(paths) == 1:
            image = QImage(str(paths[0]))
            if not image.isNull():
                mime.setImageData(image)
        QApplication.clipboard().setMimeData(mime)

    def contextMenuEvent(self, event):
        if self._view == "folder":
            self._show_menu(position=event.globalPos())
            event.accept()
            return
        super().contextMenuEvent(event)

    def delete_selection(self):
        paths = [Path(p) for p in self._selection if Path(p).exists()]
        if not paths:
            return
        if len(paths) > 1:
            from PySide6.QtWidgets import QMessageBox
            answer = QMessageBox.question(
                self, tr("Delete screenshots"),
                tr("Delete %d screenshots?") % len(paths))
            if answer != QMessageBox.Yes:
                return
        for path in paths:
            shots.ScreenshotStore.delete(path)
        self._selection = set()
        self._fill()

    def keyPressEvent(self, event):
        if event.key() == Qt.Key_Escape:
            self.go_back()
            event.accept()
            return
        if event.key() == Qt.Key_A and (event.modifiers() & Qt.ControlModifier):
            self.select_all()
            event.accept()
            return
        if event.key() == Qt.Key_Delete:
            self.delete_selection()
            event.accept()
            return
        if event.key() == Qt.Key_C and (event.modifiers() & Qt.ControlModifier):
            self.copy_selection()
            event.accept()
            return
        super().keyPressEvent(event)

    def mousePressEvent(self, event):
        if self._view == "folder" and event.button() == Qt.LeftButton:
            self._rubber_origin = event.position().toPoint()
            self._selection = set()
            self._paint_selection()

    def mouseMoveEvent(self, event):
        if self._rubber_origin is None:
            return
        from PySide6.QtWidgets import QRubberBand
        if self._rubber is None:
            self._rubber = QRubberBand(QRubberBand.Rectangle, self)
        rect = QRect(self._rubber_origin, event.position().toPoint()).normalized()
        self._rubber.setGeometry(rect)
        self._rubber.show()
        for key, card in self._cards.items():
            if not hasattr(card, "geometry"):
                continue
            area = QRect(card.mapTo(self, QPoint(0, 0)), card.size())
            if rect.intersects(area):
                self._selection.add(key)
        self._paint_selection()

    def mouseReleaseEvent(self, event):
        if self._rubber is not None:
            self._rubber.hide()
        self._rubber_origin = None

    def _load_more(self):
        self._limit += 120
        self._fill()

    def showEvent(self, event):
        super().showEvent(event)
        if getattr(self, "_dirty", False):
            self._dirty = False
            QTimer.singleShot(0, self._fill)

    def refresh(self):
        self._fill()

    def refresh_now(self):
        """Refresh button: re-read the folder right away, watcher or not."""
        self._dirty = False
        self._refresh_timer.stop()
        if hasattr(self, "_selection"):
            self._selection.clear()
        self._fill()

    # --------------------------------------------------------------------- fill
    def _fill(self):
        import time as _t3
        _fill_started = _t3.time()
        store_ = self._shot_store()
        is_shot = self._view == "shot"
        self.back_button.setVisible(self._view != "games")
        self.search.setVisible(self._view == "games")
        self.scroll.setVisible(not is_shot)
        self.single.setVisible(is_shot)
        self.empty.setVisible(False)

        if is_shot:
            self._fill_single()
            return

        host = QWidget()
        grid = QGridLayout(host)
        grid.setSpacing(14)
        grid.setContentsMargins(0, 0, 0, 0)
        self._cards = {}
        width = max(360, self.width() - 60)

        if self._view == "games":
            self.title_label.setText(tr("Screenshots"))
            games = store_.games_with_shots()
            needle = (self.search.text() or "").strip().lower()
            if needle:
                games = [g for g in games if needle in self._search_blob(g[0])]
            self.count_label.setText(tr("%d screenshot(s)") % sum(c for _f, c in games))
            columns = self._columns(width, self.COVER)
            for index, (folder, count) in enumerate(games):
                card = self._game_card(folder, count)
                grid.addWidget(card, index // columns, index % columns)
                self._cards[folder] = card
            self.empty.setText(tr("No screenshots"))
            self.empty.setVisible(not games)
            grid.setRowStretch(len(games) // columns + 1, 1)
        else:
            self.title_label.setText(self._library_title(self._folder))
            paths = store_.shots_for(self._folder)
            self.count_label.setText(tr("%d screenshot(s)") % len(paths))
            columns = self._columns(width, self.THUMB)
            self._thumb_jobs = []
            shown = paths[:self._limit]
            for index, path in enumerate(shown):
                card, art = self._shot_card(path, deferred=True)
                grid.addWidget(card, index // columns, index % columns)
                self._cards[str(path)] = card
                self._thumb_jobs.append((art, path))
            if len(paths) > self._limit:
                more = QPushButton(tr("Load more (%d left)") % (len(paths) - self._limit))
                more.clicked.connect(self._load_more)
                grid.addWidget(more, len(shown) // columns + 1, 0, 1, min(columns, 4))
            if self._thumb_jobs:
                self._thumb_timer.start()
            else:
                self._thumb_timer.stop()
            self.empty.setText(tr("No screenshots"))
            self.empty.setVisible(not paths)
            grid.setRowStretch(len(shown) // columns + 2, 1)

        self.scroll.setWidget(host)
        self._watch_paths()
        # a rebuilt gallery has brand new cards, so what used to be painted no
        # longer means anything (this is what killed the ring after Back)
        self._selection &= set(self._cards.keys())
        self._painted_selection = set()
        self._paint_selection()
        try:
            from .core import debug_log
            debug_log("gallery %s rebuilt in %.0f ms (%d cards)"
                      % (self._view, (_t3.time() - _fill_started) * 1000.0,
                         len(self._cards)))
        except Exception:
            pass

    def _fill_single(self):
        path = self._shot
        self.title_label.setText(path.name if path else "")
        self.count_label.setText("")
        if path is None or not path.exists():
            self.empty.setVisible(True)
            self.single.setVisible(False)
            return
        from PySide6.QtGui import QImageReader
        reader = QImageReader(str(path))
        size = reader.size()
        width = max(320, self.width() - 80)
        height = max(200, self.height() - 220)
        scaled = self._fast_pixmap(path, (width, height))
        self.shot_image.setPixmap(scaled)
        self.shot_info.setText("%s   \u2022   %d x %d   \u2022   %s"
                               % (path.name, size.width(), size.height(),
                                  time.strftime("%Y-%m-%d %H:%M",
                                                time.localtime(path.stat().st_mtime))))

    # -------------------------------------------------------------------- cards
    def _game_card(self, folder, count):
        card = QFrame()
        card.setObjectName("shotcard")
        card.setCursor(Qt.PointingHandCursor)
        card.setFixedWidth(self.COVER[0] + 30)
        card.setStyleSheet(CARD_QSS % dict(self.window.palette, border="2px solid transparent"))
        lay = QVBoxLayout(card)
        lay.setContentsMargins(10, 10, 10, 10)
        lay.setSpacing(6)
        art = QLabel()
        art.setFixedSize(*self.COVER)
        art.setAlignment(Qt.AlignCenter)
        # no colour of its own: the cover fills the box, so anything left over
        # showed up as strips of a different shade down the sides
        art.setStyleSheet("QLabel{background:transparent;border-radius:6px;}")
        cover = self._cover_for(folder)
        if cover is not None:
            art.setPixmap(rounded_pixmap(
                fill_pixmap(cover, *self.COVER, widget=art), 6))
        lay.addWidget(art, 0, Qt.AlignHCenter)
        name = QLabel(self._library_title(folder))
        name.setObjectName("h3")
        name.setWordWrap(True)
        name.setFixedHeight(48)
        lay.addWidget(name)
        sub = QLabel(tr("%d Screenshot(s)") % count)
        sub.setObjectName("sub")
        lay.addWidget(sub)
        card.mouseDoubleClickEvent = lambda _e, f=folder: self.open_folder(f)
        card.mousePressEvent = lambda e, f=folder: self._game_pressed(e, f)
        card.setProperty("selected", "false")
        return card

    def _shot_card(self, path, deferred=False):
        card = QFrame()
        card.setObjectName("shotcard")
        card.setCursor(Qt.PointingHandCursor)
        card.setFixedWidth(self.THUMB[0] + 16)
        card.setStyleSheet(CARD_QSS % dict(self.window.palette, border="2px solid transparent"))
        lay = QVBoxLayout(card)
        lay.setContentsMargins(8, 8, 8, 8)
        lay.setSpacing(4)
        art = QLabel()
        art.setFixedSize(*self.THUMB)
        art.setAlignment(Qt.AlignCenter)
        # the shot fills the box: a label colour here left bars beside a cover
        # that is not exactly the thumbnail's aspect ratio
        art.setStyleSheet("QLabel{background:transparent;border-radius:6px;}")
        if deferred:
            pass                      # _fill() queues the job after adding the card
        else:
            pixmap = self._cached_thumb(path, self.THUMB)
            if not pixmap.isNull():
                art.setPixmap(rounded_pixmap(
                    fill_pixmap(pixmap, *self.THUMB, widget=art), 6))
        lay.addWidget(art, 0, Qt.AlignHCenter)
        name = QLabel(path.name)
        name.setObjectName("sub")
        name.setWordWrap(True)
        lay.addWidget(name)
        card.mouseDoubleClickEvent = lambda _e, p=path: self.open_shot(p)
        card.mousePressEvent = lambda e, p=path: self._card_pressed(e, p)
        card.setProperty("selected", "false")
        return card, art

    # ------------------------------------------------------------------ actions
    def _open_current_folder(self):
        store_ = self._shot_store()
        if self._view == "folder" and self._folder:
            shots.open_folder(store_.folder_for(self._folder))
        else:
            try:
                store_.root.mkdir(parents=True, exist_ok=True)
            except Exception:
                pass
            shots.open_folder(store_.root)

    def _copy_shot(self):
        if self._shot and self._shot.exists():
            from PySide6.QtWidgets import QApplication
            QApplication.clipboard().setPixmap(QPixmap(str(self._shot)))

    def _open_shot(self):
        """Open in the program associated with PNG; explorer covers odd setups."""
        if not (self._shot and self._shot.exists()):
            return
        target = str(self._shot)
        try:
            os.startfile(target)
            return
        except Exception:
            pass
        try:
            import subprocess
            subprocess.Popen(["explorer", target])
            return
        except Exception:
            pass
        try:
            import subprocess
            subprocess.Popen(["rundll32", "shell32.dll,ShellExec_RunDLL", target])
        except Exception:
            pass

    def _reveal_shot(self):
        if self._shot and self._shot.exists():
            shots.reveal_in_explorer(self._shot)

    def _delete_shot(self):
        if not self._shot:
            return
        shots.ScreenshotStore.delete(self._shot)
        self.open_folder(self._folder)

    def resizeEvent(self, event):
        super().resizeEvent(event)
        if not getattr(self, "_resize_timer", None):
            self._resize_timer = QTimer(self)
            self._resize_timer.setSingleShot(True)
            self._resize_timer.timeout.connect(self._fill)
        self._resize_timer.start(150)


class ScreenshotMixin:
    def set_screenshot_folder(self, folder):
        opts = self.config.setdefault("screenshot", {})
        opts["path"] = folder or ""
        self.shot_store = shots.ScreenshotStore(folder or None)
        store.update_config_section("screenshot", {"path": folder or ""})
        if hasattr(self, "shots_page"):
            self.shots_page.refresh()

    def open_screenshot_folder(self):
        """Reveal Pictures\\HyggerPresence in Explorer."""
        store_ = getattr(self, "shot_store", None)
        folder = store_.root if store_ is not None else None
        if folder is None:
            from .screenshot import default_base_dir
            folder = default_base_dir()
        try:
            Path(folder).mkdir(parents=True, exist_ok=True)
        except Exception:
            pass
        shots.open_folder(folder)

    def current_game_title(self):
        game = self.engine.game or {}
        return (game.get("original") or game.get("title") or "").strip()

    def game_in_foreground(self):
        """True when the detected game owns the foreground window."""
        try:
            from .winapi import get_foreground_pid
            pid = get_foreground_pid()
        except Exception:
            return False
        if not pid:
            return False
        game = self.engine.game
        if not game:
            return False
        try:
            tracked = set(self.engine.pids_for_game(game) or ())
        except Exception:
            tracked = set()
        if pid in tracked:
            return True
        try:
            from .winapi import get_ancestor_pids
            return bool(tracked & set(get_ancestor_pids(pid) or ()))
        except Exception:
            return False

    def take_screenshot(self):
        """Grab the game, or its upscaled picture while Magpie scales it."""
        if not hasattr(self, "shot_store"):
            return
        import time as _t
        now = _t.time()
        if now - getattr(self, "_last_capture_at", 0.0) < 0.4:
            debug_log("capture ignored: %.2fs after the previous one"
                      % (now - getattr(self, "_last_capture_at", 0.0)))
            return
        self._last_capture_at = now
        if not self.game_in_foreground():
            return

        # No delay: the window does not move away, and a delayed grab used to
        # capture whatever had the focus by then.
        self._capturing = True
        opts = (self.config.get("screenshot") or {})
        import time as _t
        _started = _t.time()
        pixmap = shots.capture_window(hide_cursor=bool(opts.get("hide_cursor", False)))
        if pixmap is None:
            self._capturing = False
        else:
            try:
                debug_log("capture %dx%d in %.0f ms"
                          % (pixmap.width(), pixmap.height(),
                             (_t.time() - _started) * 1000.0))
            except Exception:
                pass
        if pixmap is None:
            return
        self._deliver_capture(pixmap, opts)

    def _deliver_capture(self, pixmap, opts):
        try:
            debug_log("capture %dx%d -> folder %r"
                      % (pixmap.width(), pixmap.height(),
                         self.current_game_title() or shots.FOLDER_FALLBACK))
        except Exception:
            pass
        if opts.get("trim_bars", True):
            trimmed = shots.trim_bars(pixmap)
            if trimmed is not pixmap:
                pixmap = trimmed
        shots.beep(opts.get("sound") or "")
        title = self.current_game_title() or shots.FOLDER_FALLBACK
        store_ = self.shot_store
        copy_after = bool(opts.get("copy_clipboard"))

        def save_in_background():
            try:
                store_.save(pixmap, title)
            except Exception as exc:
                debug_log("capture not saved: %s" % exc)
                self._capturing = False
                return
            self._capturing = False
            self.shot_signals.finished.emit(pixmap if copy_after else None)

        threading.Thread(target=save_in_background, daemon=True).start()

    def _on_shot_saved(self, pixmap):
        """GUI thread: clipboard copy plus the deferred gallery refresh."""
        if pixmap is not None:
            self._copy_to_clipboard(pixmap)
        self._after_screenshot()

    def _copy_to_clipboard(self, pixmap):
        from PySide6.QtWidgets import QApplication
        try:
            QApplication.clipboard().setPixmap(pixmap)
        except Exception:
            pass

    def _after_screenshot(self):
        """Rebuild once, 1.5 s after the last shot, instead of after every one."""
        page = getattr(self, "shots_page", None)
        if page is None:
            return
        page._dirty = True
        timer = getattr(self, "_shot_refresh_timer", None)
        if timer is None:
            timer = QTimer(self)
            timer.setSingleShot(True)
            timer.setInterval(1500)
            timer.timeout.connect(self._flush_shot_refresh)
            self._shot_refresh_timer = timer
        timer.start()

    def _flush_shot_refresh(self):
        page = getattr(self, "shots_page", None)
        if page is None or not page._dirty:
            return
        if page.isVisible():
            page._dirty = False
            page._fill()
        # hidden: keep _dirty so showEvent() rebuilds when the page comes back

    def _push_shot_count(self):
        return 0

    def _on_hotkey(self, _name):
        self.take_screenshot()

    def set_sound(self, path):
        opts = self.config.setdefault("screenshot", {})
        opts["sound"] = path or ""
        store.update_config_section("screenshot", {"sound": path or ""})

    def play_sound(self):
        shots.beep((self.config.get("screenshot") or {}).get("sound") or "")

    def set_hotkey(self, spec):
        opts = self.config.setdefault("screenshot", {})
        opts["hotkey"] = spec
        store.update_config_section("screenshot", {"hotkey": spec})
        self._sync_hotkey_poll()

    def _hotkey_parsed(self):
        return self._parsed_hotkeys()[0] if self._parsed_hotkeys() else None

    def _parsed_hotkeys(self):
        """[(action, (modifiers, key))] for every combo that is set."""
        opts = (self.config.get("screenshot") or {})
        out = []
        seen = set()
        for action, field in (("window", "hotkey"),):
            spec = (opts.get(field) or "").strip()
            if not spec:
                continue
            parsed = hotkey_mod.parse(spec)
            if not parsed or parsed in seen:
                continue
            seen.add(parsed)
            out.append((action, parsed))
        return out

    def _sync_hotkey_poll(self):
        """Poll for the combos only while a game is being tracked.

        Nothing is registered with Windows any more: RegisterHotKey is
        system-wide, so a bare letter combo swallowed that letter in every
        program, and the manager stayed bound to the *old* combo after a change
        (which is why the hotkey only worked after Clear + Set again). Polling
        costs microseconds and lets the combo be limited to the game window.
        """
        timer = getattr(self, "_hotkey_timer", None)
        if timer is None:
            return
        want = bool(self._parsed_hotkeys()) and self.engine.game is not None
        if want and not timer.isActive():
            timer.start()
        elif not want and timer.isActive():
            timer.stop()
            self._hotkey_state = {}

    def _poll_hotkey(self):
        combos = self._parsed_hotkeys()
        if not combos:
            return
        states = getattr(self, "_hotkey_state", None)
        if not isinstance(states, dict):
            states = {}
            self._hotkey_state = states
        try:
            import ctypes
            user32 = ctypes.windll.user32
            hits = []
            for action, (modifiers, key) in combos:
                need = []
                if modifiers & 0x0002:
                    need.append(0x11)   # Ctrl
                if modifiers & 0x0001:
                    need.append(0x12)   # Alt
                if modifiers & 0x0004:
                    need.append(0x10)   # Shift
                if modifiers & 0x0008:
                    need.append(0x5B)   # Win
                down = bool(user32.GetAsyncKeyState(key) & 0x8000)
                mods_ok = (all(user32.GetAsyncKeyState(vk) & 0x8000
                               for vk in need) if need else True)
                hits.append((action, down and mods_ok))
        except Exception:
            return
        for action, pressed in hits:
            was = states.get(action, False)
            states[action] = pressed
            if not pressed or was:
                continue
            # take_screenshot() itself refuses to run unless the game owns the
            # foreground window, but the timer is also stopped while nothing runs
            self.take_screenshot()

    def edit_hotkey(self, field=None, parent=None, apply=None):
        """Open the capture dialog; keyboard input never leaks to Settings.

        `apply` is the setter for the field that was edited - without it every
        dialog wrote the *window* hotkey, so binding the screen hotkey also
        replaced the window one and both combos fired a window capture.
        """
        field = field or getattr(self, "shot_hotkey", None)
        apply = apply or self.set_hotkey
        if parent is None:
            # MainWindow calls this on itself (self.window is the inherited
            # QWidget.window() method there, which is not a QWidget at all)
            parent = self if isinstance(self, QMainWindow) else getattr(self, "window", None)
            if not isinstance(parent, QWidget):
                parent = None
        dialog = HotkeyDialog(parent, field.text() if field else "")
        debug_log("hotkey dialog: opening (parent=%r)" % (parent,))
        if isinstance(parent, QWidget):
            # centre it on the window that asked, so it cannot open off-screen
            screen = parent.screen()
            if screen is not None:
                area = screen.availableGeometry()
                size = dialog.sizeHint()
                x = parent.frameGeometry().center().x() - size.width() // 2
                y = parent.frameGeometry().center().y() - size.height() // 2
                x = max(area.left(), min(x, area.right() - size.width()))
                y = max(area.top(), min(y, area.bottom() - size.height()))
                dialog.move(x, y)
        dialog.raise_()
        shown = dialog.exec()
        debug_log("hotkey dialog: closed (%s)" % bool(shown))
        if shown and field is not None:
            field.setText(dialog.spec)
            field.setPlaceholderText(tr("Not set"))
            apply(dialog.spec)



class SettingsPage(ScreenshotSettingsMixin, Page):
    """Settings with the 1.0.4 shape: General / Presence (4 sub tabs) / Launchers /
    Updates. Every field has the explanation *under* it as small grey text, and each
    group has its own "Reset to default"."""

    def __init__(self, window):
        super().__init__(window)
        outer = QVBoxLayout(self)
        outer.setContentsMargins(20, 16, 20, 16)
        outer.setSpacing(10)

        title = QLabel(tr("Settings"))
        title.setObjectName("h1")
        outer.addWidget(title)

        self.tabs = QTabWidget()
        outer.addWidget(self.tabs, 1)
        self._build_general()
        self._build_presence()
        self._build_vndb()
        self._build_launchers()
        self._build_updates()

        buttons = QHBoxLayout()
        save = QPushButton("Save")
        save.setObjectName("primary")
        save.clicked.connect(self.save)
        buttons.addWidget(save)
        # "Saved" sits next to the button instead of a second window to dismiss
        self.saved_label = QLabel("")
        self.saved_label.setObjectName("saved")
        buttons.addWidget(self.saved_label)
        buttons.addStretch(1)
        self._saved_timer = QTimer(self)
        self._saved_timer.setSingleShot(True)
        self._saved_timer.timeout.connect(self._clear_saved)
        self.version = QLabel("")
        self.version.setObjectName("sub")
        self.version.hide()
        outer.addLayout(buttons)

        self._reload_launchers()
        self._sync_enabled_fields()

    # ------------------------------------------------------------ helpers
    VARIABLES = (
        ("{title}", "{title} – game title (original script)"),
        ("{romanized_title}", "{romanized_title} – romanised title"),
        ("{developer}", "{developer} – developer name"),
        ("{year}", "{year} – release year"),
        ("{status}", "{status} – Reading / Paused / Idle"),
        ("{session_time}", "{session_time} – this session, formatted"),
        ("{total_time}", "{total_time} – all playtime, formatted"),
        ("{rating_average}", "{rating_average} – VNDB raw average rating"),
        ("{rating_weighted}", "{rating_weighted} – VNDB Bayesian rating"),
        ("{vndb_rank}", "{vndb_rank} – VNDB rating rank (e.g. #4)"),
        ("{vndb_popularity}", "{vndb_popularity} – VNDB popularity rank"),
        ("{bangumi_rating}", "{bangumi_rating} – Bangumi score"),
        ("{bangumi_rank}", "{bangumi_rank} – Bangumi rank"),
        ("{egs_median}", "{egs_median} – ErogameScape median score"),
        ("{egs_average}", "{egs_average} – ErogameScape average score"),
        ("{egs_rank}", "{egs_rank} – ErogameScape rank"),
        ("{vndb_user_vote}", "{vndb_user_vote} – your personal VNDB vote"),
        ("{vndb_label}", "{vndb_label} – your VNDB list status"),
        ("{vndb}", "{vndb} – VNDB id (used in the button URL)"),
    )

    def _build_variables(self):
        page, layout = self._page()
        self._variable_pills = {}
        self._variable_texts = {}
        for token, description in self.VARIABLES:
            translated = tr(description)
            parts = translated.split("\u2013", 1)
            explanation = parts[1].strip() if len(parts) > 1 else translated
            row = QWidget()
            line = QHBoxLayout(row)
            line.setContentsMargins(0, 0, 0, 0)
            line.setSpacing(8)
            pill = QLabel(token)
            pill.setCursor(Qt.PointingHandCursor)
            pill.setToolTip(tr("Click to copy"))
            pill.setObjectName("pill")
            badge = QLabel("\u2713")
            badge.setObjectName("tick")
            badge.setFixedWidth(14)
            badge.setStyleSheet("QLabel{color:#22c55e;font-weight:700;}"
                                "QLabel{background:transparent;}")
            badge.hide()
            pill._badge = badge
            pill.mousePressEvent = lambda _e, tk=token, pl=pill: self._copy_token(tk, pl)
            line.addWidget(pill)
            line.addWidget(badge)
            text = QLabel(explanation)
            text.setWordWrap(True)
            line.addWidget(text, 1)
            layout.addWidget(row)
            self._variable_pills[token] = pill
            self._variable_texts.setdefault("_", [])
            self._variable_texts["_"].append((text, description))
        layout.addStretch(1)
        return page

    def _copy_token(self, token, pill=None):
        from PySide6.QtWidgets import QApplication
        QApplication.clipboard().setText(token)
        if pill is not None:
            badge = getattr(pill, "_badge", None)
            if badge is not None:
                badge.show()
                QTimer.singleShot(900, badge.hide)

    def refresh_variables(self):
        for label, description in getattr(self, "_variable_texts", {}).get("_", []):
            translated = tr(description)
            parts = translated.split("\u2013", 1)
            label.setText(parts[1].strip() if len(parts) > 1 else translated)
        if not hasattr(self, "_variables_label"):
            return
        from PySide6.QtWidgets import QApplication
        theme = self.window.palette
        rows = []
        for token, description in self.VARIABLES:
            translated = tr(description)
            parts = translated.split("\u2013", 1)
            explanation = parts[1].strip() if len(parts) > 1 else translated
            rows.append(
                '<div style="margin-bottom:7px;">'
                '<a href="%s" style="font-family:Consolas,\'Courier New\',monospace;'
                ' background:%s; padding:2px 6px; border-radius:4px; color:%s;'
                ' text-decoration:none;">%s</a>&nbsp;&nbsp;'
                '<span style="color:%s;">%s</span></div>'
                % (token, theme["surface2"], theme["text"], token,
                   theme["subtext"], explanation))
        self._variables_label.setText("".join(rows))

    @staticmethod
    def _help(parent, text):
        label = QLabel(text)
        label.setObjectName("help")
        label.setWordWrap(True)
        parent.addWidget(label)
        return label

    def _page(self):
        """Content inside a scroll area - the Advanced tab does not fit otherwise."""
        from PySide6.QtWidgets import QScrollArea
        content = QWidget()
        content.setObjectName("pagebody")
        layout = QVBoxLayout(content)
        layout.setContentsMargins(14, 14, 14, 14)
        layout.setSpacing(6)
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.NoFrame)
        scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        scroll.setWidget(content)
        return scroll, layout

    # ------------------------------------------------------------ General
    def _build_general(self):
        page, layout = self._page()
        config = self.window.config

        layout.addWidget(QLabel(tr("Discord Application ID")))
        row = QHBoxLayout()
        self.client_id = QLineEdit(config.get("client_id", ""))
        self.client_id.setPlaceholderText(tr("Optional — required only for Discord Rich Presence"))
        row.addWidget(self.client_id, 1)
        how = QPushButton(tr("How to get ID?"))
        how.clicked.connect(self._how_to_get_id)
        row.addWidget(how)
        layout.addLayout(row)
        self._help(layout, tr("Paste your Discord Application ID to display your game status on Discord. "
                              "Playtime tracking and statistics still work if left blank."))

        layout.addSpacing(10)
        self.close_tray = QCheckBox(tr("Minimize to system tray when closing the window"))
        self.close_tray.setChecked(bool(config.get("close_to_tray", True)))
        layout.addWidget(self.close_tray)

        self.start_windows = QCheckBox(tr("Launch automatically with Windows (minimized to tray)"))
        self.start_windows.setChecked(store.startup_enabled())
        layout.addWidget(self.start_windows)
        self.startup_label = self._help(
            layout, tr("Adds a single shortcut to your Windows Startup folder."))
        self.startup_label.setText(tr("Reading the startup shortcut\u2026"))

        self.debug_box = QCheckBox(tr("Debug mode \u2013 write presence_debug.log"))
        self.debug_box.setChecked(bool(config.get("debug_log", False)))
        layout.addWidget(self.debug_box)
        self._help(layout, tr("Logs window focus and process-matching details to presence_debug.log "
                              "for troubleshooting. Everything stays local on your PC."))

        self.auto_fetch_box = QCheckBox(
            tr("Refresh metadata & ratings when a game starts").replace("&", "&&"))
        self.auto_fetch_box.setChecked(bool(config.get("auto_fetch_vndb", False)))
        layout.addWidget(self.auto_fetch_box)
        self._help(layout, tr("Automatically updates title, developer, release year, and platform "
                              "ratings once per launch. Requires an internet connection; failures are ignored."))

        layout.addSpacing(14)
        layout.addWidget(QLabel(tr("Theme")))
        self.theme_box = NoWheelCombo()
        self.theme_box.setObjectName("theme")
        for key, label in THEME_CHOICES:
            self.theme_box.addItem(tr(label), key)
        cur_theme = config.get("theme") or "dark"
        t_idx = self.theme_box.findData(cur_theme)
        self.theme_box.setCurrentIndex(t_idx if t_idx >= 0 else 0)
        self.theme_box.currentIndexChanged.connect(self._theme_changed)
        theme_row = QHBoxLayout()
        theme_row.addWidget(self.theme_box)
        theme_row.addStretch(1)
        layout.addLayout(theme_row)

        # Material 3 Expressive seed color picker row (shown only when M3E theme is active)
        self.m3e_color_row_widget = QWidget()
        self.m3e_color_row_widget.setStyleSheet("background:transparent;")
        m3e_row = QHBoxLayout(self.m3e_color_row_widget)
        m3e_row.setContentsMargins(0, 6, 0, 2)
        m3e_row.setSpacing(6)
        m3e_row.addWidget(QLabel(tr("Accent color")))
        self._m3e_swatch_btns = []
        for hx, _name in M3E_SEED_PRESETS:
            sw = QPushButton("")
            sw.setFixedSize(26, 22)
            sw.setCursor(Qt.PointingHandCursor)
            sw.setAutoDefault(False)
            sw.setStyleSheet(
                f"QPushButton{{background:{hx};border:1px solid rgba(255,255,255,0.25);"
                f"border-radius:11px;padding:0;}}"
                f"QPushButton:hover{{border:2px solid #ffffff;}}"
            )
            sw.clicked.connect(lambda _c=False, c=hx: self._set_m3e_seed(c))
            m3e_row.addWidget(sw)
            self._m3e_swatch_btns.append(sw)
        self.m3e_custom_btn = QPushButton(tr("Custom\u2026"))
        self.m3e_custom_btn.setAutoDefault(False)
        self.m3e_custom_btn.clicked.connect(self._pick_m3e_seed)
        m3e_row.addWidget(self.m3e_custom_btn)
        m3e_row.addStretch(1)
        layout.addWidget(self.m3e_color_row_widget)
        self._sync_m3e_seed_row()
        self._help(layout, tr("Switches between Dark, Light, and Material 3 Expressive themes immediately."))

        layout.addSpacing(14)
        layout.addWidget(QLabel(tr("Language")))
        self.language_box = NoWheelCombo()
        self.language_box.setObjectName("language")
        for code, name in LANGUAGES:
            self.language_box.addItem(name, code)
        current = config.get("language") or "en"
        index = self.language_box.findData(current)
        self.language_box.setCurrentIndex(index if index >= 0 else 0)
        self.language_box.currentIndexChanged.connect(self._language_changed)
        language_row = QHBoxLayout()
        language_row.addWidget(self.language_box)
        reload_strings = QPushButton(tr("Reload translations"))
        reload_strings.clicked.connect(self._reload_translations)
        language_row.addWidget(reload_strings)
        language_row.addStretch(1)
        layout.addLayout(language_row)
        self._help(layout, tr("Switches the interface language immediately — no restart needed."))

        layout.addSpacing(14)
        layout.addWidget(QLabel(tr("Library title")))
        title_row = QHBoxLayout()
        title_row.setSpacing(6)
        self.title_group = QButtonGroup(self)
        self.title_original = QPushButton(tr("Original title"))
        self.title_romanised = QPushButton(tr("Romanised title"))
        for index, button in enumerate((self.title_original, self.title_romanised)):
            button.setObjectName("segment")
            button.setCheckable(True)
            button.setCursor(Qt.PointingHandCursor)
            # the style sheet padding alone clips the first glyph on some fonts
            button.setMinimumHeight(34)
            button.setMinimumWidth(
                button.fontMetrics().horizontalAdvance(button.text()) + 58)
            button.setSizePolicy(QSizePolicy.Minimum, QSizePolicy.Fixed)
            self.title_group.addButton(button, index)
            title_row.addWidget(button)
        title_row.addStretch(1)
        layout.addLayout(title_row)
        romanised = (config.get("library_title_mode") or "original") == "romanized"
        (self.title_romanised if romanised else self.title_original).setChecked(True)
        self.title_group.buttonClicked.connect(self._title_mode_changed)
        self._help(layout, tr("Choose whether the Library displays original titles (e.g. Japanese) or romanized titles."))

        layout.addSpacing(14)
        layout.addWidget(QLabel(tr("Idle after")))
        idle_row = QHBoxLayout()
        self.idle_seconds = NoWheelSpinBox()
        # seconds, not minutes: idling out after forty seconds is a real thing
        self.idle_seconds.setRange(IDLE_SECONDS_MIN, IDLE_SECONDS_MAX)
        self.idle_seconds.setSingleStep(10)
        self.idle_seconds.setSuffix(" s")
        self.idle_seconds.setFixedWidth(120)
        self.idle_seconds.setValue(self._stored_idle_seconds(config))
        idle_row.addWidget(self.idle_seconds)
        idle_row.addStretch(1)
        layout.addLayout(idle_row)
        self._help(layout, tr("Marks your status as Idle after this many seconds without keyboard or "
                              "mouse input (10 s to 4 h). Idle time is excluded from your session, "
                              "total playtime, and statistics."))


        layout.addSpacing(14)
        layout.addSpacing(14)
        layout.addWidget(QLabel(tr("Data files")))
        summary = store.data_summary()
        self.data_label = QLabel("")
        self.data_label.setObjectName("help")
        layout.addWidget(self.data_label)
        self._refresh_data_label()
        self._help(layout, tr("Your library, settings, and playtime history (games.json, config.json, "
                              "stats.db) live in %APPDATA%\\HyggerPresence. To restore a backup, copy "
                              "your files there and click Reload data."))
        data_row = QHBoxLayout()
        reload_button = QPushButton("Reload data")
        reload_button.clicked.connect(self._reload_data)
        import_button = QPushButton("Import 1.x data\u2026")
        import_button.clicked.connect(self._import_legacy)
        folder_button = QPushButton("Open data folder")
        folder_button.clicked.connect(self._open_folder)
        for button in (reload_button, import_button, folder_button):
            data_row.addWidget(button)
        data_row.addStretch(1)
        layout.addLayout(data_row)
        layout.addStretch(1)
        self.tabs.addTab(page, tr("General"))

    def _reload_translations(self):
        from . import i18n as strings
        strings.reload_locales()
        strings.apply_language(self.window.config.get("language") or "en")
        self._retranslate_tabs()
        QMessageBox.information(self, tr("Translations"), "Reloaded from hp2/locales.")

    def _sync_m3e_seed_row(self):
        key = (self.theme_box.currentData() or "dark") if hasattr(self, "theme_box") else "dark"
        if hasattr(self, "m3e_color_row_widget"):
            self.m3e_color_row_widget.setVisible(key in ("m3e_dark", "m3e_light"))

    def _set_m3e_seed(self, seed_hex):
        self.window.set_m3e_seed(seed_hex)

    def _pick_m3e_seed(self):
        cur = self.window.config.get("m3e_seed") or M3E_SEED_DEFAULT
        dlg = ColorPickerDialog(
            self, initial_hex=cur,
            title=tr("Material 3 Expressive color"),
            swatches=tuple(hx for hx, _ in M3E_SEED_PRESETS) + CHART_COLOURS[:8],
            allow_reset=(cur.lower() != M3E_SEED_DEFAULT),
        )
        if not dlg.exec():
            return
        if dlg.reset_requested:
            self.window.set_m3e_seed(M3E_SEED_DEFAULT)
        elif dlg.selected_hex:
            self.window.set_m3e_seed(dlg.selected_hex)

    def _theme_changed(self, _index):
        key = self.theme_box.currentData() or "dark"
        self._sync_m3e_seed_row()
        self.window.set_theme(key)

    def _language_changed(self, _index):
        code = self.language_box.currentData() or "en"
        self.window.config["language"] = code
        try:
            store.save_config(self.window.config)
        except Exception:
            pass
        # re-translate the live window: no restart needed
        i18n.apply_language(code, root=self.window)
        if hasattr(self, "refresh_variables"):
            self.refresh_variables()
        self._retranslate_tabs()
        self.window.refresh_language()

    @staticmethod
    def _stored_idle_seconds(config):
        """Seconds in config, clamped to the range the spin box can show."""
        try:
            seconds = int(config.get("idle_seconds") or IDLE_SECONDS_DEFAULT)
        except (TypeError, ValueError):
            seconds = IDLE_SECONDS_DEFAULT
        return max(IDLE_SECONDS_MIN, min(IDLE_SECONDS_MAX, seconds))

    def _title_mode_changed(self, *_args):
        mode = "romanized" if self.title_group.checkedId() == 1 else "original"
        self.window.config["library_title_mode"] = mode
        try:
            store.save_config(self.window.config)
        except Exception:
            pass
        self.window.library_page.refresh()

    def _retranslate_tabs(self):
        for tabs, captions in ((getattr(self, "tabs", None),
                                ("General", "Presence", "VNDB & Ratings",
                                 "Launchers", "Updates", "Screenshots")),
                               (getattr(self, "presence_tabs", None),
                                ("Reading", "Paused", "Idle", "Advanced", "Variables"))):
            if tabs is None:
                continue
            for index, caption in enumerate(captions):
                if index < tabs.count():
                    tabs.setTabText(index, tr(caption).replace("&", "&&"))
        try:
            self._refresh_data_label()
        except Exception:
            pass
        try:
            self.window.stats_page._refresh_range_button()
        except Exception:
            pass
        try:
            self._refresh_update_notes()
        except Exception:
            pass
        try:
            if getattr(self, "version_label", None) is not None:
                self.version_label.setText(
                    "%s %s" % (tr("Current version:"), APP_VERSION))
            self._refresh_skip_label()
        except Exception:
            pass
        # table headers live outside the label registry, so translate them here
        try:
            self.window.library_page.retranslate()
        except Exception:
            pass
        try:
            self.launcher_list.setHorizontalHeaderLabels([tr("Launcher")])
        except Exception:
            pass

    def _refresh_update_notes(self):
        key = getattr(self, "_update_notes_key", None)
        if not key:
            return
        kind, value = key
        if kind == "up_to_date":
            self.update_notes.setText(tr("You are up to date (%s).") % value)
        elif kind == "text":
            self.update_notes.setText(tr(value))
        elif kind == "available":
            self.update_notes.setText(tr("Update available"))
        elif kind == "available_full":
            version, notes = value
            text = tr("Version %s is available.") % version
            if notes:
                text += "\n" + notes
            self.update_notes.setText(text)

    def _refresh_data_label(self):
        summary = store.data_summary()
        template = tr("Currently loaded: %d game(s), %d session(s)")
        self.data_label.setText(template % (summary["games"], summary["sessions"]))

    def showEvent(self, event):
        super().showEvent(event)
        if getattr(self, "_vars_dirty", False):
            self._vars_dirty = False
            self.refresh_variables()
        if not getattr(self, "_startup_label_loaded", False):
            self._startup_label_loaded = True
            # one PowerShell call, only the first time the page is opened
            QTimer.singleShot(0, self._refresh_startup_label)

    def _flash_saved(self):
        """Say Saved next to the button, then fade out on its own."""
        self.saved_label.setText(tr("Saved"))
        theme = getattr(self.window, "palette", None) or {}
        self.saved_label.setStyleSheet(
            "QLabel#saved{color:%s;font-weight:600;padding-left:2px;}"
            % (theme.get("green") or "#16a34a"))
        self._saved_timer.start(2500)

    def _clear_saved(self):
        self.saved_label.setText("")

    def _refresh_startup_label(self):
        """Show where the Startup shortcut points, so a stale one is obvious."""
        label = getattr(self, "startup_label", None)
        if label is None:
            return
        target = store.startup_target() if store.startup_enabled() else None
        if target is None:
            label.setText(tr("Not set: Hygger Presence does not start with Windows."))
            return
        missing = not Path(target).exists()
        label.setText(
            (tr("Shortcut points to: %s") + (tr(" (file is missing)" ) if missing else ""))
            % target)

    def _how_to_get_id(self):
        QMessageBox.information(
            self, tr("How to get ID?"),
            tr("1. Open https://discord.com/developers/applications\n"
               "2. Click \u201cNew Application\u201d, enter a name (e.g. Hygger Presence), and create it\n"
               "3. Under \u201cGeneral Information\u201d, copy the Application ID\n"
               "4. Paste it here and click Save"))

    def _how_to_get_vndb_token(self):
        QMessageBox.information(
            self, tr("How to get a VNDB API token?"),
            tr("1. Log in to https://vndb.org and open your profile \u2192 Applications (https://vndb.org/u/tokens)\n"
               "2. Click \u201cCreate new token\u201d and give it a label\n"
               "3. Tick \u201clistread\u201d (to sync your VNDB library) and optionally \u201clistwrite\u201d "
               "(to auto-mark games as Playing)\n"
               "4. Copy the token, paste it above, and click Verify"))

    # ------------------------------------------------------------ VNDB & Ratings
    def _build_vndb(self):
        page, layout = self._page()
        config = self.window.config
        vcfg = config.get("vndb") or {}
        rcfg = config.get("ratings") or {}

        layout.addWidget(QLabel(tr("VNDB API token (optional)")))
        token_row = QHBoxLayout()
        self.vndb_token_edit = QLineEdit(vcfg.get("api_token") or "")
        self.vndb_token_edit.setEchoMode(QLineEdit.Password)
        self.vndb_token_edit.setPlaceholderText(tr("Optional — paste your personal VNDB token"))
        token_row.addWidget(self.vndb_token_edit, 1)

        self.vndb_token_show = QPushButton(tr("Show"))
        self.vndb_token_show.setCheckable(True)
        self.vndb_token_show.toggled.connect(
            lambda on: self.vndb_token_edit.setEchoMode(
                QLineEdit.Normal if on else QLineEdit.Password))
        token_row.addWidget(self.vndb_token_show)

        self.vndb_verify_btn = QPushButton(tr("Verify"))
        self.vndb_verify_btn.clicked.connect(self._verify_vndb_token)
        token_row.addWidget(self.vndb_verify_btn)

        how_token = QPushButton(tr("How to get token?"))
        how_token.clicked.connect(self._how_to_get_vndb_token)
        token_row.addWidget(how_token)
        layout.addLayout(token_row)

        self.vndb_token_status = QLabel("")
        self.vndb_token_status.setObjectName("help")
        self.vndb_token_status.setWordWrap(True)
        self._refresh_token_status(vcfg)
        layout.addWidget(self.vndb_token_status)
        self._help(layout, tr("Your token is stored locally in config.json and only sent to api.vndb.org. "
                              "Every feature below is optional and can be toggled on or off independently."))

        layout.addSpacing(12)
        layout.addWidget(QLabel(tr("VNDB features (optional)")))
        self.vndb_search_box = QCheckBox(tr("Enable VNDB title search when adding or editing games"))
        self.vndb_search_box.setChecked(bool(vcfg.get("enable_search", True)))
        layout.addWidget(self.vndb_search_box)
        self._help(layout, tr("Search VNDB by game name right inside Add Game and Edit Game instead of "
                              "pasting a URL or ID manually."))

        self.vndb_sync_box = QCheckBox(tr("Enable VNDB library sync (show every game from your VNDB list)"))
        self.vndb_sync_box.setChecked(bool(vcfg.get("enable_list_sync", False)))
        self.vndb_sync_box.toggled.connect(self._sync_vndb_fields)
        layout.addWidget(self.vndb_sync_box)
        self._help(layout, tr("Requires a token with listread permission. Games on your VNDB list without "
                              "a local .exe appear as unlinked entries until you attach an executable."))

        label_row = QHBoxLayout()
        label_row.addSpacing(22)
        label_row.addWidget(QLabel(tr("Sync labels:")))
        self._sync_label_checks = {}
        saved_labels = {int(x) for x in (vcfg.get("sync_labels") or []) if str(x).isdigit()}
        for lid, lname in ((1, "Playing"), (2, "Finished"), (3, "Stalled"),
                           (4, "Dropped"), (5, "Wishlist")):
            cb = QCheckBox(tr(lname))
            cb.setChecked(lid in saved_labels)
            label_row.addWidget(cb)
            self._sync_label_checks[lid] = cb
        label_row.addStretch(1)
        layout.addLayout(label_row)
        self._help(layout, tr("Leave all unchecked to sync every game on your VNDB list."))

        sync_opts_row = QHBoxLayout()
        sync_opts_row.addSpacing(22)
        self.vndb_auto_sync_box = QCheckBox(tr("Auto-sync VNDB list when the app starts"))
        self.vndb_auto_sync_box.setChecked(bool(vcfg.get("auto_sync_on_start", False)))
        sync_opts_row.addWidget(self.vndb_auto_sync_box)
        self.vndb_sync_now_btn = QPushButton(tr("Sync now"))
        self.vndb_sync_now_btn.clicked.connect(self._sync_vndb_from_settings)
        sync_opts_row.addWidget(self.vndb_sync_now_btn)
        sync_opts_row.addStretch(1)
        layout.addLayout(sync_opts_row)

        layout.addSpacing(6)
        self.vndb_mark_playing_box = QCheckBox(
            tr("Automatically mark a game as \u201cPlaying\u201d on VNDB when launched"))
        self.vndb_mark_playing_box.setChecked(bool(vcfg.get("auto_mark_playing", False)))
        layout.addWidget(self.vndb_mark_playing_box)
        self._help(layout, tr("Requires a token with listwrite permission. Only updates titles not yet "
                              "marked Playing or Finished, so replays keep your Finished status."))

        layout.addSpacing(14)
        layout.addWidget(QLabel(tr("Platform ratings & rankings")))
        self.rate_vndb_rank_box = QCheckBox(tr("Fetch VNDB rating rank and popularity rank"))
        self.rate_vndb_rank_box.setChecked(bool(rcfg.get("fetch_vndb_rank", True)))
        layout.addWidget(self.rate_vndb_rank_box)

        self.rate_bangumi_box = QCheckBox(tr("Fetch Bangumi (bgm.tv) rating and rank"))
        self.rate_bangumi_box.setChecked(bool(rcfg.get("fetch_bangumi", True)))
        layout.addWidget(self.rate_bangumi_box)

        self.rate_egs_box = QCheckBox(tr("Fetch ErogameScape median, average, and rank"))
        self.rate_egs_box.setChecked(bool(rcfg.get("fetch_erogamescape", True)))
        layout.addWidget(self.rate_egs_box)
        self._help(layout, tr("ErogameScape restricts access in some regions outside Japan. "
                              "If it is blocked or unreachable from your connection, it displays N/A automatically."))

        layout.addStretch(1)
        self._sync_vndb_fields()
        self.tabs.addTab(page, tr("VNDB & Ratings").replace("&", "&&"))

    def _refresh_token_status(self, vcfg):
        user = (vcfg.get("username") or "").strip()
        perms = [str(p) for p in (vcfg.get("permissions") or []) if p]
        token = (vcfg.get("api_token") or "").strip()
        if user:
            perm_text = ", ".join(perms) if perms else tr("none")
            self.vndb_token_status.setText(
                tr("Linked account: @%s (permissions: %s)") % (user, perm_text))
        elif token:
            self.vndb_token_status.setText(tr("Token entered — click Verify to test permissions."))
        else:
            self.vndb_token_status.setText(tr("No VNDB token linked (optional)."))

    def _sync_vndb_fields(self, *_args):
        sync_on = self.vndb_sync_box.isChecked()
        for cb in self._sync_label_checks.values():
            cb.setEnabled(sync_on)
        self.vndb_auto_sync_box.setEnabled(sync_on)
        self.vndb_sync_now_btn.setEnabled(sync_on)

    def _verify_vndb_token(self):
        token = self.vndb_token_edit.text().strip()
        if not token:
            vcfg = self.window.config.setdefault("vndb", {})
            vcfg["api_token"] = ""
            vcfg["username"] = ""
            vcfg["user_id"] = ""
            vcfg["permissions"] = []
            self._refresh_token_status(vcfg)
            return
        self.vndb_verify_btn.setEnabled(False)
        self.vndb_verify_btn.setText(tr("Checking\u2026"))
        bridge = FetchSignals(self)

        def done(_unused, result):
            self.vndb_verify_btn.setEnabled(True)
            self.vndb_verify_btn.setText(tr("Verify"))
            if result and result.get("ok"):
                vcfg = self.window.config.setdefault("vndb", {})
                vcfg["api_token"] = token
                vcfg["username"] = result.get("username") or ""
                vcfg["user_id"] = result.get("id") or ""
                vcfg["permissions"] = list(result.get("permissions") or [])
                store.save_config(self.window.config)
                self._refresh_token_status(vcfg)
            else:
                err = (result or {}).get("error") or tr("Verification failed.")
                self.vndb_token_status.setText(err)
                QMessageBox.warning(self, tr("VNDB"), err)

        bridge.done.connect(done)
        self._verify_bridge = bridge

        def worker():
            from .vndb import verify_token
            bridge.done.emit(None, verify_token(token))

        threading.Thread(target=worker, daemon=True).start()

    def _sync_vndb_from_settings(self):
        self.save()
        self.window.library_page.sync_vndb_library(silent=False)

    # ------------------------------------------------------------ Presence
    def _build_presence(self):
        self.presence_tabs = QTabWidget()
        self.presence_tabs.setObjectName("sub")
        config = self.window.config
        self.fields = {}
        self.enabled = {}
        self.template_defaults = {}
        for status in ("Reading", "Paused", "Idle"):
            page, layout = self._page()
            template = config["templates"].get(status, DEFAULT_TEMPLATES[status])
            self.fields[status] = {}
            self.enabled[status] = {}
            for key, caption, help_text in (
                    ("name", "Title", "Top bold line on your Discord card (e.g. {title})."),
                    ("details", "Line 1", "Second line on the card (e.g. {developer} | {year})."),
                    ("state", "Line 2", "Third line on the card (e.g. {status} \u2022 Total {total_time}).")):
                head = QHBoxLayout()
                head.addWidget(QLabel(caption))
                head.addStretch(1)
                if key != "name":
                    box = QCheckBox("show")
                    box.setChecked(bool(template.get(key + "_enabled", True)))
                    box.toggled.connect(self._sync_enabled_fields)
                    head.addWidget(box)
                    self.enabled[status][key + "_enabled"] = box
                layout.addLayout(head)
                edit = QLineEdit(template.get(key, ""))
                layout.addWidget(edit)
                self.fields[status][key] = edit
                self._help(layout, help_text)
                try:
                    edit.textChanged.connect(self._sync_enabled_fields)
                except Exception:
                    pass
            reset = QPushButton("Reset \u201c%s\u201d to default" % status)
            reset.clicked.connect(lambda _c=False, s=status: self._reset_status(s))
            layout.addWidget(reset)
            layout.addStretch(1)
            self.presence_tabs.addTab(page, status)

        # ---- Advanced (images / button / timer / formats) ----
        page, layout = self._page()
        opts = config["presence"]
        layout.addWidget(QLabel("Large image"))
        large_row = QHBoxLayout()
        self.large_mode = NoWheelCombo()
        self.large_mode.addItems(["VNDB cover", "Custom"])
        self.large_mode.setSizeAdjustPolicy(QComboBox.AdjustToContents)
        self.large_mode.setMinimumWidth(
            _combo_width(self.large_mode, ("VNDB cover", "Custom")))
        self.large_mode.setCurrentIndex(0 if opts.get("large_image_mode", "vndb") == "vndb" else 1)
        large_row.addWidget(self.large_mode)
        self.custom_large = QLineEdit(opts.get("custom_large_image", ""))
        large_row.addWidget(self.custom_large, 1)
        layout.addLayout(large_row)
        self._help(layout, "Discord asset key or an https:// image URL.")
        layout.addWidget(QLabel("Large image hover text"))
        self.large_text = QLineEdit(opts.get("large_text", "{title}"))
        layout.addWidget(self.large_text)
        self._help(layout, tr("Displayed when hovering over the large image. Supports all "
                              "variables, such as {title} or {bangumi_rating}."))

        layout.addSpacing(8)
        layout.addWidget(QLabel("Small image"))
        small_row = QHBoxLayout()
        self.small_mode = NoWheelCombo()
        self.small_mode.addItems(["None", "Custom"])
        self.small_mode.setSizeAdjustPolicy(QComboBox.AdjustToContents)
        self.small_mode.setMinimumWidth(
            _combo_width(self.small_mode, ("None", "Custom")))
        self.small_mode.setCurrentIndex(1 if opts.get("small_image_mode") == "custom" else 0)
        small_row.addWidget(self.small_mode)
        self.custom_small = QLineEdit(opts.get("custom_small_image", ""))
        small_row.addWidget(self.custom_small, 1)
        layout.addLayout(small_row)
        layout.addWidget(QLabel("Small image hover text"))
        self.small_text = QLineEdit(opts.get("small_text", ""))
        layout.addWidget(self.small_text)
        self._help(layout, tr("Disabled while Small image is set to None. "
                              "Hover text supports all variables and can be previewed on the Detection page."))

        layout.addSpacing(8)
        self.show_timer = QCheckBox("Show the elapsed timer while Reading")
        self.show_timer.setChecked(bool(opts.get("show_timer", True)))
        layout.addWidget(self.show_timer)
        self.button_enabled = QCheckBox("Show a button under the presence")
        self.button_enabled.setChecked(bool(opts.get("button_enabled", True)))
        layout.addWidget(self.button_enabled)
        layout.addWidget(QLabel("Button label"))
        self.button_label = QLineEdit(opts.get("button_label", "View on VNDB"))
        layout.addWidget(self.button_label)
        layout.addWidget(QLabel("Button URL"))
        self.button_url = QLineEdit(opts.get("button_url", "https://vndb.org/{vndb}"))
        layout.addWidget(self.button_url)
        self._help(layout, tr("Shown as a clickable button at the bottom of your Discord card. "
                              "{vndb} is replaced with the VNDB ID (e.g. v2002)."))

        layout.addSpacing(8)
        layout.addWidget(QLabel(tr("Time formats")))
        self.session_fmt = QLineEdit(opts.get("session_time_format") or store.TIMEFORMAT)
        self.total_fmt = QLineEdit(opts.get("total_time_format") or store.TIMEFORMAT)
        layout.addWidget(QLabel(tr("Session time")))
        layout.addWidget(self.session_fmt)
        layout.addWidget(QLabel(tr("Total time")))
        layout.addWidget(self.total_fmt)
        presets = QHBoxLayout()
        for label, fmt in (("1h 23m 04s", store.TIMEFORMAT),
                           ("01:23:04", "{hh}:{mm}:{ss}"),
                           ("1:23:04 / 12:03", "{h:}{mm}:{ss}"),
                           ("1h 23m 4s", "{h}h {m}m {s}s"),
                           ("01h23m04s", "{hh}h{mm}m{ss}s")):
            chip = QPushButton(label)
            chip.clicked.connect(lambda _c=False, f=fmt: self._apply_format(f))
            presets.addWidget(chip)
        presets.addStretch(1)
        layout.addLayout(presets)
        self._help(layout, tr(
            "Tokens: {h} {m} {s} (no leading zero), {hh} {mm} {ss} (zero-padded), {h:} {mm}:{ss} (with colons).\n"
            "Conditionals: {h?}\u2026{/h} renders only if hours > 0; {!h}\u2026{/!h} only if hours == 0 (works for m and s too)."))

        layout.addSpacing(8)
        layout.addWidget(QLabel(tr("Variables available in every line")))
        self._help(layout,
                   "{title}  {romanized_title}  {developer}  {year}  {status}  "
                   "{session_time}  {total_time}  {rating_average}  {rating_weighted}  "
                   "{vndb_rank}  {vndb_popularity}  {bangumi_rating}  {bangumi_rank}  "
                   "{egs_median}  {egs_average}  {egs_rank}  {vndb_user_vote}  "
                   "{vndb_label}  {vndb}")
        reset = QPushButton("Reset presence settings to default")
        reset.clicked.connect(self._reset_presence)
        layout.addWidget(reset)
        layout.addStretch(1)
        self.presence_tabs.addTab(page, "Advanced")
        self.presence_tabs.addTab(self._build_variables(),
                                 tr("Variables"))

        wrapper = QWidget()
        wrapper_layout = QVBoxLayout(wrapper)
        wrapper_layout.setContentsMargins(0, 0, 0, 0)
        wrapper_layout.addWidget(self.presence_tabs)
        self.tabs.addTab(wrapper, tr("Presence"))

        self.large_mode.currentIndexChanged.connect(self._sync_enabled_fields)
        self.small_mode.currentIndexChanged.connect(self._sync_enabled_fields)
        self.button_enabled.toggled.connect(self._sync_enabled_fields)

    def _apply_format(self, fmt):
        self.session_fmt.setText(fmt)
        self.total_fmt.setText(fmt)

    def _sync_enabled_fields(self, *_args):
        custom_large = self.large_mode.currentIndex() == 1
        self.custom_large.setEnabled(custom_large)
        custom_small = self.small_mode.currentIndex() == 1
        self.custom_small.setEnabled(custom_small)
        self.small_text.setEnabled(custom_small)
        enabled = self.button_enabled.isChecked()
        self.button_label.setEnabled(enabled)
        self.button_url.setEnabled(enabled)
        for status, boxes in self.enabled.items():
            edits = self.fields[status]
            if "details_enabled" in boxes:
                edits["details"].setEnabled(boxes["details_enabled"].isChecked())
            if "state_enabled" in boxes:
                edits["state"].setEnabled(boxes["state_enabled"].isChecked())

    def _reset_status(self, status):
        default = DEFAULT_TEMPLATES[status]
        for key in ("name", "details", "state"):
            self.fields[status][key].setText(default.get(key, ""))
        for key in ("details_enabled", "state_enabled"):
            if key in self.enabled[status]:
                self.enabled[status][key].setChecked(bool(default.get(key, True)))
        self._sync_enabled_fields()

    def _reset_presence(self):
        opts = store.DEFAULT_PRESENCE
        self.large_mode.setCurrentIndex(0 if opts["large_image_mode"] == "vndb" else 1)
        self.custom_large.setText(opts["custom_large_image"])
        self.large_text.setText(opts["large_text"])
        self.small_mode.setCurrentIndex(1 if opts["small_image_mode"] == "custom" else 0)
        self.custom_small.setText(opts["custom_small_image"])
        self.small_text.setText(opts["small_text"])
        self.show_timer.setChecked(opts["show_timer"])
        self.button_enabled.setChecked(opts["button_enabled"])
        self.button_label.setText(opts["button_label"])
        self.button_url.setText(opts["button_url"])
        self._apply_format(store.TIMEFORMAT)
        self._sync_enabled_fields()

    # ------------------------------------------------------------ Launchers
    def _build_launchers(self):
        page = QWidget()
        self.launchers_tab = page
        launch_layout = QVBoxLayout(page)
        launch_layout.setContentsMargins(14, 14, 14, 14)
        self.launcher_list = QTableWidget(0, 1)
        self.launcher_list.setHorizontalHeaderLabels([tr("Launcher")])
        self.launcher_list.verticalHeader().setVisible(False)
        self.launcher_list.setSelectionBehavior(QTableWidget.SelectRows)
        self.launcher_list.setSelectionMode(QTableWidget.SingleSelection)
        self.launcher_list.setEditTriggers(QTableWidget.NoEditTriggers)
        stored = (self.window.config.get("ui") or {}).get("launcher_columns")
        for index, width in enumerate(stored or (420,)):
            self.launcher_list.setColumnWidth(index, int(width))
        self.launcher_list.horizontalHeader().setStretchLastSection(True)
        self.launcher_list.horizontalHeader().sectionResized.connect(
            self._remember_launcher_columns)
        self.launcher_list.doubleClicked.connect(lambda _i: self._edit_launcher())
        launch_layout.addWidget(self.launcher_list, 1)
        self._help(launch_layout, tr(
            "Configured launchers appear under the Start \u25be menu in the Library. "
            "Locale Emulator profiles are imported from LEConfig.xml next to LEProc.exe."))
        row_box = QHBoxLayout()
        add_menu = QPushButton("Add\u2026")
        from PySide6.QtWidgets import QMenu
        menu = QMenu(add_menu)
        menu.addAction(tr("Locale Emulator profiles\u2026"), self._add_le)
        menu.addAction(tr("GalFC\u2026"), self._add_galfc)
        menu.addAction(tr("Custom command\u2026"), self._add_custom)
        add_menu.setMenu(menu)
        edit = QPushButton("Edit\u2026")
        edit.clicked.connect(self._edit_launcher)
        remove = QPushButton("Remove")
        remove.clicked.connect(self._remove_launcher)
        row_box.addWidget(add_menu)
        row_box.addWidget(edit)
        row_box.addWidget(remove)
        row_box.addStretch(1)
        launch_layout.addLayout(row_box)
        self.tabs.addTab(page, tr("Launchers"))

    # ------------------------------------------------------------ Updates
    def _build_updates(self):
        page = QWidget()
        layout = QVBoxLayout(page)
        layout.setContentsMargins(14, 14, 14, 14)
        self.version_label = QLabel("%s %s" % (tr("Current version:"), APP_VERSION))
        layout.addWidget(self.version_label)
        self.auto_check = QCheckBox("Check for updates when the app starts")
        self.auto_check.setChecked(bool(self.window.config.get("auto_check", True)))
        layout.addWidget(self.auto_check)
        self.skip_label = QLabel("")
        self.skip_label.setObjectName("help")
        layout.addWidget(self.skip_label)
        row = QHBoxLayout()
        self.check_button = QPushButton(tr("Check now"))
        self.check_button.clicked.connect(lambda: self.check_updates())
        self.update_button = QPushButton("Update now")
        self.update_button.setToolTip(tr("Becomes available when a newer release exists"))
        self.update_button.setEnabled(False)
        self.update_button.clicked.connect(self.install_update)
        self.clear_skip_button = QPushButton("Clear skipped version")
        self.clear_skip_button.setToolTip(
            "You chose \u201cskip this version\u201d for a release. This forgets that, so "
            "you get told about it again.")
        self.clear_skip_button.clicked.connect(self.clear_skip)
        for button in (self.check_button, self.update_button, self.clear_skip_button):
            row.addWidget(button)
        row.addStretch(1)
        layout.addLayout(row)
        self.update_notes = QLabel("")
        self.update_notes.setObjectName("help")
        self.update_notes.setWordWrap(True)
        layout.addWidget(self.update_notes)
        self.update_progress = QProgressBar()
        self.update_progress.setRange(0, 100)
        self.update_progress.setValue(0)
        # no text inside the bar: grey-on-accent is unreadable in both themes and
        # the percentage is already in the label above it
        self.update_progress.setTextVisible(False)
        self.update_progress.setFixedHeight(16)
        self.update_progress.setMaximumWidth(420)
        self.update_progress.hide()
        layout.addWidget(self.update_progress)
        self._update_thread = None
        self._update_signals = None
        self._help(layout, "Updating replaces this .exe in place; games.json, "
                           "config.json and stats.db are kept.")
        layout.addStretch(1)
        self.tabs.addTab(page, tr("Updates"))
        self.tabs.addTab(self._build_screenshot(), tr("Screenshots"))
        self._refresh_skip_label()

    # ------------------------------------------------------------ data actions
    def _reload_data(self):
        window = self.window
        fresh = store.load_config()
        # update in place: window.config and app.config must stay the same object
        window.config.clear()
        window.config.update(fresh)
        window.app.config = window.config
        window.engine.games = store.load_games()
        window.engine.client_id = window.config.get("client_id", "")
        window.engine.templates = window.config.get("templates") or DEFAULT_TEMPLATES
        window.engine.opts = window.config.get("presence") or {}
        window.engine.rpc = None
        self.client_id.setText(window.config.get("client_id", ""))
        try:
            if window.app.stats:
                window.app.stats.close()
            window.app.stats = StatsStore(store.STATS_FILE)
            window.engine.stats = window.app.stats
            window.stats_page.refresh()
        except Exception:
            pass
        window.library_page.refresh()
        window.library_page.refresh_menu()
        self._reload_launchers()
        window.now_page.update_from_engine()
        self._refresh_data_label()
        summary = store.data_summary()
        QMessageBox.information(
            self, tr("Reload"),
            tr("Loaded %d game(s) and %d session(s).") % (summary["games"],
                                                      summary["sessions"]))

    def _import_legacy(self):
        from . import store as store_module
        imported = store_module.import_legacy()
        if imported:
            self._reload_data()
            return
        summary = store.data_summary()
        answer = QMessageBox.question(
            self, tr("Import 1.x data"),
            tr("Nothing was copied from the folder above.\n\n"
               "This folder already has %d game(s) and %d session(s), so it is probably "
               "already imported - press \u201cReload data\u201d if you just replaced the files.\n\n"
               "Pick the files manually instead?") % (summary["games"], summary["sessions"]))
        if answer == QMessageBox.Yes:
            self._choose_import_files()

    def _choose_import_files(self):
        from PySide6.QtWidgets import QFileDialog
        paths, _ = QFileDialog.getOpenFileNames(
            self, "Select 1.x data files", str(store.APP_DIR),
            "Hygger data (games.json config.json stats.db);;All files (*.*)")
        if not paths:
            return
        imported, skipped = [], []
        for path in paths:
            done = store.import_file(path)
            (imported if done else skipped).append(done or Path(path).name)
        if imported:
            self._reload_data()
        else:
            QMessageBox.warning(self, "Import",
                                "Nothing imported (those files already hold data).\n"
                                + "\n".join(skipped))

    def _open_folder(self):
        from PySide6.QtGui import QDesktopServices
        from PySide6.QtCore import QUrl
        QDesktopServices.openUrl(QUrl.fromLocalFile(str(store.APP_DIR)))

    # ------------------------------------------------------------ updates
    def retranslate(self):
        """Labels on this page that carry a value, not just a fixed string."""
        try:
            self.version_label.setText(
                "%s %s" % (tr("Current version:"), APP_VERSION))
        except Exception:
            pass
        for name in ("_refresh_data_label", "_refresh_skip_label",
                     "_refresh_update_notes"):
            method = getattr(self, name, None)
            if method is None:
                continue
            try:
                method()
            except Exception:
                pass

    def _refresh_skip_label(self):
        skipped = self.window.config.get("skip_version") or ""
        self.skip_label.setText(tr("Skipped version: %s")
                                % (skipped or tr("none")))
        self.clear_skip_button.setEnabled(bool(skipped))

    def clear_skip(self):
        self.window.config["skip_version"] = ""
        store.save_config(self.window.config)
        self._refresh_skip_label()

    def check_updates(self, silent=False):
        self.check_button.setEnabled(False)
        self.check_button.setText(tr("Checking\u2026"))
        self.window.check_updates(silent=silent, from_settings=True)

    def on_update_found(self, info):
        self.check_button.setEnabled(True)
        self.check_button.setText(tr("Check now"))
        if not info:
            self._update_notes_key = ("text", "Could not check for updates.")
            self.update_notes.setText(tr("Could not check for updates."))
            return
        if not info.get("version"):
            self._update_notes_key = ("text", "No releases found yet.")
            self.update_notes.setText(tr("No releases found yet."))
            return
        if updater.is_newer(info["version"], APP_VERSION):
            self.update_button.setEnabled(True)
            notes = (info.get("notes") or "")[:400]
            self._update_notes_key = ("available_full", (info["version"], notes))
            self._refresh_update_notes()
        else:
            self.update_button.setEnabled(False)
            self._update_notes_key = ("up_to_date", APP_VERSION)
            self.update_notes.setText((tr("You are up to date (%s).") % APP_VERSION))

    def install_update(self):
        info = getattr(self.window, "update_info", None)
        if not info:
            return
        asset = updater.pick_exe(info)
        if not asset:
            QMessageBox.warning(self, tr("Update"), tr("This release has no .exe asset."))
            return
        if not updater.can_self_update():
            QMessageBox.information(
                self, tr("Update"),
                tr("This build runs from source, so it cannot replace itself."))
            return
        if self._update_thread is not None:
            return                      # a download is already running
        self._update_signals = UpdateSignals(self)
        self._update_signals.progress.connect(self._on_update_progress)
        self._update_signals.finished.connect(self._on_update_done)
        self.update_button.setEnabled(False)
        self.check_button.setEnabled(False)
        self.clear_skip_button.setEnabled(False)
        self.update_progress.setRange(0, 0)      # busy until the first chunk
        self.update_progress.show()
        self.update_notes.setText(tr("Downloading the new version\u2026"))
        signals = self._update_signals

        def report(received, total):
            signals.progress.emit(int(received), int(total))

        def worker():
            try:
                ok, message, path = updater.download_update(asset, progress=report)
            except Exception as error:      # never leave the UI waiting
                ok, message, path = False, "Download failed: %s" % error, None
            signals.finished.emit(bool(ok), str(message), str(path or ""))

        self._update_thread = threading.Thread(target=worker, daemon=True)
        self._update_thread.start()

    def _on_update_progress(self, received, total):
        if total > 0:
            # a gzipped response can deliver more bytes than its Content-Length,
            # so hold at 99% until the download really finishes
            percent = max(0, min(99, received * 100 // total))
            self.update_progress.setRange(0, 100)
            self.update_progress.setValue(percent)
            self.update_notes.setText(
                tr("Downloading the new version\u2026 %d%%") % percent)
        else:
            self.update_progress.setRange(0, 0)
            self.update_notes.setText(
                tr("Downloading the new version\u2026 %.1f MB")
                % (received / (1024.0 * 1024.0)))

    def _on_update_done(self, ok, message, path=""):
        self._update_thread = None
        self.check_button.setEnabled(True)
        self.clear_skip_button.setEnabled(True)
        if not ok:
            self.update_progress.hide()
            self.update_button.setEnabled(True)
            self._refresh_skip_label()
            self._update_notes_key = ("text", "Could not install the update.")
            self.update_notes.setText(tr("Could not install the update."))
            QMessageBox.warning(self, "Update", message)
            return
        self.update_progress.setRange(0, 100)
        self.update_progress.setValue(100)
        # the swap runs from the shutdown path, so "later" is a real option:
        # the .bat only starts once the app is on its way out
        window = self.window
        window.app.pending_update = path
        version = (getattr(window, "update_info", None) or {}).get("version") or ""
        box = QMessageBox(self)
        box.setWindowTitle(tr("Update ready"))
        box.setIcon(QMessageBox.Question)
        box.setText(tr("Version %s has been downloaded.") % version
                    if version else tr("The new version has been downloaded."))
        box.setInformativeText(
            tr("Restart now to install it, or choose Later and it is installed "
               "the next time you close Hygger Presence."))
        restart = box.addButton(tr("Restart now"), QMessageBox.AcceptRole)
        later = box.addButton(tr("Later"), QMessageBox.RejectRole)
        box.setDefaultButton(later)
        box.exec()
        if box.clickedButton() is restart:
            self.update_notes.setText(tr("Restarting to finish the update\u2026"))
            QTimer.singleShot(150, window._quit)
            return
        self._update_notes_key = (
            "text", "The update will be installed when you close Hygger Presence.")
        self.update_notes.setText(
            tr("The update will be installed when you close Hygger Presence."))
        window.show_update_hint(tr("Update %s ready") % version if version
                                else tr("An update is ready"))
        # the window may well be in the tray at this point: put a dot on the
        # tray icon so the waiting update cannot be missed
        window.set_tray_badge(True, tr("Update %s ready") % version if version
                             else tr("An update is ready"))

    # ------------------------------------------------------------ launchers
    def _reload_launchers(self):
        launchers = self.window.config.get("launchers") or []
        self.launcher_list.setRowCount(len(launchers))
        for row, launcher in enumerate(launchers):
            name_item = QTableWidgetItem(launcher.get("name", ""))
            detail = (launcher.get("le_path") or launcher.get("galfc_path")
                      or launcher.get("command") or "")
            name_item.setToolTip("%s\n%s\n%s" % (launcher.get("name", ""),
                                                  (launcher.get("type") or "").upper(),
                                                  detail))
            self.launcher_list.setItem(row, 0, name_item)

    def _commit_launchers(self):
        self._reload_launchers()
        self.window.library_page.refresh_menu()

    def _selected_launcher(self):
        rows = self.launcher_list.selectionModel().selectedRows()
        if not rows:
            return None, None
        index = rows[0].row()
        launchers = self.window.config.get("launchers") or []
        if 0 <= index < len(launchers):
            return index, launchers[index]
        return None, None

    def _add_le(self):
        dialog = LeProfilesDialog(self, self.window.config.get("launchers") or [])
        if not dialog.exec():
            return
        added = 0
        for name, guid, le_path in dialog.selection():
            if any(l.get("guid") == guid
                   for l in self.window.config.get("launchers") or []):
                continue
            self.window.config.setdefault("launchers", []).append(
                {"name": "LE \u2013 %s" % name, "type": "le", "le_path": le_path,
                 "guid": guid})
            added += 1
        if added:
            self._commit_launchers()
        else:
            QMessageBox.information(self, "Launchers",
                                    tr("Those profiles are already added."))

    def _add_galfc(self):
        if any(l.get("type") == "galfc" for l in self.window.config.get("launchers") or []):
            QMessageBox.information(
                self, "Launchers",
                "GalFC can only be added once. Select the existing one and use Edit\u2026")
            return
        dialog = LauncherDialog(self, None, "galfc")
        if dialog.exec():
            self.window.config.setdefault("launchers", []).append(dialog.launcher)
            self._commit_launchers()

    def _add_custom(self):
        dialog = LauncherDialog(self, None, "custom")
        if dialog.exec():
            self.window.config.setdefault("launchers", []).append(dialog.launcher)
            self._commit_launchers()

    def _edit_launcher(self):
        index, launcher = self._selected_launcher()
        if launcher is None:
            QMessageBox.information(self, "Launchers", "Select a launcher first.")
            return
        dialog = LauncherDialog(self, launcher, launcher.get("type", "custom"))
        if dialog.exec():
            self._commit_launchers()

    def _remove_launcher(self):
        index, launcher = self._selected_launcher()
        if launcher is None:
            QMessageBox.information(self, "Launchers", "Select a launcher first.")
            return
        if QMessageBox.question(
                self, tr("Remove launcher"),
                'Remove \u201c%s\u201d from the Start menu?' % launcher.get("name", "")) \
                != QMessageBox.Yes:
            return
        self.window.config["launchers"].pop(index)
        self._commit_launchers()

    def _remember_launcher_columns(self, *_args):
        ui = self.window.config.setdefault("ui", {})
        ui["launcher_columns"] = [self.launcher_list.columnWidth(i) for i in range(1)]

    def save_state(self):
        self._remember_launcher_columns()

    # ------------------------------------------------------------ save
    def save(self):
        window = self.window
        config = window.config
        config["client_id"] = self.client_id.text().strip()
        config["debug_log"] = bool(self.debug_box.isChecked())
        config["close_to_tray"] = bool(self.close_tray.isChecked())
        config["idle_seconds"] = int(self.idle_seconds.value())
        config["auto_check"] = bool(self.auto_check.isChecked())
        config["auto_fetch_vndb"] = bool(self.auto_fetch_box.isChecked())
        vcfg = dict(config.get("vndb") or {})
        new_token = self.vndb_token_edit.text().strip()
        if new_token != (vcfg.get("api_token") or "").strip():
            vcfg["username"] = ""
            vcfg["user_id"] = ""
            vcfg["permissions"] = []
        vcfg["api_token"] = new_token
        vcfg["enable_search"] = bool(self.vndb_search_box.isChecked())
        vcfg["enable_list_sync"] = bool(self.vndb_sync_box.isChecked())
        vcfg["sync_labels"] = [lid for lid, cb in self._sync_label_checks.items()
                               if cb.isChecked()]
        vcfg["auto_sync_on_start"] = bool(self.vndb_auto_sync_box.isChecked())
        vcfg["auto_mark_playing"] = bool(self.vndb_mark_playing_box.isChecked())
        config["vndb"] = vcfg
        config["ratings"] = {
            "fetch_vndb_rank": bool(self.rate_vndb_rank_box.isChecked()),
            "fetch_bangumi": bool(self.rate_bangumi_box.isChecked()),
            "fetch_erogamescape": bool(self.rate_egs_box.isChecked()),
        }
        self._refresh_token_status(vcfg)
        config["templates"] = {
            status: dict(
                {key: edit.text() for key, edit in self.fields[status].items()},
                **{key: bool(box.isChecked())
                   for key, box in self.enabled[status].items()})
            for status in self.fields}
        config["presence"] = {
            "large_image_mode": "vndb" if self.large_mode.currentIndex() == 0 else "custom",
            "custom_large_image": self.custom_large.text().strip(),
            "large_text": self.large_text.text(),
            "small_image_mode": "custom" if self.small_mode.currentIndex() == 1 else "none",
            "custom_small_image": self.custom_small.text().strip(),
            "small_text": self.small_text.text(),
            "show_timer": bool(self.show_timer.isChecked()),
            "button_enabled": bool(self.button_enabled.isChecked()),
            "button_label": self.button_label.text().strip() or "View on VNDB",
            "button_url": self.button_url.text().strip() or "https://vndb.org/{vndb}",
            "session_time_format": self.session_fmt.text().strip() or store.TIMEFORMAT,
            "total_time_format": self.total_fmt.text().strip() or store.TIMEFORMAT,
        }
        store.save_config(config)
        debug_log("settings saved: large=%r (%s) small=%r (%s) theme=%r"
                  % (config["presence"].get("custom_large_image"),
                     config["presence"].get("large_image_mode"),
                     config["presence"].get("custom_small_image"),
                     config["presence"].get("small_image_mode"),
                     config.get("theme")))
        engine = window.engine
        engine.client_id = config["client_id"]
        engine.templates = config["templates"]
        engine.opts = config["presence"]
        # do NOT touch the live Discord connection here: an in-flight call that is
        # abandoned leaves an orphan socket behind and every later call times out.
        # The supervisor pushes the new templates on its next keepalive.
        engine.set_idle_seconds(config["idle_seconds"])
        engine.wake_for_new_settings()
        try:
            self.window.library_page._apply_view(
                config["ui"].get("library_view", "list"))
            self.window.library_page.refresh_menu()
            self.window.library_page.update_vndb_controls()
            self.window.library_page.refresh()
        except Exception:
            pass
        from .core import set_debug_enabled
        set_debug_enabled(bool(config["debug_log"]))
        if bool(self.start_windows.isChecked()) != store.startup_enabled():
            ok = store.set_startup(bool(self.start_windows.isChecked()))
            import sys as _sys
            if ok and self.start_windows.isChecked():
                # remember what the .lnk points at, so a later launch can tell
                # whether the shortcut went stale without asking COM every time
                target = (Path(_sys.executable).resolve()
                          if getattr(_sys, "frozen", False)
                          else Path(_sys.argv[0]).resolve())
                config["startup_exe"] = str(target)
                store.save_config(config)
            elif not ok:
                self.start_windows.setChecked(store.startup_enabled())
                QMessageBox.warning(
                    self, tr("Start with Windows"),
                    tr("Windows did not accept the Startup shortcut. Try again, "
                       "or add Hygger Presence to shell:startup yourself."))
        self._refresh_startup_label()
        self._refresh_data_label()
        self._flash_saved()


class HotkeyDialog(QDialog):
    """Capture one key combination, with live feedback for every key pressed."""

    MODIFIERS = {}

    def __init__(self, parent, current=""):
        super().__init__(parent)
        HotkeyDialog.MODIFIERS = {Qt.Key_Control: "Ctrl", Qt.Key_Alt: "Alt",
                                  Qt.Key_Shift: "Shift", Qt.Key_Meta: "Win"}
        self.spec = (current or "").strip()
        # Start empty on purpose: the old combination is not a useful starting
        # point when the point of opening this is to change it.
        self._candidate = ""
        self._held = []
        self.setWindowTitle(tr("Screenshot hotkey"))
        self.setMinimumWidth(440)

        layout = QVBoxLayout(self)
        layout.setContentsMargins(18, 18, 18, 14)
        layout.setSpacing(10)

        self.value = QLabel("")
        self.value.setObjectName("h2")
        self.value.setAlignment(Qt.AlignCenter)
        self.value.setMinimumHeight(54)
        layout.addWidget(self.value)

        self.pills = QHBoxLayout()
        self.pills.setSpacing(6)
        layout.addLayout(self.pills)

        hint = QLabel(tr("Press the combination, then Save. Escape removes the "
                         "hotkey, Cancel keeps the old one."))
        hint.setObjectName("help")
        hint.setWordWrap(True)
        layout.addWidget(hint)
        self.warn = QLabel("")
        self.warn.setObjectName("help")
        self.warn.setWordWrap(True)
        layout.addWidget(self.warn)
        layout.addStretch(1)

        buttons = QHBoxLayout()
        clear = QPushButton(tr("Clear"))
        clear.clicked.connect(self._clear)
        cancel = QPushButton(tr("Cancel"))
        cancel.clicked.connect(self.reject)
        self.save_button = QPushButton(tr("Save"))
        self.save_button.setObjectName("primary")
        self.save_button.clicked.connect(self._accept)
        buttons.addWidget(clear)
        buttons.addStretch(1)
        buttons.addWidget(cancel)
        buttons.addWidget(self.save_button)
        layout.addLayout(buttons)
        self._refresh()

    def showEvent(self, event):
        super().showEvent(event)
        self.activateWindow()
        self.setFocus(Qt.OtherFocusReason)

    def _refresh(self):
        self.value.setText(self._candidate or tr("Not set"))
        self.save_button.setEnabled(bool(self._candidate))
        while self.pills.count():
            item = self.pills.takeAt(0)
            widget = item.widget()
            if widget is not None:
                widget.deleteLater()
        labels = list(self._held)
        if self._candidate:
            labels.append(self._candidate)
        for text in labels:
            pill = QLabel(text)
            pill.setObjectName("pill")
            self.pills.addWidget(pill)
        self.pills.addStretch(1)
        self.warn.setText("")
        if self._candidate and "+" not in self._candidate:
            self.warn.setText(
                tr("Without Ctrl, Alt or Shift this key also fires while you type "
                   "in the game: every press takes a screenshot."))

    def _clear(self):
        self._candidate = ""
        self._held = []
        self._refresh()

    def _accept(self):
        if not self._candidate:
            return
        self.spec = self._candidate
        self.accept()

    def keyPressEvent(self, event):
        key = event.key()
        if key == Qt.Key_Escape:
            # Escape means "no hotkey": the old combination is dropped.
            self.spec = ""
            self._candidate = ""
            self.accept()
            return
        if key in (Qt.Key_Return, Qt.Key_Enter):
            self._accept()
            return
        if key == Qt.Key_Backspace:
            return
        name = self.MODIFIERS.get(key)
        if name:
            if name not in self._held:
                self._held.append(name)
                self._refresh()
            return
        parsed = from_qt(key, event.modifiers())
        if parsed is None:
            return
        self._candidate = describe(parsed[0], parsed[1])
        self._held = []
        self._refresh()

    def keyReleaseEvent(self, event):
        name = self.MODIFIERS.get(event.key())
        if name and name in self._held:
            self._held.remove(name)
            self._refresh()
        super().keyReleaseEvent(event)


# ------------------------------------------------------------------ routes
def parse_route_time(text):
    """Read a typed duration exactly like the library's Total time field.

    '727' is 727 seconds (12m 07s), '12:07' is 12m 07s, '1:02:05' is 1h 02m 05s
    and units work too ('1h 30m', '90m', '45s'). Returns None for empty text so
    callers can tell "nothing typed" from "zero".
    """
    from .core import parse_time_input
    if not (text or "").strip():
        return None
    return float(parse_time_input(text))


def _polish(widget):
    """Re-run the style sheet rules after a dynamic property changed."""
    widget.style().unpolish(widget)
    widget.style().polish(widget)
    widget.update()


# The routes table is built from fixed-width columns, not a QTableWidget: the
# header, the rows and the total line have to line up with each other, so every
# width lives here once.
ROUTES_GRIP_W = 16       # the handle a route is dragged by
ROUTES_ORDER_W = 40      # the number the player types to tell routes apart
ROUTES_CAT_W = 96        # the category a route is filed under
ROUTES_TIME_W = 100      # the two time columns leave the name room to read
ROUTES_COUNT_W = 18      # the count-this-route switch
ROUTES_BIN_W = 28
ROUTES_GAP = 6
# Everything to the right of the accumulative column, gaps included. The header
# and the total line park a spacer this wide so their captions stay on top of
# the fields they name.
ROUTES_TAIL = ROUTES_GAP + ROUTES_COUNT_W + ROUTES_GAP + ROUTES_BIN_W

# The combo entry that creates a category instead of picking one. A NUL byte
# cannot be typed into a category name, so this never clashes with a real one.
NEW_CATEGORY = "\u0000new-category"


class RouteGrip(QWidget):
    """The handle in front of a route: pressing it drags the whole row."""

    def __init__(self, row):
        super().__init__(row)
        self.row = row
        self.setObjectName("routegrip")
        self.setFixedWidth(ROUTES_GRIP_W)
        self.setMinimumHeight(30)
        self.setCursor(Qt.OpenHandCursor)
        self.setToolTip(tr("Drag this route to move it. Dropping it on another "
                           "category files it under that category."))

    def paintEvent(self, event):
        painter = QPainter(self)
        painter.setRenderHint(QPainter.Antialiasing, True)
        hover = self.underMouse()
        color = QColor(self.palette().color(QPalette.WindowText))
        color.setAlpha(190 if hover else 125)
        pen = QPen(color)
        pen.setWidth(2)
        pen.setCapStyle(Qt.RoundCap)
        painter.setPen(pen)
        middle = self.width() / 2.0
        center = self.height() / 2.0
        for step in (-6.0, -2.0, 2.0, 6.0):
            painter.drawLine(QPointF(middle - 4.0, center + step),
                             QPointF(middle + 4.0, center + step))
        painter.end()

    def enterEvent(self, event):
        self.update()
        super().enterEvent(event)

    def leaveEvent(self, event):
        self.update()
        super().leaveEvent(event)

    def mousePressEvent(self, event):
        if event.button() == Qt.LeftButton:
            self.row.begin_drag(event.globalPosition().toPoint())
            event.accept()
            return
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event):
        if event.buttons() & Qt.LeftButton:
            self.row.drag_to(event.globalPosition().toPoint())
        event.accept()

    def mouseReleaseEvent(self, event):
        if event.button() == Qt.LeftButton:
            self.row.end_drag()
        event.accept()


class _RouteCombo(QComboBox):
    """A category picker that never changes from the mouse wheel.

    A closed combo sits in the middle of the list, so scrolling the page used to
    land on one and quietly refile the route under the pointer - and the combo
    also took the keyboard on a wheel pass (Qt's WheelFocus), which kept the
    next wheel working on it. The wheel is ignored here and scrolls the page
    instead; the category is picked by clicking the combo and choosing, or with
    the arrow keys once it was clicked.
    """

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setFocusPolicy(Qt.StrongFocus)

    def wheelEvent(self, event):
        event.ignore()


class RouteRow(QFrame):
    """One route: grip, read order, name, category, the two times and switches."""

    def __init__(self, editor, name="", seconds=0.0, acc=0.0, order=1,
                 count=True, category=""):
        super().__init__()
        from .core import format_time
        self.editor = editor
        self.original = name
        self.category = category or ""
        self._last_edited = "route"
        self.setObjectName("routerow")
        row = QHBoxLayout(self)
        row.setContentsMargins(0, 0, 0, 0)
        row.setSpacing(ROUTES_GAP)
        self.grip = RouteGrip(self)
        # the read order is the player's own label: it is stored as typed and
        # never moves the row, so a number can be edited without the list jumping
        self.order_field = QLineEdit(str(order))
        self.order_field.setObjectName("routeorder")
        self.order_field.setFixedWidth(ROUTES_ORDER_W)
        self.order_field.setMinimumHeight(30)
        self.order_field.setMaxLength(4)
        self.order_field.setAlignment(Qt.AlignCenter)
        self.order_field.setValidator(QIntValidator(1, 9999, self))
        self.order_field.setToolTip(tr("Read order. The accumulative time follows "
                                       "this number, not the position in the list."))
        self.name_field = QLineEdit(name)
        self.name_field.setPlaceholderText(tr("Route name"))
        self.name_field.setMinimumHeight(30)
        # a combo, not a text field: a category is created once and then picked,
        # so a typo cannot quietly split one category in two
        self.cat_box = _RouteCombo()
        self.cat_box.setObjectName("routecat")
        self.cat_box.setFixedWidth(ROUTES_CAT_W)
        self.cat_box.setMinimumHeight(30)
        self.cat_box.setMaxVisibleItems(16)
        self.cat_box.setToolTip(tr("The category this route is filed under. Pick "
                                   "\u201c%s\u201d to make a new one.")
                                % tr("New category\u2026"))
        self.route_field = QLineEdit(format_time(seconds) if seconds else "")
        self.route_field.setObjectName("routetime")
        self.route_field.setFixedWidth(ROUTES_TIME_W)
        self.route_field.setMinimumHeight(30)
        self.route_field.setPlaceholderText(tr("0s"))
        self.route_field.setToolTip(tr("Time spent in this route. Type 1h 20m, "
                                       "80:30 or 4830"))
        self.route_field.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        self.acc_field = QLineEdit(format_time(acc) if acc else "")
        self.acc_field.setObjectName("routetime")
        self.acc_field.setFixedWidth(ROUTES_TIME_W)
        self.acc_field.setMinimumHeight(30)
        self.acc_field.setPlaceholderText(tr("0s"))
        self.acc_field.setToolTip(tr("Playtime reached when this route ends. It is "
                                     "rebuilt from the routes that count."))
        self.acc_field.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        self.count_box = QCheckBox()
        self.count_box.setChecked(bool(count))
        self.count_box.setFixedWidth(ROUTES_COUNT_W)
        self.count_box.setToolTip(tr("Count this route's time in the accumulative "
                                     "column and in the total"))
        self.bin_button = QToolButton()
        self.bin_button.setObjectName("bin")
        self.bin_button.setIcon(QIcon(trash_pixmap()))
        self.bin_button.setIconSize(QSize(16, 16))
        self.bin_button.setToolTip(tr("Remove this route"))
        self.bin_button.setCursor(Qt.PointingHandCursor)
        self.bin_button.setFixedSize(ROUTES_BIN_W, 30)
        row.addWidget(self.grip)
        row.addWidget(self.order_field)
        row.addWidget(self.name_field, 1)
        row.addWidget(self.cat_box)
        row.addWidget(self.route_field)
        row.addWidget(self.acc_field)
        row.addWidget(self.count_box, 0, Qt.AlignCenter)
        row.addWidget(self.bin_button)
        self.route_field.textEdited.connect(lambda *_: self._mark("route"))
        self.acc_field.textEdited.connect(lambda *_: self._mark("acc"))
        for field in (self.name_field, self.route_field, self.acc_field):
            field.editingFinished.connect(lambda row=self: editor.commit_row(row))
        self.order_field.editingFinished.connect(lambda row=self: editor.commit_order(row))
        self.cat_box.activated.connect(lambda index, row=self: editor.pick_category(row, index))
        self.count_box.toggled.connect(lambda state, row=self: editor.set_count(row, state))
        self.bin_button.clicked.connect(lambda: editor.remove_row(self))

    def _mark(self, which):
        self._last_edited = which

    # ------------------------------------------------------------- dragging
    def begin_drag(self, position):
        self.editor.begin_drag(self, position)

    def drag_to(self, position):
        self.editor.drag_to(position)

    def end_drag(self):
        self.editor.end_drag()

    # ---------------------------------------------------------------- state
    def set_times(self, seconds, acc):
        from .core import format_time
        if not self.route_field.hasFocus():
            self.route_field.setText(format_time(seconds) if seconds else "")
        if not self.acc_field.hasFocus():
            self.acc_field.setText(format_time(acc) if acc else "")

    def set_counted(self, count):
        blocked = self.count_box.blockSignals(True)
        self.count_box.setChecked(bool(count))
        self.count_box.blockSignals(blocked)

    def set_order(self, order):
        if not self.order_field.hasFocus():
            self.order_field.setText(str(order))

    def set_category_display(self, category):
        index = self.cat_box.findData(category or "")
        if index < 0:
            self.editor.fill_categories(force=True)
            index = self.cat_box.findData(category or "")
        blocked = self.cat_box.blockSignals(True)
        self.cat_box.setCurrentIndex(max(index, 0))
        self.cat_box.blockSignals(blocked)

    def reset_category_items(self, categories):
        """Rebuild the list of categories, keeping the one this row shows."""
        blocked = self.cat_box.blockSignals(True)
        self.cat_box.clear()
        self.cat_box.addItem(tr("No category"), "")
        for name in categories:
            self.cat_box.addItem(name, name)
        self.cat_box.addItem(tr("New category\u2026"), NEW_CATEGORY)
        self.cat_box.blockSignals(blocked)
        self.set_category_display(self.category)


class GroupHead(QWidget):
    """The caption of a category: it sums the group and drags the whole group."""

    def __init__(self, editor, category):
        super().__init__(editor.body)
        self.editor = editor
        self.category = category
        self.setObjectName("routegroup")
        self.setCursor(Qt.OpenHandCursor)
        self.setToolTip(tr("Drag this heading to move the whole category."))
        self._press = None
        line = QHBoxLayout(self)
        line.setContentsMargins(0, 6, 0, 0)
        line.setSpacing(ROUTES_GAP)
        # start under the route names, so the caption reads as their heading
        line.addSpacing(ROUTES_GRIP_W + ROUTES_GAP + ROUTES_ORDER_W + ROUTES_GAP)
        self.label = QLabel(category or tr("No category"))
        self.label.setObjectName("caps")
        self.value = QLabel("")
        self.value.setObjectName("sub")
        self.value.setAlignment(Qt.AlignLeft | Qt.AlignVCenter)
        self.value.setToolTip(tr("The routes of this category added up"))
        line.addWidget(self.label, 0)
        line.addWidget(self.value, 0)
        line.addStretch(1)
        line.addSpacing(ROUTES_TAIL)

    def mousePressEvent(self, event):
        if event.button() == Qt.LeftButton:
            self._press = event.globalPosition().toPoint()
            self.editor.begin_group_drag(self.category, self._press)
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event):
        if self._press is not None:
            self.editor.drag_group_to(event.globalPosition().toPoint())
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event):
        if self._press is not None:
            self._press = None
            self.editor.end_group_drag()
        super().mouseReleaseEvent(event)


class RoutesEditor(QWidget):
    """Routes of one game: the time in the route and the total so far.

    Typing either number fills the other in: the route time is what remains
    after the route read before it, the accumulative time is the playtime
    reached when the route ends. Times are typed by hand and saved on
    focus-out; the app never guesses where a chapter ends and nothing here
    touches the session clock, statistics or Discord.

    The accumulative column walks the routes in read order: sorted by the
    numbers the player typed, the position in the list only breaking a tie
    between two routes that share a number. The numbers are stored exactly as
    typed and no route is ever renumbered, and the list is never re-sorted
    behind the player's back either: it stays the order they dragged it into.
    Two routes may share one number, which is how two branches read at the same
    time are marked; the number is then drawn in red so it never looks like a
    mistake that was silently fixed. The count switch takes a route out of the
    accumulative column and out of the total without deleting it.

    Rows are dragged by their grip. Dropping a row on the middle of another
    route files it where that route sits, so it takes over that route's
    category; dropping it at the bottom of a block keeps that block's category;
    dragging a block's heading moves the whole block.
    """

    def __init__(self, parent, engine, game, on_change=None):
        super().__init__(parent)
        self.engine = engine
        self.game = game
        self.on_change = on_change
        self.rows = []
        self._order = []          # ("head", category) / ("row", widget), top to bottom
        self._heads = {}          # category -> caption widget
        self._head_values = {}    # category -> the label holding its sum
        self._cat_list = []
        self._signature = None
        self._updating = False
        self._removing = False
        self._drag = None
        self._group_drag = None
        self._message = ""

        layout = QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(6)

        # one line for the whole editor: the section name and both column
        # captions, so the card does not grow a second header row
        self.head = QWidget()
        self.head.setObjectName("routeshead")
        head = QHBoxLayout(self.head)
        head.setContentsMargins(0, 0, 0, 2)
        head.setSpacing(ROUTES_GAP)
        self.order_head = QLabel(tr("ORDER"))
        self.order_head.setObjectName("caps")
        self.order_head.setFixedWidth(ROUTES_ORDER_W)
        self.order_head.setAlignment(Qt.AlignCenter)
        self.order_head.setToolTip(tr("Read order \u2013 the accumulative time "
                                      "follows this number, not the position "
                                      "in the list."))
        title = QLabel(tr("ROUTES"))
        title.setObjectName("caps")
        self.cat_head = QLabel(tr("CATEGORY"))
        self.cat_head.setObjectName("caps")
        self.cat_head.setFixedWidth(ROUTES_CAT_W)
        self.cat_head.setAlignment(Qt.AlignLeft | Qt.AlignVCenter)
        self.route_head = QLabel(tr("ROUTE TIME"))
        self.route_head.setObjectName("caps")
        self.route_head.setFixedWidth(ROUTES_TIME_W)
        self.route_head.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        self.acc_head = QLabel(tr("ACCUMULATIVE"))
        self.acc_head.setObjectName("caps")
        self.acc_head.setFixedWidth(ROUTES_TIME_W)
        self.acc_head.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        head.addSpacing(ROUTES_GRIP_W + ROUTES_GAP)
        head.addWidget(self.order_head)
        head.addWidget(title, 1)
        head.addWidget(self.cat_head)
        head.addWidget(self.route_head)
        head.addWidget(self.acc_head)
        # addSpacing is a spacer, not an item: it carries the whole tail
        head.addSpacing(ROUTES_TAIL)
        layout.addWidget(self.head)

        # the rows live in their own widget: a reorder can then lift them all out
        # of the layout and put them back in one go, and a widget that is parked
        # here can never be left floating on top of another row
        self.body = QWidget()
        self.body.setObjectName("routesbody")
        self.rows_box = QVBoxLayout(self.body)
        self.rows_box.setContentsMargins(0, 0, 0, 0)
        self.rows_box.setSpacing(6)
        self.rows_box.setAlignment(Qt.AlignTop)
        layout.addWidget(self.body)

        # the total is a plain line of text under the rows, not another box, and
        # it carries the + as well: one row for both keeps the card short and
        # puts the button right where the next route is going to appear
        self.total_row = QWidget()
        self.total_row.setObjectName("routestotal")
        total_line = QHBoxLayout(self.total_row)
        total_line.setContentsMargins(0, 8, 0, 0)
        total_line.setSpacing(ROUTES_GAP)
        self.add_button = QToolButton()
        self.add_button.setObjectName("add")
        self.add_button.setText("+")
        self.add_button.setToolTip(tr("Add a route"))
        self.add_button.setCursor(Qt.PointingHandCursor)
        self.add_button.setFixedSize(32, 30)
        self.add_button.clicked.connect(self.add_row)
        total_line.addWidget(self.add_button, 0, Qt.AlignLeft)
        total_line.addStretch(1)
        self.total_caps = QLabel(tr("TOTAL"))
        self.total_caps.setObjectName("caps")
        total_line.addWidget(self.total_caps)
        self.total_value = QLabel("")
        self.total_value.setObjectName("totalvalue")
        self.total_value.setFixedWidth(ROUTES_TIME_W)
        self.total_value.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        total_line.addWidget(self.total_value)
        total_line.addSpacing(ROUTES_TAIL)
        layout.addWidget(self.total_row)

        # the message shares the action row, so a hint or an error no longer
        # adds a line of its own under the button
        self.hint = QLabel("")
        self.hint.setObjectName("help")
        self.hint.setWordWrap(True)
        self.hint.setAlignment(Qt.AlignLeft | Qt.AlignVCenter)

        actions = QHBoxLayout()
        actions.setSpacing(8)
        # the message takes the free width, so it stays on one line; the button
        # keeps its natural size instead of stretching across an empty card
        actions.addWidget(self.hint, 1)
        self.set_button = QPushButton(tr("Set current time"))
        # the same blue as the Start button in the library
        self.set_button.setObjectName("primary")
        self.set_button.setSizePolicy(QSizePolicy.Fixed, QSizePolicy.Fixed)
        self.set_button.setCursor(Qt.PointingHandCursor)
        self.set_button.setToolTip(tr("Use the playtime the app has recorded so far"))
        self.set_button.clicked.connect(self.set_current)
        actions.addWidget(self.set_button, 0)
        layout.addLayout(actions)
        # everything stays at the top; the card grows with its rows instead of
        # leaving the + stranded at the bottom of an empty box
        layout.addStretch(1)

        self.refresh(force=True)

    # ---------------------------------------------------------------- data
    def set_game(self, game):
        if game is not self.game:
            self.game = game
            self.refresh(force=True)
        else:
            self.refresh()

    def _entries(self):
        """The stored routes, in stored (read) order, with the total so far."""
        return self.engine.routes(self.game) if self.game else []

    @staticmethod
    def _display(entries):
        """The rows grouped by category, in the order the first one appears."""
        groups = []
        seen = {}
        for entry in entries:
            index = seen.get(entry["category"])
            if index is None:
                seen[entry["category"]] = len(groups)
                groups.append((entry["category"], [entry]))
            else:
                groups[index][1].append(entry)
        return groups

    @staticmethod
    def _with_headers(groups):
        # a card that has never been categorised keeps the plain 2.3.4 look
        return len(groups) > 1 or any(name for name, _ in groups)

    def _collect(self):
        """The stored routes in read order, with what the widgets show now.

        The list the game keeps is the order the routes are drawn in, block by
        block and the way the player dragged them: that is what the VNDB note
        follows. The accumulative column does not ride on it - it is sorted by
        the read order numbers, and only a tie falls back on this position. The
        numbers are read off the widgets here.
        """
        by_name = {row.original: row for row in self.rows if row.original}
        entries = []
        for entry in self._entries():
            item = dict(entry)
            row = by_name.get(entry["name"])
            if row is not None:
                item["category"] = row.category
                item["count"] = row.count_box.isChecked()
                try:
                    order = int((row.order_field.text() or "").strip())
                except (TypeError, ValueError):
                    order = 0
                if order > 0:
                    item["order"] = order
            entries.append(item)
        return entries

    def _lookup(self, row, entries):
        """(index, entry) of the route a row stands for, matched by its name."""
        if row.original:
            for index, entry in enumerate(entries):
                if entry["name"] == row.original:
                    return index, entry
        return None, None

    @staticmethod
    def _next_order(entries):
        return (max(entry["order"] for entry in entries) + 1) if entries else 1

    def _editing(self):
        """True while a field of this editor holds the keyboard."""
        focused = QApplication.focusWidget()
        for row in self.rows:
            if focused in (row.name_field, row.route_field, row.acc_field,
                           row.order_field):
                return True
        return False

    # -------------------------------------------------------------- refresh
    def refresh(self, force=False):
        if self._updating:
            return
        if not force and self._editing():
            return
        try:
            self._refresh(force)
        except RuntimeError:
            # a field still had focus while its page was being torn down (the
            # dialog closes right after typing); the widgets are already gone
            return

    def _refresh(self, force=False):
        entries = self._entries()
        signature = [(entry["name"], entry["category"]) for entry in entries]
        if force or signature != self._signature or len(entries) != len(self.rows):
            self._build(entries)
            self._signature = signature
        self.fill_categories()
        self._sync_values(entries)
        self._sync_heads(entries)
        self._sync_footer(entries)

    # ---------------------------------------------------------------- build
    def _build(self, entries):
        """Lay the stored list out again, reusing the rows that are still here.

        Rows are never destroyed and rebuilt for an ordinary edit: a widget that
        is deleted while the user is clicking in the list leaves the layout
        holding a dead child, which is what used to paint one row on top of
        another.
        """
        groups = self._display(entries)
        existing = {}
        for row in self.rows:
            if row.original:
                existing.setdefault(row.original, row)
        keep = set()
        rows = []
        for category, members in groups:
            for entry in members:
                row = existing.get(entry["name"])
                if row is None:
                    row = RouteRow(self, entry["name"], entry["seconds"],
                                   entry["acc"], entry["order"], entry["count"],
                                   category)
                else:
                    row.category = entry["category"]
                keep.add(row)
                rows.append(row)
        for row in self.rows:
            if row not in keep:
                row.setParent(None)
                row.hide()
                row.deleteLater()
        self._rebuild_order(rows)

    def _head_for(self, category):
        """The caption widget of a category, created on first use."""
        head = self._heads.get(category)
        if head is None:
            head = GroupHead(self, category)
            self._heads[category] = head
            self._head_values[category] = head.value
        return head

    def _rebuild_order(self, rows):
        """Show these rows, in this order, with one block per group.

        The rows are grouped by category before they are laid out, so a group is
        always a single block: a route can never leave its category split in two
        halves with another group in between while it is being dragged around.
        """
        groups = []
        index = {}
        for row in rows:
            key = row.category
            if key not in index:
                index[key] = len(groups)
                groups.append((key, []))
            groups[index[key]][1].append(row)
        order = []
        for category, members in groups:
            self._head_for(category)
            order.append(("head", category))
            order.extend(("row", row) for row in members)
        self._order = order
        self.setUpdatesEnabled(False)
        try:
            box = self.rows_box
            while box.count():
                widget = box.takeAt(0).widget()
                if widget is not None:
                    # a widget taken out of a layout keeps its old geometry, so
                    # it would sit on top of the rows that are put back: park it
                    # on the body until it is readded below
                    widget.setParent(self.body)
            for kind, payload in self._order:
                box.addWidget(self._heads[payload] if kind == "head" else payload)
            box.activate()
            self.rows = [payload for kind, payload in self._order if kind == "row"]
        finally:
            self.setUpdatesEnabled(True)

    def _sync_values(self, entries):
        by_name = {entry["name"]: entry for entry in entries}
        counts = {}
        for entry in entries:
            counts[entry["order"]] = counts.get(entry["order"], 0) + 1
        for row in self.rows:
            entry = by_name.get(row.original)
            if entry is None:
                continue
            row.set_order(entry["order"])
            row.set_times(entry["seconds"], entry["acc"])
            row.set_counted(entry["count"])
            row.set_category_display(entry["category"])
            self._flag_order(row, counts.get(entry["order"], 0) > 1)

    def _flag_order(self, row, duplicate):
        """Show a read order two routes share, instead of quietly fixing it."""
        duplicate = bool(duplicate)
        current = row.order_field.property("duplicate")
        if current is not None and bool(current) == duplicate:
            return
        row.order_field.setProperty("duplicate", duplicate)
        row.order_field.setToolTip(
            tr("Another route uses this read order. Nothing is renumbered: "
               "the one higher in the list is counted first.")
            if duplicate else
            tr("Read order, for your own notes. Type any number: the row does "
               "not move and no other route is renumbered."))
        _polish(row.order_field)

    def _sync_heads(self, entries=None):
        """Show a heading over every group that has a row on screen."""
        used = {}
        for row in self.rows:
            used[row.category] = used.get(row.category, 0) + 1
        show = len(used) > 1 or any(used)
        for category, head in self._heads.items():
            head.setVisible(show and used.get(category, 0) > 0)

    def _category_names(self):
        names = {entry["category"] for entry in self._entries() if entry["category"]}
        names.update(row.category for row in self.rows if row.category)
        return sorted(names, key=str.casefold)

    def fill_categories(self, force=False):
        """Hand every row the same list of categories to pick from."""
        names = self._category_names()
        if not force and names == self._cat_list:
            return
        self._cat_list = names
        for row in self.rows:
            row.reset_category_items(names)

    def _header_sums(self, entries):
        sums = {}
        for entry in entries:
            total = sums.get(entry["category"], 0.0)
            if entry["count"]:
                total += entry["seconds"]
            sums[entry["category"]] = total
        return sums

    def _sync_footer(self, entries):
        from .core import format_time
        has_rows = bool(entries)
        # the card stays on screen with no routes at all: ROUTES is the caption
        # that always makes sense, the numbers arrive with the first row
        self.head.setVisible(True)
        for caption in (self.cat_head, self.order_head, self.route_head,
                        self.acc_head, self.total_caps, self.total_value):
            caption.setVisible(has_rows)
        self.total_row.setVisible(True)
        counted = sum(entry["seconds"] for entry in entries if entry["count"])
        skipped = sum(entry["seconds"] for entry in entries if not entry["count"])
        self.total_value.setText(format_time(counted) if has_rows else "")
        # the number the total would show with every route counted, so a switch
        # that is off somewhere in the list cannot be mistaken for a lost route
        self.total_caps.setText(tr("TOTAL") if not skipped else tr("TOTAL COUNTED"))
        self.total_value.setToolTip(
            (tr("%s with every route counted") % format_time(counted + skipped))
            if skipped else "")
        sums = self._header_sums(entries)
        for category, value in self._head_values.items():
            value.setText(format_time(sums.get(category, 0.0)))
        has_game = bool(self.game)
        self.add_button.setEnabled(has_game)
        # the button only has something to fill in once a route exists
        self.set_button.setVisible(has_rows)
        self.set_button.setEnabled(has_game)
        # the label stays in the layout even when it is empty: a hidden widget
        # would leave the button floating in the middle of the row
        self.hint.setText(self._message or ("" if self.rows else self._help()))

    def _help(self):
        return tr("Click + to track routes and playtime. Drag the left grip to reorder; "
                  "cumulative totals follow the Order numbers.")

    def _say(self, text):
        """Put a message on the action row (it takes the empty-state help's place)."""
        self._message = text
        self.hint.setText(text)

    # -------------------------------------------------------------- writing
    @staticmethod
    def _sequence(entries):
        """The indexes of the entries in read order.

        The order numbers decide and the position in the list breaks a tie; an
        entry with no number at all comes after the numbered ones.
        """
        return sorted(range(len(entries)),
                      key=lambda index: (entries[index]["order"] or 10 ** 9, index))

    @classmethod
    def _recompute(cls, entries):
        """Hand out the running total along the read order."""
        acc = 0.0
        for index in cls._sequence(entries):
            entry = entries[index]
            if entry["count"]:
                acc += entry["seconds"]
            entry["acc"] = acc

    def _write(self, entries):
        """Hand the whole list to the engine: one save, one running total."""
        self._recompute(entries)
        self._updating = True
        try:
            ok = self.engine.set_all_routes(
                self.game,
                [(entry["name"], entry["seconds"], entry["acc"], entry["count"],
                  entry["category"], entry["order"]) for entry in entries])
        finally:
            self._updating = False
        return bool(ok)

    def _after_write(self, rebuild=False):
        """Bring the widgets up to date in place: nothing is rebuilt, nothing blinks.

        `rebuild` is for the edits that change which group a row belongs to (a
        drag, a category pick, a delete). The rows themselves are reused, so the
        layout only re-lays itself out; it never flashes a blank card.
        """
        if rebuild:
            self._build(self._entries())
        entries = self._entries()
        self._signature = [(entry["name"], entry["category"]) for entry in entries]
        self._message = ""
        self.fill_categories()
        self._sync_values(entries)
        self._sync_heads(entries)
        self._sync_footer(entries)
        if self.on_change is not None:
            self.on_change()

    # ------------------------------------------------------------- dragging
    # ------------------------------------------------------------- dragging
    def begin_drag(self, row, position):
        self._drag = {"row": row, "start": position, "active": False}

    def drag_to(self, position):
        drag = self._drag
        if not drag:
            return
        row = drag["row"]
        if not drag["active"]:
            if (position - drag["start"]).manhattanLength() < QApplication.startDragDistance():
                return
            drag["active"] = True
            row.setProperty("dragging", True)
            _polish(row)
        self._reorder(row, position)

    def end_drag(self):
        drag, self._drag = self._drag, None
        if not drag or not drag["active"]:
            return
        row = drag["row"]
        row.setProperty("dragging", False)
        _polish(row)
        if not row.original:
            return
        # what is on screen now is what the player sees: save exactly that
        entries = self._collect_rows()
        if not self._write(entries):
            self._say(tr("Could not save the new order."))
            return
        self._after_write(rebuild=True)

    def _collect_rows(self):
        """The stored routes in the order the rows stand on screen."""
        entries = {entry["name"]: entry for entry in self._collect()}
        ordered = []
        for row in self.rows:
            entry = entries.pop(row.original, None) if row.original else None
            if entry is not None:
                ordered.append(entry)
        ordered.extend(entries.values())
        return ordered

    def begin_group_drag(self, category, position):
        self._group_drag = {"category": category, "start": position,
                            "active": False, "target": None}

    def drag_group_to(self, position):
        drag = self._group_drag
        if not drag:
            return
        if not drag["active"]:
            if (position - drag["start"]).manhattanLength() < QApplication.startDragDistance():
                return
            drag["active"] = True
            head = self._heads[drag["category"]]
            head.setProperty("dragging", True)
            _polish(head)
        target = self._group_slot(position, drag["category"])
        if target == drag["target"]:
            return
        old = self._heads.get(drag["target"])
        if old is not None:
            old.setProperty("dropbefore", False)
            _polish(old)
        drag["target"] = target
        head = self._heads.get(target)
        if head is not None:
            head.setProperty("dropbefore", True)
            _polish(head)

    def _group_slot(self, position, category):
        """The group the dragged one is dropped in front of, or "" for the end.

        The middle of a group's first route is its tipping point: above it the
        group goes in front, below it the pointer is inside that group and the
        dragged one keeps looking further down.
        """
        local = self.body.mapFromGlobal(position)
        spans = []
        for kind, payload in self._order:
            if kind == "head":
                spans.append([payload, None])
            elif spans and spans[-1][1] is None:
                spans[-1][1] = payload
        for payload, first in spans:
            if payload == category:
                continue
            if first is not None:
                middle = first.y() + first.height() / 2.0
            else:
                head = self._heads[payload]
                middle = head.y() + head.height()
            if local.y() < middle:
                return payload
        return ""

    def end_group_drag(self):
        drag, self._group_drag = self._group_drag, None
        if not drag or not drag["active"]:
            return
        category = drag["category"]
        head = self._heads.get(category)
        if head is not None:
            head.setProperty("dragging", False)
            _polish(head)
        target = self._heads.get(drag["target"])
        if target is not None:
            target.setProperty("dropbefore", False)
            _polish(target)
        target = drag["target"]
        if target is None or target == category or not self.game:
            return
        entries = self._entries()
        block = [entry for entry in entries if entry["category"] == category]
        rest = [entry for entry in entries if entry["category"] != category]
        if not block:
            return
        position = len(rest)
        for index, entry in enumerate(rest):
            if entry["category"] == target:
                position = index
                break
        entries = rest[:position] + block + rest[position:]
        if [entry["name"] for entry in entries] == [entry["name"] for entry in self._entries()]:
            return
        if not self._write(entries):
            self._say(tr("Could not save the new category order."))
            return
        self._after_write(rebuild=True)

    def _bands(self, dragged=None):
        """The groups on screen: a band starts at its heading.

        The heading belongs to its own group, so a drop under a heading or in
        the space under the last route of a group files the route under that
        group instead of falling into the group that comes next.
        """
        bands = []
        for kind, payload in self._order:
            if kind == "head":
                bands.append({"category": payload, "rows": []})
            elif payload is not dragged and bands:
                bands[-1]["rows"].append(payload)
        return bands

    def _reorder(self, row, position):
        """Move the dragged row to the place under the pointer.

        The group the pointer is inside is the one the row joins; inside that
        group the row goes before the first route whose middle the pointer has
        passed, so dropping it at the bottom of a group keeps it in that group.
        """
        local = self.body.mapFromGlobal(position)
        bands = self._bands(dragged=row)
        if not bands:
            return
        chosen = 0
        for index, band in enumerate(bands):
            if self._heads[band["category"]].y() <= local.y():
                chosen = index
        band = bands[chosen]
        before = None
        after = None
        for other in band["rows"]:
            middle = other.y() + other.height() / 2.0
            if local.y() < middle:
                before = other
                break
            after = other
        row.category = band["category"]
        others = [other for other in self.rows if other is not row]
        if before is not None:
            index = others.index(before)
        elif after is not None:
            index = others.index(after) + 1
        else:
            # the group was left with nothing but the route in the air: it lands
            # right under that group's heading
            index = sum(len(item["rows"]) for item in bands[:chosen])
        rows = others[:index] + [row] + others[index:]
        if rows == self.rows:
            return
        self._rebuild_order(rows)
        self._sync_heads()
        self._sync_footer(self._entries())

    # ------------------------------------------------------------- actions
    def add_row(self):
        if not self.game:
            return
        if any(not row.original for row in self.rows):
            self.rows[-1].name_field.setFocus()
            return
        # the new row joins the category that is being written last, which is
        # where the eye already is after pressing +
        category = self.rows[-1].category if self.rows else ""
        orders = []
        for row in self.rows:
            try:
                orders.append(int((row.order_field.text() or "").strip()))
            except (TypeError, ValueError):
                continue
        order = (max(orders) + 1) if orders else 1
        row = RouteRow(self, "", 0.0, 0.0, order, True, category)
        self._rebuild_order(list(self.rows) + [row])
        self._sync_heads()
        self._message = ""
        self.hint.setText("")
        row.name_field.setFocus()

    def commit_row(self, row):
        if not self.game or self._updating or self._removing:
            return
        name = (row.name_field.text() or "").strip()
        if not name:
            return
        entries = self._collect()
        index, entry = self._lookup(row, entries)
        if entry is None:
            # the blank row from +: it joins the end of the list
            entry = {"name": name, "seconds": 0.0, "acc": 0.0,
                     "order": self._next_order(entries), "count": True,
                     "category": row.category}
            entries.append(entry)
            index = len(entries) - 1
        elif name != row.original and any(other["name"] == name for other in entries):
            self._say(tr("There is already a route called \u201c%s\u201d.") % name)
            return
        route_raw = (row.route_field.text() or "").strip()
        acc_raw = (row.acc_field.text() or "").strip()
        route_typed = parse_route_time(route_raw) if route_raw else 0.0
        acc_typed = parse_route_time(acc_raw) if acc_raw else 0.0
        if route_typed is None or acc_typed is None:
            for field in (row.route_field, row.acc_field):
                field.setStyleSheet("border:1px solid #ef4444;")
            self._say(tr("That time cannot be read. Try 1h 30m, 1:30 or 90."))
            return
        row.route_field.setStyleSheet("")
        row.acc_field.setStyleSheet("")
        entry["name"] = name
        entry["count"] = bool(row.count_box.isChecked())
        entry["category"] = row.category
        sequence = self._sequence(entries)
        position = sequence.index(index) if index in sequence else -1
        previous = entries[sequence[position - 1]]["acc"] if position > 0 else 0.0
        if row._last_edited == "acc" and acc_raw:
            acc = max(previous, acc_typed)
            entry["seconds"] = acc - previous
        else:
            entry["seconds"] = max(0.0, route_typed)
        if not self._write(entries):
            self._say(tr("Could not save the route."))
            return
        if name != row.original:
            row.original = name
        self._after_write(rebuild=True)

    def commit_order(self, row):
        """Read the typed order number out of the row.

        The number is the player's own label for a route: it is stored exactly as
        typed, no other route is renumbered and the row does not move. Two
        routes may share one - that is how two branches read at the same time are
        marked - and both are drawn in red so it does not look like a fix that
        was silently made. Moving a route is what the grip is for.
        """
        if not self.game or self._updating or self._removing:
            return
        try:
            wanted = int((row.order_field.text() or "").strip())
        except (TypeError, ValueError):
            wanted = 0
        entries = self._collect()
        index, entry = self._lookup(row, entries)
        if entry is None:
            return
        stored = [other for other in self._entries()
                  if other["name"] == entry["name"]]
        stored = stored[0]["order"] if stored else entry["order"]
        if wanted < 1:
            self._say(tr("The read order is a number from 1."))
            # the field still holds the keyboard, so put the old number back by
            # hand instead of through set_order, which leaves a focused field be
            row.order_field.setText(str(stored))
            return
        if wanted == stored:
            return
        entry["order"] = wanted
        if not self._write(entries):
            self._say(tr("Could not save the new order."))
            return
        self._after_write()
        shared = [other["name"] for other in self._entries()
                  if other["order"] == wanted and other["name"] != entry["name"]]
        if shared:
            self._say(tr("Another route already uses the read order %d. Both are "
                         "kept; the accumulative column follows the position in "
                         "the list until the numbers differ.") % wanted)

    def pick_category(self, row, index):
        """A category was picked for this row (or a new one was asked for)."""
        if not self.game or self._updating:
            return
        value = row.cat_box.itemData(index)
        if value == NEW_CATEGORY:
            self.create_category(row)
            return
        value = value or ""
        if value == row.category:
            return
        row.category = value
        self._move_to_category(row)

    def create_category(self, row):
        """Ask for a name, create the category and file this row under it."""
        name, ok = QInputDialog.getText(self, tr("New category"),
                                        tr("Name of the new category:"),
                                        QLineEdit.Normal, "")
        name = (name or "").strip()
        if not ok or not name:
            row.set_category_display(row.category)
            return
        row.category = name
        self.fill_categories(force=True)
        row.set_category_display(name)
        self._move_to_category(row)

    def _move_to_category(self, row):
        """File the row under the category it now has, in the place it already holds.

        A category says which part of the game it is, not when it was read: only
        the read order number moves a route along the accumulative column.
        """
        if not self._write(self._collect()):
            return
        self._after_write(rebuild=True)

    def set_count(self, row, state):
        """Take a route out of the accumulative column and the total."""
        if not self.game or self._updating:
            return
        entries = self._collect()
        index, entry = self._lookup(row, entries)
        if entry is None:
            return
        # _collect already reads the checkbox, so "nothing changed" has to be
        # asked of the stored list, not of the entry it hands over
        stored = [item for item in self._entries() if item["name"] == row.original]
        if stored and bool(stored[0]["count"]) == bool(state):
            return
        entry["count"] = bool(state)
        if not self._write(entries):
            return
        self._after_write()

    def set_current(self):
        if not self.game:
            return
        from .core import format_time
        entries = self._collect()
        if not entries:
            self._say(tr("Add a route first."))
            return
        recorded = float(self.engine.total_seconds or 0.0)
        # the button makes the running total reach the recorded one, so it fills
        # in the route that comes last in read order, not last in the list
        sequence = self._sequence(entries)
        last = sequence[-1]
        previous = entries[sequence[-2]]["acc"] if len(sequence) > 1 else 0.0
        if recorded <= previous:
            self._say(tr("The recorded total (%s) is not larger than the route above.")
                              % format_time(recorded))
            return
        question = tr("Set the accumulative time of \u201c%s\u201d to the current total playtime (%s)?") % (
            entries[last]["name"], format_time(recorded))
        if QMessageBox.question(self, tr("Set current time"), question) != QMessageBox.Yes:
            return
        entries[last]["count"] = True
        entries[last]["seconds"] = recorded - previous
        self._write(entries)
        self._after_write()

    def remove_row(self, row):
        entries = self._collect()
        index, entry = self._lookup(row, entries)
        if entry is not None:
            question = tr("Remove the route \u201c%s\u201d and its time?") % entry["name"]
            if QMessageBox.question(self, tr("Remove route"), question) != QMessageBox.Yes:
                return
            entries.pop(index)
            # the numbers belong to the player: deleting a row never renumbers
            # the ones that are left
            if not self._write(entries):
                return
        # taking the row out of the layout moves the focus, which fires the
        # field's editingFinished and would re-add the route we just deleted
        self._removing = True
        try:
            row.setParent(None)
            row.hide()
            row.deleteLater()
        finally:
            self._removing = False
        self._after_write(rebuild=True)



class VndbSearchDialog(QDialog):
    """Search VNDB by title and pick a visual novel."""

    def __init__(self, window, initial_query=""):
        super().__init__(window)
        self.window = window
        self.selected = None
        self._req_id = 0
        self.setWindowTitle(tr("Search VNDB"))
        self.resize(620, 420)
        outer = QVBoxLayout(self)
        outer.setSpacing(8)

        bar = QHBoxLayout()
        self.query_edit = QLineEdit(initial_query)
        self.query_edit.setPlaceholderText(tr("Enter game title (English, Japanese, or romaji)…"))
        self.query_edit.returnPressed.connect(self._run_search)
        bar.addWidget(self.query_edit, 1)
        self.search_btn = QPushButton(tr("Search"))
        self.search_btn.setObjectName("primary")
        self.search_btn.setAutoDefault(False)
        self.search_btn.clicked.connect(self._run_search)
        bar.addWidget(self.search_btn)
        outer.addLayout(bar)

        self.status_label = QLabel(tr("Type a visual novel title and press Search."))
        self.status_label.setObjectName("sub")
        outer.addWidget(self.status_label)

        self.results_list = QListWidget()
        self.results_list.itemDoubleClicked.connect(lambda _i: self._accept_current())
        self.results_list.currentRowChanged.connect(
            lambda row: self.use_btn.setEnabled(row >= 0))
        outer.addWidget(self.results_list, 1)

        buttons = QHBoxLayout()
        buttons.addStretch(1)
        cancel = QPushButton(tr("Cancel"))
        cancel.setAutoDefault(False)
        cancel.clicked.connect(self.reject)
        self.use_btn = QPushButton(tr("Use selected"))
        self.use_btn.setObjectName("primary")
        self.use_btn.setEnabled(False)
        self.use_btn.setAutoDefault(False)
        self.use_btn.clicked.connect(self._accept_current)
        buttons.addWidget(cancel)
        buttons.addWidget(self.use_btn)
        outer.addLayout(buttons)

        self._signals = VndbSearchSignals(self)
        self._signals.done.connect(self._on_results)
        if initial_query.strip():
            QTimer.singleShot(0, self._run_search)

    def _run_search(self):
        query = self.query_edit.text().strip()
        if not query:
            return
        self._req_id += 1
        rid = self._req_id
        self.search_btn.setEnabled(False)
        self.status_label.setText(tr("Searching VNDB…"))
        self.results_list.clear()
        self.use_btn.setEnabled(False)
        app = self.window.app
        signals = self._signals

        def worker():
            try:
                rows = app.search_vndb(query, limit=15)
            except Exception:
                rows = []
            signals.done.emit(rid, rows)

        threading.Thread(target=worker, daemon=True).start()

    def _on_results(self, rid, rows):
        if rid != self._req_id:
            return
        self.search_btn.setEnabled(True)
        self.results_list.clear()
        if not rows:
            self.status_label.setText(tr("No matching visual novels found."))
            return
        self.status_label.setText(tr("%d result(s) — double-click or click Use selected") % len(rows))
        for info in rows:
            title = info.get("original") or info.get("title") or info.get("id")
            rom = info.get("romanized") or ""
            extra = f" / {rom}" if rom and rom != title else ""
            text = "[%s] %s%s  (%s · %s)" % (
                info.get("id", ""), title, extra,
                info.get("year") or "????", info.get("developer") or "Unknown")
            item = QListWidgetItem(text)
            item.setData(Qt.UserRole, info)
            self.results_list.addItem(item)
        self.results_list.setCurrentRow(0)

    def _accept_current(self):
        item = self.results_list.currentItem()
        if item is None:
            return
        self.selected = item.data(Qt.UserRole)
        self.accept()


class VndbListBlock(QFrame):
    """Inline VNDB list editor card (labels, vote, calendar dates, notes, releases)."""

    RELEASE_STATUSES = (
        (2, "Obtained"),
        (1, "Pending"),
        (3, "On loan"),
        (0, "Unknown"),
        (-1, "Remove"),
    )
    VOTE_ITEMS = (
        (None, "Remove vote"),
        (10.0, "10 (masterpiece)"),
        (9.0, "9 (excellent)"),
        (8.0, "8 (very good)"),
        (7.0, "7 (good)"),
        (6.0, "6 (decent)"),
        (5.0, "5 (so-so)"),
        (4.0, "4 (weak)"),
        (3.0, "3 (bad)"),
        (2.0, "2 (awful)"),
        (1.0, "1 (worst ever)"),
    )

    def __init__(self, parent, window, game, on_updated=None):
        super().__init__(parent)
        self.setObjectName("card")
        self.window = window
        self.game = game
        self.on_updated = on_updated
        self.vndb_id = ""
        self._label_checks = {}
        self._release_rows = []
        self._release_updates = {}
        self._load_req_id = 0

        box = QVBoxLayout(self)
        box.setContentsMargins(18, 14, 18, 14)
        box.setSpacing(10)

        top = QHBoxLayout()
        top.setSpacing(10)
        hdr = QLabel(tr("VNDB LIST"))
        hdr.setObjectName("caps")
        top.addWidget(hdr)
        self.status_banner = QLabel("")
        self.status_banner.setObjectName("sub")
        top.addWidget(self.status_banner, 1)
        self.reload_btn = QPushButton(tr("Reload"))
        self.reload_btn.setAutoDefault(False)
        self.reload_btn.clicked.connect(lambda: self.load_for(self.vndb_id))
        top.addWidget(self.reload_btn)
        box.addLayout(top)

        self.inner = QWidget()
        self.inner.setObjectName("transparentpanel")
        self.inner.setStyleSheet("QWidget#transparentpanel{background:transparent;}")
        body = QVBoxLayout(self.inner)
        body.setContentsMargins(0, 0, 0, 0)
        body.setSpacing(10)

        # Labels (system + custom, excluding virtual No label / Voted)
        lbl_row = QHBoxLayout()
        lbl_row.setSpacing(12)
        lbl_cap = QLabel(tr("Labels"))
        lbl_cap.setMinimumWidth(120)
        lbl_row.addWidget(lbl_cap, 0, Qt.AlignTop)
        self.labels_host = QWidget()
        self.labels_host.setObjectName("transparentpanel")
        self.labels_layout = FlowLayout(self.labels_host, margin=0, spacing=10)
        lbl_row.addWidget(self.labels_host, 1)
        body.addLayout(lbl_row)

        grid = QGridLayout()
        grid.setHorizontalSpacing(12)
        grid.setVerticalSpacing(8)
        grid.setColumnStretch(1, 1)

        def flbl(text):
            lbl = QLabel(tr(text))
            lbl.setMinimumWidth(120)
            return lbl

        # Vote 1..10 without .5 and all items visible without scrolling
        grid.addWidget(flbl("Vote"), 0, 0)
        self.vote_box = NoWheelCombo()
        for val, label in self.VOTE_ITEMS:
            self.vote_box.addItem(tr(label), val)
        self.vote_box.setMaxVisibleItems(12)
        grid.addWidget(self.vote_box, 0, 1)

        # Start / Finish date with clickable CalendarPopup matching Statistics
        def make_date_row(row_idx, caption):
            grid.addWidget(flbl(caption), row_idx, 0)
            rbox = QHBoxLayout()
            rbox.setSpacing(6)
            btn = QPushButton(tr("Not set"))
            btn.setObjectName("date")
            btn.setCursor(Qt.PointingHandCursor)
            btn.setAutoDefault(False)
            btn.setProperty("iso_date", "")
            btn.clicked.connect(lambda _c=False, b=btn: self._open_calendar(b))
            rbox.addWidget(btn, 1)
            today_btn = QPushButton(tr("Today"))
            today_btn.setAutoDefault(False)
            today_btn.clicked.connect(lambda _c=False, b=btn: self._set_date_btn(b, self._today_iso()))
            clr_btn = QPushButton(tr("Clear"))
            clr_btn.setAutoDefault(False)
            clr_btn.clicked.connect(lambda _c=False, b=btn: self._set_date_btn(b, ""))
            rbox.addWidget(today_btn)
            rbox.addWidget(clr_btn)
            grid.addLayout(rbox, row_idx, 1)
            return btn

        self.start_btn = make_date_row(1, "Start date")
        self.finish_btn = make_date_row(2, "Finish date")
        body.addLayout(grid)

        # Play time helper (no clipboard copy)
        from .core import format_time
        pt_row = QHBoxLayout()
        pt_row.setSpacing(10)
        tracked_secs = float(game.get("total_seconds") or 0)
        avg_mins = int(game.get("length_minutes") or 0)
        avg_votes = int(game.get("length_votes") or 0)
        avg_txt = (
            "%dh %02dm (%d %s)" % (avg_mins // 60, avg_mins % 60, avg_votes, tr("votes"))
            if avg_mins > 0 else "N/A"
        )
        self.playtime_lbl = QLabel(
            tr("Tracked: %s  \u00b7  VNDB Avg Length: %s") % (format_time(tracked_secs), avg_txt)
        )
        self.playtime_lbl.setObjectName("sub")
        pt_row.addWidget(self.playtime_lbl, 1)
        self.vote_pt_btn = QPushButton(tr("Vote play time on VNDB \u2197"))
        self.vote_pt_btn.setAutoDefault(False)
        self.vote_pt_btn.setToolTip(
            tr("Opens the VNDB page in your browser so you can submit a play time vote."))
        self.vote_pt_btn.clicked.connect(self._open_playtime_on_vndb)
        pt_row.addWidget(self.vote_pt_btn)
        body.addLayout(pt_row)

        # Notes
        notes_row = QHBoxLayout()
        notes_row.setSpacing(12)
        notes_cap = flbl("Notes")
        notes_row.addWidget(notes_cap, 0, Qt.AlignTop)
        from PySide6.QtWidgets import QTextEdit
        self.notes_edit = QTextEdit()
        self.notes_edit.setPlaceholderText(tr("Personal notes (synced to your VNDB list, max 2000 characters)…"))
        self.notes_edit.setFixedHeight(74)
        notes_row.addWidget(self.notes_edit, 1)
        body.addLayout(notes_row)

        # Releases
        rel_row = QHBoxLayout()
        rel_row.setSpacing(12)
        rel_cap = flbl("Releases")
        rel_row.addWidget(rel_cap, 0, Qt.AlignTop)
        rel_col = QVBoxLayout()
        rel_col.setSpacing(6)
        self.rel_list_layout = QVBoxLayout()
        self.rel_list_layout.setSpacing(5)
        rel_col.addLayout(self.rel_list_layout)
        add_rel_row = QHBoxLayout()
        add_rel_row.setSpacing(8)
        self.add_rel_combo = NoWheelCombo()
        self.add_rel_combo.addItem(tr("— add release —"), None)
        add_rel_row.addWidget(self.add_rel_combo, 1)
        self.add_rel_status = NoWheelCombo()
        for code, lbl in ((2, "Obtained"), (1, "Pending"), (3, "On loan"), (0, "Unknown")):
            self.add_rel_status.addItem(tr(lbl), code)
        add_rel_row.addWidget(self.add_rel_status)
        self.add_rel_btn = QPushButton(tr("Add"))
        self.add_rel_btn.setAutoDefault(False)
        self.add_rel_btn.clicked.connect(self._add_selected_release)
        add_rel_row.addWidget(self.add_rel_btn)
        rel_col.addLayout(add_rel_row)
        rel_row.addLayout(rel_col, 1)
        body.addLayout(rel_row)

        # Action buttons inside the VNDB List card
        btns = QHBoxLayout()
        btns.setSpacing(8)
        self.remove_btn = QPushButton(tr("Remove from VNDB List"))
        self.remove_btn.setObjectName("danger")
        self.remove_btn.setAutoDefault(False)
        self.remove_btn.clicked.connect(self._delete_entry)
        btns.addWidget(self.remove_btn)
        btns.addStretch(1)
        self.save_btn = QPushButton(tr("Save to VNDB"))
        self.save_btn.setObjectName("primary")
        self.save_btn.setAutoDefault(False)
        self.save_btn.clicked.connect(self._save_entry)
        btns.addWidget(self.save_btn)
        body.addLayout(btns)

        box.addWidget(self.inner)

        self._load_signals = FetchSignals(self)
        self._load_signals.done.connect(self._on_loaded)
        self._save_signals = FetchSignals(self)
        self._save_signals.done.connect(self._on_saved)

        # Pre-seed local cached values immediately at 0 ms so UI never looks blank
        self._seed_local()

    def _seed_local(self):
        self._populate_labels_ui(None, set(self.game.get("vndb_labels") or []))
        self._set_vote_value(self.game.get("vndb_vote") or "")
        self._set_date_btn(self.start_btn, self.game.get("vndb_started") or "")
        self._set_date_btn(self.finish_btn, self.game.get("vndb_finished") or "")
        self.notes_edit.setPlainText(self.game.get("vndb_notes") or "")

    @staticmethod
    def _today_iso():
        from datetime import date
        return date.today().isoformat()

    @staticmethod
    def _set_date_btn(btn, iso):
        clean = str(iso or "").strip()
        btn.setProperty("iso_date", clean)
        btn.setText(clean if clean else tr("Not set"))

    def _open_calendar(self, btn):
        from datetime import date
        raw = str(btn.property("iso_date") or "").strip()
        try:
            parts = [int(p) for p in raw.split("-")[:3]]
            if len(parts) == 3:
                cur = QDate(parts[0], parts[1], parts[2])
            elif len(parts) == 2:
                cur = QDate(parts[0], parts[1], 1)
            elif len(parts) == 1 and parts[0] > 1900:
                cur = QDate(parts[0], 1, 1)
            else:
                cur = QDate.currentDate()
        except Exception:
            t = date.today()
            cur = QDate(t.year, t.month, t.day)
        popup = CalendarPopup(self, cur)
        popup.picked.connect(lambda d, b=btn: self._set_date_btn(b, d.isoformat()))
        popup.move(btn.mapToGlobal(btn.rect().bottomLeft()))
        popup.show()

    def _set_vote_value(self, raw_vote):
        clean = str(raw_vote or "").strip()
        if not clean or clean in ("-", "N/A"):
            self.vote_box.setCurrentIndex(0)
            return
        try:
            rounded = int(round(float(clean)))
            idx = self.vote_box.findData(float(max(1, min(10, rounded))))
            self.vote_box.setCurrentIndex(idx if idx >= 0 else 0)
        except Exception:
            self.vote_box.setCurrentIndex(0)

    def _open_playtime_on_vndb(self):
        if not self.vndb_id:
            return
        from PySide6.QtGui import QDesktopServices
        from PySide6.QtCore import QUrl
        QDesktopServices.openUrl(QUrl(f"https://vndb.org/{self.vndb_id}"))

    def load_for(self, vndb_id):
        from .vndb import parse_vndb_id
        vid = parse_vndb_id(vndb_id or "") or ""
        self.vndb_id = vid
        token = self.window.app.vndb_token()
        if not vid:
            self.inner.hide()
            self.reload_btn.hide()
            self.status_banner.setText(tr("Set a VNDB ID above to manage your VNDB list."))
            return
        if not token:
            self.inner.hide()
            self.reload_btn.hide()
            self.status_banner.setText(tr("Add a VNDB API token in Settings to edit your list here."))
            return
        self.inner.show()
        self.reload_btn.show()
        self.status_banner.setText(tr("Loading VNDB list entry…"))
        self.save_btn.setEnabled(False)
        self.remove_btn.setEnabled(False)
        self._load_req_id += 1
        req_id = self._load_req_id
        signals = self._load_signals

        def worker():
            from .vndb import fetch_user_entry
            res = fetch_user_entry(vid, token)
            signals.done.emit(req_id, res)

        threading.Thread(target=worker, daemon=True).start()

    def _populate_labels_ui(self, labels, active_ids_or_names):
        from .vndb import _is_assignable_label
        while self.labels_layout.count():
            it = self.labels_layout.takeAt(0)
            if it.widget():
                it.widget().deleteLater()
        self._label_checks = {}
        if not labels:
            labels = [
                {"id": 1, "label": "Playing"},
                {"id": 2, "label": "Finished"},
                {"id": 3, "label": "Stalled"},
                {"id": 4, "label": "Dropped"},
                {"id": 5, "label": "Wishlist"},
                {"id": 7, "label": "Private"},
            ]
        for lb in labels:
            if not _is_assignable_label(lb):
                continue
            lid = int(lb["id"])
            name = lb.get("label") or str(lid)
            cb = QCheckBox(tr(name))
            checked = (lid in active_ids_or_names) or (name in active_ids_or_names)
            cb.setChecked(checked)
            self.labels_layout.addWidget(cb)
            self._label_checks[lid] = (cb, name)

    def _on_loaded(self, req_id, res):
        if req_id != self._load_req_id:
            return
        entry, labels, all_releases, err = res
        if err:
            self.status_banner.setText(err)
            return
        self.save_btn.setEnabled(True)
        self.remove_btn.setEnabled(entry is not None)
        self.status_banner.setText(
            tr("Synced (%s)") % self.vndb_id
            if entry is not None else
            tr("Not on your VNDB list yet — click Save to VNDB to add it."))

        active_ids = {int(lb.get("id")) for lb in (entry or {}).get("labels", []) if lb.get("id") is not None}
        self._populate_labels_ui(labels, active_ids if entry is not None else set(self.game.get("vndb_labels") or []))

        if entry is not None:
            v = entry.get("vote")
            self._set_vote_value(v / 10.0 if v is not None else "")
            self._set_date_btn(self.start_btn, entry.get("started") or "")
            self._set_date_btn(self.finish_btn, entry.get("finished") or "")
            self.notes_edit.setPlainText(entry.get("notes") or "")
        existing_rels = {r["id"]: r for r in (entry or {}).get("releases", []) if r.get("id")}
        self._rebuild_releases_ui(existing_rels, all_releases)

    def _rebuild_releases_ui(self, existing_rels, all_releases):
        while self.rel_list_layout.count():
            it = self.rel_list_layout.takeAt(0)
            w = it.widget()
            if w:
                w.deleteLater()
        self._release_rows = []
        self._release_updates = {}
        for _rid, rel in existing_rels.items():
            self._append_release_row(rel, int(rel.get("list_status") if rel.get("list_status") is not None else 2))
        self.add_rel_combo.clear()
        self.add_rel_combo.addItem(tr("— add release —"), None)
        for rel in all_releases or []:
            rid = rel.get("id")
            if not rid or rid in existing_rels:
                continue
            rdate = rel.get("released") or "????"
            plats = ",".join(rel.get("platforms") or [])
            langs = ",".join((l.get("lang") or "") for l in (rel.get("languages") or []) if l.get("lang"))
            title = rel.get("alttitle") or rel.get("title") or rid
            label = f"{rdate} · {title} [{rid}] ({plats}{' · ' + langs if langs else ''})"
            self.add_rel_combo.addItem(label, rel)

    def _append_release_row(self, rel, status_code):
        rid = rel["id"]
        row_w = QWidget()
        row_w.setObjectName("transparentpanel")
        hbox = QHBoxLayout(row_w)
        hbox.setContentsMargins(0, 0, 0, 0)
        hbox.setSpacing(8)
        combo = NoWheelCombo()
        for code, lbl in self.RELEASE_STATUSES:
            combo.addItem(tr(lbl), code)
        idx = combo.findData(int(status_code))
        combo.setCurrentIndex(idx if idx >= 0 else 0)
        self._release_updates[rid] = int(combo.currentData())
        combo.currentIndexChanged.connect(
            lambda _i, r=rid, c=combo: self._release_updates.__setitem__(r, int(c.currentData()))
        )
        hbox.addWidget(combo)
        rdate = rel.get("released") or "????"
        title = rel.get("alttitle") or rel.get("title") or rid
        lbl = QLabel(f"{rdate}  \u00b7  {title} ({rid})")
        lbl.setWordWrap(True)
        hbox.addWidget(lbl, 1)
        self.rel_list_layout.addWidget(row_w)
        self._release_rows.append((rid, rel))

    def _add_selected_release(self):
        rel = self.add_rel_combo.currentData()
        if not isinstance(rel, dict) or not rel.get("id"):
            return
        st = int(self.add_rel_status.currentData())
        self._append_release_row(rel, st)
        self.add_rel_combo.removeItem(self.add_rel_combo.currentIndex())

    def _save_entry(self):
        token = self.window.app.vndb_token()
        if not token or not self.vndb_id:
            return
        label_ids = [lid for lid, (cb, _name) in self._label_checks.items() if cb.isChecked()]
        label_names = [name for lid, (cb, name) in self._label_checks.items() if cb.isChecked() and lid != 7]
        vote_val = self.vote_box.currentData()
        started = str(self.start_btn.property("iso_date") or "").strip() or None
        finished = str(self.finish_btn.property("iso_date") or "").strip() or None
        notes = self.notes_edit.toPlainText()
        rel_updates = dict(self._release_updates)

        self.save_btn.setEnabled(False)
        self.save_btn.setText(tr("Saving…"))
        signals = self._save_signals
        vid = self.vndb_id

        def worker():
            from .vndb import update_user_entry, update_release_status
            ok, err = update_user_entry(
                vid, token, label_ids=label_ids, vote=vote_val,
                started=started, finished=finished, notes=notes,
            )
            if ok:
                for rid, st in rel_updates.items():
                    rok, rerr = update_release_status(rid, token, status=st)
                    if not rok and not err:
                        err = rerr
            signals.done.emit("save", (ok, err, label_names, vote_val, started or "", finished or "", notes))

        threading.Thread(target=worker, daemon=True).start()

    def _delete_entry(self):
        if QMessageBox.question(
                self, tr("VNDB"),
                tr("Remove this visual novel (and its releases) from your VNDB list?")) != QMessageBox.Yes:
            return
        token = self.window.app.vndb_token()
        self.remove_btn.setEnabled(False)
        signals = self._save_signals
        vid = self.vndb_id

        def worker():
            from .vndb import delete_user_entry
            ok, err = delete_user_entry(vid, token)
            signals.done.emit("delete", (ok, err))

        threading.Thread(target=worker, daemon=True).start()

    def _on_saved(self, mode, payload):
        self.save_btn.setEnabled(True)
        self.save_btn.setText(tr("Save to VNDB"))
        if mode == "delete":
            ok, err = payload
            if not ok:
                self.remove_btn.setEnabled(True)
                QMessageBox.warning(self, tr("VNDB"), err or tr("Could not remove from VNDB list."))
                return
            self.game["vndb_labels"] = []
            self.game["vndb_vote"] = ""
            self.game["vndb_started"] = ""
            self.game["vndb_finished"] = ""
            self.game["vndb_notes"] = ""
            self.game["vndb_synced"] = False
            self.status_banner.setText(tr("Removed from VNDB list."))
            if callable(self.on_updated):
                self.on_updated()
            return
        ok, err, label_names, vote_val, started, finished, notes = payload
        if not ok:
            QMessageBox.warning(self, tr("VNDB"), err or tr("Failed to update VNDB list."))
            return
        self.game["vndb_labels"] = label_names
        self.game["vndb_vote"] = str(int(round(vote_val))) if vote_val is not None else ""
        self.game["vndb_started"] = started
        self.game["vndb_finished"] = finished
        self.game["vndb_notes"] = notes
        self.game["vndb_synced"] = True
        self.remove_btn.setEnabled(True)
        self.status_banner.setText(tr("Saved to VNDB list."))
        store.save_games(self.window.engine.games)
        if callable(self.on_updated):
            self.on_updated()


class GameEditorDialog(QDialog):
    """Unified single-page Game Details dialog (metadata, ratings, VNDB list, routes)."""

    def __init__(self, window, game):
        super().__init__(window)
        self.window = window
        self.game = game
        self._cover_url = ""
        self.setWindowTitle(tr("Game Details"))
        self.setPalette(_build_qpalette(window.palette))
        self.setStyleSheet(f"QDialog{{background:{window.palette['bg']};}}")
        apply_dark_title(self, is_dark_palette(window.palette))
        self.setMinimumWidth(840)
        screen = QApplication.primaryScreen()
        max_h = (screen.availableGeometry().height() - 60) if screen else 860
        self.resize(960, min(820, max_h))

        outer = QVBoxLayout(self)
        outer.setContentsMargins(18, 16, 18, 14)
        outer.setSpacing(12)

        scroll = QScrollArea()
        scroll.setObjectName("routescroll")
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.NoFrame)
        scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        content = QWidget()
        body = QVBoxLayout(content)
        body.setContentsMargins(2, 2, 8, 8)
        body.setSpacing(14)

        def make_card(title_key=None):
            card = QFrame()
            card.setObjectName("card")
            box = QVBoxLayout(card)
            box.setContentsMargins(18, 14, 18, 14)
            box.setSpacing(10)
            if title_key:
                hdr = QLabel(tr(title_key))
                hdr.setObjectName("caps")
                box.addWidget(hdr)
            return card, box

        def field_label(text):
            lbl = QLabel(tr(text))
            lbl.setMinimumWidth(120)
            return lbl

        # ---------------- Header + 3-Platform Rating Strip ----------------
        header_card, header_outer = make_card()
        header_row = QHBoxLayout()
        header_row.setSpacing(18)

        self.cover_thumb = QLabel("VN")
        self.cover_thumb.setFixedSize(96, 136)
        self.cover_thumb.setAlignment(Qt.AlignCenter)
        self.cover_thumb.setStyleSheet(
            "background:%s;border:1px solid %s;border-radius:8px;color:%s;font-weight:600;"
            % (window.palette["surface2"], window.palette["border"], window.palette["subtext"])
        )
        header_row.addWidget(self.cover_thumb, 0, Qt.AlignTop)

        summary_col = QVBoxLayout()
        summary_col.setSpacing(8)
        title_line = QHBoxLayout()
        title_line.setSpacing(8)
        self.header_title = QLabel(game.get("original") or game.get("title") or tr("Untitled"))
        self.header_title.setObjectName("h2")
        self.header_title.setWordWrap(True)
        title_line.addWidget(self.header_title, 1)

        self.source_pill = QLabel("")
        self.source_pill.setObjectName("pill")
        title_line.addWidget(self.source_pill, 0, Qt.AlignTop)

        self.start_btn = QPushButton(tr("Start"))
        self.start_btn.setObjectName("primary")
        self.start_btn.setAutoDefault(False)
        self.start_btn.setMenu(self._build_start_menu())
        title_line.addWidget(self.start_btn, 0, Qt.AlignTop)
        summary_col.addLayout(title_line)

        self.header_meta = QLabel("")
        self.header_meta.setObjectName("sub")
        self.header_meta.setWordWrap(True)
        summary_col.addWidget(self.header_meta)

        # 3 Prominent Platform Rating Tiles
        ratings_row = QHBoxLayout()
        ratings_row.setSpacing(10)
        self._rate_tiles = {}
        tile_style = (
            "QFrame#ratetile{background:%s;border:1px solid %s;border-radius:8px;}"
            % (window.palette["surface2"], window.palette["border"])
        )
        for pkey, ptitle in (
            ("vndb", tr("VNDB (Weighted / Average)")),
            ("bangumi", "Bangumi"),
            ("egs", tr("ErogameScape (Median / Average)")),
        ):
            tile = QFrame()
            tile.setObjectName("ratetile")
            tile.setStyleSheet(tile_style)
            tbox = QVBoxLayout(tile)
            tbox.setContentsMargins(12, 8, 12, 8)
            tbox.setSpacing(3)
            cap = QLabel(ptitle)
            cap.setObjectName("caps")
            tbox.addWidget(cap)
            val = QLabel("N/A")
            val.setObjectName("h2")
            tbox.addWidget(val)
            sub = QLabel("")
            sub.setObjectName("help")
            sub.setWordWrap(True)
            tbox.addWidget(sub)
            ratings_row.addWidget(tile, 1)
            self._rate_tiles[pkey] = (val, sub)
        summary_col.addLayout(ratings_row)

        self.vndb_info = QLabel("")
        self.vndb_info.setObjectName("help")
        self.vndb_info.setWordWrap(True)
        summary_col.addWidget(self.vndb_info)

        header_row.addLayout(summary_col, 1)
        header_outer.addLayout(header_row)
        body.addWidget(header_card)

        # ---------------- 1. Details & Sources Card ----------------
        details_card, details_box = make_card("GAME DETAILS")
        form = QGridLayout()
        form.setHorizontalSpacing(12)
        form.setVerticalSpacing(9)
        form.setColumnStretch(1, 1)

        form.addWidget(field_label("Title (original)"), 0, 0)
        self.title_edit = QLineEdit(game.get("original") or game.get("title") or "")
        self.title_edit.textChanged.connect(
            lambda txt: self.header_title.setText(txt.strip() or tr("Untitled")))
        form.addWidget(self.title_edit, 0, 1, 1, 2)

        form.addWidget(field_label("Romanised title"), 1, 0)
        self.romanised_edit = QLineEdit(game.get("romanized") or "")
        form.addWidget(self.romanised_edit, 1, 1, 1, 2)

        form.addWidget(field_label("Executable"), 2, 0)
        exe_row = QHBoxLayout()
        exe_row.setSpacing(8)
        self.exe_edit = QLineEdit(game.get("exe") or "")
        self.exe_edit.setPlaceholderText(tr("Path to the game's .exe file"))
        exe_row.addWidget(self.exe_edit, 1)
        browse = QPushButton(tr("Browse\u2026"))
        browse.setAutoDefault(False)
        browse.setFixedWidth(96)
        browse.clicked.connect(self._browse_exe)
        exe_row.addWidget(browse)
        form.addLayout(exe_row, 2, 1, 1, 2)

        # Emulator dropdown + aligned Title ID row
        self._detected_rom_path = (game.get("emulator_rom_path") or "").strip()
        form.addWidget(field_label("Emulator"), 3, 0)
        self.emu_combo = QComboBox()
        for key, label in EMULATOR_CHOICES:
            self.emu_combo.addItem(tr(label), key)
        cur_emu = entry_emulator_key(game) if is_emulator_entry(game) else ""
        emu_idx = self.emu_combo.findData(cur_emu)
        self.emu_combo.setCurrentIndex(emu_idx if emu_idx >= 0 else 0)
        form.addWidget(self.emu_combo, 3, 1, 1, 2)

        self.emu_label = field_label("Title ID")
        form.addWidget(self.emu_label, 4, 0)
        self.emu_row_widget = QWidget()
        self.emu_row_widget.setStyleSheet("background:transparent;")
        emu_row = QHBoxLayout(self.emu_row_widget)
        emu_row.setContentsMargins(0, 0, 0, 0)
        emu_row.setSpacing(8)
        self.emu_tid_edit = QLineEdit(game.get("emulator_title_id") or "")
        emu_row.addWidget(self.emu_tid_edit, 1)
        self.emu_detect_btn = QPushButton(tr("Detect running\u2026"))
        self.emu_detect_btn.setAutoDefault(False)
        self.emu_detect_btn.clicked.connect(self._detect_emulator)
        emu_row.addWidget(self.emu_detect_btn)
        form.addWidget(self.emu_row_widget, 4, 1, 1, 2)
        self.exe_edit.textChanged.connect(self._on_exe_changed)
        self.emu_combo.currentIndexChanged.connect(self._sync_emulator_fields)
        self._sync_emulator_fields()

        from .core import format_time
        form.addWidget(field_label("Total time"), 5, 0)
        time_row = QHBoxLayout()
        time_row.setSpacing(10)
        self.time_edit = QLineEdit(format_time(game.get("total_seconds", 0)))
        self._total_text = self.time_edit.text()
        self.time_edit.setPlaceholderText("e.g. 3h15m, 195m, 3:15:00")
        time_row.addWidget(self.time_edit, 1)
        cur_time = QLabel(tr("Current: %s") % format_time(game.get("total_seconds", 0)))
        cur_time.setObjectName("sub")
        time_row.addWidget(cur_time)
        form.addLayout(time_row, 5, 1, 1, 2)

        form.addWidget(field_label("VNDB ID / link"), 6, 0)
        self.vndb_edit = QLineEdit(game.get("vndb_id") or "")
        self.vndb_edit.setPlaceholderText("v64038 or https://vndb.org/v64038")
        form.addWidget(self.vndb_edit, 6, 1)

        btn_row = QHBoxLayout()
        btn_row.setSpacing(6)
        search_enabled = bool(((window.config or {}).get("vndb") or {}).get("enable_search", True))
        self.search_vndb_btn = QPushButton(tr("Search\u2026"))
        self.search_vndb_btn.setAutoDefault(False)
        self.search_vndb_btn.setVisible(search_enabled)
        self.search_vndb_btn.clicked.connect(self._search_vndb)
        btn_row.addWidget(self.search_vndb_btn)

        self.fetch_btn = QPushButton(tr("Fetch metadata & ratings").replace("&", "&&"))
        self.fetch_btn.setAutoDefault(False)
        self.fetch_btn.clicked.connect(self._fetch_all)
        btn_row.addWidget(self.fetch_btn)

        cover_button = QPushButton(tr("Change cover\u2026"))
        cover_button.setAutoDefault(False)
        cover_button.clicked.connect(self._pick_cover)
        btn_row.addWidget(cover_button)
        form.addLayout(btn_row, 6, 2)

        src_row = QHBoxLayout()
        src_row.setSpacing(16)
        self.manual_box = QCheckBox(tr("Manual (show when VNDB sync is off)"))
        self.manual_box.setChecked(bool(game.get("manual", True)))
        self.manual_box.toggled.connect(self._refresh_summary)
        src_row.addWidget(self.manual_box)
        self.vndb_list_box = QCheckBox(tr("On VNDB List (synced)"))
        self.vndb_list_box.setChecked(bool(game.get("vndb_synced", False)))
        self.vndb_list_box.toggled.connect(self._refresh_summary)
        src_row.addWidget(self.vndb_list_box)
        src_row.addStretch(1)
        form.addLayout(src_row, 7, 1, 1, 2)

        # Collapsible Advanced fields on a transparent background (no dark box)
        self.adv_toggle = QCheckBox(tr("Show advanced fields (extra processes, Bangumi / EGS IDs)"))
        self.adv_toggle.setChecked(False)
        form.addWidget(self.adv_toggle, 8, 1, 1, 2)

        self.adv_panel = QWidget()
        self.adv_panel.setObjectName("transparentpanel")
        self.adv_panel.setStyleSheet("QWidget#transparentpanel{background:transparent;}")
        adv_grid = QGridLayout(self.adv_panel)
        adv_grid.setContentsMargins(0, 4, 0, 0)
        adv_grid.setHorizontalSpacing(12)
        adv_grid.setVerticalSpacing(8)
        adv_grid.setColumnStretch(1, 1)

        adv_grid.addWidget(field_label("Extra process names"), 0, 0)
        self.proc_edit = QLineEdit(", ".join(game.get("process_names") or []))
        self.proc_edit.setPlaceholderText(
            tr("Optional, comma-separated — only needed if the game spawns an .exe outside its folder"))
        adv_grid.addWidget(self.proc_edit, 0, 1)

        adv_grid.addWidget(field_label("Bangumi / EGS ID"), 1, 0)
        id_row = QHBoxLayout()
        id_row.setSpacing(10)
        self.bgm_edit = QLineEdit(game.get("bangumi_id") or "")
        self.bgm_edit.setPlaceholderText(tr("Bangumi ID (auto)"))
        self.egs_edit = QLineEdit(game.get("egs_id") or "")
        self.egs_edit.setPlaceholderText(tr("ErogameScape ID (auto)"))
        id_row.addWidget(self.bgm_edit, 1)
        id_row.addWidget(self.egs_edit, 1)
        adv_grid.addLayout(id_row, 1, 1)
        self.adv_panel.setVisible(False)
        self.adv_toggle.toggled.connect(self.adv_panel.setVisible)
        form.addWidget(self.adv_panel, 9, 0, 1, 3)

        details_box.addLayout(form)
        body.addWidget(details_card)

        # ---------------- 2. Embedded VNDB List Block ----------------
        self.vndb_list_block = VndbListBlock(
            content, window, game, on_updated=self._on_vndb_list_updated
        )
        body.addWidget(self.vndb_list_block)

        # ---------------- 3. Routes Card ----------------
        routes_card, routes_box = make_card("ROUTES")
        routes_box.setSpacing(8)
        hint = QLabel(tr("Track route times manually. Kept with this game without affecting the session clock or statistics."))
        hint.setObjectName("help")
        hint.setWordWrap(True)
        routes_box.addWidget(hint)

        self.routes_editor = RoutesEditor(routes_card, self.window.engine, self.game)
        self.routes_editor.setMinimumHeight(140)
        routes_box.addWidget(self.routes_editor)
        body.addWidget(routes_card)
        body.addStretch(1)

        scroll.setWidget(content)
        outer.addWidget(scroll, 1)

        buttons = QHBoxLayout()
        buttons.setContentsMargins(2, 4, 2, 0)
        buttons.setSpacing(10)
        buttons.addStretch(1)
        cancel = QPushButton(tr("Cancel"))
        cancel.setAutoDefault(False)
        cancel.setMinimumWidth(92)
        cancel.clicked.connect(self.reject)
        save = QPushButton(tr("Save"))
        save.setObjectName("primary")
        save.setAutoDefault(False)
        save.setDefault(False)
        save.setMinimumWidth(92)
        save.clicked.connect(self._save)
        buttons.addWidget(cancel)
        buttons.addWidget(save)
        outer.addLayout(buttons)

        self._fetch_signals = FetchSignals(self)
        self._fetch_signals.done.connect(self._on_fetched)
        self._refresh_summary()
        self._refresh_cover()
        self.vndb_list_block.load_for(self.vndb_edit.text())

    def _build_start_menu(self):
        lib = getattr(self.window, "library_page", None)
        if lib is not None and hasattr(lib, "build_start_menu_for"):
            return lib.build_start_menu_for(
                self._launch_target, parent=self,
                after_action=lambda g, launcher: lib.start_game(g, launcher=launcher),
            )
        menu = QMenu(self)
        menu.addAction(tr("Start (normal)"))
        return menu

    def _launch_target(self):
        # Use currently typed .exe so user can test launching before clicking Save
        exe_text = self.exe_edit.text().strip()
        if exe_text and exe_text != (self.game.get("exe") or "").strip():
            self.game["exe"] = exe_text
        return self.game

    def _on_vndb_list_updated(self):
        self.vndb_list_box.setChecked(bool(self.game.get("vndb_synced", False)))
        self._refresh_summary()

    def _refresh_summary(self, *_args):
        is_manual = bool(self.manual_box.isChecked())
        is_synced = bool(self.vndb_list_box.isChecked())
        if is_manual and is_synced:
            self.source_pill.setText(tr("Manual + VNDB List"))
        elif is_manual:
            self.source_pill.setText(tr("Manual"))
        elif is_synced:
            self.source_pill.setText(tr("Synced from VNDB"))
        else:
            self.source_pill.setText(tr("Hidden"))

        g = self.game
        self.header_meta.setText("%s  \u00b7  %s" % (g.get("developer") or "Unknown", g.get("year") or "????"))

        vn_avg = g.get("rating_average") or "N/A"
        vn_w = g.get("rating_weighted") or vn_avg
        vn_rank = g.get("vndb_rank") or "N/A"
        vn_pop = g.get("vndb_popularity") or "N/A"
        vn_votes = g.get("vndb_votes") or "N/A"
        self._rate_tiles["vndb"][0].setText(
            f"{vn_w} / {vn_avg}" if (vn_w != "N/A" or vn_avg != "N/A") else "N/A"
        )
        self._rate_tiles["vndb"][1].setText(
            f"{tr('Rank')} {vn_rank}  \u00b7  {tr('Popularity')} {vn_pop}\n"
            f"{vn_votes} {tr('votes')}"
        )

        bg_r = g.get("bangumi_rating") or "N/A"
        bg_rank = g.get("bangumi_rank") or "N/A"
        bg_votes = g.get("bangumi_votes") or "N/A"
        self._rate_tiles["bangumi"][0].setText(str(bg_r))
        self._rate_tiles["bangumi"][1].setText(f"{tr('Rank')} {bg_rank}\n{bg_votes} {tr('votes')}")

        eg_m = g.get("egs_median") or "N/A"
        eg_a = g.get("egs_average") or "N/A"
        eg_rank = g.get("egs_rank") or "N/A"
        eg_votes = g.get("egs_votes") or "N/A"
        self._rate_tiles["egs"][0].setText(
            f"{eg_m} / {eg_a}" if (eg_m != "N/A" or eg_a != "N/A") else "N/A"
        )
        self._rate_tiles["egs"][1].setText(
            f"{tr('Rank')} {eg_rank}\n{eg_votes} {tr('votes')}"
        )

        self.vndb_info.setText(self._describe(g))

    def _refresh_cover(self):
        url = (self.game.get("image") or "").strip()
        if not url:
            self._cover_url = ""
            self.cover_thumb.setPixmap(QPixmap())
            self.cover_thumb.setText("VN")
            return
        if url == self._cover_url:
            return
        self._cover_url = url
        request = getattr(self.window, "request_cover", None)
        if callable(request):
            request(url, self._apply_cover)

    def _apply_cover(self, url, image):
        if url != self._cover_url or image is None or image.isNull():
            return
        self.cover_thumb.setPixmap(
            rounded_pixmap(fill_pixmap(image, 96, 136, self.cover_thumb), 8))

    @staticmethod
    def _describe(game):
        labels = game.get("vndb_labels") or []
        vote = game.get("vndb_vote") or ""
        notes = (game.get("vndb_notes") or "").strip()
        parts = []
        if labels:
            parts.append("%s: %s" % (tr("VNDB List"), ", ".join(str(x) for x in labels)))
        if vote:
            parts.append("%s: %s" % (tr("Your vote"), vote))
        if notes:
            parts.append("%s: %s" % (tr("Notes"), notes[:80] + ("…" if len(notes) > 80 else "")))
        return "  \u00b7  ".join(parts)

    def _browse_exe(self):
        from PySide6.QtWidgets import QFileDialog
        path, _ = QFileDialog.getOpenFileName(self, tr("Select executable"), "",
                                              "Executable (*.exe)")
        if path:
            self.exe_edit.setText(str(Path(path).resolve()))
            self.manual_box.setChecked(True)

    def _search_vndb(self):
        seed = self.title_edit.text().strip() or self.romanised_edit.text().strip()
        dlg = VndbSearchDialog(self.window, initial_query=seed)
        if dlg.exec() and dlg.selected:
            info = dlg.selected
            self.vndb_edit.setText(info.get("id") or "")
            if not self.title_edit.text().strip():
                self.title_edit.setText(info.get("original") or info.get("title") or "")
            if not self.romanised_edit.text().strip():
                self.romanised_edit.setText(info.get("romanized") or "")
            self._fetch_all()
            self.vndb_list_block.load_for(self.vndb_edit.text())

    def _pick_cover(self):
        vndb_id = (self.vndb_edit.text() or "").strip()
        match = re.search(r"(v\d+)", vndb_id, re.I)
        if not match:
            QMessageBox.warning(self, tr("Cover"), tr("Set the VNDB id first."))
            return
        dialog = CoverPickerDialog(self.window, match.group(1).lower())
        if dialog.exec() and dialog.selected is not None:
            if dialog.selected:
                self.game["image"] = dialog.selected
            self._refresh_cover()
            store.save_games(self.window.engine.games)
            self.window.now_page.update_from_engine()

    def _fetch_all(self):
        raw_vndb = (self.vndb_edit.text() or "").strip()
        match = re.search(r"(v\d+)", raw_vndb, re.I)
        probe = dict(self.game)
        probe["vndb_id"] = match.group(1).lower() if match else ""
        probe["original"] = self.title_edit.text().strip() or probe.get("original") or ""
        probe["title"] = probe["original"]
        probe["romanized"] = self.romanised_edit.text().strip() or probe.get("romanized") or ""
        probe["bangumi_id"] = self.bgm_edit.text().strip()
        probe["egs_id"] = self.egs_edit.text().strip()
        if not probe["vndb_id"] and not probe["original"] and not probe["romanized"]:
            QMessageBox.warning(self, tr("VNDB"), tr("Enter a VNDB ID or game title first."))
            return
        self.fetch_btn.setEnabled(False)
        self.fetch_btn.setText(tr("Fetching\u2026"))
        app = self.window.app
        signals = self._fetch_signals

        def worker():
            try:
                info = app.fetch_game_ratings(probe, skip_egs_if_blocked=False)
            except Exception:
                info = None
            signals.done.emit(probe, info)

        threading.Thread(target=worker, daemon=True).start()

    def _on_fetched(self, _probe, info):
        self.fetch_btn.setEnabled(True)
        self.fetch_btn.setText(tr("Fetch metadata & ratings").replace("&", "&&"))
        if not info:
            QMessageBox.warning(self, tr("VNDB"), tr("Lookup failed (network?)."))
            return
        if info.get("id"):
            self.vndb_edit.setText(info["id"])
            if info["id"] != self.vndb_list_block.vndb_id:
                self.vndb_list_block.load_for(info["id"])
        merge_vndb(self.game, info)
        if not self.game.get("image") and info.get("image"):
            self.game["image"] = info["image"]
        if not self.title_edit.text().strip():
            self.title_edit.setText(self.game.get("original") or self.game.get("title") or "")
        if not self.romanised_edit.text().strip():
            self.romanised_edit.setText(self.game.get("romanized") or "")
        if info.get("bangumi_id") and not self.bgm_edit.text().strip():
            self.bgm_edit.setText(str(info["bangumi_id"]))
        if info.get("egs_id") and not self.egs_edit.text().strip():
            self.egs_edit.setText(str(info["egs_id"]))
        self._refresh_summary()
        self._refresh_cover()

    def _on_exe_changed(self, text):
        emu = emulator_key_from_exe(text)
        if emu:
            idx = self.emu_combo.findData(emu)
            if idx >= 0 and self.emu_combo.currentIndex() != idx:
                self.emu_combo.setCurrentIndex(idx)

    def _sync_emulator_fields(self, *_args):
        emu = (self.emu_combo.currentData() or "").strip()
        show = bool(emu)
        self.emu_label.setVisible(show)
        self.emu_row_widget.setVisible(show)
        if emu:
            self.emu_tid_edit.setPlaceholderText(_emulator_tid_placeholder(emu))

    def _detect_emulator(self):
        emu = (self.emu_combo.currentData() or "").strip()
        if not emu:
            return
        emu_name = emulator_label(emu) or emu
        games, exes = detect_running_emulator(emu)
        if not games:
            if exes:
                if not self.exe_edit.text().strip():
                    self.exe_edit.setText(exes[0])
                QMessageBox.information(
                    self, tr("Detect running emulator"),
                    tr("%s is running, but no game is started yet.\n\n"
                       "Launch the game inside %s first, then click Detect again "
                       "(or type its Title ID manually).") % (emu_name, emu_name),
                )
            else:
                QMessageBox.information(
                    self, tr("Detect running emulator"),
                    tr("No running %s process was found.\n\n"
                       "Start the game in %s first, or type its Title ID manually.") % (emu_name, emu_name),
                )
            return
        picked = games[0]
        if len(games) > 1:
            labels = [
                f"{g['title_id']} \u2014 {g['game_title']}" if g["game_title"] else g["title_id"]
                for g in games
            ]
            choice, ok = QInputDialog.getItem(
                self, tr("Detect running emulator"),
                tr("Pick the running %s game:") % emu_name, labels, 0, False,
            )
            if not ok:
                return
            picked = games[labels.index(choice)]
        if picked.get("exe"):
            self.exe_edit.setText(picked["exe"])
        self.emu_tid_edit.setText(picked["title_id"])
        if picked.get("rom_path"):
            self._detected_rom_path = picked["rom_path"]
        self._sync_emulator_fields()

    def _save(self):
        from .core import parse_time_input
        exe_text = self.exe_edit.text().strip()
        emu = (self.emu_combo.currentData() or "").strip() or emulator_key_from_exe(exe_text)
        raw_tid = self.emu_tid_edit.text().strip()
        if emu:
            tid = normalize_title_id(emu, raw_tid)
            if not tid:
                emu_name = emulator_label(emu) or emu
                example = _emulator_tid_placeholder(emu)
                QMessageBox.warning(
                    self, tr("Game Details"),
                    tr("Enter a valid %s Title ID (e.g. %s), or start the game and click Detect.")
                    % (emu_name, example),
                )
                return
            self.game["emulator"] = emu
            self.game["emulator_title_id"] = tid
            if emu in ("ryujinx", "eden") and self._detected_rom_path:
                self.game["emulator_rom_path"] = self._detected_rom_path
            elif emu not in ("ryujinx", "eden"):
                self.game.pop("emulator_rom_path", None)
        else:
            self.game.pop("emulator", None)
            self.game.pop("emulator_title_id", None)
            self.game.pop("emulator_rom_path", None)
        self.game["original"] = self.title_edit.text().strip()
        self.game["title"] = self.game["original"]
        self.game["romanized"] = self.romanised_edit.text().strip()
        self.game["exe"] = exe_text
        raw_vndb = (self.vndb_edit.text() or "").strip()
        m = re.search(r"(v\d+)", raw_vndb, re.I)
        self.game["vndb_id"] = m.group(1).lower() if m else raw_vndb
        self.game["bangumi_id"] = self.bgm_edit.text().strip()
        self.game["egs_id"] = self.egs_edit.text().strip()
        self.game["manual"] = bool(self.manual_box.isChecked())
        self.game["vndb_synced"] = bool(self.vndb_list_box.isChecked())
        self.game["process_names"] = [name.strip() for name in
                                      (self.proc_edit.text() or "").split(",")
                                      if name.strip()]
        if self.time_edit.text().strip() != self._total_text.strip():
            # Only when the field really changed: an untouched field must keep
            # its sub-second value, otherwise just fixing a title would drop a
            # fraction and stats.db would be up to 1 s ahead again.
            self.game["total_seconds"] = parse_time_input(self.time_edit.text())
        self.accept()


class SessionsDialog(QDialog):
    """The session log: delete a test launch, selected rows, or a whole range."""

    PER_PAGE = (50, 100, 250, 500, 1000)

    def __init__(self, page, day_from, day_to, only_title=None, only_vndb=None):
        super().__init__(page)
        self.page = page
        self.app = page.app
        self.day_from = day_from
        self.day_to = day_to
        self.only_title = only_title
        self.only_vndb = only_vndb
        self.setWindowTitle(tr("Sessions \u2013 %s") % only_title
                            if only_title else tr("All sessions"))
        self.resize(720, 500)
        outer = QVBoxLayout(self)
        head_row = QHBoxLayout()
        head_row.setContentsMargins(0, 0, 0, 0)
        head_row.setSpacing(8)
        head = QLabel((tr("Sessions of %s between %s and %s")
                       % (only_title, day_from, day_to))
                      if only_title else
                      tr("Every reading session between %s and %s")
                      % (day_from, day_to))
        head.setObjectName("sub")
        head_row.addWidget(head, 1)
        if only_title:
            self.color_btn = QPushButton(tr("Chart color"))
            self.color_btn.setAutoDefault(False)
            self.color_btn.setCursor(Qt.PointingHandCursor)
            self.color_btn.clicked.connect(self._pick_chart_color)
            head_row.addWidget(self.color_btn)
            self._sync_color_btn()
        outer.addLayout(head_row)
        self.note = QLabel("")
        self.note.setObjectName("sub")
        outer.addWidget(self.note)

        # paging: a few hundred rows are fine in a table, a few thousand are
        # not, so the query asks for one page at a time
        self.per_page = int(getattr(page, "sessions_per_page", 100) or 100)
        if self.per_page not in self.PER_PAGE:
            self.per_page = 100
        self.page_index = 0
        self._pages = 1
        pager = QHBoxLayout()
        pager.addWidget(QLabel(tr("Rows per page")))
        self.per_page_box = QComboBox()
        for size in self.PER_PAGE:
            self.per_page_box.addItem(str(size), size)
        self.per_page_box.setCurrentIndex(self.PER_PAGE.index(self.per_page))
        self.per_page_box.currentIndexChanged.connect(self._per_page_changed)
        pager.addWidget(self.per_page_box)
        pager.addStretch(1)
        self.prev_button = QPushButton(tr("\u2039 Previous"))
        self.prev_button.clicked.connect(lambda: self._goto(self.page_index - 1))
        self.next_button = QPushButton(tr("Next \u203a"))
        self.next_button.clicked.connect(lambda: self._goto(self.page_index + 1))
        self.page_label = QLabel("")
        self.page_label.setObjectName("sub")
        pager.addWidget(self.prev_button)
        pager.addWidget(self.page_label)
        pager.addWidget(self.next_button)
        outer.addLayout(pager)

        self.table = QTableWidget(0, 4)
        self.table.setHorizontalHeaderLabels([tr("Date"), tr("Visual novel"),
                                              tr("Length"), tr("Started")])
        self.table.verticalHeader().setVisible(False)
        self.table.setSelectionBehavior(QTableWidget.SelectRows)
        self.table.setSelectionMode(QTableWidget.ExtendedSelection)
        self.table.horizontalHeader().setStretchLastSection(True)
        self.table.setColumnWidth(0, 100)
        self.table.setColumnWidth(1, 300)
        # 2.3.0: movable columns here too, order kept for the next time
        self._remember_header = attach_column_tools(self.table, "sessions",
                                                    page.window)
        outer.addWidget(self.table, 1)

        buttons = QHBoxLayout()
        self.delete_selected = QPushButton("Delete selected")
        self.delete_selected.setObjectName("primary")
        self.delete_selected.clicked.connect(self._delete_selected)
        self.delete_range = QPushButton("Delete whole range")
        self.delete_range.clicked.connect(self._delete_range)
        close = QPushButton("Close")
        close.clicked.connect(self.accept)
        buttons.addWidget(self.delete_selected)
        buttons.addWidget(self.delete_range)
        buttons.addStretch(1)
        buttons.addWidget(close)
        outer.addLayout(buttons)
        self._reload()

    def _sync_color_btn(self):
        if not hasattr(self, "color_btn") or not self.only_title:
            return
        custom = ((self.page.window.config.get("ui") or {}).get("game_colors") or {})
        hx = custom.get(self.only_title) or self.page.chart.colours.get(self.only_title) or CHART_COLOURS[0]
        pix = QPixmap(12, 12)
        pix.fill(Qt.transparent)
        p = QPainter(pix)
        p.setRenderHint(QPainter.Antialiasing)
        p.setBrush(QColor(hx))
        p.setPen(Qt.NoPen)
        p.drawEllipse(1, 1, 10, 10)
        p.end()
        self.color_btn.setIcon(QIcon(pix))

    def _pick_chart_color(self):
        if not self.only_title:
            return
        self.page._pick_game_color(self.only_title)
        self._sync_color_btn()

    def _reload(self):
        from .core import format_time
        stats = getattr(self.app, "stats", None)
        total = (stats.count_sessions(self.day_from, self.day_to,
                                      title=self.only_title,
                                      vndb_id=self.only_vndb)
                 if stats else 0)
        self._pages = max(1, (total + self.per_page - 1) // self.per_page)
        # clamping here keeps the page valid after a delete emptied the last one
        self.page_index = max(0, min(self.page_index, self._pages - 1))
        rows = (stats.sessions(self.day_from, self.day_to,
                               limit=self.per_page,
                               offset=self.page_index * self.per_page,
                               title=self.only_title,
                               vndb_id=self.only_vndb)
                if stats else [])
        self.note.setText(tr("%d sessions") % total if total else "")
        self.page_label.setText(tr("Page %d of %d")
                                % (self.page_index + 1, self._pages))
        self.prev_button.setEnabled(self.page_index > 0)
        self.next_button.setEnabled(self.page_index < self._pages - 1)
        self.table.setRowCount(len(rows))
        for index, (row_id, day, title, seconds, start_ts) in enumerate(rows):
            started = time.strftime("%H:%M", time.localtime(start_ts)) if start_ts else ""
            items = [QTableWidgetItem(str(day)), QTableWidgetItem(title or ""),
                     QTableWidgetItem(format_time(seconds)), QTableWidgetItem(started)]
            for column, item in enumerate(items):
                self.table.setItem(index, column, item)
            self.table.item(index, 0).setData(Qt.UserRole, row_id)

    def _goto(self, index):
        index = max(0, min(index, self._pages - 1))
        if index != self.page_index:
            self.page_index = index
            self._reload()

    def _per_page_changed(self, _index=None):
        size = self.per_page_box.currentData()
        if not size or int(size) == self.per_page:
            return
        self.per_page = int(size)
        self.page.sessions_per_page = self.per_page   # remembered while it runs
        self.page_index = 0
        self._reload()

    def delete(self, ids):
        stats = getattr(self.app, "stats", None)
        if stats and ids:
            stats.delete_sessions(ids)
        self._reload()
        self.page.refresh()

    def _delete_selected(self):
        ids = []
        for index in self.table.selectionModel().selectedRows():
            item = self.table.item(index.row(), 0)
            if item is not None and item.data(Qt.UserRole) is not None:
                ids.append(item.data(Qt.UserRole))
        if not ids:
            QMessageBox.information(self, "Sessions", tr("Select at least one row first."))
            return
        if QMessageBox.question(self, tr("Delete sessions"),
                                tr("Delete %d session(s)? This cannot be undone.") % len(ids)) \
                != QMessageBox.Yes:
            return
        self.delete(ids)

    def _delete_range(self):
        who = ("\u201c%s\u201d" % self.only_title) if self.only_title else "every visual novel"
        if QMessageBox.question(
                self, tr("Delete range"),
                tr("Delete every session of %s between %s and %s?")
                % (who, self.day_from, self.day_to)) != QMessageBox.Yes:
            return
        stats = getattr(self.app, "stats", None)
        if stats:
            if self.only_title or self.only_vndb:
                stats.delete_range_for(self.day_from, self.day_to,
                                       self.only_title, self.only_vndb)
            else:
                stats.delete_range(self.day_from, self.day_to)
        self._reload()
        self.page.refresh()




class _AddGameSignals(QObject):
    done = Signal(int, str, str, object)


class AddGameDialog(QDialog):
    """Add a game by executable + VNDB search (or link/ID) + optional playtime."""

    def __init__(self, window):
        super().__init__(window)
        self.window = window
        self.game = None
        self._req_id = 0
        self._add_req_id = 0
        self._adding = False
        self.setWindowTitle(tr("Add game"))
        self.setMinimumWidth(600)
        outer = QVBoxLayout(self)
        form = QGridLayout()
        form.setHorizontalSpacing(10)
        form.setVerticalSpacing(6)

        def help_label(text, row):
            label = QLabel(tr(text))
            label.setObjectName("help")
            label.setWordWrap(True)
            form.addWidget(label, row, 1, 1, 2)
            return label

        form.addWidget(QLabel(tr("Executable")), 0, 0)
        self.exe_edit = QLineEdit()
        self.exe_edit.setPlaceholderText(tr("Path to the game's .exe file"))
        form.addWidget(self.exe_edit, 0, 1)
        browse = QPushButton(tr("Browse\u2026"))
        browse.setAutoDefault(False)
        browse.clicked.connect(self._browse)
        form.addWidget(browse, 0, 2)
        help_label("Select the .exe file you launch to play the game.", 1)

        self._detected_rom_path = ""
        row_idx = 2
        form.addWidget(QLabel(tr("Emulator")), row_idx, 0)
        self.emu_combo = QComboBox()
        for key, label in EMULATOR_CHOICES:
            self.emu_combo.addItem(tr(label), key)
        form.addWidget(self.emu_combo, row_idx, 1, 1, 2)
        row_idx += 1

        self.emu_tid_label = QLabel(tr("Title ID"))
        self.emu_tid_edit = QLineEdit()
        self.emu_detect_btn = QPushButton(tr("Detect running\u2026"))
        self.emu_detect_btn.setAutoDefault(False)
        self.emu_detect_btn.clicked.connect(self._detect_emulator)
        form.addWidget(self.emu_tid_label, row_idx, 0)
        form.addWidget(self.emu_tid_edit, row_idx, 1)
        form.addWidget(self.emu_detect_btn, row_idx, 2)
        row_idx += 1

        self.emu_hint = QLabel("")
        self.emu_hint.setObjectName("help")
        self.emu_hint.setWordWrap(True)
        form.addWidget(self.emu_hint, row_idx, 1, 1, 2)
        row_idx += 1

        self.emu_combo.currentIndexChanged.connect(self._sync_emulator_fields)
        self.exe_edit.textChanged.connect(self._on_exe_changed)
        self._sync_emulator_fields()

        search_enabled = bool(((window.config or {}).get("vndb") or {}).get("enable_search", True))
        if search_enabled:
            form.addWidget(QLabel(tr("Search VNDB")), row_idx, 0)
            self.search_edit = QLineEdit()
            self.search_edit.setPlaceholderText(tr("Search by title (e.g. Steins;Gate, CLANNAD)…"))
            self.search_edit.returnPressed.connect(self._search_vndb)
            form.addWidget(self.search_edit, row_idx, 1)
            self.search_btn = QPushButton(tr("Search"))
            self.search_btn.setAutoDefault(False)
            self.search_btn.clicked.connect(self._search_vndb)
            form.addWidget(self.search_btn, row_idx, 2)
            row_idx += 1

            self.search_status = QLabel("")
            self.search_status.setObjectName("help")
            self.search_status.hide()
            form.addWidget(self.search_status, row_idx, 1, 1, 2)
            row_idx += 1

            self.search_list = QListWidget()
            self.search_list.setMaximumHeight(135)
            self.search_list.hide()
            self.search_list.itemClicked.connect(self._pick_search_result)
            self.search_list.itemDoubleClicked.connect(self._pick_search_result)
            form.addWidget(self.search_list, row_idx, 1, 1, 2)
            row_idx += 1
        else:
            self.search_edit = None
            self.search_list = None

        form.addWidget(QLabel(tr("VNDB ID / link")), row_idx, 0)
        self.vndb_edit = QLineEdit()
        self.vndb_edit.setPlaceholderText("v64038 or https://vndb.org/v64038")
        form.addWidget(self.vndb_edit, row_idx, 1, 1, 2)
        row_idx += 1
        help_label(
            "Paste a VNDB page link (e.g. https://vndb.org/v64038) or ID (v64038), or pick a result above.",
            row_idx,
        )
        row_idx += 1

        form.addWidget(QLabel(tr("Previous play time")), row_idx, 0)
        self.time_edit = QLineEdit()
        self.time_edit.setPlaceholderText("0h")
        form.addWidget(self.time_edit, row_idx, 1, 1, 2)
        row_idx += 1
        help_label("Optional. Existing playtime before adding to Hygger Presence (e.g. 3h15m, 195m, 3:15:00).", row_idx)
        row_idx += 1

        form.addWidget(QLabel(tr("Extra process names")), row_idx, 0)
        self.proc_edit = QLineEdit()
        form.addWidget(self.proc_edit, row_idx, 1, 1, 2)
        row_idx += 1
        help_label(
            "Optional, comma-separated. Only needed if the game runs under an .exe outside its folder.",
            row_idx,
        )
        row_idx += 1

        form.setRowStretch(row_idx, 1)
        outer.addLayout(form)

        buttons = QHBoxLayout()
        self.add_status = QLabel("")
        self.add_status.setObjectName("sub")
        self.add_status.hide()
        buttons.addWidget(self.add_status)
        buttons.addStretch(1)
        self.cancel_btn = QPushButton(tr("Cancel"))
        self.cancel_btn.setAutoDefault(False)
        self.cancel_btn.clicked.connect(self.reject)
        self.add_btn = QPushButton(tr("Add"))
        self.add_btn.setObjectName("primary")
        self.add_btn.setAutoDefault(False)
        self.add_btn.setDefault(False)
        self.add_btn.clicked.connect(self._add)
        buttons.addWidget(self.cancel_btn)
        buttons.addWidget(self.add_btn)
        outer.addLayout(buttons)

        self._search_signals = VndbSearchSignals(self)
        self._search_signals.done.connect(self._on_search_results)
        self._add_signals = _AddGameSignals(self)
        self._add_signals.done.connect(self._on_add_fetched)

    def _on_exe_changed(self, text):
        emu = emulator_key_from_exe(text)
        if emu:
            idx = self.emu_combo.findData(emu)
            if idx >= 0 and self.emu_combo.currentIndex() != idx:
                self.emu_combo.setCurrentIndex(idx)

    def _sync_emulator_fields(self, *_args):
        emu = (self.emu_combo.currentData() or "").strip()
        show = bool(emu)
        for w in (self.emu_tid_label, self.emu_tid_edit, self.emu_detect_btn, self.emu_hint):
            w.setVisible(show)
        if emu:
            self.emu_tid_edit.setPlaceholderText(_emulator_tid_placeholder(emu))
            self.emu_hint.setText(_emulator_tid_hint(emu))

    def _detect_emulator(self):
        emu = (self.emu_combo.currentData() or "").strip()
        if not emu:
            return
        emu_name = emulator_label(emu) or emu
        games, exes = detect_running_emulator(emu)
        if not games:
            if exes:
                if not self.exe_edit.text().strip():
                    self.exe_edit.setText(exes[0])
                QMessageBox.information(
                    self, tr("Detect running emulator"),
                    tr("%s is running, but no game is started yet.\n\n"
                       "Launch the game inside %s first, then click Detect again "
                       "(or type its Title ID manually).") % (emu_name, emu_name),
                )
            else:
                QMessageBox.information(
                    self, tr("Detect running emulator"),
                    tr("No running %s process was found.\n\n"
                       "Start the game in %s first, or type its Title ID manually.") % (emu_name, emu_name),
                )
            return
        picked = games[0]
        if len(games) > 1:
            labels = [
                f"{g['title_id']} \u2014 {g['game_title']}" if g["game_title"] else g["title_id"]
                for g in games
            ]
            choice, ok = QInputDialog.getItem(
                self, tr("Detect running emulator"),
                tr("Pick the running %s game:") % emu_name, labels, 0, False,
            )
            if not ok:
                return
            picked = games[labels.index(choice)]
        if picked.get("exe"):
            self.exe_edit.setText(picked["exe"])
        self.emu_tid_edit.setText(picked["title_id"])
        if picked.get("rom_path"):
            self._detected_rom_path = picked["rom_path"]
        if self.search_edit is not None and picked.get("game_title") and not self.search_edit.text().strip():
            self.search_edit.setText(picked["game_title"])

    def _browse(self):
        from PySide6.QtWidgets import QFileDialog
        path, _ = QFileDialog.getOpenFileName(self, tr("Select game executable"), "",
                                              "Executable (*.exe)")
        if path:
            resolved = str(Path(path).resolve())
            self.exe_edit.setText(resolved)
            if (self.search_edit is not None
                    and not self.search_edit.text().strip()
                    and not is_known_emulator_exe(resolved)):
                self.search_edit.setText(Path(path).stem)

    def _search_vndb(self):
        if self.search_edit is None:
            return
        query = self.search_edit.text().strip()
        if not query:
            return
        self._req_id += 1
        rid = self._req_id
        self.search_btn.setEnabled(False)
        self.search_status.setText(tr("Searching VNDB…"))
        self.search_status.show()
        self.search_list.clear()
        app = self.window.app
        signals = self._search_signals

        def worker():
            try:
                rows = app.search_vndb(query, limit=12)
            except Exception:
                rows = []
            signals.done.emit(rid, rows)

        threading.Thread(target=worker, daemon=True).start()

    def _on_search_results(self, rid, rows):
        if rid != self._req_id or self.search_edit is None:
            return
        self.search_btn.setEnabled(True)
        self.search_list.clear()
        if not rows:
            self.search_list.hide()
            self.search_status.setText(tr("No matching visual novels found."))
            self.search_status.show()
            return
        self.search_status.setText(tr("Click a result to fill the VNDB ID:"))
        self.search_status.show()
        for info in rows:
            title = info.get("original") or info.get("title") or info.get("id")
            rom = info.get("romanized") or ""
            extra = f" / {rom}" if rom and rom != title else ""
            item = QListWidgetItem("[%s] %s%s (%s)" % (
                info.get("id", ""), title, extra, info.get("year") or "????"))
            item.setData(Qt.UserRole, info)
            self.search_list.addItem(item)
        self.search_list.show()

    def _pick_search_result(self, item):
        info = item.data(Qt.UserRole) or {}
        if info.get("id"):
            self.vndb_edit.setText(info["id"])

    def reject(self):
        self._add_req_id += 1
        self._adding = False
        super().reject()

    def _set_adding_state(self, busy):
        self._adding = bool(busy)
        self.add_btn.setEnabled(not busy)
        self.add_btn.setText(tr("Adding\u2026") if busy else tr("Add"))
        for w in (self.exe_edit, self.vndb_edit, self.time_edit, self.proc_edit,
                  self.emu_combo, self.emu_tid_edit, self.emu_detect_btn):
            w.setEnabled(not busy)
        if self.search_edit is not None:
            self.search_edit.setEnabled(not busy)
            self.search_btn.setEnabled(not busy)
        if busy:
            self.add_status.setText(tr("Fetching metadata & ratings\u2026"))
            self.add_status.show()
        else:
            self.add_status.setText("")
            self.add_status.hide()

    def _add(self):
        if self._adding:
            return
        exe = self.exe_edit.text().strip()
        if not exe or not Path(exe).exists():
            QMessageBox.warning(self, tr("Add game"), tr("Pick an existing .exe first."))
            return
        emu = (self.emu_combo.currentData() or "").strip() or emulator_key_from_exe(exe)
        if emu:
            tid = normalize_title_id(emu, self.emu_tid_edit.text())
            if not tid:
                emu_name = emulator_label(emu) or emu
                example = _emulator_tid_placeholder(emu)
                QMessageBox.warning(
                    self, tr("Add game"),
                    tr("Enter a valid %s Title ID (e.g. %s), or start the game and click Detect.")
                    % (emu_name, example),
                )
                return
        match = re.search(r"(v\d+)", self.vndb_edit.text() or "", re.I)
        if not match:
            QMessageBox.warning(self, tr("Add game"),
                                tr("Enter a VNDB ID (e.g. v64038) or pick a game from VNDB search."))
            return
        vndb_id = match.group(1).lower()
        self._add_req_id += 1
        rid = self._add_req_id
        self._set_adding_state(True)
        app = self.window.app
        signals = self._add_signals

        def worker():
            try:
                info = app.fetch_game_ratings({"vndb_id": vndb_id}, skip_egs_if_blocked=True)
            except Exception:
                info = None
            try:
                signals.done.emit(rid, exe, vndb_id, info)
            except Exception:
                pass

        threading.Thread(target=worker, daemon=True).start()

    def _on_add_fetched(self, rid, exe, vndb_id, info):
        if rid != self._add_req_id:
            return
        self._set_adding_state(False)
        if not info or not info.get("id"):
            QMessageBox.warning(self, tr("Add game"),
                                tr("Could not fetch that VN from VNDB (network?)."))
            return
        from .core import parse_time_input
        self.game = {
            "exe": exe, "vndb_id": vndb_id,
            "title": info.get("title") or Path(exe).stem,
            "original": info.get("original") or info.get("title") or Path(exe).stem,
            "romanized": info.get("romanized") or "",
            "image": info.get("image") or "",
            "developer": info.get("developer") or "Unknown",
            "year": info.get("year") or "????",
            "rating_average": info.get("rating_average") or "N/A",
            "rating_weighted": info.get("rating_weighted") or "N/A",
            "vndb_rank": info.get("vndb_rank") or "N/A",
            "vndb_popularity": info.get("vndb_popularity") or "N/A",
            "vndb_votes": info.get("vndb_votes") or "N/A",
            "bangumi_id": info.get("bangumi_id") or "",
            "bangumi_rating": info.get("bangumi_rating") or "N/A",
            "bangumi_rank": info.get("bangumi_rank") or "N/A",
            "bangumi_votes": info.get("bangumi_votes") or "N/A",
            "egs_id": info.get("egs_id") or "",
            "egs_median": info.get("egs_median") or "N/A",
            "egs_average": info.get("egs_average") or "N/A",
            "egs_rank": info.get("egs_rank") or "N/A",
            "egs_votes": info.get("egs_votes") or "N/A",
            "manual": True,
            "process_names": [name.strip() for name in
                              (self.proc_edit.text() or "").split(",") if name.strip()],
            "total_seconds": parse_time_input(self.time_edit.text()),
        }
        emu = (self.emu_combo.currentData() or "").strip() or emulator_key_from_exe(exe)
        if emu:
            tid = normalize_title_id(emu, self.emu_tid_edit.text())
            if tid:
                self.game["emulator"] = emu
                self.game["emulator_title_id"] = tid
                if emu in ("ryujinx", "eden") and self._detected_rom_path:
                    self.game["emulator_rom_path"] = self._detected_rom_path
        self.accept()


class LauncherDialog(QDialog):
    """Everything about one launcher in a single window, per type.

    Locale Emulator: name, LEProc.exe, profile, generated command (read only).
    GalFC:           name, GalFC.exe, generated command (read only).
    Custom:          name, command (editable).
    """

    def __init__(self, page, launcher=None, kind="custom"):
        super().__init__(page)
        self.page = page
        self.launcher = launcher if launcher is not None else {}
        is_edit = launcher is not None
        self.setWindowTitle("Edit launcher" if is_edit else tr("Add launcher"))
        self.setMinimumWidth(560)
        outer = QVBoxLayout(self)
        self.form = QGridLayout()
        self.form.setHorizontalSpacing(10)
        self._rows = {}

        def add_row(key, caption, widget, button=None):
            row = self.form.rowCount()
            label = QLabel(caption)
            self.form.addWidget(label, row, 0)
            self.form.addWidget(widget, row, 1)
            if button is not None:
                self.form.addWidget(button, row, 2)
            self._rows[key] = (label, widget, button)
            return row

        self.name_edit = QLineEdit(self.launcher.get("name", ""))
        add_row("name", tr("Name"), self.name_edit)

        self.type_box = QComboBox()
        self.type_box.addItems(["Locale Emulator", "GalFC", "Custom command"])
        order = {"le": 0, "galfc": 1, "custom": 2}
        self.type_box.setCurrentIndex(order.get(kind, 2))
        add_row("type", "Type", self.type_box)

        self.le_edit = QLineEdit(self.launcher.get("le_path", ""))
        le_browse = QPushButton("Browse\u2026")
        le_browse.clicked.connect(self._browse_le)
        add_row("le_path", tr("LEProc.exe"), self.le_edit, le_browse)

        self.profile_box = QComboBox()
        add_row("profile", tr("LE profile"), self.profile_box)

        self.galfc_edit = QLineEdit(self.launcher.get("galfc_path", ""))
        galfc_browse = QPushButton("Browse\u2026")
        galfc_browse.clicked.connect(self._browse_galfc)
        add_row("galfc", "GalFC.exe", self.galfc_edit, galfc_browse)

        self.command_edit = QLineEdit(self.launcher.get("command", ""))
        add_row("command", tr("Command"), self.command_edit)

        outer.addLayout(self.form)
        self.command_help = QLabel("")
        self.command_help.setObjectName("help")
        self.command_help.setWordWrap(True)
        outer.addWidget(self.command_help)

        buttons = QHBoxLayout()
        buttons.addStretch(1)
        cancel = QPushButton("Cancel")
        cancel.clicked.connect(self.reject)
        save = QPushButton("Save")
        save.setObjectName("primary")
        save.clicked.connect(self._save)
        buttons.addWidget(cancel)
        buttons.addWidget(save)
        outer.addLayout(buttons)

        self.type_box.currentIndexChanged.connect(self._sync)
        self.profile_box.currentIndexChanged.connect(self._sync_command)
        self.le_edit.textChanged.connect(self._sync_command)
        self.galfc_edit.textChanged.connect(self._sync_command)
        self._load_profiles()
        self._sync()

    def _kind(self):
        return {0: "le", 1: "galfc", 2: "custom"}[self.type_box.currentIndex()]

    def _show(self, key, visible):
        label, widget, button = self._rows[key]
        for item in (label, widget, button):
            if item is not None:
                item.setVisible(visible)

    def _sync(self):
        kind = self._kind()
        self._show("type", False)          # the type is fixed by the menu entry
        self._show("le_path", kind == "le")
        self._show("profile", kind == "le")
        self._show("galfc", kind == "galfc")
        self._rows["command"][0].setText(tr("Command"))
        self.command_edit.setReadOnly(kind != "custom")
        if kind == "le" and not self.name_edit.text().strip():
            self.name_edit.setText("LE \u2013 %s" % (self.profile_box.currentText() or "profile"))
        self._sync_command()
        self.adjustSize()

    def _sync_command(self, *_args):
        kind = self._kind()
        if kind == "le":
            profile = self.profile_box.currentText()
            self.command_edit.setText('"%s" -runas %s "%%1"'
                                      % (self.le_edit.text().strip(),
                                         self.profile_box.currentData() or ""))
            self.command_help.setText("Generated from LEProc.exe and the profile (%s) \u2013 "
                                      "read only. %%1 is the game." % (profile or "none"))
        elif kind == "galfc":
            self.command_edit.setText('"%s" "%%1"' % self.galfc_edit.text().strip())
            self.command_help.setText("Generated from GalFC.exe \u2013 read only. "
                                      "%%1 is the game.")
        else:
            self.command_help.setText("Use %1 for the game path, e.g. "
                                      '\u201c"C:\\tool.exe\u201d "%1"\u201d.')

    def _profiles(self):
        path = self.le_edit.text().strip()
        if not path:
            return []
        config_path = Path(path).parent / "LEConfig.xml"
        if not config_path.exists():
            return []
        try:
            import xml.etree.ElementTree as ET
            root = ET.parse(config_path).getroot()
            return [(profile.get("Name") or "Unnamed", profile.get("Guid") or "")
                    for profile in root.findall(".//Profile") if profile.get("Guid")]
        except Exception:
            return []

    def _load_profiles(self):
        current = self.profile_box.currentData() or self.launcher.get("guid")
        self.profile_box.clear()
        for name, guid in self._profiles():
            self.profile_box.addItem(name, guid)
        if current:
            index = self.profile_box.findData(current)
            if index >= 0:
                self.profile_box.setCurrentIndex(index)

    def _browse_le(self):
        from PySide6.QtWidgets import QFileDialog
        path, _ = QFileDialog.getOpenFileName(self, "Select LEProc.exe", "",
                                              "LEProc.exe (LEProc.exe);;Executable (*.exe)")
        if path:
            self.le_edit.setText(path)
            self._load_profiles()

    def _browse_galfc(self):
        from PySide6.QtWidgets import QFileDialog
        path, _ = QFileDialog.getOpenFileName(self, "Select GalFC.exe", "",
                                              "GalFC.exe (GalFC.exe);;Executable (*.exe)")
        if path:
            self.galfc_edit.setText(path)
            self.adjustSize()

    def _save(self):
        name = self.name_edit.text().strip()
        if not name:
            QMessageBox.warning(self, tr("Launcher"), tr("A name is required."))
            return
        kind = self._kind()
        launcher = {"name": name, "type": kind}
        if kind == "le":
            path = self.le_edit.text().strip()
            if not path:
                QMessageBox.warning(self, tr("Launcher"), tr("Select LEProc.exe."))
                return
            if not self.profile_box.currentData():
                QMessageBox.warning(self, tr("Launcher"), tr("Select an LE profile."))
                return
            launcher["le_path"] = path
            launcher["guid"] = self.profile_box.currentData()
        elif kind == "galfc":
            path = self.galfc_edit.text().strip()
            if not path:
                QMessageBox.warning(self, tr("Launcher"), tr("Select GalFC.exe."))
                return
            launcher["galfc_path"] = path
        else:
            command = self.command_edit.text().strip()
            if not command:
                QMessageBox.warning(self, tr("Launcher"), tr("Enter a command."))
                return
            launcher["command"] = command
        self.launcher.clear()
        self.launcher.update(launcher)
        self.accept()


class LeProfilesDialog(QDialog):
    """Pick any number of Locale Emulator profiles (checkboxes + select all)."""

    def __init__(self, page, existing):
        super().__init__(page)
        self.existing = existing
        self.setWindowTitle("Locale Emulator profiles")
        self.setMinimumWidth(460)
        outer = QVBoxLayout(self)
        outer.addWidget(QLabel(tr("LEProc.exe")))
        row = QHBoxLayout()
        self.path_edit = QLineEdit()
        row.addWidget(self.path_edit, 1)
        browse = QPushButton("Browse\u2026")
        browse.clicked.connect(self._browse)
        row.addWidget(browse)
        outer.addLayout(row)

        outer.addWidget(QLabel("Profiles to add"))
        self.list = QListWidget()
        outer.addWidget(self.list, 1)

        select_row = QHBoxLayout()
        all_button = QPushButton("Select all")
        all_button.clicked.connect(lambda: self._check(True))
        none_button = QPushButton("Deselect all")
        none_button.clicked.connect(lambda: self._check(False))
        select_row.addWidget(all_button)
        select_row.addWidget(none_button)
        select_row.addStretch(1)
        outer.addLayout(select_row)

        buttons = QHBoxLayout()
        buttons.addStretch(1)
        cancel = QPushButton("Cancel")
        cancel.clicked.connect(self.reject)
        add = QPushButton("Add selected")
        add.setObjectName("primary")
        add.clicked.connect(self._accept)
        buttons.addWidget(cancel)
        buttons.addWidget(add)
        outer.addLayout(buttons)

        # reuse the path remembered by an existing LE launcher
        for launcher in existing:
            if launcher.get("type") == "le" and launcher.get("le_path"):
                self.path_edit.setText(launcher["le_path"])
                break
        self._load()

    def _browse(self):
        from PySide6.QtWidgets import QFileDialog
        path, _ = QFileDialog.getOpenFileName(self, "Select LEProc.exe", "",
                                              "LEProc.exe (LEProc.exe);;Executable (*.exe)")
        if path:
            self.path_edit.setText(path)
            self._load()

    def _profiles(self):
        path = self.path_edit.text().strip()
        if not path:
            return []
        config_path = Path(path).parent / "LEConfig.xml"
        if not config_path.exists():
            return []
        try:
            import xml.etree.ElementTree as ET
            root = ET.parse(config_path).getroot()
            return [(profile.get("Name") or "Unnamed", profile.get("Guid") or "")
                    for profile in root.findall(".//Profile") if profile.get("Guid")]
        except Exception:
            return []

    def _load(self):
        self.list.clear()
        taken = {l.get("guid") for l in self.existing if l.get("type") == "le"}
        for name, guid in self._profiles():
            item = QListWidgetItem(name)
            item.setFlags(item.flags() | Qt.ItemIsUserCheckable)
            item.setCheckState(Qt.Unchecked)
            item.setData(Qt.UserRole, guid)
            if guid in taken:
                item.setFlags(item.flags() & ~Qt.ItemIsEnabled)
                item.setText(tr("%s (already added)") % name)
            self.list.addItem(item)
        if not self.list.count():
            item = QListWidgetItem("Select LEProc.exe first (LEConfig.xml next to it)")
            item.setFlags(Qt.NoItemFlags)
            self.list.addItem(item)

    def _check(self, state):
        for index in range(self.list.count()):
            item = self.list.item(index)
            if item.flags() & Qt.ItemIsEnabled:
                item.setCheckState(Qt.Checked if state else Qt.Unchecked)

    def _accept(self):
        self.accept()

    def selection(self):
        path = self.path_edit.text().strip()
        chosen = []
        for index in range(self.list.count()):
            item = self.list.item(index)
            if (item.flags() & Qt.ItemIsEnabled) and item.checkState() == Qt.Checked:
                chosen.append((item.text(), item.data(Qt.UserRole), path))
        return chosen


class CalendarPopup(QWidget):
    """Small frameless calendar used by the From / To buttons."""

    picked = Signal(object)

    def __init__(self, parent, current):
        super().__init__(parent, Qt.Popup)
        from PySide6.QtGui import QTextCharFormat
        from PySide6.QtWidgets import QCalendarWidget
        self.setObjectName("popup")
        layout = QVBoxLayout(self)
        layout.setContentsMargins(8, 8, 8, 8)
        self.calendar = QCalendarWidget()
        self.calendar.setGridVisible(False)
        self.calendar.setVerticalHeaderFormat(QCalendarWidget.NoVerticalHeader)
        self.calendar.setHorizontalHeaderFormat(QCalendarWidget.ShortDayNames)
        self.calendar.setNavigationBarVisible(True)
        theme = getattr(getattr(parent, "window", None), "palette", DARK)
        normal = QTextCharFormat()
        normal.setForeground(QColor(theme["text"]))
        for day in (Qt.Saturday, Qt.Sunday):
            self.calendar.setWeekdayTextFormat(day, normal)
        header = QTextCharFormat()
        header.setForeground(QColor(theme["subtext"]))
        self.calendar.setHeaderTextFormat(header)
        self.calendar.setSelectedDate(current)
        self.calendar.clicked.connect(self._pick)
        layout.addWidget(self.calendar)

    def _pick(self, value):
        self.picked.emit(value.toPython())
        self.close()


class CardFrame(QFrame):
    """A VN cell: click selects, double click opens its sessions."""

    clicked = Signal()
    double = Signal()

    def __init__(self, palette_map=None):
        super().__init__()
        self.setObjectName("card")
        self.setCursor(Qt.PointingHandCursor)
        self._selected = False
        self._palette_map = dict(palette_map or {})
        self._apply_style()

    def _apply_style(self):
        accent = self._palette_map.get("accent", "#5b8def")
        border = ("2px solid %s" % accent) if self._selected else "2px solid transparent"
        try:
            self.setStyleSheet(STAT_CARD_QSS % dict(self._palette_map, border=border))
        except (KeyError, TypeError):
            pass

    def mousePressEvent(self, event):
        self.clicked.emit()
        super().mousePressEvent(event)

    def mouseDoubleClickEvent(self, event):
        self.double.emit()
        super().mouseDoubleClickEvent(event)

    def set_selected(self, flag):
        flag = bool(flag)
        if flag == self._selected:
            return
        self._selected = flag
        self._apply_style()
        # the inline stylesheet is not always repainted on its own
        self.update()


class _CoverBridge(QObject):
    done = Signal(object)


class CoverPickerDialog(QDialog):
    """Pick one of the VN covers from vndb.org/v<id>/cv (the API only gives one)."""

    def __init__(self, window, vndb_id):
        super().__init__(window)
        self.window = window
        self.vndb_id = vndb_id
        self.selected = None
        self.setWindowTitle("Choose a cover")
        self.resize(560, 480)
        outer = QVBoxLayout(self)
        outer.addWidget(QLabel(tr("Covers of https://vndb.org/%s") % vndb_id))
        self.status = QLabel("Loading\u2026")
        self.status.setObjectName("sub")
        outer.addWidget(self.status)

        from PySide6.QtWidgets import QScrollArea
        self.area = QScrollArea()
        self.area.setWidgetResizable(True)
        self.area.setFrameShape(QFrame.NoFrame)
        inner = QWidget()
        self.grid = QGridLayout(inner)
        self.grid.setSpacing(10)
        self.area.setWidget(inner)
        outer.addWidget(self.area, 1)

        buttons = QHBoxLayout()
        self.use_button = QPushButton("Use selected")
        self.use_button.setObjectName("primary")
        self.use_button.setEnabled(False)
        self.use_button.clicked.connect(self.accept)
        default = QPushButton("Reset to default")
        default.clicked.connect(self._reset)
        cancel = QPushButton("Cancel")
        cancel.clicked.connect(self.reject)
        buttons.addWidget(self.use_button)
        buttons.addWidget(default)
        buttons.addStretch(1)
        buttons.addWidget(cancel)
        outer.addLayout(buttons)

        self.buttons = {}
        self._bridge = _CoverBridge(self)
        self._bridge.done.connect(self._on_urls)
        threading.Thread(target=self._fetch, daemon=True).start()

    def _fetch(self):
        try:
            from .vndb import cover_urls
            urls, error = cover_urls(self.vndb_id), None
        except Exception as exception:
            urls, error = [], str(exception)
        self._bridge.done.emit((urls, error))

    def _on_urls(self, payload):
        urls, error = payload
        if error:
            self.status.setText(tr("Could not load the cover page: %s") % error)
            return
        if not urls:
            self.status.setText(tr("No covers found for this VN."))
            return
        self.status.setText(tr("%d cover(s) \u2013 click one") % len(urls))
        self._build(urls)

    def _build(self, urls):
        for index, url in enumerate(urls):
            button = QToolButton()
            button.setObjectName("cover")
            button.setCursor(Qt.PointingHandCursor)
            button.setFixedSize(110, 150)
            button.setToolTip(url)
            button.setProperty("cover_url", url)
            button.clicked.connect(lambda _c=False, u=url: self._select(u))
            self.grid.addWidget(button, index // 4, index % 4)
            self.buttons[url] = button
            self.window.request_cover(url, self._set_icon)

    def _set_icon(self, url, image):
        button = self.buttons.get(url)
        if button is None or image is None:
            return
        from PySide6.QtGui import QPixmap
        pixmap = QPixmap.fromImage(image).scaled(100, 140, Qt.KeepAspectRatio,
                                                 Qt.SmoothTransformation)
        button.setIcon(QIcon(pixmap))
        button.setIconSize(pixmap.size())

    def _select(self, url):
        self.selected = url
        self.use_button.setEnabled(True)
        for other, button in self.buttons.items():
            button.setStyleSheet("border: 2px solid #5b8def;" if other == url else "")

    def _reset(self):
        self.selected = ""
        self.accept()


# --------------------------------------------------------------------------- window
class MainWindow(ScreenshotMixin, QMainWindow):
    def __init__(self, app):
        super().__init__()
        self.app = app
        self.engine = app.engine
        self.config = app.config
        # 2.3.2: the light theme used to be session-only; the choice is kept now
        stored_theme = str((self.config or {}).get("theme") or "").strip().lower()
        stored_seed = str((self.config or {}).get("m3e_seed") or M3E_SEED_DEFAULT).strip()
        self.palette = resolve_theme_palette(stored_theme, stored_seed)
        qapp = QApplication.instance()
        if qapp is not None and not isinstance(qapp.style(), NoFocusRectStyle):
            qapp.setStyle(NoFocusRectStyle(qapp.style()))
        self.visible_games = []
        self._cover_callbacks = {}

        self.setWindowTitle("Hygger Presence")
        self.setWindowFlags(Qt.FramelessWindowHint | Qt.Window)
        # Starting size in logical pixels: small enough to sit next to the game
        # on a 1080p screen, big enough for four cover cards in a row. 2.3.0
        # remembers the size and place the user picked last time.
        width, height = 1120, 780
        screen = QApplication.primaryScreen()
        area = (screen.availableGeometry() if screen is not None
                else QRect(0, 0, 1920, 1080))
        width = min(width, area.width() - 40)
        height = min(height, area.height() - 40)
        position = None
        self._start_maximised = False
        self._geometry_saved = False
        saved = self.config.get("window") or {}
        if isinstance(saved, dict):
            try:
                stored_w = int(saved.get("w") or 0)
                stored_h = int(saved.get("h") or 0)
            except (TypeError, ValueError):
                stored_w = stored_h = 0
            if stored_w >= 940 and stored_h >= 640:
                width = min(stored_w, area.width())
                height = min(stored_h, area.height())
            try:
                x = int(saved.get("x"))
                y = int(saved.get("y"))
            except (TypeError, ValueError):
                x = y = None
            if x is not None and y is not None:
                # only reuse the place if a usable part of the window is on this
                # screen (the monitor layout may have changed since last time)
                visible = QRect(x, y, width, height).intersected(area)
                if visible.width() >= 300 and visible.height() >= 200:
                    position = (x, y)
            self._start_maximised = bool(saved.get("max"))
        self.resize(width, height)
        if position is not None:
            self.move(position[0], position[1])
        self.setMinimumSize(940, 640)

        shell = QWidget()
        self.setCentralWidget(shell)
        column = QVBoxLayout(shell)
        column.setContentsMargins(0, 0, 0, 0)
        column.setSpacing(0)

        self.title_bar = TitleBar(self, self.toggle_theme)
        self.burger = QToolButton()
        self.burger.setObjectName("burger")
        self.burger.setIcon(paint_burger(18))
        self.burger.setIconSize(QSize(18, 18))
        self.burger.setCursor(Qt.PointingHandCursor)
        self.burger.setToolTip(tr("Show / hide the sidebar"))
        self.burger.clicked.connect(self.toggle_sidebar)
        self._burger_active = True
        self.title_bar.layout().insertWidget(0, self.burger)
        # a QFrame wrapper paints reliably (a python QWidget subclass does not
        # always honour a stylesheet background)
        self.title_frame = TitleStrip()
        self.title_frame.setObjectName("titlebar")
        frame_layout = QVBoxLayout(self.title_frame)
        frame_layout.setContentsMargins(0, 0, 0, 0)
        frame_layout.setSpacing(0)
        frame_layout.addWidget(self.title_bar)
        # a real widget line, drawn by QStyle: stylesheets/palette fills on the
        # strip itself never showed up, a frame line is painted by the style
        self.title_line = TitleLine()
        frame_layout.addWidget(self.title_line)
        column.addWidget(self.title_frame)

        body = QHBoxLayout()
        body.setContentsMargins(0, 0, 0, 0)
        body.setSpacing(0)
        column.addLayout(body, 1)

        sidebar = QFrame()
        sidebar.setObjectName("sidebar")
        sidebar.setFixedWidth(190)
        side_column = QVBoxLayout(sidebar)
        side_column.setContentsMargins(EDGE, 14, EDGE, 10)
        side_column.setSpacing(4)
        self.nav_buttons = []
        self._nav_icon_kinds = ("library", "detection", "statistics", "screenshots", "settings")
        for index, label in enumerate((tr("Library"), tr("Detection"),
                                       tr("Statistics"), tr("Screenshots"),
                                       tr("Settings"))):
            button = QPushButton(label)
            button.setObjectName("nav")
            button.setCheckable(True)
            button.setChecked(index == 0)
            button.setCursor(Qt.PointingHandCursor)
            button.clicked.connect(lambda _c=False, i=index: self.go(i))
            side_column.addWidget(button)
            self.nav_buttons.append(button)
        self._side_layout = side_column
        side_column.addStretch(1)
        self.status_label = QLabel(tr("Waiting for a game…"))
        self.status_label.setObjectName("sub")
        self.status_label.setWordWrap(True)
        side_column.addWidget(self.status_label)
        self.status_label.setVisible(False)   # the bottom bar shows it now
        # quiet "update available" hint - no tray balloons / toasts at all
        self.update_hint = QLabel("")
        self.update_hint.setObjectName("sub")
        self.update_hint.setWordWrap(True)
        self.update_hint.setVisible(False)
        self.update_hint.setStyleSheet("color:#f5c451;")
        side_column.addWidget(self.update_hint)
        body.addWidget(sidebar)
        self.sidebar = sidebar

        self.stack = QStackedWidget()
        self.library_page = LibraryPage(self)
        self.now_page = NowPage(self)
        self.stats_page = StatsPage(self)
        self.shots_page = ScreenshotPage(self)
        self.settings_page = SettingsPage(self)
        for page in (self.library_page, self.now_page, self.stats_page,
                     self.shots_page, self.settings_page):
            self.stack.addWidget(page)
        body.addWidget(self.stack, 1)

        self.status_bar = QFrame()
        self.status_bar.setObjectName("statusbar")
        bar = QHBoxLayout(self.status_bar)
        bar.setContentsMargins(EDGE, 5, EDGE, 7)
        bar.setSpacing(0)
        self._status_bar_layout = bar
        self.status_text = QLabel("Waiting for a game\u2026")
        self.status_text.setObjectName("sub")
        self.status_text.setTextFormat(Qt.RichText)
        bar.addWidget(self.status_text, 1)
        self.grip = QSizeGrip(shell)
        self.grip.setFixedSize(14, 14)
        bar.addWidget(self.grip, 0, Qt.AlignBottom)
        column.addWidget(self.status_bar)

        if (self.config.get("ui") or {}).get("sidebar_collapsed"):
            self.sidebar.setVisible(False)
        self.target = None
        self._snap = None
        shot_opts = (self.config.get("screenshot") or {})
        self.shot_store = shots.ScreenshotStore(shot_opts.get("path") or None)
        self.shot_signals = ShotSignals(self)
        self.shot_signals.finished.connect(self._on_shot_saved)
        self._hotkey_state = {}
        # 40 ms so a tap is never missed, and only while a game is tracked: the
        # combo is not registered with Windows, so it never steals a key from
        # another program and it keeps working after the combo is changed
        self._hotkey_timer = QTimer(self)
        self._hotkey_timer.setInterval(40)
        self._hotkey_timer.timeout.connect(self._poll_hotkey)
        self.native_snap = winframe.apply_native_frame(self)
        if self.native_snap:
            self._frame_filter = winframe.NativeFrameFilter(lambda: self)
            QApplication.instance().installNativeEventFilter(self._frame_filter)
        self.apply_theme()
        self._setup_icon()
        self._dark_filter = DarkDialogFilter(
            lambda: is_dark_palette(self.palette),
            get_palette=lambda: _build_qpalette(self.palette),
        )
        QApplication.instance().installEventFilter(self._dark_filter)
        self._setup_tray()
        # Detection is event driven: a window-show hook and the foreground hook
        # both call tick() within ~120 ms, so the only timers left are a slow
        # safety probe while nothing is tracked and the 1 s tick while a game
        # runs (it also accumulates the clock). An idle window therefore wakes
        # up once every IDLE_TICK_MS instead of ten times a second.
        self._busy = None                       # None until the first tick
        self._painted_stamp = None              # last (second, status, game) drawn
        self.timer = QTimer(self)               # 1 s detection tick (busy only)
        self.timer.timeout.connect(self.tick)
        self.idle_timer = QTimer(self)          # cheap "did a game appear?" probe
        self.idle_timer.timeout.connect(self.tick)
        # the clock in the UI counts whole seconds, so 250 ms bought nothing
        self.clock_timer = QTimer(self)
        self.clock_timer.timeout.connect(self.refresh_clock_display)
        self.presence_timer = QTimer(self)
        self.presence_timer.timeout.connect(self.engine.ensure_presence)
        self.presence_timer.start(20000)
        self.cover_timer = QTimer(self)
        self.cover_timer.timeout.connect(self.drain_covers)
        if self._cover_callbacks or self.app.cover_bytes:
            # a page built during __init__ already asked for covers, before this
            # timer existed: pick those up instead of leaving them undrawn
            self.cover_timer.start(300)
        self.tick()
        self.update_info = None
        QTimer.singleShot(2500, self.startup_update_check)
        QTimer.singleShot(3200, self.startup_vndb_sync)
        # a Startup shortcut that points at a file which no longer exists would
        # silently start nothing; this costs one stat() in the normal case
        try:
            if store.ensure_startup_entry(self.config):
                store.save_config(self.config)
        except Exception:
            pass

        # 1.0.4-style foreground hook: status flips in milliseconds, not seconds.
        # Use a zero-argument Signal + SimpleQueue so no Python `object` ref is
        # ever marshalled through shiboken6 from the Win32 ctypes hook thread.
        class _FocusBridge(QObject):
            fired = Signal()

        self._focus_queue = queue.SimpleQueue()
        self._focus_bridge = _FocusBridge(self)
        self._focus_bridge.fired.connect(self._drain_focus_queue)
        self._focus_timer = QTimer(self)
        self._focus_timer.setSingleShot(True)
        self._focus_timer.setInterval(60)
        self._focus_timer.timeout.connect(self.tick)

        def _enqueue_focus(hwnd=None):
            try:
                self._focus_queue.put_nowait(hwnd)
                self._focus_bridge.fired.emit()
            except Exception:
                pass

        try:
            self.engine.start_focus_hook(_enqueue_focus)
        except Exception as error:
            print("focus hook unavailable:", error)

    STATUS_COLOURS = {"Reading": "#3ba55d", "Paused": "#e05a4a", "Idle": "#f5c451"}

    def update_status_bar(self, preview):
        """One line with a coloured dot: status - title - session - total."""
        from .core import format_time
        if not hasattr(self, "status_text"):
            return          # the pages are built before the status bar exists
        if not preview:
            message = (tr("Detection error") if self.engine.last_error
                       else tr("Waiting for a game\u2026"))
            self.status_text.setText(
                '<span style="color:#5f6672;">\u25cf</span>&nbsp;&nbsp;%s' % message)
            return
        status = preview.get("status") or ""
        colour = self.STATUS_COLOURS.get(status, "#5f6672")
        discord = ""
        self.status_text.setText(
            '<span style="color:%s;">\u25cf</span>&nbsp;&nbsp;%s<b>:</b> %s '
            '&nbsp;\u2022&nbsp; %s %s &nbsp;\u2022&nbsp; %s %s'
            % (colour, tr(status) if status else "\u2014",
               preview.get("title") or "",
               tr("Session"), format_time(self.engine.session_seconds),
               tr("Total"), format_time(self.engine.total_seconds)))

    def refresh_language(self):
        """Texts that are built outside the label registry (2.3.0).

        The status bar is rich text and the table headers are painted by the
        header view, so neither is in i18n's registry; both are rebuilt here
        whenever the language changes.
        """
        library = getattr(self, "library_page", None)
        if library is not None:
            try:
                library.retranslate()
            except Exception:
                pass
        settings = getattr(self, "settings_page", None)
        if settings is not None and hasattr(settings, "_retranslate_tabs"):
            try:
                settings._retranslate_tabs()
            except Exception:
                pass
        if settings is not None and hasattr(settings, "retranslate"):
            try:
                settings.retranslate()
            except Exception:
                pass
        now = getattr(self, "now_page", None)
        if now is not None and hasattr(now, "retranslate"):
            try:
                now.retranslate()
            except Exception:
                pass
        for name in ("shots_page", "stats_page"):
            page = getattr(self, name, None)
            if page is not None and hasattr(page, "refresh"):
                try:
                    page.refresh()
                except Exception:
                    pass
        try:
            self.update_status_bar(getattr(self.engine, "preview", None))
        except Exception:
            pass

    # ------------------------------------------------------------- updates
    def startup_update_check(self):
        if not self.config.get("auto_check", True):
            return
        self.check_updates(silent=True)

    def check_updates(self, silent=False, from_settings=False):
        class Bridge(QObject):
            done = Signal(object)

        bridge = Bridge(self)
        bridge.done.connect(lambda info: self._on_update_result(info, silent, from_settings))
        self._update_bridge = bridge

        def worker():
            try:
                info = updater.latest_release()
            except Exception as error:
                info = {"status": "error", "error": str(error)}
            bridge.done.emit(info)

        import threading
        threading.Thread(target=worker, daemon=True).start()

    def _on_update_result(self, info, silent, from_settings):
        self.update_info = info
        if self.settings_page:
            self.settings_page.on_update_found(info)
        if info.get("status") != "ok":
            if not silent:
                QMessageBox.information(
                    self, tr("Check Update"),
                    tr("Could not check for updates.\n%s") % info.get("error", ""))
            return
        if not updater.is_newer(info.get("version", "0"), APP_VERSION):
            return
        skipped = (self.config.get("skip_version") or "") == info.get("version")
        if skipped and not from_settings:
            return
        if silent and not self.config.get("auto_check", True):
            return
        if silent:
            self.show_update_hint(tr("Update available") + " " + info["version"])
            return
        answer = QMessageBox.question(
            self, tr("Update available"),
            tr("Version %s is available.") % info["version"] + "\n\n"
            + (info.get("notes") or "")[:400] + "\n\n" + tr("Update now?"))
        if answer == QMessageBox.Yes:
            self.settings_page.install_update()
        elif answer == QMessageBox.No and not skipped:
            if QMessageBox.question(
                    self, tr("Skip this version"),
                    tr("Stop telling me about %s?") % info["version"]) == QMessageBox.Yes:
                self.config["skip_version"] = info["version"]
                store.save_config(self.config)
                self.settings_page._refresh_skip_label()

    # ------------------------------------------------------------- native frame
    def nativeEvent(self, event_type, message):
        show_id = winframe.show_window_message()
        if show_id:
            import ctypes
            from ctypes import wintypes
            try:
                raw = ctypes.cast(int(message),
                                  ctypes.POINTER(wintypes.MSG)).contents
                if raw.message == show_id:
                    # a second launch asked us to come back from the tray
                    QTimer.singleShot(0, self._restore_window)
                    return True, 0
            except Exception:
                pass
        handled = winframe.handle_native_event(
            self, event_type, message, title_height=self.title_bar.height() + 2,
            skip_rects=self._caption_buttons())
        if handled is not None:
            return handled
        return super().nativeEvent(event_type, message)

    # ------------------------------------------------------------- native frame
    def caption_button_rects(self):
        return self._caption_buttons()

    def _caption_buttons(self):
        rects = []
        for button in (getattr(self.title_bar, "theme_button", None),
                       getattr(self.title_bar, "minimise_button", None),
                       getattr(self.title_bar, "maximise_button", None),
                       getattr(self.title_bar, "close_button", None),
                       getattr(self, "burger", None)):
            if button is None:
                continue
            try:
                top_left = button.mapTo(self, QPoint(0, 0))
                rects.append(QRect(top_left.x() - 2, top_left.y() - 2,
                                   button.width() + 4, button.height() + 4))
            except Exception:
                continue
        return rects

    def showEvent(self, event):
        super().showEvent(event)
        # Qt can reset the style after the first show: re-apply the native frame
        if getattr(self, "native_snap", False):
            winframe.apply_native_frame(self)
        if getattr(self, "_start_maximised", False):
            self._start_maximised = False
            QTimer.singleShot(0, self.showMaximized)

    # ------------------------------------------------------------- snap preview
    def show_snap_preview(self, target, animate_from=None):
        if self._snap is None:
            self._snap = SnapPreview()
        self._snap.show_target(target, animate_from)

    def hide_snap_preview(self):
        if self._snap is not None:
            self._snap.hide_preview()

    def snap_preview_visible(self):
        return self._snap is not None and self._snap.isVisible()

    # ------------------------------------------------------------- resize
    RESIZE_MARGIN = 6

    def _edges_at(self, position):
        margin = self.RESIZE_MARGIN
        return (position.x() <= margin,
                position.x() >= self.width() - margin,
                position.y() <= margin,
                position.y() >= self.height() - margin)

    def mousePressEvent(self, event):
        if getattr(self, "native_snap", False):
            super().mousePressEvent(event)
            return
        if event.button() == Qt.LeftButton:
            edges = self._edges_at(_as_point(event.position()))
            if any(edges):
                self._resize_edges = edges
                self._resize_origin = (_as_point(event.globalPosition()),
                                       QRect(self.geometry()))
                event.accept()
                return
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event):
        if getattr(self, "_resize_origin", None) and (event.buttons() & Qt.LeftButton):
            origin, geometry = self._resize_origin
            delta = _as_point(event.globalPosition()) - origin
            left, right, top, bottom = getattr(self, "_resize_edges", (False,) * 4)
            rectangle = QRect(geometry)
            if left:
                rectangle.setLeft(min(geometry.left() + delta.x(),
                                      rectangle.right() - self.minimumWidth()))
            if right:
                rectangle.setRight(max(geometry.right() + delta.x(),
                                       rectangle.left() + self.minimumWidth()))
            if top:
                rectangle.setTop(min(geometry.top() + delta.y(),
                                     rectangle.bottom() - self.minimumHeight()))
            if bottom:
                rectangle.setBottom(max(geometry.bottom() + delta.y(),
                                        rectangle.top() + self.minimumHeight()))
            self.setGeometry(rectangle)
            event.accept()
            return
        left, right, top, bottom = self._edges_at(_as_point(event.position()))
        if (left and top) or (right and bottom):
            self.setCursor(Qt.SizeFDiagCursor)
        elif (right and top) or (left and bottom):
            self.setCursor(Qt.SizeBDiagCursor)
        elif left or right:
            self.setCursor(Qt.SizeHorCursor)
        elif top or bottom:
            self.setCursor(Qt.SizeVerCursor)
        else:
            self.unsetCursor()
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event):
        self._resize_origin = None
        super().mouseReleaseEvent(event)

    def goto_launchers(self):
        """Settings > Launchers (used by the Start menu)."""
        self.go(4)
        try:
            self.settings_page.tabs.setCurrentWidget(self.settings_page.launchers_tab)
        except Exception:
            pass

    # ------------------------------------------------------------- sidebar
    def toggle_sidebar(self):
        """Collapse the sidebar; while collapsed the burger doubles as navigation."""
        ui = self.config.setdefault("ui", {})
        if self.sidebar.isVisible():
            self.sidebar.setVisible(False)
            ui["sidebar_collapsed"] = True
        else:
            self.sidebar.setVisible(True)
            ui["sidebar_collapsed"] = False

    def _sidebar_menu(self):
        from PySide6.QtWidgets import QMenu
        menu = QMenu(self)
        for index, label in enumerate(("Library", "Detection", "Statistics",
                                       "Screenshots", "Settings")):
            menu.addAction(tr(label), lambda i=index: self.go(i))
        menu.addSeparator()
        menu.addAction(tr("Show sidebar"), self.toggle_sidebar)
        menu.popup(self.burger.mapToGlobal(self.burger.rect().bottomLeft()))

    # ------------------------------------------------------------- icon / tray
    def _app_icon(self):
        """icon.ico from the data folder, the bundle, or one level up.

        In a PyInstaller build icon.ico lives inside the bundle (_MEIPASS), not
        next to the exe, so the bundle has to be searched too - otherwise the
        title bar and the tray fell back to the drawn sun.
        """
        from .core import APP_DIR, BUNDLE_DIR
        folders = [Path(APP_DIR), Path(BUNDLE_DIR), Path(APP_DIR).parent,
                   Path(__file__).resolve().parent.parent]
        seen = set()
        for folder in folders:
            candidate = folder / "icon.ico"
            key = str(candidate)
            if key in seen or not candidate.exists():
                continue
            seen.add(key)
            icon = QIcon(str(candidate))
            if not icon.isNull():
                return icon
        from PySide6.QtWidgets import QStyle
        # QStyle.SP_ApplicationIcon is gone in PySide6 6.x: the enums are
        # scoped now, and the un-scoped name raised AttributeError whenever
        # icon.ico was missing.
        return self.style().standardIcon(QStyle.StandardPixmap.SP_ApplicationIcon)

    def _setup_icon(self):
        icon = self._app_icon()
        self.setWindowIcon(icon)
        self.title_bar.setWindowIcon(icon)
        self.title_bar.set_title_icon(icon)

    def _setup_tray(self):
        from PySide6.QtWidgets import QMenu, QSystemTrayIcon
        self.tray = None
        if not QSystemTrayIcon.isSystemTrayAvailable():
            return
        self.tray = QSystemTrayIcon(self._app_icon(), self)
        self.tray.setToolTip("Hygger Presence")
        menu = QMenu(self)
        menu.addAction(tr("Open"), self._restore_window)
        self.tray_presence = menu.addAction(tr("Presence: ON"), self._tray_toggle_presence)
        self.tray_update = menu.addAction(
            tr("Restart to install the update"), self._restart_for_update)
        self.tray_update.setVisible(False)
        menu.addSeparator()
        menu.addAction(tr("Quit"), self._quit)
        self.tray.setContextMenu(menu)
        self.tray.activated.connect(self._tray_activated)
        self.tray.show()
        self._refresh_tray_menu()

    def _badged_icon(self, base, size=32):
        """Tray icon with a red dot: an update is downloaded and waiting."""
        pixmap = base.pixmap(QSize(size, size))
        if pixmap.isNull():
            from PySide6.QtWidgets import QStyle
            pixmap = self.style().standardIcon(
                QStyle.StandardPixmap.SP_ApplicationIcon).pixmap(QSize(size, size))
        canvas = QPixmap(pixmap.size())
        canvas.fill(Qt.transparent)
        painter = QPainter(canvas)
        painter.setRenderHint(QPainter.Antialiasing, True)
        painter.drawPixmap(0, 0, pixmap)
        dot = max(6.0, size * 0.38)
        margin = size * 0.04
        rect = QRectF(size - dot - margin, size - dot - margin, dot, dot)
        painter.setPen(QPen(QColor("#ffffff"), max(1.0, size * 0.07)))
        painter.setBrush(QColor("#e5484d"))
        painter.drawEllipse(rect)
        painter.end()
        return QIcon(canvas)

    def set_tray_badge(self, enabled, tooltip=""):
        """Show/hide the 'update waiting' dot on the tray icon."""
        if self.tray is None:
            return
        base = self._app_icon()
        self.tray.setIcon(self._badged_icon(base) if enabled else base)
        if not enabled:
            self.tray.setToolTip("Hygger Presence")
        elif tooltip:
            self.tray.setToolTip("Hygger Presence \u2013 %s" % tooltip)

    def show_update_hint(self, message):
        label = getattr(self, "update_hint", None)
        if label is None:
            return
        label.setText(message)
        label.setVisible(bool(message))

    def _refresh_tray_menu(self):
        if self.tray is None:
            return
        text = tr("Presence: ON") if self.engine.presence_enabled else tr("Presence: OFF")
        self.tray_presence.setText(text)
        pending = bool(getattr(self.app, "pending_update", None))
        if getattr(self, "tray_update", None) is not None:
            self.tray_update.setVisible(pending)
        lines = ["Hygger Presence", text]
        if pending:
            version = (getattr(self, "update_info", None) or {}).get("version") or ""
            lines.append(tr("Update %s ready") % version if version
                         else tr("An update is ready"))
        self.tray.setToolTip("\n".join(lines))
        if pending:
            self.set_tray_badge(True)

    def _restart_for_update(self):
        self.settings_page.update_notes.setText(
            tr("Restarting to finish the update\u2026"))
        QTimer.singleShot(150, self._quit)

    def _tray_toggle_presence(self):
        self.engine.set_presence_enabled(not self.engine.presence_enabled)
        self.now_page.update_from_engine()
        self._refresh_tray_menu()

    def _tray_activated(self, reason):
        from PySide6.QtWidgets import QSystemTrayIcon
        if reason in (QSystemTrayIcon.Trigger, QSystemTrayIcon.DoubleClick):
            self._restore_window()

    def _restore_window(self):
        # show() first: a window hidden by the tray is not "minimised", and
        # showNormal() alone can leave Qt thinking it is still visible, which
        # paints an empty frame on screen
        self.show()
        self.showNormal()
        self.setWindowState(self.windowState() & ~Qt.WindowMinimized
                            | Qt.WindowActive)
        self.raise_()
        self.activateWindow()
        if getattr(self, "native_snap", False):
            winframe.apply_native_frame(self)
        self.update()

    def save_window_state(self):
        """Remember size/place/maximised for the next start (2.3.0)."""
        if getattr(self, "_geometry_saved", False):
            return
        self._geometry_saved = True
        try:
            normal = self.normalGeometry() if self.isMaximized() else self.geometry()
            self.config["window"] = {
                "w": int(normal.width()), "h": int(normal.height()),
                "x": int(normal.x()), "y": int(normal.y()),
                "max": bool(self.isMaximized())}
            store.save_config(self.config)
        except Exception as error:
            debug_log("window state not saved: %s" % error)

    def _quit(self):
        self.save_window_state()
        if self.app is not None:
            self.app.shutdown()
        QApplication.quit()

    def closeEvent(self, event):
        if self.tray is not None and self.config.get("close_to_tray", True):
            self.hide()
            event.ignore()
            return
        self._quit()
        event.accept()

    # ------------------------------------------------------------- helpers
    def go(self, index):
        self.stack.setCurrentIndex(index)
        for position, button in enumerate(self.nav_buttons):
            button.setChecked(position == index)
        self._refresh_nav_icons()
        if hasattr(self, "sidebar"):
            self.sidebar.update()
        # paint the page the moment it opens: while a game runs the clock tick
        # owns the numbers, and it would otherwise arrive up to a second later
        if index == 2:
            if self.engine.game is None:
                self.stats_page.refresh_now()   # nothing is running to sync with
            else:
                # the same pass that paints Detection, from the same sample
                self._paint_live(force=True)
        elif index == 1:
            self.now_page.update_from_engine()

    def flash_status(self, text, seconds=2.5):
        """Temporary message in the status bar."""
        try:
            self.status_text.setText(text)
            QTimer.singleShot(int(seconds * 1000), self._refresh_status)
        except Exception:
            pass

    def set_theme(self, theme_key):
        key = (theme_key or "dark").strip().lower()
        if key not in THEMES:
            key = "dark"
        seed = str((self.config or {}).get("m3e_seed") or M3E_SEED_DEFAULT).strip()
        self.palette = resolve_theme_palette(key, seed)
        self.apply_theme()
        try:
            self.config["theme"] = key
            store.save_config(self.config)
            debug_log("theme switched to %s" % key)
        except Exception:
            pass

    def set_m3e_seed(self, seed_hex):
        col = QColor(seed_hex or M3E_SEED_DEFAULT)
        if not col.isValid():
            return
        hx = col.name()
        self.config["m3e_seed"] = hx
        key = str((self.config or {}).get("theme") or "dark").strip().lower()
        if key in ("m3e_dark", "m3e_light"):
            self.palette = resolve_theme_palette(key, hx)
            self.apply_theme()
        try:
            store.save_config(self.config)
        except Exception:
            pass

    def toggle_theme(self):
        cur = (self.config.get("theme") or "dark").lower()
        self.set_theme("light" if cur == "dark" else "dark")

    def _refresh_nav_icons(self):
        expressive = bool(self.palette.get("expressive"))
        active_col = self.palette.get("on_primary_container", "#ffffff")
        idle_col = self.palette.get("subtext", "#9aa0aa")
        for idx, button in enumerate(getattr(self, "nav_buttons", ())):
            if expressive and idx < len(getattr(self, "_nav_icon_kinds", ())):
                col = active_col if button.isChecked() else idle_col
                button.setIcon(paint_nav_icon(self._nav_icon_kinds[idx], col, size=18))
                button.setIconSize(QSize(18, 18))
            else:
                button.setIcon(QIcon())

    def _apply_expressive_layout(self):
        """Switch structural layout geometry between Classic and Material 3 Expressive."""
        expressive = bool(self.palette.get("expressive"))
        if hasattr(self, "title_bar"):
            self.title_bar.setFixedHeight(42 if expressive else 36)
        if hasattr(self, "title_line"):
            self.title_line.setVisible(not expressive)
        if hasattr(self, "sidebar"):
            self.sidebar.setFixedWidth(196 if expressive else 190)
        if hasattr(self, "_side_layout"):
            if expressive:
                self._side_layout.setContentsMargins(12, 16, 12, 14)
                self._side_layout.setSpacing(8)
            else:
                self._side_layout.setContentsMargins(EDGE, 14, EDGE, 10)
                self._side_layout.setSpacing(4)
        if hasattr(self, "_status_bar_layout"):
            if expressive:
                self._status_bar_layout.setContentsMargins(18, 7, 18, 7)
            else:
                self._status_bar_layout.setContentsMargins(EDGE, 5, EDGE, 7)
        if hasattr(self, "stats_page") and hasattr(self.stats_page, "_kpi_cards"):
            for i, card in enumerate(self.stats_page._kpi_cards):
                card.setObjectName(f"kpi{i}" if expressive else "card")
                card.style().unpolish(card)
                card.style().polish(card)
        self._refresh_nav_icons()

    def apply_theme(self):
        self.palette_bg = self.palette["bg"]
        qapp = QApplication.instance()
        if qapp is not None:
            qapp.setPalette(_build_qpalette(self.palette))
        palette = dict(self.palette)
        palette["check"] = check_icon_path()
        palette["arrow"] = arrow_icon_path()
        self.setUpdatesEnabled(False)
        try:
            self._apply_expressive_layout()
            self.setStyleSheet(qss(palette))
            self.title_line.update()
            self.title_frame.update()
            self.title_bar.update()
            if hasattr(self, "shots_page"):
                if self.shots_page.isVisible():
                    self.shots_page._fill()
                else:
                    self.shots_page._dirty = True
            if hasattr(self, "settings_page"):
                if self.settings_page.isVisible():
                    self.settings_page.refresh_variables()
                else:
                    self.settings_page._vars_dirty = True
            apply_dark_title(self, is_dark_palette(self.palette))
            self.now_page.update_from_engine()
            if hasattr(self, "library_page"):
                self.library_page.update_icons()
            if hasattr(self, "stats_page"):
                if self.stats_page.isVisible():
                    self.stats_page.refresh()
                else:
                    self.stats_page._theme_dirty = True
        finally:
            self.setUpdatesEnabled(True)

    def request_cover(self, url, callback):
        if not url:
            return
        # A url can be wanted by more than one widget at a time: the library
        # card and the preview on Detection ask for the same picture, and the
        # late sweep asks again. Keep every callback: keying one callback per
        # url meant the last caller silently stole the others, which is why a
        # cover showed up in the grid but stayed blank in the preview.
        waiters = self._cover_callbacks.setdefault(url, [])
        if callback not in waiters:
            waiters.append(callback)
        if url in self.app.cover_cache:
            cached = self.app.cover_cache[url]
            # "None" means an earlier decode failed. Retry once per session
            # instead of painting that card blank until the app is restarted.
            if cached is not None or url in self.app.cover_retried:
                self._cover_callbacks.pop(url, None)
                callback(url, cached)
                return
            self.app.cover_retried.add(url)
            self.app.cover_cache.pop(url, None)
        on_disk = cover_bytes_from_disk(url)
        if on_disk is not None:
            self.app.cover_bytes[url] = on_disk
            self._start_cover_drain()
            return
        if url in self.app.cover_pending:
            self._start_cover_drain()
            return
        self.app.cover_pending.add(url)
        self._start_cover_drain()
        self.app.cover_queue.put(url)
        self.app.start_cover_worker()

    def _start_cover_drain(self):
        # the drain timer only runs while something is actually pending; pages are
        # built before this timer exists, so their first cards arrive here first
        timer = getattr(self, "cover_timer", None)
        if timer is not None and not timer.isActive():
            timer.start(300)

    def drain_covers(self):
        from PySide6.QtGui import QImage
        for url, data in list(self.app.cover_bytes.items()):
            if url in self.app.cover_cache:
                continue
            image = QImage()
            if image.loadFromData(data):
                # 2.3.0: keep a downscaled copy. The full 1000 px VNDB jpg was
                # kept for the session of every game opened, for a 150 px label.
                if (image.width() > COVER_MAX.width()
                        or image.height() > COVER_MAX.height()):
                    image = image.scaled(COVER_MAX, Qt.KeepAspectRatio,
                                         Qt.SmoothTransformation)
                self.app.cover_cache[url] = image
                while len(self.app.cover_cache) > MAX_COVER_RAM:
                    self.app.cover_cache.popitem(last=False)
            else:
                self.app.cover_cache[url] = None
            self.app.cover_bytes.pop(url, None)
        for url, callbacks in list(self._cover_callbacks.items()):
            if url in self.app.cover_cache:
                self._cover_callbacks.pop(url, None)
                image = self.app.cover_cache[url]
                for callback in callbacks:
                    try:
                        callback(url, image)
                    except Exception:
                        pass
            elif url not in self.app.cover_bytes and url not in self.app.cover_pending:
                # the worker finished without pixels (404, offline, broken
                # jpeg). Give up on it: keeping the callback would keep the
                # drain timer polling every 300 ms for the rest of the session,
                # which is exactly the kind of idle wakeup 2.2.0 removes.
                self._cover_callbacks.pop(url, None)
                for callback in callbacks:
                    try:
                        callback(url, None)
                    except Exception:
                        pass
        # nothing left to decode: stop waking up three times a second
        if not self._cover_callbacks and not self.app.cover_bytes:
            self.cover_timer.stop()
            # A card that was built while its picture was still on the way can
            # end up without one (seen on the last cards of a large library).
            # One late sweep makes that self-heal instead of waiting for the
            # user to press Refresh.
            QTimer.singleShot(1500, self.sweep_missing_covers)

    def sweep_missing_covers(self):
        page = getattr(self, "library_page", None)
        if page is None:
            return
        for card in list(getattr(page, "_cards", []) or []):
            if getattr(card, "_cover", None) is not None:
                continue
            url = (getattr(card, "game", None) or {}).get("image") or ""
            if not url:
                continue
            self.app.cover_cache.pop(url, None)
            self.request_cover(url, card._got_cover)

    def refresh_clock_display(self):
        """Repaint the running clocks once a second (the detection tick's job too)."""
        self._paint_live()

    def _paint_live(self, force=False):
        """Paint Detection, the status bar and Statistics from ONE time sample.

        2.3.4 already refreshed both cards in the same pass, but each side still
        called time.time() for itself (refresh_now -> pending_seconds). Two calls
        a few milliseconds apart can land on different sides of a whole second,
        so the two cards showed 11 s against 12 s for the same playtime. The
        engine now stamps session/total from the sample taken here and the
        Statistics page is handed that same sample instead of sampling again.

        The detection tick and the clock timer both call in; the stamp below
        keeps it to one paint per second (plus an immediate one when the status
        or the game changed), so two painters can never draw two seconds.
        """
        engine = self.engine
        if engine.game is None:
            self.now_page.update_from_engine()
            return
        now = time.time()
        stamp = (int(now), engine.status, id(engine.game))
        if not force and stamp == getattr(self, "_painted_stamp", None):
            return
        self._painted_stamp = stamp
        engine.sample_clock(now)
        self.now_page.update_from_engine()
        if engine.status != "Reading":
            # update_from_engine() is stamp-guarded and returns early while the
            # session and the total stand still, but the preview's own clock
            # (paused/idle) still has to tick
            self.now_page.refresh_preview_timer()
        if self.stats_page.isVisible():
            self.stats_page.refresh_now(now)

    def _drain_focus_queue(self):
        """Drain queued WinEvent handles on the GUI thread (coalesced)."""
        latest = None
        got_any = False
        while True:
            try:
                item = self._focus_queue.get_nowait()
            except queue.Empty:
                break
            got_any = True
            # Prefer a foreground event (None) over an earlier window-show hwnd
            if item is None:
                latest = None
            elif latest is None:
                latest = item
        if got_any:
            self._focus_changed(latest)

    def _focus_changed(self, hwnd=None):
        """Coalesce a burst of focus events into a single tick.

        `hwnd` is only passed for window-show events. While idle it tells us
        which window just appeared, so a game that starts in the background is
        detected immediately and a browser popup is ignored.
        """
        if self._busy is False:
            try:
                if hwnd:
                    if self.engine.game_of_window(hwnd) is None:
                        return
                elif self.engine._focused_library_game() is None:
                    return
            except Exception:
                pass
        if not self._focus_timer.isActive():
            self._focus_timer.start()

    BUSY_TICK_MS = 1000
    # A hook normally decides this in milliseconds (EVENT_SYSTEM_FOREGROUND plus
    # the window-show hook), but hooks do not fire on every setup (remote desktop,
    # some fullscreen games, a broken WinEvent provider), so this probe is the
    # safety net. 3 s keeps a missed launch feeling instant while cutting the idle
    # wake-ups by two thirds; the engine also only scans every 2 s when nothing is
    # tracked (IDLE_SCAN_INTERVAL).
    IDLE_TICK_MS = 3000

    def _adapt_timers(self):
        """Pick the timer set that matches the current state.

        Busy (a game is tracked): 1 s tick + 1 s clock.
        Idle: one cheap probe every IDLE_TICK_MS (1 s); a window that appears
        also fires the hook, so detection is usually immediate.
        """
        busy = self.engine.game is not None
        if busy == self._busy:
            return
        self._busy = busy
        if busy:
            self.idle_timer.stop()
            self.timer.start(self.BUSY_TICK_MS)
            self.clock_timer.start(self.BUSY_TICK_MS)
        else:
            self.timer.stop()
            self.clock_timer.stop()
            self.idle_timer.start(self.IDLE_TICK_MS)

    def startup_vndb_sync(self):
        vcfg = (self.config or {}).get("vndb") or {}
        if (vcfg.get("enable_list_sync") and vcfg.get("auto_sync_on_start")
                and (vcfg.get("api_token") or "").strip()):
            self.library_page.sync_vndb_library(silent=True)

    def _maybe_auto_fetch(self):
        """Refresh metadata/ratings and optionally mark Playing on VNDB when a game starts."""
        game = self.engine.game
        key = None
        if game is not None and self.engine.status == "Reading":
            key = game.get("exe")
        if key == getattr(self, "_auto_fetch_key", None):
            return
        self._auto_fetch_key = key
        if key is None:
            return
        cfg = self.config or {}
        vcfg = cfg.get("vndb") or {}
        do_fetch = bool(cfg.get("auto_fetch_vndb"))
        do_mark = bool(vcfg.get("auto_mark_playing") and (vcfg.get("api_token") or "").strip())
        if not do_fetch and not do_mark:
            return
        vndb_id = (game.get("vndb_id") or "").strip().lower()
        if not vndb_id and not do_fetch:
            return
        signals = getattr(self, "_fetch_signals", None)
        if signals is None:
            signals = FetchSignals(self)

            def apply_fetch(target, info):
                if info and merge_vndb(target, info):
                    store.save_games(self.engine.games)
                    self.library_page.refresh()
                    self.now_page.update_from_engine()

            signals.done.connect(apply_fetch)
            self._fetch_signals = signals
        app = self.app
        token = (vcfg.get("api_token") or "").strip()

        def worker():
            info = None
            if do_fetch:
                try:
                    info = app.fetch_game_ratings(game, skip_egs_if_blocked=True)
                except Exception:
                    info = None
            if do_mark and vndb_id:
                try:
                    from .vndb import mark_playing
                    if mark_playing(vndb_id, token):
                        info = info or {}
                        labels = list(game.get("vndb_labels") or [])
                        if "Playing" not in labels:
                            labels = [x for x in labels if x not in ("Stalled", "Dropped", "Wishlist")]
                            labels.insert(0, "Playing")
                        info["vndb_labels"] = labels
                except Exception:
                    pass
            signals.done.emit(game, info)

        threading.Thread(target=worker, daemon=True).start()

    def tick(self):
        self.engine.tick()
        # one paint for Detection, the status bar and Statistics, from one sample
        self._paint_live()
        # start/stop the hotkey poll with the game (a few instructions per tick)
        self._sync_hotkey_poll()
        if not self.engine.preview:
            if self.engine.last_error:
                self.status_label.setText(tr("Detection error:"))
                self.status_label.setToolTip(self.engine.last_error)
            else:
                self.status_label.setText(tr("Waiting for a game…"))
                self.status_label.setToolTip("")
        else:
            self.status_label.setText(self.engine.status or "")
        self._adapt_timers()
        # the Library row only needs a one-second timer while a game runs
        self.library_page.sync_live_timer(self.engine.game is not None)
        self._maybe_auto_fetch()
        # refresh on this clock too: it is the same 1 s the engine ticked on,
        # so the row cannot fall behind the number it is showing
        if self.library_page.isVisible():
            self.library_page._live_refresh()

    def add_game_dialog(self):
        from PySide6.QtWidgets import QFileDialog, QInputDialog
        exe, _ = QFileDialog.getOpenFileName(self, "Select game executable",
                                             "", "Executable (*.exe)")
        if not exe:
            return
        link, ok = QInputDialog.getText(self, "VNDB",
                                        "VNDB link or ID (e.g. v64038):")
        if not ok or not link.strip():
            return
        import re
        match = re.search(r"(v\d+)", link, re.I)
        if not match:
            QMessageBox.warning(self, "VNDB", "Could not find a VNDB id.")
            return
        vndb_id = match.group(1).lower()
        info = self.app.fetch_vndb(vndb_id) or {}
        game = {
            "exe": str(Path(exe).resolve()), "vndb_id": vndb_id,
            "title": info.get("title") or Path(exe).stem,
            "original": info.get("original") or info.get("title") or Path(exe).stem,
            "romanized": info.get("romanized") or "",
            "image": info.get("image") or "",
            "developer": info.get("developer") or "Unknown",
            "year": info.get("year") or "????",
            "rating_average": info.get("rating_average") or "N/A",
            "rating_weighted": info.get("rating_weighted") or "N/A",
            "process_names": [], "total_seconds": 0,
        }
        self.engine.games = [g for g in self.engine.games
                             if g.get("exe") != game["exe"]] + [game]
        store.save_games(self.engine.games)
        self.library_page.refresh()
        self.go(0)


def run():
    app = QApplication.instance() or QApplication([])
    application = Application()
    window = MainWindow(application)
    application.window = window
    window.show()
    return app.exec()


class Application:
    """Owns the engine, the store and the cover cache (Qt-free where possible)."""

    def __init__(self):
        self.config = store.load_config()
        # the window is built in English and then translated, so switching
        # languages later can always go back to the original strings
        set_language("en")
        self.games = store.load_games()
        # early 2.3.0 builds stored a crop per game; this build does not use it
        for game in self.games:
            game.pop("square_cover", None)
            game.pop("square_cover_url", None)
        self.stats = StatsStore(store.STATS_FILE)
        # totals are only reconciled when the user asks for it (Library ->
        # Sync totals); raising them on startup made Detection jump on its
        # own, which looked like the app inventing play time
        self.cover_cache = OrderedDict()
        self.cover_bytes = {}
        self.cover_pending = set()
        self.cover_retried = set()
        self.cover_queue = queue.Queue()
        self.cover_workers = 0
        self.session = None
        from .core import set_debug_enabled
        set_debug_enabled(bool(self.config.get("debug_log", False)))
        self.engine = Engine(
            client_id=self.config.get("client_id", ""),
            templates=self.config.get("templates") or DEFAULT_TEMPLATES,
            stats=self.stats,
            presence=self.config.get("presence") or {},
            idle_seconds=self.config.get("idle_seconds"),
            record_time=self.config.get("record_time", True))
        self.engine.games = self.games
        self.engine.on_save = lambda: store.save_games(self.engine.games)
        # 2.3.4 wrote the running stretch into stats.db without adding it to the
        # game's total, so a few titles carry a sub-second gap that is enough to
        # show a different second on the two cards. Fold those back once - only
        # gaps of the leak's own size, never a real disagreement.
        try:
            if self.engine.repair_leaked_totals():
                store.save_games(self.engine.games)
        except Exception as error:
            print("total repair skipped: %s" % error)
        self.window = None
        # set once an update has been downloaded; the swap is scheduled in
        # shutdown() so "Later" really means "when you close the app"
        self.pending_update = None

    USER_AGENT = ("HyggerPresence/2.4.0 "
                  "(+https://github.com/hyther1111/HyggerPresence)")

    def fetch(self, url):
        import requests
        if self.session is None:
            self.session = requests.Session()
            # imgur answers the default "python-requests" agent with 429, which
            # is why a perfectly good small image never showed up. A real UA
            # (and no keep-alive surprises) makes the same URL work.
            self.session.headers.update({"User-Agent": self.USER_AGENT,
                                         "Accept": "image/*,*/*;q=0.8"})
        response = self.session.get(url, timeout=(4, 15))
        response.raise_for_status()
        return response.content

    def start_cover_worker(self):
        """Keep at most COVER_WORKERS downloads going at once."""
        if self.cover_workers >= COVER_WORKERS:
            return
        self.cover_workers += 1

        def worker():
            try:
                while True:
                    try:
                        url = self.cover_queue.get(timeout=0.4)
                    except queue.Empty:
                        return
                    if url in self.cover_cache or url in self.cover_bytes:
                        self.cover_pending.discard(url)
                        continue
                    try:
                        data = self.fetch(url)
                    except Exception as error:
                        debug_log("cover fetch failed: %s" % error)
                    else:
                        self.cover_bytes[url] = data
                        cover_bytes_to_disk(url, data)
                    finally:
                        self.cover_pending.discard(url)
            finally:
                self.cover_workers -= 1

        threading.Thread(target=worker, daemon=True).start()

    def vndb_token(self):
        return ((self.config.get("vndb") or {}).get("api_token") or "").strip()

    def fetch_vndb(self, vndb_id):
        from .vndb import fetch_vndb
        r_cfg = self.config.get("ratings") or {}
        return fetch_vndb(
            vndb_id,
            token=self.vndb_token(),
            include_ranks=bool(r_cfg.get("fetch_vndb_rank", True)),
        )

    def fetch_game_ratings(self, game, skip_egs_if_blocked=True):
        from .ratings import fetch_all_ratings
        r_cfg = self.config.get("ratings") or {}
        return fetch_all_ratings(
            game,
            token=self.vndb_token(),
            fetch_vndb_rank=bool(r_cfg.get("fetch_vndb_rank", True)),
            fetch_bangumi_flag=bool(r_cfg.get("fetch_bangumi", True)),
            fetch_egs_flag=bool(r_cfg.get("fetch_erogamescape", True)),
            skip_egs_if_blocked=skip_egs_if_blocked,
        )

    def search_vndb(self, query, limit=15):
        from .vndb import search_vndb
        return search_vndb(query, token=self.vndb_token(), limit=limit)

    def shutdown(self):
        # 2.3.2: an older copy of the app still running in the tray used to write
        # its stale config back on exit, which silently undid a Save made in the
        # newer window. Remember when we started and only write if nobody else
        # touched config.json in the meantime.
        try:
            stamp = store.CONFIG_FILE.stat().st_mtime_ns
        except OSError:
            stamp = None
        for page in (getattr(self.window, "library_page", None),
                     getattr(self.window, "settings_page", None)):
            try:
                if page is not None:
                    page.save_state()
            except Exception:
                pass
        try:
            window = getattr(self, "window", None)
            if window is not None:
                window.save_window_state()
        except Exception:
            pass
        try:
            # the window owns the live config; self.config may be a stale dict
            live = getattr(getattr(self, "window", None), "config", None) or self.config
            try:
                now = store.CONFIG_FILE.stat().st_mtime_ns
            except OSError:
                now = None
            if stamp is not None and now is not None and now != stamp:
                debug_log("config.json changed while running; not overwriting it")
            else:
                store.save_config(live)
                try:
                    stored = (live.get("presence") or {}).get("custom_large_image")
                    debug_log("config.json written on exit: large=%r theme=%r"
                              % (stored, live.get("theme")))
                except Exception:
                    pass
        except Exception:
            pass
        try:
            self.engine.close()
        except Exception:
            pass
        try:
            # writing [] here used to create an empty games.json, which then
            # blocked the 1.x import ("file already exists")
            if self.engine.games or store.GAMES_FILE.exists():
                store.save_games(self.engine.games)
        except Exception:
            pass
        try:
            if self.stats:
                self.stats.close()
        except Exception:
            pass
        pending = getattr(self, "pending_update", None)
        if pending:
            # last thing we do: hand the exe swap to a batch that waits for this
            # process to disappear (it also relaunches the new version)
            try:
                updater.install_on_exit(pending)
            except Exception:
                pass
