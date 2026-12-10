"""UI strings, translations and live language switching.

Translations live in one JSON file per language, next to this module:

    hp2/locales/zh_TW.json

The keys are the English source strings exactly as they appear in the UI; the
values are the translated text. Anything missing falls back to English, so a
partial translation is always safe. After editing a file, press
Settings -> General -> "Reload translations" (no restart needed).

Two mechanisms are used:

* ``tr("Some English text")`` for strings wrapped at construction time;
* ``apply_language(code, root=window)`` which walks an already built widget tree,
  remembers every label/button/tab/menu whose English text has a translation and
  re-applies it - that is what makes switching languages work instantly.

The window is always built in English, then translated, so switching back to
English can restore the original strings.
"""

import json
from pathlib import Path

from PySide6.QtCore import QObject

LOCALE_DIR = Path(__file__).resolve().parent / "locales"

LANGUAGES = (("en", "English"), ("zh_TW", "\u7e41\u9ad4\u4e2d\u6587"),
             ("zh_CN", "\u7b80\u4f53\u4e2d\u6587"))

_current = "en"
_tables = {}
_registry = []
_filter = None
_qt_translator = None


def _load(code):
    if code in _tables:
        return _tables[code]
    path = LOCALE_DIR / ("%s.json" % code)
    table = {}
    if path.exists():
        try:
            table = json.loads(path.read_text(encoding="utf-8-sig"))
        except Exception as error:                   # a broken file must not kill the UI
            from .core import debug_log
            debug_log("locale %s failed to load: %s" % (code, error))
            table = {}
    _tables[code] = {str(key): str(value) for key, value in table.items()}
    return _tables[code]


def reload_locales():
    """Forget cached tables so edited JSON files are picked up."""
    _tables.clear()
    return len(_tables)


def set_language(code):
    global _current
    _current = code if any(code == key for key, _ in LANGUAGES) else "en"
    _load(_current)
    _install_qt_translations(_current)


def language():
    return _current


def _install_qt_translations(code):
    """Load Qt's own translations so OK / Cancel / Yes / No are localised too."""
    global _qt_translator
    try:
        from PySide6.QtCore import QLibraryInfo, QTranslator
        from PySide6.QtWidgets import QApplication
        app = QApplication.instance()
        if app is None:
            return False
        # drop the previous one, otherwise OK/Cancel stay in the old language
        if _qt_translator is not None:
            try:
                app.removeTranslator(_qt_translator)
            except Exception:
                pass
            _qt_translator = None
        if code == "en":
            return False
        path = QLibraryInfo.path(QLibraryInfo.TranslationsPath)
        for name in ("qtbase_%s" % code, "qt_%s" % code):
            translator = QTranslator(app)
            if translator.load(name, path) or translator.load(name):
                app.installTranslator(translator)
                _qt_translator = translator
                return True
    except Exception:
        pass
    return False


def tr(text):
    return _load(_current).get(text, text)


def _sources():
    sources = set()
    for code, _name in LANGUAGES:
        sources.update(_load(code).keys())
    return sources


def _escape_amp(text):
    """Preserve literal '&' in Qt buttons/tabs instead of creating '_' mnemonics."""
    s = str(text or "")
    if "&" not in s:
        return s
    return s.replace("&&", "\x00").replace("&", "&&").replace("\x00", "&&")


