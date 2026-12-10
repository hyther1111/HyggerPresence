"""Hygger Presence 1.0.4 - Detector"""
from .core import *          # stdlib / third-party handles + constants + helpers
from .winapi import *        # ctypes layer: foreground window, idle, process snapshot
from .emulators import (
    emulator_key_from_exe,
    entry_emulator_key,
    inspect_eden_pid,
    inspect_ryujinx_pid,
    is_emulator_entry,
    is_known_emulator_exe,
    match_ryujinx_game,
    match_vita3k_game,
    normalize_ryujinx_title_id,
    normalize_vita3k_title_id,
    parse_vita3k_window_title,
)


class DetectorMixin:
    def _resolved(self, path_str):
        """Path.resolve() with a cache.

        1.0.3: resolve() is a GetFinalPathNameByHandle syscall and measured
        ~140 µs here — the single most expensive thing the old scan did, since it
        ran once per (game × process). Existing paths are cached for good, misses
        for 30 s so a path that appears later is still picked up.
        """
        try:
            key = str(path_str).strip()
        except Exception:
            key = ""
        if not key:
            return None
        hit = _resolve_cache.get(key)
        if hit is not None:
            value, is_real, stamp = hit
            if is_real or (time.monotonic() - stamp) < 30.0:
                return value
        try:
            value = Path(path_str).resolve()
        except Exception:
            try:
                value = Path(path_str)
            except Exception:
                return None
        try:
            is_real = value.exists()
        except Exception:
            is_real = False
        if key:
            if len(_resolve_cache) > 4096:
                _resolve_cache.clear()
            _resolve_cache[key] = (value, is_real, time.monotonic())
        return value

    def _proc_exe(self, pid):
        """Resolved image path of one pid (None when unreadable)."""
        try:
            raw = psutil.Process(pid).exe()
            return self._resolved(raw) if raw else None
        except (psutil.NoSuchProcess, psutil.AccessDenied, psutil.ZombieProcess, OSError):
            return None
        except Exception:
            return None

    @staticmethod
    def _is_blocked_emulator_exe(game):
        """True when a plain (non-emulator) entry points at a known emulator .exe.

        Prevents bare-exe false positives where opening an emulator's game list
        would falsely mark a plain library entry as 'Reading'.
        """
        if not game or is_emulator_entry(game):
            return False
        return is_known_emulator_exe(game.get("exe") or "")

    def _vita3k_visible_titles(self, pid):
        """Visible top-level window titles for a Vita3K process.

        Detection checks whether a visible game window (with Title ID) exists.
        Whether the game window vs. the Vita3K main launcher window is focused
        is handled in resolve_focus(), so clicking Vita3K's main screen while a
        game is still open transitions cleanly to Paused instead of flickering
        through 'Waiting for a game'.
        """
        return visible_window_titles_for_pid(pid)

    def _emulator_score_for_pid(self, game, pid, titles_cache=None, open_files_cache=None):
        """Return (score, parsed_info) for matching an emulator entry against `pid`."""
        emu = entry_emulator_key(game)
        if emu == "vita3k":
            if titles_cache is not None:
                if pid not in titles_cache:
                    titles_cache[pid] = self._vita3k_visible_titles(pid)
                titles = titles_cache[pid]
            else:
                titles = self._vita3k_visible_titles(pid)
            return match_vita3k_game(game, titles)
        if emu == "ryujinx":
            # Fast incremental log reader (~0.02 ms) — avoids psutil.open_files() (~76 ms)
            if open_files_cache is not None and pid in open_files_cache:
                info = open_files_cache[pid]
            else:
                exe_hint = game.get("exe") or ""
                info = inspect_ryujinx_pid(pid, exe_path=exe_hint)
                if open_files_cache is not None:
                    open_files_cache[pid] = info
            wanted_id = normalize_ryujinx_title_id(game.get("emulator_title_id") or "")
            if info and wanted_id and info.get("title_id") == wanted_id:
                return 100, info
            return 0, None
        if emu == "eden":
            # Fast incremental log reader (~0.02 ms) for Eden (nightly & master)
            if open_files_cache is not None and pid in open_files_cache:
                info = open_files_cache[pid]
            else:
                exe_hint = game.get("exe") or ""
                info = inspect_eden_pid(pid, exe_path=exe_hint)
                if open_files_cache is not None:
                    open_files_cache[pid] = info
            wanted_id = normalize_ryujinx_title_id(game.get("emulator_title_id") or "")
            if info and wanted_id and info.get("title_id") == wanted_id:
                return 100, info
            return 0, None
        return 0, None

    def _log_emulator_match(self, game, score, pids, parsed):
        """Log emulator matches once per (game, pids, title_id) change."""
        tid = (parsed or {}).get("title_id") or game.get("emulator_title_id") or ""
        sig = (game.get("vndb_id") or "", tid, score, tuple(sorted(pids)))
        if getattr(self, "_last_emu_log_sig", None) == sig:
            return
        self._last_emu_log_sig = sig
        title = (game.get("original") or game.get("title") or "").strip()
        emu = entry_emulator_key(game)
        self._debug(
            f"emulator match [{emu}]: {title} title_id={tid} score={score} pids={sorted(pids)}"
        )

    def emulator_game_for_pid(self, pid, pname=None):
        """Resolve a running emulator pid to the matching emulator library entry, or None."""
        if not pid:
            return None
        low_name = (pname or "").strip().lower()
        if not low_name:
            pexe = self._proc_exe(pid)
            low_name = pexe.name.lower() if pexe else _proc_cache["names"].get(pid, "")
        emu = emulator_key_from_exe(low_name)
        if not emu:
            return None
        titles_cache = {}
        open_files_cache = {}
        best, best_score = None, 0
        for g in self.games:
            if not is_emulator_entry(g) or entry_emulator_key(g) != emu:
                continue
            score, _parsed = self._emulator_score_for_pid(
                g, pid, titles_cache=titles_cache, open_files_cache=open_files_cache
            )
            if score > best_score:
                best, best_score = g, score
        return best if best_score > 0 else None

    def get_game_pids(self, game):
        """Match running processes to a library entry.

        Priority:
          1) Full resolved path of game["exe"]
          2) Same filename + same parent folder (handles some path quirks)
          3) Extra process_names (Locale Emulator helpers, etc.)
          4) Any other .exe that runs from the game's own folder
          5) Bare filename ONLY if that filename is unique in the library

        1.0.3: driven by one Toolhelp snapshot (see snapshot_processes) and the
        exe path is read only for processes whose name can match.
        """
        if self._is_blocked_emulator_exe(game):
            return set()
        if is_emulator_entry(game):
            emu = entry_emulator_key(game)
            raw_exe = (game.get("exe") or "").strip()
            target_name = Path(raw_exe).name.lower() if raw_exe else ""
            pids = set()
            titles_cache = {}
            open_files_cache = {}
            for pid, _ppid, pname in snapshot_processes():
                if not pname:
                    continue
                if target_name:
                    if pname != target_name and emulator_key_from_exe(pname) != emu:
                        continue
                elif emulator_key_from_exe(pname) != emu:
                    continue
                score, _parsed = self._emulator_score_for_pid(
                    game, pid, titles_cache=titles_cache, open_files_cache=open_files_cache
                )
                if score > 0:
                    pids.add(pid)
            return pids

        raw_exe = (game.get("exe") or "").strip()
        extra_names = {
            n.strip().lower()
            for n in game.get("process_names", [])
            if n.strip()
        }
        if not raw_exe and not extra_names:
            return set()
        target_path = self._resolved(raw_exe)
        target_name = Path(raw_exe).name.lower() if raw_exe else ""
        target_parent = target_path.parent if target_path else None
        allow_name_match = self._allow_name_match(target_name)
        folder = self._game_folder(game)
        folder_ok = bool(folder) and self._folder_exclusive(game, folder)
        hint = folder_exe_names(folder) if folder_ok else frozenset()

        pids = set()
        for pid, _ppid, pname in snapshot_processes():
            if not pname:
                continue
            if pname in extra_names:          # helper names: no path needed
                pids.add(pid)
                continue
            if not target_name or pname != target_name:
                # 1.0.3: a differently named exe started from the game's folder
                # (patched exe / bundled engine) still belongs to this entry.
                if folder_ok and pname in hint:
                    pexe = self._proc_exe(pid)
                    if self._exe_in_game_folder(game, pexe):
                        pids.add(pid)
                continue
            pexe = self._proc_exe(pid)
            if pexe and target_path and pexe == target_path:
                pids.add(pid)
            elif pexe and target_parent and pexe.parent == target_parent:
                pids.add(pid)
            elif pname in hint and self._exe_in_game_folder(game, pexe):
                pids.add(pid)
            elif allow_name_match:
                pids.add(pid)
        return pids

    def _game_folder(self, game):
        """Folder the library exe lives in (works even if the file is gone)."""
        path = self._resolved(game.get("exe", ""))
        return path.parent if path else None

    def _folder_exclusive(self, game, folder):
        """True when no *other* library entry lives under this folder.

        Keeps the folder rule safe for people who keep games flat in one
        directory (D:\\VN\\a.exe, D:\\VN\\b.exe): there the folder says nothing
        about which game a process belongs to.
        """
        if not folder:
            return False
        prefix = str(folder).lower().rstrip("\\/") + os.sep
        for other in self.games:
            if other is game:
                continue
            other_path = self._resolved(other.get("exe", ""))
            if other_path and str(other_path).lower().startswith(prefix):
                return False
        return True

    def _exe_in_game_folder(self, game, pexe):
        """`pexe` is an exe running from this game's own folder."""
        if not pexe:
            return False
        folder = self._game_folder(game)
        if not folder or not is_under(pexe, folder):
            return False
        return self._folder_exclusive(game, folder)

    def is_game_running(self, game):
        return len(self.get_game_pids(game)) > 0

    def find_active_game(self):
        """One process snapshot → best matching library game + its PIDs.

        Score: path=100, same folder+name=90, process_names=70,
               other exe from the game folder=60, unique filename=10.
        Returns (game, pids) or (None, set()).
        """
        procs = snapshot_processes()

        # name -> [pid] so each library entry only has to look at the handful of
        # processes that could match it (the old shape compared every game
        # against every process on every scan).
        by_name, name_of, name_counts = {}, {}, {}
        for pid, _ppid, pname in procs:
            if pname:
                by_name.setdefault(pname, []).append(pid)
                name_of[pid] = pname
        for g in self.games:
            n = Path(g.get("exe", "")).name.lower() if g.get("exe") else ""
            if n:
                name_counts[n] = name_counts.get(n, 0) + 1

        exe_of = {}

        def exe_path(pid):
            if pid not in exe_of:
                exe_of[pid] = self._proc_exe(pid)
            return exe_of[pid]

        best, best_score, best_pids = None, -1, set()

        # ── Emulator entries (strict per-game matching, zero bare-exe fallback) ──
        emu_titles_cache = {}
        emu_open_files_cache = {}
        for g in self.games:
            if not is_emulator_entry(g):
                continue
            emu = entry_emulator_key(g)
            if not emu:
                continue
            raw_exe = (g.get("exe") or "").strip()
            target_name = Path(raw_exe).name.lower() if raw_exe else ""
            candidate_pids = set()
            if target_name:
                candidate_pids.update(by_name.get(target_name, ()))
            for pname, plist in by_name.items():
                if emulator_key_from_exe(pname) == emu:
                    candidate_pids.update(plist)
            if not candidate_pids:
                continue
            score, pids, matched_parsed = 0, set(), None
            for pid in candidate_pids:
                sc, parsed = self._emulator_score_for_pid(
                    g, pid, titles_cache=emu_titles_cache, open_files_cache=emu_open_files_cache
                )
                if sc > 0:
                    pids.add(pid)
                    if sc > score:
                        score, matched_parsed = sc, parsed
            if score > best_score and pids:
                best, best_score, best_pids = g, score, pids
                self._log_emulator_match(g, score, pids, matched_parsed)

        for g in self.games:
            if is_emulator_entry(g) or self._is_blocked_emulator_exe(g):
                continue
            raw_exe = (g.get("exe") or "").strip()
            extra_names = {n.strip().lower() for n in g.get("process_names", []) if n.strip()}
            if not raw_exe and not extra_names:
                continue
            target_path = self._resolved(raw_exe)
            target_name = Path(raw_exe).name.lower() if raw_exe else ""
            target_parent = target_path.parent if target_path else None
            same_name = name_counts.get(target_name, 0)

            candidate_pids = set(by_name.get(target_name, ())) if target_name else set()
            for extra in extra_names:
                candidate_pids.update(by_name.get(extra, ()))

            score, pids = 0, set()
            for pid in candidate_pids:
                pname = name_of.get(pid, "")
                pexe = exe_path(pid)
                hit = False
                if target_path and pexe and pexe == target_path:
                    score, hit = max(score, 100), True
                elif (target_path and pexe and target_name
                      and pname == target_name
                      and target_parent and pexe.parent == target_parent):
                    score, hit = max(score, 90), True
                elif pname in extra_names:
                    score, hit = max(score, 70), True
                elif target_name and pname == target_name and same_name <= 1:
                    score, hit = max(score, 10), True
                if hit:
                    pids.add(pid)
            if score > best_score:
                best, best_score, best_pids = g, score, pids

        # ── 1.0.3: other executables inside each game's own folder ──────────
        # Only when nothing stronger was found, and only for folders that belong
        # to exactly one library entry. This is what removes the need for the
        # user to discover and type "process_names" themselves.
        if best_score < 60:
            folder_entries, hint_union = [], set()
            for g in self.games:
                if is_emulator_entry(g) or self._is_blocked_emulator_exe(g):
                    continue
                folder = self._game_folder(g)
                if not folder or not self._folder_exclusive(g, folder):
                    continue
                names = folder_exe_names(folder)
                if not names:
                    continue
                folder_entries.append((g, folder, names))
                hint_union |= names
            if folder_entries:
                folder_pids = {}
                for pid, _ppid, pname in procs:
                    if pname not in hint_union:
                        continue
                    pexe = exe_path(pid)
                    if not pexe:
                        continue
                    for g, folder, names in folder_entries:
                        if pname in names and is_under(pexe, folder):
                            folder_pids.setdefault(id(g), (g, set()))[1].add(pid)
                for g, hits in folder_pids.values():
                    if hits and 60 > best_score:
                        best, best_score, best_pids = g, 60, hits

        return (best, best_pids) if best_score > 0 else (None, set())

    def _allow_name_match(self, target_name):
        """Bare-filename matching is only safe while that name is unique here."""
        if not target_name:
            return False
        same = sum(1 for g in self.games
                   if Path(g.get("exe", "")).name.lower() == target_name)
        return same <= 1

    def _library_names(self):
        """Every exe name the library can match (used by the focus hook).

        Includes the executables found inside each game's folder, so launching a
        differently named game exe still triggers the fast snapshot refresh.
        Cached until the library changes.
        """
        signature = tuple(g.get("exe", "") for g in self.games)
        if getattr(self, "_lib_names_sig", None) == signature:
            return self._lib_names_cache
        names = set()
        for g in self.games:
            name = Path(g.get("exe", "")).name.lower() if g.get("exe") else ""
            if name:
                names.add(name)
            for extra in g.get("process_names", []):
                extra = extra.strip().lower()
                if extra:
                    names.add(extra)
            folder = self._game_folder(g)
            if folder:
                names |= folder_exe_names(folder)
        self._lib_names_sig = signature
        self._lib_names_cache = names
        return names

    def _pid_matches_game(self, pid, game):
        """True when one pid looks like `game` — same rules as get_game_pids().

        1.0.3: one handle (exe) instead of two; the name comes from the exe
        basename, or from the cached snapshot when the handle is denied.
        """
        pexe = self._proc_exe(pid)
        pname = pexe.name.lower() if pexe else _proc_cache["names"].get(pid, "")
        if not pexe and not pname:
            return False

        if self._is_blocked_emulator_exe(game):
            return False
        if is_emulator_entry(game):
            emu = entry_emulator_key(game)
            if not pname or emulator_key_from_exe(pname) != emu:
                return False
            score, _parsed = self._emulator_score_for_pid(game, pid)
            return score > 0

        target_path = self._resolved(game.get("exe", ""))
        target_name = Path(game.get("exe", "")).name.lower() if game.get("exe") else ""
        extra_names = {n.strip().lower() for n in game.get("process_names", []) if n.strip()}

        if target_path and pexe and pexe == target_path:
            return True
        if (target_path and target_name and pexe and target_name
                and pexe.name.lower() == target_name and pexe.parent == target_path.parent):
            return True
        if pname and pname in extra_names:
            return True
        # 1.0.3: the window belongs to a differently named exe from the game's own
        # folder (patched exe / bundled engine) — same rule as find_active_game.
        if pexe and self._exe_in_game_folder(game, pexe):
            return True
        if pname and target_name and pname == target_name and self._allow_name_match(target_name):
            return True
        return False

    def resolve_focus(self, game, pids):
        """Does the foreground window belong to this game?

        Returns ("focused" | "paused" | "unknown", reason).

        1.0.3 fix: 1.0.2 asked only `fg in pids`. That is true only when the exe
        stored in the library is itself the process that owns the window. Any game
        started through Locale Emulator / GalFC / AlphaROMdiE / a stub launcher
        runs as a *child* of the detected process, so the window owner was never
        in `pids` → status locked on "Paused" → Session 0s (the stopwatch only
        runs while Reading). Now the process tree is taken into account.
        """
        fg = get_foreground_pid()
        self._last_fg = fg
        if not fg:
            # Cannot tell (fullscreen switch, lock screen, other desktop...).
            # Better than guessing "paused": keep the game's time running and let
            # the idle threshold decide, instead of freezing at 0s forever.
            return "unknown", "no-foreground-window"
        if fg in pids:
            if is_emulator_entry(game):
                emu = entry_emulator_key(game)
                if emu == "vita3k":
                    fg_hwnd = foreground_window()
                    fg_title = window_title(fg_hwnd) if fg_hwnd else ""
                    parsed = parse_vita3k_window_title(fg_title)
                    wanted_id = normalize_vita3k_title_id(game.get("emulator_title_id") or "")
                    if not parsed or (wanted_id and parsed["title_id"] != wanted_id):
                        return "paused", "vita3k-non-game-window-focused"
                elif emu in ("ryujinx", "eden"):
                    _sc, parsed = self._emulator_score_for_pid(game, fg)
                    if parsed and parsed.get("paused"):
                        return "paused", f"{emu}-emulation-paused"
            return "focused", "foreground-is-matched-pid"
        # The matched process is a launcher/wrapper and the window belongs to a
        # child of it (Locale Emulator, GalFC, bootstrapper, game relaunching).
        for ancestor in get_ancestor_pids(fg):
            if ancestor in pids:
                return "focused", f"foreground-child-of-{ancestor}"
        # Only a helper (process_names) was matched, or the stored exe path is
        # stale (folder moved, re-patched exe...): judge by the window owner.
        if self._pid_matches_game(fg, game):
            return "focused", "foreground-looks-like-game"
        return "paused", f"foreground-pid={fg}"

    def get_status(self, game, pids=None):
        if pids is None:
            pids = self.get_game_pids(game)
        if not pids:
            return "Idle"
        focus, why = self.resolve_focus(game, pids)
        if focus == "paused":
            if DEBUG_LOG_ENABLED:
                fg_desc = ""
                if getattr(self, "_last_fg", None):
                    fg_desc = " fg=" + self._describe_pid(self._last_fg)
                self._debug(
                    f"status=Paused game={Path(game.get('exe', '')).name} "
                    f"reason={why}{fg_desc} pids={sorted(pids)} games={len(self.games)}"
                )
            return "Paused"
        if effective_idle_seconds() >= IDLE_THRESHOLD:
            self._debug(f"status=Idle game={Path(game.get('exe', '')).name} reason={why}")
            return "Idle"
        self._debug(f"status=Reading game={Path(game.get('exe', '')).name} reason={why}")
        return "Reading"