def _collect_entries(root):
    """Collect translatable widget entries under `root` without mutating _registry."""
    from PySide6.QtWidgets import (QAbstractButton, QComboBox, QLineEdit, QMenu,
                                   QTabWidget, QTableWidget, QWidget)
    sources = _sources()
    entries = []
    record = entries.append
    for child in root.findChildren(QWidget):
        # never touch input fields: their text is user data, not a label
        if isinstance(child, QLineEdit):
            continue
        try:
            text = child.text()
        except Exception:
            text = None
        if text:
            raw_text = text.replace("&&", "&") if isinstance(child, QAbstractButton) else text
            if raw_text in sources:
                record(["text", child, raw_text, isinstance(child, QAbstractButton)])
        # tooltips are user visible too: without this every hover text stayed
        # English no matter which language was chosen
        try:
            tip = child.toolTip()
        except Exception:
            tip = ""
        if tip and tip in sources:
            record(["tip", child, tip])
    for tabs in root.findChildren(QTabWidget):
        for index in range(tabs.count()):
            caption = tabs.tabText(index)
            raw_cap = caption.replace("&&", "&")
            if raw_cap in sources:
                record(["tab", tabs, index, raw_cap])
    for combo in root.findChildren(QComboBox):
        for index in range(combo.count()):
            caption = combo.itemText(index)
            if caption in sources:
                record(["item", combo, index, caption])
    for menu in root.findChildren(QMenu):
        for action in menu.actions():
            caption = action.text()
            raw_cap = caption.replace("&&", "&")
            if raw_cap in sources:
                record(["action", action, raw_cap])
    for line in root.findChildren(QLineEdit):
        hint = line.placeholderText()
        if hint and hint in sources:
            record(["hint", line, hint])
    # table headers: columns are renamed at runtime, so the registry needs them
    for table in root.findChildren(QTableWidget):
        for index in range(table.columnCount()):
            item = table.horizontalHeaderItem(index)
            caption = item.text() if item is not None else ""
            if caption and caption in sources:
                record(["header", table, index, caption])
    return entries


def _apply_entries(entries):
    """Apply active language translations to the given entry list."""
    from PySide6.QtWidgets import QLineEdit as _Line
    alive = []
    for entry in entries:
        kind = entry[0]
        try:
            if kind == "text":
                widget = entry[1]
                if isinstance(widget, _Line):
                    continue
                translated = tr(entry[2])
                if len(entry) > 3 and entry[3]:
                    translated = _escape_amp(translated)
                widget.setText(translated)
            elif kind == "tab":
                entry[1].setTabText(entry[2], _escape_amp(tr(entry[3])))
            elif kind == "item":
                combo, index = entry[1], entry[2]
                current = combo.currentIndex()
                combo.setItemText(index, tr(entry[3]))
                combo.setCurrentIndex(current)
            elif kind == "action":
                entry[1].setText(_escape_amp(tr(entry[2])))
            elif kind == "tip":
                entry[1].setToolTip(tr(entry[2]))
            elif kind == "hint":
                entry[1].setPlaceholderText(tr(entry[2]))
            elif kind == "header":
                item = entry[1].horizontalHeaderItem(entry[2])
                if item is not None:
                    item.setText(tr(entry[3]))
            alive.append(entry)
        except Exception:
            continue
    return alive


def register_tree(root):
    """Remember every widget in the persistent main tree whose text has a translation."""
    _registry.extend(_collect_entries(root))
    return len(_registry)


def apply_to(root):
    """Translate a freshly built dialog tree without touching MainWindow or leaking entries."""
    entries = _collect_entries(root)
    _apply_entries(entries)
    return len(entries)


class _ShowFilter(QObject):
    """Translate every dialog the moment it is shown."""

    def eventFilter(self, obj, event):
        import threading
        if threading.current_thread() is not threading.main_thread():
            return False
        if obj is None or event is None:
            return False
        from PySide6.QtCore import QEvent
        if event.type() == QEvent.Show:
            try:
                from PySide6.QtWidgets import QMessageBox
                if isinstance(obj, QMessageBox):
                    message = obj.text()
                    if message in _sources():
                        obj.setText(tr(message))
                    caption = obj.windowTitle()
                    if caption in _sources():
                        obj.setWindowTitle(tr(caption))
                    return False
                if obj.metaObject().className().endswith("Dialog"):
                    caption = obj.windowTitle()
                    if caption in _sources():
                        obj.setWindowTitle(tr(caption))
                    apply_to(obj)
            except Exception:
                pass
        return False


def install(app):
    global _filter
    try:
        _filter = _ShowFilter()
        app.installEventFilter(_filter)
        return True
    except Exception:
        return False


def apply_language(code, root=None):
    """Translate the persistent live UI (the first call also remembers the sources)."""
    global _registry
    set_language(code)
    if root is not None and not _registry:
        register_tree(root)
    _registry = _apply_entries(_registry)
    return len(_registry)
