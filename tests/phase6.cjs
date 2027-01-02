// Run after npm run build with Playwright available on NODE_PATH.
// The mock transports stay inside Chromium. No account or clipboard writes.
// Set HYGGER_BENCHMARK to a JSON output path for the 160-game timing fixture.
// Set HYGGER_RAPID=1 as well for consecutive frame pairs without a settling delay.
const { chromium } = require("playwright");
const fs = require("node:fs"),
  path = require("node:path"),
  assert = require("node:assert/strict");
const benchmark = process.env.HYGGER_BENCHMARK;
const locales = Object.fromEntries(
  ["en", "zh_TW", "zh_CN"].map((k) => [
    k,
    JSON.parse(
      fs.readFileSync("src-tauri/resources/locales/" + k + ".json", "utf8").replace(/^\uFEFF/, ""),
    ),
  ]),
);
async function run() {
  const browser = await chromium.launch({
    headless: true,
    channel: process.env.HYGGER_BROWSER || "msedge",
  });
  const p = await browser.newPage({ viewport: { width: 940, height: 640 } });
  const errors = [];
  p.on("pageerror", (e) => errors.push(String(e)));
  p.setDefaultTimeout(3500);
  const save = async (name) => {
    if (process.env.HYGGER_TEST_OUTPUT)
      await p.screenshot({ path: path.join(process.env.HYGGER_TEST_OUTPUT, name + ".png") });
  };
  try {
    await p.route("**/*", (route) => {
      const u = new URL(route.request().url());
      if (u.hostname === "hygger-img.localhost")
        return route.fulfill({
          headers: { "Access-Control-Allow-Origin": "*" },
          contentType: "image/svg+xml",
          body: '<svg xmlns="http://www.w3.org/2000/svg" width="220" height="320"><rect width="220" height="320" fill="#888"/></svg>',
        });
      if (u.hostname === "localhost" && (u.pathname === "/" || u.pathname.startsWith("/assets/")))
        return route.fulfill({ path: "dist" + (u.pathname === "/" ? "/index.html" : u.pathname) });
      return route.abort();
    });
    await p.addInitScript(({ tables, profile, ratings, reading, tools, hookParity, libEnhance, phase2 }) => {
      let config = {
        theme: reading ? location.search.slice(1) || "dark" : "m3e_dark",
        language: "en",
        auto_check: tools,
        stop_counting_finished_games: false,
        merge_sessions_enabled: false,
        merge_sessions_gap_minutes: 3,
        texthook: phase2 ? { enabled: true } : undefined,
        ui: location.search === "?missing-font" ? {font_family: "Absent Family"} : {},
        vndb: { api_token: "fixture", enable_search: true, enable_list_sync: Boolean(libEnhance) },
      };
      try {
        const persisted = sessionStorage.getItem("__hygger_test_config");
        if (persisted) config = JSON.parse(persisted);
      } catch {}
      const auto = tools && location.search === "?auto";
      if (auto) config.updates = {
        app: {check_on_startup:false, auto_update:true},
        lunahook: {check_on_startup:false, auto_update:false},
        wordcount: {check_on_startup:false, auto_update:true},
      };
      let scanner = { installed: true, version: "0.1.4", supported_engines_count: 26 };
      const titles = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta", "Eta", "Theta", "Iota"];
      if (profile) while (titles.length < 160) titles.push("Fixture " + titles.length);
      const games = titles.map((title, i) => ({
        title,
        original: title,
        manual: true,
        exe: "C:\\Fixture\\" + title + ".exe",
        vndb_id: "v" + (i + 1),
        total_seconds: 4500 + i,
        image: "https://example.invalid/" + i,
      }));
      if (ratings) {
        games.length = 1;
        Object.assign(games[0], {
          original: "偽りのアリス -Retold Tale-", title: "偽りのアリス -Retold Tale-",
          romanized: "Itsuwari no Alice -Retold Tale-", vndb_id: "v59728", year: "2026",
          bangumi_id: "294837", bangumi_url: "https://bgm.tv/subject/294837",
          bangumi_rating: "6.8", bangumi_rank: "N/A", bangumi_votes: "4",
        });
      }
      if (libEnhance) {
        games.length = 0;
        games.push(
          {
            title: "Zeta", original: "Zeta", manual: true, vndb_synced: true, vndb_labels: ["Playing"],
            exe: "C:\\Fixture\\Zeta.exe", vndb_id: "v10", released: "2020-06-15", year: "2020",
            total_seconds: 7200, image: "https://example.invalid/zeta.jpg",
            rating_weighted: "7.80", bangumi_rating: "7.5", egs_median: "82",
          },
          {
            title: "Alpha", original: "Alpha", manual: true, vndb_synced: false, vndb_labels: [],
            exe: "C:\\Fixture\\Alpha.exe", vndb_id: "", released: "", year: "????",
            total_seconds: 0, image: "",
          },
          {
            title: "Gamma", original: "Gamma", manual: true, vndb_synced: false, vndb_labels: [],
            exe: "C:\\Fixture\\Gamma.exe", vndb_id: "v20", released: "2020-01-10", year: "2020",
            total_seconds: 3600, image: "C:\\Fixture\\custom_gamma.png",
            custom_cover_url: "https://example.invalid/sq.png",
            rating_weighted: "8.90", bangumi_rating: "N/A", egs_median: "91",
          },
          {
            title: "Beta", original: "Beta", manual: false, vndb_synced: true, vndb_labels: ["Finished"],
            exe: "", vndb_id: "v30", year: "2018",
            total_seconds: 0, image: "https://example.invalid/beta.jpg",
            rating_weighted: "6.40", bangumi_rating: "8.4", egs_median: "N/A",
          },
          {
            title: "Delta", original: "Delta", manual: true, vndb_synced: true, vndb_labels: ["Wishlist"],
            exe: "C:\\Fixture\\Delta.exe", vndb_id: "v40", released: "2023-11-24", year: "2023",
            total_seconds: 1800, image: "C:\\Fixture\\local_delta.png",
            rating_weighted: "N/A", bangumi_rating: "6.1", egs_median: "74",
          },
          {
            title: "Epsilon", original: "Epsilon", manual: true, vndb_synced: false, vndb_labels: [],
            exe: "C:\\Fixture\\Epsilon.exe", vndb_id: "v50", year: "",
            total_seconds: 9000, image: "https://example.invalid/eps.jpg",
            rating_weighted: "8.10", bangumi_rating: "7.9", egs_median: "85",
          },
        );
      }
      const bangumi = {
        bangumi_id: "593796", bangumi_checked_id: "593796", bangumi_url: "https://bgm.tv/subject/593796",
        bangumi_rating: "6.3", bangumi_rank: "#5799", bangumi_votes: "22",
      };
      const today = new Date().toLocaleDateString("sv-SE");
      const baseTs = Math.floor(new Date(today + "T14:00:00").getTime() / 1000);
      const phase2History = [
        // Exact user example: 10s, 27s (gap 90s), 2m 10s (gap 120s) -> 2m 47s (167s)
        { id: 101, vndb_id: "v1", title: "Alpha", day: today, start_ts: baseTs, seconds: 10 },
        { id: 102, vndb_id: "v1", title: "Alpha", day: today, start_ts: baseTs + 100, seconds: 27 },
        { id: 103, vndb_id: "v1", title: "Alpha", day: today, start_ts: baseTs + 247, seconds: 130 },
        // Gap >= 3m (180s) -> separate visual session, plus overlapping 5th session -> 2 raw merged into 90s
        { id: 104, vndb_id: "v1", title: "Alpha", day: today, start_ts: baseTs + 557, seconds: 60 },
        { id: 105, vndb_id: "v1", title: "Alpha", day: today, start_ts: baseTs + 612, seconds: 30 },
        // Different game interleaved inside the same window -> NEVER merges with Alpha
        { id: 106, vndb_id: "v2", title: "Beta", day: today, start_ts: baseTs + 50, seconds: 60 },
      ];
      const mergeVisualFixture = (list, gapMin, q) => {
        const needle = (q || "").trim().toLowerCase();
        const filtered = needle
          ? list.filter((s) => (s.title + " " + s.day).toLowerCase().includes(needle))
          : list.slice();
        const threshold = Math.max(1, Math.min(60, Math.round(gapMin || 3))) * 60;
        const byGame = new Map();
        for (const s of filtered) {
          const gk = s.vndb_id || s.title;
          if (!byGame.has(gk)) byGame.set(gk, []);
          byGame.get(gk).push(s);
        }
        const merged = [];
        for (const group of byGame.values()) {
          group.sort((a, b) => a.start_ts - b.start_ts || a.id - b.id);
          let cur = null, curEnd = 0;
          for (const s of group) {
            const part = { id: s.id, day: s.day, start_ts: s.start_ts, seconds: s.seconds };
            const sEnd = s.start_ts + s.seconds;
            if (cur && Math.max(0, s.start_ts - curEnd) < threshold) {
              cur.seconds += s.seconds;
              curEnd = Math.max(curEnd, sEnd);
              cur.raw_ids.push(s.id);
              cur.parts.push(part);
            } else {
              if (cur) merged.push(cur);
              cur = { id: s.id, day: s.day, title: s.title, seconds: s.seconds, start_ts: s.start_ts, raw_ids: [s.id], parts: [part] };
              curEnd = sEnd;
            }
          }
          if (cur) merged.push(cur);
        }
        merged.sort((a, b) => b.day.localeCompare(a.day) || b.start_ts - a.start_ts || b.id - a.id);
        return { all: merged, rawCount: filtered.length };
      };
      const history = phase2
        ? phase2History
        : Array.from({ length: 121 }, (_, i) => ({
            title: titles[i % 9],
            id: i + 1,
            seconds: 60,
            day: today,
            start_ts: 1700000000 + i,
          }));
      const shots = Array.from({ length: 64 }, (_, i) => ({
        path: "C:\\Fixture\\" + i + ".png",
        name: i + ".png",
        mtime: 1700000000 + i,
        thumb: String(i).padStart(32, "0"),
      }));
      const logs = (window.calls = []);
      let lang = "en",
        callbacks = {},
        listeners = {};
      window.__totalListeners = () => Object.values(listeners).reduce((sum, s) => sum + s.size, 0);
      window.emit = (k, payload = {}) => listeners[k]?.forEach(id => callbacks[id]?.({ payload }));
      let selected = null;
      const analytics = {
        game_key: "v1", progress_mode: "chinese_chars_only", progress_mode_explicit: false,
        unique_chars_read: 12500, progress_percent: null, target_chars: null, cn_ratio: 0.5,
      };
      const defaultHost = {
        codepage: 936,
        flush_delay_ms: 200,
        max_buffer_size: 3000,
        max_cache_len: 1000,
        max_output_len: 1000,
        inject_delay_ms: 0,
        win32_generic_hooks: false,
      };
      const hook = {
        settings: {
          enabled: true,
          auto_attach: true,
          auto_copy: false,
          auto_copy_lines: 1,
          copy_paused: false,
          pause_hotkey: "",
          flush_delay_ms: 200,
          dedup_repeated_chars: true,
          merge_line_breaks: false,
          remove_spaces: false,
          drop_consecutive_duplicates: true,
          codepage: 936,
          count_skipped_in_progress: false,
          max_buffer_size: 3000,
          max_cache_len: 1000,
          max_output_len: 1000,
          inject_delay_ms: 0,
          win32_generic_hooks: false,
          auto_select_matching_contexts: false,
        },
        active_codepage: 936,
        use_custom_hook_settings: false,
        effective_host_settings: { ...defaultHost },
        analytics,
        install_status: { status: "installed", version: "1", installed_at: "", hook_dir: "" },
        threads: [],
        selected_thread_id: null,
        selected_thread_ids: [],
        selected_handles: [],
        selected_thread_sig: null,
        saved_selected_threads: [],
        saved_hook_codes: [],
        state: "idle",
        target_game_key: "",
        target_game_title: "",
        target_exe_lower: "",
        target_vndb_id: "",
      };
      if (hookParity) {
        hook.state = "attached";
        hook.attached_pid = 4242;
        hook.target_arch = "x86";
        hook.target_arch_label = "32-bit";
        hook.target_game_key = "v1";
        hook.target_game_title = "D.C.II";
        hook.active_codepage = 932;
        hook.settings.codepage = 932;
        hook.effective_host_settings = { ...defaultHost, codepage: 932 };
        hook.saved_hook_codes = ["EDNHS8@1CC90:DC2TYC.exe", "HSN-4@401000:DC2TYC.exe"];
        hook.threads = [
          {
            handle: 1,
            id: "4242:1cc90:1111:0",
            pid: 4242,
            addr: 0x1cc90,
            ctx: 0x1111,
            ctx2: 0,
            hook_code: "EDNHS8@1CC90:DC2TYC.exe",
            hook_name: "Circus1_2",
            is_embed: true,
            signature: "Circus1_2|EDNHS8@1CC90:DC2TYC.exe|1111|0",
            last_text: "「おはよう、義之くん！」",
            line_count: 3,
          },
          {
            handle: 2,
            id: "4242:1cc90:2222:2",
            pid: 4242,
            addr: 0x1cc90,
            ctx: 0x2222,
            ctx2: 2,
            hook_code: "EDNHS8@1CC90:DC2TYC.exe",
            hook_name: "Circus1_2",
            is_embed: true,
            signature: "Circus1_2|EDNHS8@1CC90:DC2TYC.exe|2222|2",
            last_text: "「うん、おはよう朝倉！」",
            line_count: 2,
          },
          {
            handle: 3,
            id: "4242:401000:fedcba9876543211:0",
            pid: 4242,
            addr: 0x401000,
            ctx: Number(0xfedcba9876543211n),
            ctx2: 0,
            hook_code: "HSN-4@401000:DC2TYC.exe",
            hook_name: "TextOutA",
            is_embed: false,
            signature: "TextOutA|HSN-4@401000:DC2TYC.exe|0|0",
            last_text: "Menu",
            line_count: 1,
          },
        ];
      }
      window.setHookCodepage = (cp, preview) => {
        if (preview) hook.threads[0].last_text = preview;
        hook.active_codepage = cp;
        window.emit("texthook://state", structuredClone(hook));
      };
      window.hookState = (patch, enabled = true) => {
        Object.assign(analytics, patch);
        hook.settings.enabled = enabled;
        window.emit("texthook://state", structuredClone(hook));
      };
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
      window.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
        convertFileSrc: () => "http://hygger-img.localhost",
        transformCallback: (f) => {
          const i = Object.keys(callbacks).length + 1;
          callbacks[i] = f;
          return i;
        },
        unregisterCallback: () => {},
        invoke: async (cmd, args = {}, opts = {}) => {
          if (libEnhance && cmd === "vndb_parse_id_cmd") return args.input;
          if (libEnhance && cmd === "pick_file_cmd") {
            logs.push([cmd, args]);
            return "C:\\Fixture\\Desktop\\Manual Link.lnk";
          }
          if (cmd === "pick_file_cmd") return "C:\\Fixture\\picked.png";
          if (cmd === "pick_folder_cmd") return "C:\\Fixture\\GalgameShelf";
          if (cmd === "launch_game_cmd") {
            const pth = String(args?.game?.exe || "");
            if (pth && !/\.(exe|lnk|bat|cmd)$/i.test(pth)) throw "DIR_ONLY";
            return null;
          }
          if (cmd === "folder_import_scan_cmd") {
            window.emit("folder-import://progress", {
              current: 1,
              total: 4,
              folder_name: "[JP] SingleExeVN",
            });
            await new Promise((r) => setTimeout(r, 40));
            window.emit("folder-import://progress", {
              current: 4,
              total: 4,
              folder_name: "ExistingVN",
            });
            const autoExe = args.autoSelectSingleExe !== false;
            games.push(
              {
                title: "SingleExe VN",
                original: "SingleExe VN",
                manual: true,
                exe: autoExe
                  ? "C:\\Fixture\\GalgameShelf\\[JP] SingleExeVN\\Single.exe"
                  : "C:\\Fixture\\GalgameShelf\\[JP] SingleExeVN",
                vndb_id: "v901",
                year: "2024",
                total_seconds: 0,
                image: "https://example.invalid/901.jpg",
              },
              {
                title: "MultiExe VN",
                original: "MultiExe VN",
                manual: true,
                exe: "C:\\Fixture\\GalgameShelf\\MultiExeVN",
                vndb_id: "v902",
                year: "2025",
                total_seconds: 0,
                image: "https://example.invalid/902.jpg",
              },
            );
            return {
              root_dir: args.rootDir,
              scanned: 5,
              total_folders: 5,
              cancelled: false,
              imported: [
                {
                  folder_name: "[JP] SingleExeVN",
                  folder_path: "C:\\Fixture\\GalgameShelf\\[JP] SingleExeVN",
                  assigned_path: autoExe
                    ? "C:\\Fixture\\GalgameShelf\\[JP] SingleExeVN\\Single.exe"
                    : "C:\\Fixture\\GalgameShelf\\[JP] SingleExeVN",
                  path_kind: autoExe ? "auto_exe" : "folder_only",
                  vndb_id: "v901",
                  title: "SingleExe VN",
                  exe_count: 1,
                },
                {
                  folder_name: "MultiExeVN",
                  folder_path: "C:\\Fixture\\GalgameShelf\\MultiExeVN",
                  assigned_path: "C:\\Fixture\\GalgameShelf\\MultiExeVN",
                  path_kind: "folder_only",
                  vndb_id: "v902",
                  title: "MultiExe VN",
                  exe_count: 2,
                },
              ],
              unsure: [
                {
                  folder_name: "[20250418] AmbiguousTitle (CHS)",
                  folder_path: "C:\\Fixture\\GalgameShelf\\[20250418] AmbiguousTitle (CHS)",
                  cleaned_query: "AmbiguousTitle",
                  reason_code: "ambiguous",
                  reason_detail: "Ambiguous A / Ambiguous B",
                },
                {
                  folder_name: "UnsureTwo", folder_path: "C:\\Fixture\\GalgameShelf\\UnsureTwo",
                  cleaned_query: "UnsureTwo", reason_code: "low_confidence",
                },
              ],
              already_in_library: [
                {
                  folder_name: "ExistingVN",
                  folder_path: "C:\\Fixture\\GalgameShelf\\ExistingVN",
                  existing_title: "Zeta",
                  vndb_id: "v10",
                  matched_by: "vndb_id",
                },
              ],
            };
          }
          if (cmd === "folder_import_cancel_cmd") return null;
          if (cmd === "upload_custom_cover_bytes_cmd") {
            logs.push([cmd, Array.from(args.slice(0, 24))]);
            if (logs.filter(([name]) => name === cmd).length === 1) throw "All hosts failed";
            return "https://example.invalid/verified.png";
          }
          logs.push([
            cmd,
            cmd === "share_export_cmd"
              ? [opts.headers["x-export"], args.length, ...args.slice(0, 4)]
              : args,
          ]);
          if (cmd === "plugin:event|listen") {
            (listeners[args.event] ??= new Set()).add(args.handler);
            return args.handler;
          }
          if (cmd === "plugin:event|unlisten") listeners[args.event]?.delete(args.eventId);
          if (!tools && cmd === "wordcount_get_status") return {installed:false, version:null, supported_engines_count:0};
          if (cmd === "texthook_refresh_status_cmd") return structuredClone(hook.install_status);
          if (hookParity) {
            if (cmd === "texthook_state_cmd") {
              const snapshot = structuredClone(hook);
              if (window.delayHookState) await new Promise(resolve => { window.releaseState = resolve; });
              return snapshot;
            }
            if (cmd === "texthook_logs_cmd") return [];
            if (cmd === "texthook_history_page_cmd") {
              const entries = [{id: 1, ts: 1700000000, session: "a", text: "終のステラ"}];
              if (location.search === "?hook-race") {
                await new Promise(resolve => { window.releaseHistory = resolve; });
              }
              return { game_key: "v1", entries, file_size_bytes: 20, total_lines: 1, total_lines_exact: true, has_more: false, next_before_offset: 0 };
            }
            if (cmd === "texthook_validate_filter_regex_cmd") {
              if (args.pattern === "(?i)hello") return null; // Rust inline flags
              try {
                new RegExp(args.pattern);
                return null;
              } catch (e) {
                throw e instanceof Error ? e.message : String(e);
              }
            }
            if (cmd === "texthook_update_settings_cmd") {
              hook.settings = { ...hook.settings, ...args.settings };
              if (!hook.use_custom_hook_settings) {
                hook.effective_host_settings = {
                  codepage: hook.settings.codepage,
                  flush_delay_ms: hook.settings.flush_delay_ms,
                  max_buffer_size: hook.settings.max_buffer_size,
                  max_cache_len: hook.settings.max_cache_len,
                  max_output_len: hook.settings.max_output_len,
                  inject_delay_ms: hook.settings.inject_delay_ms,
                  win32_generic_hooks: hook.settings.win32_generic_hooks,
                };
                if (Array.isArray(hook.settings.text_filters) && hook.settings.text_filters.length > 0) {
                  hook.effective_text_filters = structuredClone(hook.settings.text_filters);
                }
                hook.active_codepage = hook.settings.codepage;
              }
              return structuredClone(hook);
            }
            if (cmd === "texthook_toggle_thread_cmd") {
              const set = new Set(hook.selected_thread_ids);
              const want = args.selected === null || args.selected === undefined ? !set.has(args.threadId) : Boolean(args.selected);
              if (want) set.add(args.threadId); else set.delete(args.threadId);
              hook.selected_thread_ids = hook.threads.filter((t) => set.has(t.id)).map((t) => t.id);
              hook.selected_handles = hook.threads.filter((t) => set.has(t.id)).map((t) => t.handle);
              hook.selected_thread_id = hook.selected_thread_ids[0] ?? null;
              return structuredClone(hook);
            }
            if (cmd === "texthook_select_all_hookcode_cmd") {
              const set = new Set(hook.selected_thread_ids);
              for (const t of hook.threads) {
                if (t.hook_code === args.hookCode) set.add(t.id);
              }
              hook.selected_thread_ids = hook.threads.filter((t) => set.has(t.id)).map((t) => t.id);
              hook.selected_handles = hook.threads.filter((t) => set.has(t.id)).map((t) => t.handle);
              hook.selected_thread_id = hook.selected_thread_ids[0] ?? null;
              return structuredClone(hook);
            }
            if (cmd === "texthook_update_game_hook_settings_cmd") {
              hook.use_custom_hook_settings = Boolean(args.useCustom);
              if (args.useCustom) {
                if (args.hostSettings) {
                  hook.effective_host_settings = { ...hook.effective_host_settings, ...args.hostSettings };
                  hook.active_codepage = hook.effective_host_settings.codepage;
                }
                if (Array.isArray(args.textFilters) && args.textFilters.length > 0) {
                  hook.effective_text_filters = structuredClone(args.textFilters);
                }
              } else {
                hook.effective_host_settings = {
                  codepage: hook.settings.codepage,
                  flush_delay_ms: hook.settings.flush_delay_ms,
                  max_buffer_size: hook.settings.max_buffer_size,
                  max_cache_len: hook.settings.max_cache_len,
                  max_output_len: hook.settings.max_output_len,
                  inject_delay_ms: hook.settings.inject_delay_ms,
                  win32_generic_hooks: hook.settings.win32_generic_hooks,
                };
                hook.effective_text_filters = Array.isArray(hook.settings.text_filters)
                  ? structuredClone(hook.settings.text_filters)
                  : [];
                hook.active_codepage = hook.settings.codepage;
              }
              return structuredClone(hook);
            }
            if (cmd === "texthook_reset_game_hook_settings_cmd") {
              hook.use_custom_hook_settings = false;
              hook.effective_host_settings = {
                codepage: hook.settings.codepage,
                flush_delay_ms: hook.settings.flush_delay_ms,
                max_buffer_size: hook.settings.max_buffer_size,
                max_cache_len: hook.settings.max_cache_len,
                max_output_len: hook.settings.max_output_len,
                inject_delay_ms: hook.settings.inject_delay_ms,
                win32_generic_hooks: hook.settings.win32_generic_hooks,
              };
              hook.effective_text_filters = Array.isArray(hook.settings.text_filters)
                ? structuredClone(hook.settings.text_filters)
                : [];
              hook.active_codepage = hook.settings.codepage;
              return structuredClone(hook);
            }
            if (cmd === "texthook_remove_hook_code_cmd") {
              hook.saved_hook_codes = hook.saved_hook_codes.filter((c) => c !== args.hookCode);
              return structuredClone(hook);
            }
          }
          if (tools) {
            if (auto && cmd === "updater_check_cmd")
              return {status:"ok",version:"3.0.0",is_newer:true,outcome:"game"};
            if (auto && cmd === "check_tool_update" && args.tool === "wordcount") {
              scanner = {installed:true, version:"0.1.5", supported_engines_count:29};
              return {current:"0.1.4", latest:"0.1.5", outcome:"installed"};
            }
            if (cmd === "check_tool_update") return args.tool === "wordcount"
              ? { current: "0.1.4", latest: "v0.1.5", dismissed: false }
              : { current: "1", latest: "v2", dismissed: false };
            if (cmd === "wordcount_install_or_update") scanner.version = "0.1.5";
            if (cmd === "wordcount_get_status" || cmd === "wordcount_install_or_update")
              return structuredClone(scanner);
            if (cmd === "texthook_update_settings_cmd") hook.settings = args.settings;
            if (cmd === "texthook_install_runtime_cmd") hook.install_status.version = "v2";
            if (["texthook_state_cmd", "texthook_update_settings_cmd", "texthook_install_runtime_cmd"].includes(cmd))
              return structuredClone(hook);
          }
          if (reading) {
            if (cmd === "texthook_analytics_cmd") return structuredClone(analytics);
            if (cmd === "wordcount_game_context") return {
              wordcount_lang: selected, auto_language: "zh_cn", game_dir: "C:\\Fixture",
              result: { status: "Supported", source: "known_db", engine: "Ren'Py", notes: [], language_counts: [
                {code:"jp",chars_no_punct:100000}, {code:"zh_cn",chars_no_punct:50000,speed_cph:40000,speed_with_punct_cph:48000},
                {code:"zh_tw",chars_no_punct:50010,speed_cph:40008}
              ] },
            };
            if (cmd === "wordcount_set_language") {
              selected = args.code;
              Object.assign(analytics, { progress_mode:"local_scan", target_chars:100000,
                progress_percent:12.5, progress_language:"jp", is_estimated:false });
              window.emit("wordcount://updated");
            }
            if (cmd === "texthook_update_progress_cmd") {
              window.hookState({progress_mode:args.progressMode, progress_mode_explicit:true,
                progress_percent:null, target_chars:null});
              return structuredClone(analytics);
            }
          }
          if (cmd === "i18n_set_language_cmd") lang = args.code;
          if (cmd === "save_config_cmd") {
            config = args.config;
            try {
              if (sessionStorage.getItem("__hygger_persist_config") === "1") {
                sessionStorage.setItem("__hygger_test_config", JSON.stringify(config));
              }
            } catch {}
          }
          if ((ratings || libEnhance) && cmd === "save_games_cmd") games.splice(0, games.length, ...args.games);
          if (cmd === "ratings_fetch_bulk_cmd") {
            return { results: ratings ? [{ index: 0, info: bangumi }] : [], failed: 0 };
          }
          if (ratings && cmd === "ratings_fetch_all_cmd") {
            await new Promise((resolve) => { window.finishFetch = resolve; });
            return {
              all: { ...bangumi, rating_weighted: "6.42", rating_average: "6.50", egs_median: "80" },
              vndb: { rating_weighted: "7.12", rating_average: "7.20" },
              bangumi, egs: { egs_median: "79", egs_average: "78" },
            }[args.site];
          }
          if (cmd === "update_config_section_cmd") Object.assign(config[args.section] ??= {}, args.values);
          if (phase2) {
            if (cmd === "texthook_state_cmd") {
              hook.state = "attached";
              hook.attached_pid = 4242;
              hook.target_arch = "x86";
              hook.target_arch_label = "32-bit";
              hook.target_game_key = "v1";
              hook.target_game_title = "Alpha";
              hook.settings.enabled = true;
              hook.threads = Array.from({ length: 12 }, (_, i) => ({
                handle: i + 1, id: `4242:1000:${i + 1}:0`, pid: 4242, addr: 0x1000, ctx: i + 1, ctx2: 0,
                hook_code: "HSN@1000:Alpha.exe", hook_name: "Hook" + i, is_embed: false,
                signature: `Hook${i}|HSN@1000:Alpha.exe|${i + 1}|0`, last_text: "テスト台詞 " + i, line_count: 100 + i,
              }));
              hook.selected_thread_id = "4242:1000:1:0";
              hook.selected_thread_ids = ["4242:1000:1:0"];
              hook.selected_handles = [1];
              return structuredClone(hook);
            }
            if (cmd === "texthook_logs_cmd") return [];
            if (cmd === "texthook_analytics_cmd") return structuredClone(analytics);
            if (cmd === "texthook_history_page_cmd") {
              const gkey = args.gameKey || hook.target_game_key || "v1";
              const stored = (window.__hookHistoryStore && window.__hookHistoryStore[gkey]) || [];
              const before = args.beforeByteOffset;
              const filtered = before != null ? stored.filter((e) => e.id < before) : stored;
              const lim = args.limit || 150;
              const slice = filtered.slice(-lim);
              const hasMore = filtered.length > slice.length;
              const fileSize = stored.length ? stored[stored.length - 1].id + 140 : 0;
              return {
                game_key: gkey,
                entries: slice,
                file_size_bytes: fileSize,
                total_lines: stored.length,
                total_lines_exact: true,
                has_more: hasMore,
                next_before_offset: slice[0]?.id ?? 0,
              };
            }
            if (cmd === "stats_total_cmd") {
              const rawSecs = history.reduce((a, b) => a + b.seconds, 0);
              const res = { seconds: rawSecs, sessions: history.length };
              if (args.mergeGapMinutes > 0) {
                res.merged_sessions = mergeVisualFixture(history, args.mergeGapMinutes, "").all.length;
              }
              return res;
            }
            if (cmd === "stats_count_sessions_cmd") {
              return history.filter((r) => !args.title || args.title === r.title).length;
            }
            if (cmd === "stats_merged_sessions_cmd") {
              const filtered = history.filter((r) => !args.title || args.title === r.title);
              const { all, rawCount } = mergeVisualFixture(filtered, args.gapMinutes, args.query);
              const off = args.offset || 0;
              const rows = args.limit > 0 ? all.slice(off, off + args.limit) : all.slice(off);
              return { rows, merged_count: all.length, raw_count: rawCount };
            }
            if (cmd === "stats_delete_sessions_cmd") {
              const delSet = new Set(args.ids || []);
              let removed = 0;
              for (let i = history.length - 1; i >= 0; i--) {
                if (delSet.has(history[i].id)) {
                  history.splice(i, 1);
                  removed++;
                }
              }
              return removed;
            }
          }
          if (cmd === "bangumi_verify_token_cmd") {
            if (args.token === "bad-token") {
              return {
                ok: false,
                username: "",
                nickname: "",
                error: "Invalid or expired Bangumi access token (401).",
              };
            }
            return { ok: true, username: "bgmuser", nickname: "BgmNick", error: "" };
          }
          if (cmd === "stats_sessions_cmd")
            return history
              .filter((r) => !args.title || args.title === r.title)
              .slice(args.offset || 0, (args.offset || 0) + (args.limit || 121));
          return (
            {
              save_custom_cover_file_cmd: "C:\\Fixture\\full.png",
              list_system_fonts_cmd: location.search === "?no-fonts" ? null
                : ["Arial", "Fixture Sans", "Meiryo UI", "Yu Gothic UI"],
              load_config_cmd: config,
              reload_data_cmd:{config,games,summary:{games:9,sessions:121},engine_state:{record_time:true,presence_enabled:true}},
              import_legacy_cmd:["games.json"],
              updater_check_cmd:{status:"ok",version:"3.0.0",is_newer:true,notes:"fixture"},
              vndb_verify_token_cmd:{ok:true,permissions:["listread"],username:"Sample"},
              engine_set_record_time_cmd:{record_time:args.enabled,presence_enabled:true},
              engine_set_presence_enabled_cmd:{record_time:true,presence_enabled:args.enabled},
              load_games_cmd: structuredClone(games),
              startup_enabled_cmd: false,
              startup_status_cmd: { enabled: false, target: "", exists: false, current_exe: "" },
              app_info: { app_dir: "Fixture", version: "2.4.15" },
              data_summary_cmd: { games: 9, sessions: 121 },
              i18n_get_language_cmd: lang,
              i18n_set_language_cmd: lang,
              i18n_get_table_cmd: tables[lang],
              i18n_languages_cmd: Object.keys(tables).map((code) => ({ code, label: code })),
              engine_state_cmd: window.readingState ?? {
                record_time: true,
                presence_enabled: true,
                rpc_error: "rpc: offline",
                last_error: "",
              },
              engine_pending_seconds_cmd: [0, null],
              stats_first_day_cmd: "2025-01-01",
              stats_heatmap_cmd: {
                days: [{ day: today, seconds: 7260 }], current_streak: 1, longest_streak: 1,
                active_days: 1, total_seconds: 7260, years: [Number(today.slice(0, 4))],
              },
              stats_total_cmd: { seconds: 7260, sessions: 121 },
              stats_count_sessions_cmd: 121,
              stats_by_game_cmd: games.map((g) => ({ ...g, seconds: 806, count: 13 })),
              stats_by_day_cmd: [{ day: today, seconds: 7260 }],
              stats_by_month_cmd: [{ month: today.slice(0, 7), seconds: 7260 }],
              stats_by_day_game_cmd: titles.map((vn) => ({ vn, seconds: 806, day: today })),
              stats_delete_sessions_cmd: 2,
              stats_delete_range_cmd: 121,
              stats_delete_range_for_cmd: 13,
              screenshot_default_dir_cmd: "C:\\Users\\Fixture\\Pictures\\HyggerPresence",
              screenshot_reveal_cmd: true,
              screenshot_open_folder_cmd: true,
              screenshot_games_cmd: config.screenshot?.path
                ? [{ folder: "CustomShotGame", count: 3 }]
                : titles.slice(0, 6).map((folder) => ({ folder, count: 64 })),
              screenshot_list_cmd: shots,
              screenshot_copy_files_cmd: true,
              screenshot_delete_cmd: 1,
              engine_routes_for_game_cmd: [],
              engine_running_games_cmd: [],
              stats_last_read_cmd: libEnhance
                ? { "vn:v10": "2026-03-10", "vn:v20": "2026-04-01", "vn:v30": "2026-01-15", "vn:v50": "2026-02-20" }
                : {},
              vndb_fetch_user_entry_cmd: {
                entry: { labels: [], releases: [], notes: "test", vote: 25 },
                labels: [],
                releases: [{ id: "r1", title: "First edition" }],
              },
              vndb_update_user_entry_cmd: [true, ""],
              vndb_update_release_status_cmd: [true, ""],
              vndb_delete_user_entry_cmd: [true, ""],
              vndb_search_cmd: games,
              share_export_cmd: "test.png",
            }[cmd] ?? null
          );
        },
      };
    }, { tables: locales, tools: !!process.env.HYGGER_TOOLS_TEST, profile: !!benchmark, reading: !!process.env.HYGGER_READING_TEST, ratings: !!process.env.HYGGER_RATINGS_TEST, hookParity: !!process.env.HYGGER_HOOK_PARITY_TEST, libEnhance: !!process.env.HYGGER_LIBRARY_ENHANCEMENTS_TEST, phase2: !!process.env.HYGGER_PHASE2_TEST });
    await p.goto("http://localhost/");
    const el = (s) => p.locator(s),
      nav = (i) => el(".btn-nav").nth(i).click(),
      tab = (i) => el(".settings-tabs-host > .tab-bar button").nth(i).click();
    const click = (name) =>
      p.getByRole("button", { name, exact: true }).filter({ visible: true }).last().click();
    const calls = (cmd) =>
      p.evaluate((k) => window.calls.filter(([name]) => name === k).map((x) => x[1]), cmd);
    const esc = () => p.keyboard.press("Escape");
    const check = async (name) => {
      const overflow = await el('.page-panel[data-active="true"]').evaluate(
        (e) => e.scrollWidth - e.clientWidth,
      );
      assert.ok(overflow <= 1, name + " overflow " + overflow);
      assert.equal(errors.length, 0, errors.join("\n"));
    };
    await el(".library-table tbody tr").first().waitFor();
    assert.equal((await calls("list_system_fonts_cmd")).length, 0);
    const stacks = {
      en: '"Segoe UI", "Yu Gothic UI", "Meiryo UI", "Microsoft JhengHei UI", "Microsoft YaHei UI", sans-serif',
      zh_TW: '"Segoe UI", "Microsoft JhengHei UI", "Yu Gothic UI", "Meiryo UI", "Microsoft YaHei UI", sans-serif',
      zh_CN: '"Segoe UI", "Microsoft YaHei UI", "Yu Gothic UI", "Meiryo UI", "Microsoft JhengHei UI", sans-serif',
    };
    const fontPicker = el("#ui-font");
    const applyAll = el(".settings-font input");
    const preview = el(".font-preview");
    const saveSettings = () => el(".settings-save-bar button").click();
    const appFont = () => p.evaluate(() => document.documentElement.style.getPropertyValue("--app-font"));
    const computedFont = (locator) => locator.evaluate((node) => getComputedStyle(node).fontFamily);
    if (process.env.HYGGER_PHASE2_TEST) {
      // 1. Simulated 8-hour / 5,000-line stress benchmark + listener leak check
      await p.setViewportSize({ width: 1120, height: 780 });
      for (const idx of [4, 2, 5, 0, 4]) {
        await nav(idx);
        await p.waitForTimeout(60);
      }
      const pumpStart = Date.now();
      await p.evaluate(async () => {
        const baseMs = 1700000000000;
        let offset = 100;
        for (let b = 0; b < 100; b++) {
          const batch = [];
          for (let i = 0; i < 50; i++) {
            const n = b * 50 + i + 1;
            const text = `「第${n}行の台詞テスト：春の風が桜並木を揺らし、遠くでチャイムが鳴り響いている。」`;
            offset += 140;
            batch.push({
              replaces_tail: false,
              game_key: "v1",
              file_size_bytes: offset,
              entry: { id: offset - 140, ts: baseMs + n * 5000, session: "s-1", text },
            });
          }
          window.emit("texthook://history-append", batch);
          if (b < 20) {
            const logBatch = [];
            for (let j = 0; j < 25; j++) {
              const lid = b * 25 + j + 1;
              logBatch.push({ id: lid, ts: baseMs + lid * 1000, level: "info", source: "lunahook", message: `Hook log #${lid}` });
            }
            window.emit("texthook://log-append", logBatch);
          }
          await new Promise((r) => setTimeout(r, 0));
        }
        // Pump 1-second timer / engine state ticks
        for (let t = 1; t <= 5; t++) {
          const now = Date.now() / 1000;
          window.emit("engine://state", {
            sequence: 10 + t, sampled_at: now, status_since: now - 100, clock_running: true,
            pending_seconds: 10 + t, stats_revision: 1,
            game: { title: "Alpha", original: "Alpha", exe: "C:\\Fixture\\Alpha.exe", vndb_id: "v1", total_seconds: 4500 },
            status: "Reading",
            preview: { title: "Alpha", details: "Dev | 2024", state: `Reading • Total 1h 15m ${10 + t}s`, status: "Reading", start: Math.floor(now - (10 + t)), image: "", large_image: "", small_image: "", large_text: "", small_text: "", vars: {}, vndb_id: "v1" },
            session_seconds: 10 + t, total_seconds: 4510 + t, presence_enabled: true, record_time: true,
            time_suppressed_finished: false, idle_seconds: 300, pinned_exe: null, last_error: "", rpc_connected: true, card_shown: true,
          });
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      });
      const pumpMs = Date.now() - pumpStart;
      const bench = await p.evaluate(async () => {
        const thPanel = document.querySelectorAll(".page-panel")[4];
        const thNodes = thPanel.querySelectorAll("*").length;
        const historyRows = thPanel.querySelectorAll(".th-history-row").length;
        const docNodes = document.querySelectorAll("*").length;
        const listenersBefore = window.__totalListeners();
        const buttons = [...document.querySelectorAll(".btn-nav")];
        const panels = [...document.querySelectorAll(".page-panel")];
        const frame = () => new Promise((resolve) => requestAnimationFrame(() => resolve(performance.now())));
        const seq = [0, 4, 2, 4, 5, 4, 0, 2, 5, 4, 0, 4];
        const switches = [];
        for (const tabIdx of seq) {
          await frame();
          const t0 = performance.now();
          buttons[tabIdx].click();
          await Promise.resolve();
          const commitMs = performance.now() - t0;
          const paintMs = (await frame()) - t0;
          switches.push({ tab: tabIdx, active: panels[tabIdx].dataset.active, commitMs: +commitMs.toFixed(2), paintMs: +paintMs.toFixed(2) });
        }
        const listenersAfter = window.__totalListeners();
        return {
          thNodes, historyRows, docNodes, listenersBefore, listenersAfter, switches,
          maxCommitMs: Math.max(...switches.map((s) => s.commitMs)),
          avgCommitMs: +(switches.reduce((a, b) => a + b.commitMs, 0) / switches.length).toFixed(2),
          maxPaintMs: Math.max(...switches.map((s) => s.paintMs)),
          avgPaintMs: +(switches.reduce((a, b) => a + b.paintMs, 0) / switches.length).toFixed(2),
        };
      });
      console.log("PHASE2_5000_BENCH:", JSON.stringify({ pumpMs, ...bench }));
      assert.ok(bench.historyRows <= 200, "history rows must stay strictly O(1) bounded: " + bench.historyRows);
      assert.ok(bench.thNodes < 2500, "TextHookPage DOM nodes must stay bounded: " + bench.thNodes);
      assert.ok(bench.docNodes < 4000, "Whole-app DOM nodes must stay bounded: " + bench.docNodes);
      assert.equal(bench.listenersAfter, bench.listenersBefore, "zero leaked Tauri event listeners");
      assert.ok(bench.maxCommitMs < 50, "tab switch commit must stay fast after 5000 lines: " + bench.maxCommitMs);
      assert.ok(bench.avgPaintMs < 80, "tab switch avg paint must stay fast after 5000 lines: " + bench.avgPaintMs);
      assert.ok((await el(".th-right-tab").first().innerText()).includes("5,000"), "total count reflects full 5,000 lines");
      assert.equal(await el(".th-load-older-btn").count(), 1, "older lines remain accessible via Load older lines");
      // Verify the live 5,000-line burst stayed pinned to the tail all the way to line 5000 (never froze at line 250!)
      await el(".th-history-row").filter({ hasText: "第5000行の台詞テスト" }).waitFor();
      assert.equal(await el(".th-jump-latest-btn").count(), 0, "live 5000-line stream must not falsely detach tail");

      // 1b. Scroll-up live lines -> manual scroll down -> Jump to latest continuity (never drops intermediate lines!)
      await nav(4);
      await el(".th-history-list").waitFor();
      await p.evaluate(() => {
        const list = document.querySelector(".th-history-list");
        // Scroll up to mid-list (above >24px top edge so Load older doesn't fire yet, detachedTail still false)
        list.scrollTop = 100;
        list.dispatchEvent(new Event("scroll"));
      });
      await p.evaluate(() => {
        const baseMs = 1700090000000;
        let offset = 900000;
        const batch = [];
        for (let i = 1; i <= 3; i++) {
          offset += 140;
          batch.push({
            replaces_tail: false,
            game_key: "v1",
            file_size_bytes: offset,
            entry: { id: offset - 140, ts: baseMs + i * 1000, session: "s-1", text: `Scrolled-up line #${i}` },
          });
        }
        window.__hookHistoryStore = {
          v1: Array.from({ length: 4 }, (_, i) => ({
            id: 900000 + i * 140,
            ts: baseMs + (i + 1) * 1000,
            session: "s-1",
            text: `Scrolled-up line #${i + 1}`,
          })),
        };
        window.emit("texthook://history-append", batch);
      });
      await el(".th-jump-latest-btn").filter({ hasText: "Jump to latest (3 new)" }).waitFor();
      // Manually scrolling back to bottom and receiving another line MUST NOT drop the 3 unread lines!
      await p.evaluate(() => {
        const list = document.querySelector(".th-history-list");
        list.scrollTop = list.scrollHeight;
        list.dispatchEvent(new Event("scroll"));
        window.emit("texthook://history-append", [{
          replaces_tail: false,
          game_key: "v1",
          file_size_bytes: 900000 + 4 * 140,
          entry: { id: 900000 + 3 * 140, ts: 1700090004000, session: "s-1", text: "Scrolled-up line #4" },
        }]);
      });
      await el(".th-jump-latest-btn").filter({ hasText: "Jump to latest (4 new)" }).waitFor();
      await el(".th-jump-latest-btn").click();
      await el(".th-history-row").filter({ hasText: "Scrolled-up line #1" }).waitFor();
      await el(".th-history-row").filter({ hasText: "Scrolled-up line #4" }).waitFor();
      assert.equal(await el(".th-jump-latest-btn").count(), 0);

      // 1c. Hidden-tab 250+ line + replaces_tail buffering AND hidden-tab game switch
      await nav(0); // Hide TextHookPage
      await p.evaluate(() => {
        const baseMs = 1700100000000;
        let offset = 1000000;
        const batch = [];
        for (let i = 1; i <= 230; i++) {
          const lineId = offset;
          offset += 140;
          batch.push({
            replaces_tail: false,
            game_key: "v1",
            file_size_bytes: offset,
            entry: { id: lineId, ts: baseMs + i * 1000, session: "s-2", text: `Hidden line ${i} prefix` },
          });
          if (i % 25 === 0) {
            offset += 20;
            batch.push({
              replaces_tail: true,
              game_key: "v1",
              file_size_bytes: offset,
              entry: { id: lineId, ts: baseMs + i * 1000, session: "s-2", text: `Hidden line ${i} prefix -> extended!` },
            });
          }
        }
        window.emit("texthook://history-append", batch);
      });
      await nav(4); // Return to TextHookPage
      await el(".th-history-row").filter({ hasText: "Hidden line 225 prefix -> extended!" }).waitFor();
      assert.equal(await el(".th-history-row").count(), 200, "hidden-tab flush stays capped at 200 rows");
      assert.equal(
        await el(".th-history-row").filter({ hasText: /^Hidden line 225 prefix$/ }).count(),
        0,
        "replaces_tail cleanly replaced prefix without duplicate",
      );
      // Hidden-tab lifecycle game switch (v1 -> v2) must immediately track v2 lines!
      await nav(0);
      await p.evaluate(() => {
        window.__hookHistoryStore = { ...window.__hookHistoryStore, v2: [] };
        window.emit("texthook://state", {
          install_status: { status: "installed", version: "1", installed_at: "", hook_dir: "" },
          installing: false,
          settings: { enabled: true, auto_attach: true, auto_copy: false, auto_copy_lines: 1, copy_paused: false, pause_hotkey: "Ctrl+Shift+P", flush_delay_ms: 200, dedup_repeated_chars: true, merge_line_breaks: false, remove_spaces: false, drop_consecutive_duplicates: true, codepage: 932, count_skipped_in_progress: false, max_buffer_size: 3000, max_cache_len: 1000, max_output_len: 1000, inject_delay_ms: 0, win32_generic_hooks: false, auto_select_matching_contexts: false, text_filters: [] },
          state: "attached",
          attached_pid: 5555,
          target_arch: "x64",
          target_arch_label: "64-bit",
          target_game_title: "Beta",
          target_game_key: "v2",
          target_exe_lower: "c:\\fixture\\beta.exe",
          target_vndb_id: "v2",
          threads: [],
          selected_thread_id: null,
          selected_thread_ids: [],
          selected_handles: [],
          selected_thread_sig: null,
          saved_selected_threads: [],
          saved_hook_codes: [],
          active_codepage: 932,
          has_codepage_override: false,
          use_custom_hook_settings: false,
          effective_host_settings: { codepage: 932, flush_delay_ms: 200, max_buffer_size: 3000, max_cache_len: 1000, max_output_len: 1000, inject_delay_ms: 0, win32_generic_hooks: false },
          effective_text_filters: [],
          current_session_id: "s-v2",
          burst_throttled: false,
          history_file_size_bytes: 0,
          history_count: 0,
          analytics: { game_key: "v2", session_total_chars: 12, session_unique_chars: 12, session_skipped_lines: 0, session_reading_seconds: 10, session_speed_cph: null, session_speed_with_punct_cph: null, total_chars_read: 12, unique_chars_read: 12, skipped_lines: 0, hook_reading_seconds: 10, overall_speed_cph: null, overall_speed_with_punct_cph: null, skip_active: false, progress_mode: "japanese_jiten", progress_mode_explicit: false, progress_language: "jp", cn_ratio: 0.5, custom_target_chars: 0, jiten_chars: 0, jiten_url: "", jiten_title: "", jiten_fetched_at: 0, target_chars: null, progress_percent: null, remaining_chars: null, estimated_remaining_seconds: null, is_estimated: false },
          log_count: 0,
          last_error: "",
          error_code: "",
        });
        window.emit("texthook://history-append", [{
          replaces_tail: false,
          game_key: "v2",
          file_size_bytes: 140,
          entry: { id: 0, ts: 1700200000000, session: "s-v2", text: "Game B live line captured while hidden!" },
        }]);
      });
      await nav(4);
      await el(".th-history-row").filter({ hasText: "Game B live line captured while hidden!" }).waitFor();
      assert.match(await el(".texthook-subbar").innerText(), /Beta/);

      // 2. Settings toggles for Finished-game suppression & Visual session merge (defaults OFF)
      await nav(5);
      await tab(0);
      const stopFinBox = p.getByRole("checkbox", { name: "Stop counting time for Finished games", exact: true });
      const mergeBox = p.getByRole("checkbox", { name: "Merge adjacent sessions visually", exact: true });
      const gapInput = p.getByRole("spinbutton", { name: "Max gap (minutes)", exact: true });
      assert.ok(!(await stopFinBox.isChecked()), "stop_counting_finished_games defaults OFF");
      assert.ok(!(await mergeBox.isChecked()), "merge_sessions_enabled defaults OFF");
      assert.ok(await gapInput.isDisabled(), "gap input disabled when merge is OFF");
      assert.equal(await gapInput.inputValue(), "3");

      // Verify Stats SESSIONS card when OFF shows raw count (6) without raw sub-label
      await nav(2);
      await el(".kpi2 .metric").filter({ hasText: "6" }).waitFor();
      assert.equal(await el(".kpi2 .metric-sub").count(), 0);
      await click("All Sessions…");
      await el(".sessions-count-summary").filter({ hasText: "6 sessions" }).waitFor();
      assert.equal(await el(".session-merge-badge").count(), 0);
      await esc();

      // Enable both settings & Save
      await nav(5);
      await tab(0);
      await stopFinBox.check();
      await mergeBox.check();
      assert.ok(!(await gapInput.isDisabled()), "gap input enabled when merge is ON");
      await saveSettings();
      const savedCfg = (await calls("save_config_cmd")).at(-1).config;
      assert.equal(savedCfg.stop_counting_finished_games, true);
      assert.equal(savedCfg.merge_sessions_enabled, true);
      assert.equal(savedCfg.merge_sessions_gap_minutes, 3);

      // 3. Finished-game suppression hint on DetectionPage & StatusBar
      await nav(1);
      await p.evaluate(() => {
        const now = Date.now() / 1000;
        window.emit("engine://state", {
          sequence: 99, sampled_at: now, status_since: now, clock_running: false,
          pending_seconds: 0, stats_revision: 1,
          game: { title: "Alpha", original: "Alpha", exe: "C:\\Fixture\\Alpha.exe", vndb_id: "v1", vndb_labels: ["Finished"], total_seconds: 4500 },
          status: "Reading",
          preview: { title: "Alpha", details: "Dev | 2024", state: "Reading • Total 1h 15m 00s", status: "Reading", start: null, image: "", large_image: "", small_image: "", large_text: "", small_text: "", vars: {}, vndb_id: "v1" },
          session_seconds: 0, total_seconds: 4500, presence_enabled: true, record_time: true,
          time_suppressed_finished: true, idle_seconds: 300, pinned_exe: null, last_error: "", rpc_connected: true, card_shown: true,
        });
      });
      await el(".detection-suppressed-hint").filter({ hasText: "Finished — time not recorded" }).waitFor();
      assert.match(await el(".status-bar").innerText(), /Finished — time not recorded/);

      // 4. Visual-only session merging on Statistics KPI card & All Sessions Dialog
      await nav(2);
      await el(".kpi2 .metric-sub").filter({ hasText: "6 raw" }).waitFor();
      assert.match(await el(".kpi2 .metric").innerText(), /3[\s\S]*6 raw/);
      const kpiHeights = await el(".kpi-grid > div").evaluateAll((nodes) =>
        nodes.map((n) => Math.round(n.getBoundingClientRect().height)),
      );
      assert.ok(
        Math.abs(kpiHeights[2] - kpiHeights[0]) <= 1 && Math.abs(kpiHeights[2] - kpiHeights[1]) <= 1,
        "SESSIONS KPI card height must match TIME READ and VISUAL NOVELS: " + JSON.stringify(kpiHeights),
      );

      await click("All Sessions…");
      await el(".sessions-count-summary").filter({ hasText: "3 sessions (6 raw)" }).waitFor();
      await el(".history-table tbody tr").first().waitFor();
      assert.equal(await el(".history-table tbody tr").count(), 3);
      // Verify 2m 47s chain has ×3 badge and constituent tooltip
      const chainRow = el(".history-table tbody tr").filter({ hasText: "2m 47s" });
      await chainRow.locator(".session-merge-badge").filter({ hasText: "×3" }).waitFor();
      const tip = await chainRow.locator(".session-merge-badge").getAttribute("title");
      assert.match(tip || "", /Merged from 3 raw sessions:/);
      assert.match(tip || "", /2m 10s/);

      // Delete the merged ×3 row -> confirms raw DB count & sends all 3 raw IDs atomically!
      await chainRow.click();
      await click("Delete selected");
      await el(".modal-dialog").last().getByText(/1 merged session\(s\) \(3 raw database records\)/).waitFor();
      await click("Delete");
      await p.waitForTimeout(120);
      const delIds = (await calls("stats_delete_sessions_cmd")).at(-1).ids;
      assert.deepEqual(delIds.sort((a, b) => a - b), [101, 102, 103]);
      await el(".sessions-count-summary").filter({ hasText: "2 sessions (3 raw)" }).waitFor();
      await esc();

      // 5. Full 4 themes × 3 locales × 2 sizes (940x640, 1120x780) zero-overflow audit
      for (const theme of ["dark", "light", "m3e_dark", "m3e_light"]) {
        await nav(5);
        await tab(0);
        await el("select:has(option[value=dark])").first().selectOption(theme);
        for (const lang of Object.keys(locales)) {
          await nav(5);
          await tab(0);
          await el("select:has(option[value=en])").first().selectOption(lang);
          await p.waitForFunction(
            (t) => document.querySelector(".btn-nav")?.textContent.includes(t),
            locales[lang].Library || "Library",
          );
          for (const [width, height] of [[940, 640], [1120, 780]]) {
            await p.setViewportSize({ width, height });
            const label = `phase2 ${theme} ${lang} ${width}x${height}`;
            await nav(5);
            await check(label + " Settings");
            const settingsOverflow = await el(".settings-page").evaluate((page) => {
              const nodes = [page, ...page.querySelectorAll(".settings-tab-pane, .settings-scroll-body, .settings-field-group")];
              return nodes.filter((n) => n.scrollWidth > n.clientWidth + 1).map((n) => [n.className, n.scrollWidth - n.clientWidth]);
            });
            assert.deepEqual(settingsOverflow, [], label + " Settings overflow");
            await nav(1);
            await check(label + " Detection");
            await nav(2);
            await check(label + " Statistics");
            // Regression guard (v2.4.14): no duplicate "All time" chip button next to the Range dropdown,
            // while the dropdown still exposes the "all" ("All time") preset cleanly.
            assert.equal(
              await el(".stats-period .btn-chip").count(),
              0,
              label + " duplicate All time chip button must stay removed",
            );
            assert.equal(
              await el('.stats-period select.btn-range option[value="all"]').count(),
              1,
              label + " Range dropdown must still contain All time option",
            );
            const kh = await el(".kpi-grid > div").evaluateAll((nodes) =>
              nodes.map((n) => Math.round(n.getBoundingClientRect().height)),
            );
            assert.ok(Math.abs(kh[2] - kh[0]) <= 1, label + " KPI height mismatch " + JSON.stringify(kh));
            await el(".stats-head .btn").nth(1).click(); // All Sessions…
            await el(".sessions-count-summary").waitFor();
            const modalOverflow = await el(".modal-dialog").last().evaluate((m) => m.scrollWidth - m.clientWidth);
            assert.ok(modalOverflow <= 1, label + " AllSessions modal overflow " + modalOverflow);
            await esc();
          }
        }
      }
      assert.equal(errors.length, 0, errors.join("\n"));
      console.log("PASS Phase 2: 5000-line O(1) DOM benchmark, listener hygiene, Finished suppression, visual session merge & 4x3x2 layout audit");
      return;
    }
    if (process.env.HYGGER_LIBRARY_ENHANCEMENTS_TEST) {
      const rowTitles = () =>
        el(".library-table tbody tr td:first-child").allInnerTexts();
      const cardTitles = () =>
        el(".cover-card .cover-card-title").allInnerTexts();
      const sortBtn = el(".library-sort-btn");
      const viewBtn = el(".library-view-btn");
      const filterSel = el(".library-filter-select");
      const searchInput = el(".library-search-input");

      const checkSingleRowHeader = async (label) => {
        const info = await p.evaluate(() => {
          const header = document.querySelector(".library-header");
          const hRect = header.getBoundingClientRect();
          const midY = hRect.top + hRect.height / 2;
          const children = [...header.children].map((c) => {
            const r = c.getBoundingClientRect();
            return {
              cls: c.className || c.tagName,
              dy: Math.abs(r.top + r.height / 2 - midY),
              overflowRight: r.right - hRect.right,
              width: r.width,
            };
          });
          return {
            scrollOverflow: header.scrollWidth - header.clientWidth,
            height: hRect.height,
            children,
          };
        });
        assert.ok(info.scrollOverflow <= 1, `${label} header scrollOverflow=${info.scrollOverflow}`);
        assert.ok(info.height <= 46, `${label} header wrapped height=${info.height}`);
        for (const ch of info.children) {
          assert.ok(ch.dy <= 4.5, `${label} header child ${ch.cls} misaligned dy=${ch.dy}`);
          assert.ok(ch.overflowRight <= 1.5, `${label} header child ${ch.cls} clips right by ${ch.overflowRight}`);
        }
      };

      const pickSortMenuItem = async (label) => {
        await sortBtn.click();
        await el("body > .context-menu").waitFor();
        await el("body > .context-menu").getByRole("menuitem", { name: label, exact: true }).click();
        assert.equal(await el("body > .context-menu").count(), 0);
      };

      // Verify single-row Library header (no second controls bar, no cover slider in List view)
      assert.equal(await el(".library-controls-bar").count(), 0);
      assert.equal(await el(".library-cover-btn").count(), 0, "cover width button hidden in List view");
      assert.equal(await el(".library-cover-slider").count(), 0);
      assert.equal(await el(".library-sort-select").count(), 0);
      await checkSingleRowHeader("initial 940x640");

      // Verify Settings -> General no longer renders a Cover width control
      await nav(5);
      await tab(0);
      assert.equal(await el(".settings-cover-slider").count(), 0);
      assert.equal(await el(".settings-cover-width-row").count(), 0);
      assert.equal(await p.locator(".settings-scroll-body .settings-label", { hasText: /^Cover width$/ }).count(), 0);
      await nav(0);
      await el(".library-table tbody tr").first().waitFor();

      const defaultOrder = ["Zeta", "Alpha", "Gamma", "Beta", "Delta", "Epsilon"];
      assert.deepEqual(await rowTitles(), defaultOrder);
      assert.equal(await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"), "false");
      assert.equal(await sortBtn.getAttribute("data-sort-active"), "false");
      assert.equal(await sortBtn.getAttribute("title"), "Sort: Default (Add order) (Ascending)");

      // Verify custom ContextMenu structure: 8 sort options + separator + 2 direction items with checkmarks
      await sortBtn.click();
      const sortMenu = el("body > .context-menu");
      await sortMenu.waitFor();
      assert.equal(await sortMenu.locator(".context-menu-item").count(), 10);
      assert.equal(await sortMenu.locator(".context-menu-sep").count(), 1);
      assert.equal(await sortMenu.locator('.context-menu-item[data-checked="true"]').count(), 2);
      assert.equal(
        await sortMenu.getByRole("menuitem", { name: "Default (Add order)", exact: true }).getAttribute("data-checked"),
        "true",
      );
      assert.equal(
        await sortMenu.getByRole("menuitem", { name: "Ascending (↑)", exact: true }).getAttribute("data-checked"),
        "true",
      );
      await esc();
      assert.equal(await sortMenu.count(), 0);

      // 1. Visual-only sorting across all 8 modes & asc/desc via custom ContextMenu (missing values always at bottom)
      const sortExpectations = [
        ["default", "Default (Add order)", ["Zeta", "Alpha", "Gamma", "Beta", "Delta", "Epsilon"], ["Epsilon", "Delta", "Beta", "Gamma", "Alpha", "Zeta"]],
        ["title", "Title", ["Alpha", "Beta", "Delta", "Epsilon", "Gamma", "Zeta"], ["Zeta", "Gamma", "Epsilon", "Delta", "Beta", "Alpha"]],
        ["year", "Release year", ["Beta", "Gamma", "Zeta", "Delta", "Alpha", "Epsilon"], ["Delta", "Zeta", "Gamma", "Beta", "Alpha", "Epsilon"]],
        ["playtime", "Playtime", ["Alpha", "Beta", "Delta", "Gamma", "Zeta", "Epsilon"], ["Epsilon", "Zeta", "Gamma", "Delta", "Alpha", "Beta"]],
        ["last_read", "Last read", ["Beta", "Epsilon", "Zeta", "Gamma", "Alpha", "Delta"], ["Gamma", "Zeta", "Epsilon", "Beta", "Alpha", "Delta"]],
        ["vndb_rating", "VNDB rating", ["Beta", "Zeta", "Epsilon", "Gamma", "Alpha", "Delta"], ["Gamma", "Epsilon", "Zeta", "Beta", "Alpha", "Delta"]],
        ["bangumi_rating", "Bangumi rating", ["Delta", "Zeta", "Epsilon", "Beta", "Alpha", "Gamma"], ["Beta", "Epsilon", "Zeta", "Delta", "Alpha", "Gamma"]],
        ["egs_rating", "ErogameScape rating", ["Delta", "Zeta", "Epsilon", "Gamma", "Alpha", "Beta"], ["Gamma", "Epsilon", "Zeta", "Delta", "Alpha", "Beta"]],
      ];
      for (const [mode, label, ascExp, descExp] of sortExpectations) {
        if ((await sortBtn.getAttribute("data-sort-dir")) !== "asc") {
          await pickSortMenuItem("Ascending (↑)");
        }
        await pickSortMenuItem(label);
        assert.equal(await sortBtn.getAttribute("data-sort-by"), mode);
        assert.equal(await sortBtn.getAttribute("data-sort-dir"), "asc");
        assert.equal(await sortBtn.getAttribute("data-sort-active"), mode === "default" ? "false" : "true");
        assert.equal(await sortBtn.getAttribute("title"), `Sort: ${label} (Ascending)`);
        assert.deepEqual(await rowTitles(), ascExp, `sort ${mode} asc`);
        if (mode !== "default") {
          assert.equal(await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"), "true");
        }
        await pickSortMenuItem("Descending (↓)");
        assert.equal(await sortBtn.getAttribute("data-sort-dir"), "desc");
        assert.equal(await sortBtn.getAttribute("data-sort-active"), "true");
        assert.equal(await sortBtn.getAttribute("title"), `Sort: ${label} (Descending)`);
        assert.deepEqual(await rowTitles(), descExp, `sort ${mode} desc`);
        assert.equal(await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"), "true");
      }

      // Attempt pointer drag while sorted (title desc) -> must NOT reorder or call save_games_cmd
      await pickSortMenuItem("Title");
      const r0 = await el(".library-table tbody tr").nth(0).boundingBox();
      const r2 = await el(".library-table tbody tr").nth(2).boundingBox();
      await p.mouse.move(r0.x + 20, r0.y + r0.height / 2);
      await p.mouse.down();
      await p.mouse.move(r2.x + 20, r2.y + r2.height / 2, { steps: 6 });
      await p.mouse.up();
      assert.equal((await calls("save_games_cmd")).length, 0, "sorting & blocked list drag must never call save_games_cmd");

      // Switch to Grid view while non-default sort is active -> drag-to-reorder disabled on cards too
      await viewBtn.click();
      await el(".cover-card").first().waitFor();
      assert.equal(await el(".cover-card").first().getAttribute("data-reorder-disabled"), "true");
      const c0 = await el(".cover-card").nth(0).boundingBox();
      const c2 = await el(".cover-card").nth(2).boundingBox();
      await p.mouse.move(c0.x + 20, c0.y + 20);
      await p.mouse.down();
      await p.mouse.move(c2.x + 20, c2.y + 20, { steps: 6 });
      await p.mouse.up();
      assert.equal((await calls("save_games_cmd")).length, 0, "blocked grid drag must never call save_games_cmd");

      // Restore Default (Add order) asc -> exact original order preserved, neutral accent & reorder re-enabled
      await pickSortMenuItem("Default (Add order)");
      await pickSortMenuItem("Ascending (↑)");
      assert.equal(await sortBtn.getAttribute("data-sort-active"), "false");
      assert.deepEqual(await cardTitles(), defaultOrder);
      assert.equal(await el(".cover-card").first().getAttribute("data-reorder-disabled"), "false");

      // 2. Library footer slider-icon popover Cover width (left of Per page:, Grid-only, real-time step=1 drag, typed NumberInput + clamping, Reset 168px)
      const measureGrid = () =>
        p.evaluate(() => {
          const g = document.querySelector(".library-cover-grid");
          const cards = [...document.querySelectorAll(".cover-card")];
          const first = cards[0].getBoundingClientRect();
          const topY = Math.round(first.top);
          const cols = cards.filter((c) => Math.abs(c.getBoundingClientRect().top - topY) < 4).length;
          return {
            cssVar: g.style.getPropertyValue("--library-cover-w"),
            width: first.width,
            height: first.height,
            ratio: first.height / first.width,
            cols,
          };
        });
      const checkCoverPopoverGeometry = async (label) => {
        const g = await p.evaluate(() => {
          const btn = document.querySelector(".library-cover-btn");
          const pop = document.querySelector(".library-cover-popover");
          const pager = document.querySelector(".library-pager");
          const perPage = [...pager.querySelectorAll(".sub")].at(-1);
          const bRect = btn.getBoundingClientRect();
          const pRect = pop.getBoundingClientRect();
          const ppRect = perPage.getBoundingClientRect();
          return {
            bRect: { left: bRect.left, right: bRect.right, top: bRect.top, bottom: bRect.bottom },
            pRect: { left: pRect.left, right: pRect.right, top: pRect.top, bottom: pRect.bottom },
            ppRect: { left: ppRect.left },
            vw: window.innerWidth,
            vh: window.innerHeight,
          };
        });
        assert.ok(g.bRect.right <= g.ppRect.left + 1, `${label}: slider button must be left of Per page:`);
        assert.ok(g.pRect.bottom <= g.bRect.top + 1, `${label}: popover must sit above slider button`);
        assert.ok(g.pRect.left >= 0, `${label}: popover clipped left (${g.pRect.left})`);
        assert.ok(g.pRect.top >= 0, `${label}: popover clipped top (${g.pRect.top})`);
        assert.ok(g.pRect.right <= g.vw + 1, `${label}: popover clipped right (${g.pRect.right} > ${g.vw})`);
        assert.ok(g.pRect.bottom <= g.vh + 1, `${label}: popover clipped bottom (${g.pRect.bottom} > ${g.vh})`);
      };

      const expectedRatio = 262 / 168;
      assert.equal((await measureGrid()).cssVar, "168px");

      const coverBtn = el(".library-cover-btn");
      await coverBtn.waitFor();
      assert.equal(await coverBtn.getAttribute("data-active"), "false");
      assert.equal(await coverBtn.getAttribute("title"), "Cover width: 168px");
      assert.equal(await el(".library-cover-popover").count(), 0);

      // Open popover -> verify placement above button, left of Per page:, active highlight, no clipping
      await coverBtn.click();
      const coverPopover = el(".library-cover-popover");
      const coverSlider = el(".library-cover-slider");
      const coverNumInput = el(".library-cover-popover .number-input-field");
      const coverResetBtn = el(".library-cover-reset-btn");
      await coverPopover.waitFor();
      assert.equal(await coverBtn.getAttribute("data-active"), "true");
      await checkCoverPopoverGeometry("initial 940x640");
      await check("cover popover open 940x640");

      assert.equal(await coverSlider.getAttribute("min"), "110");
      assert.equal(await coverSlider.getAttribute("max"), "300");
      assert.equal(await coverSlider.getAttribute("step"), "1");
      assert.equal(await coverNumInput.getAttribute("step"), "1");
      assert.equal(await coverNumInput.inputValue(), "168");
      assert.equal(await el(".library-cover-popover .number-input-suffix").innerText(), "px");
      assert.ok(await coverResetBtn.isDisabled());

      // Verify Escape closes popover cleanly
      await esc();
      assert.equal(await coverPopover.count(), 0);
      assert.equal(await coverBtn.getAttribute("data-active"), "false");

      // Re-open & verify outside click closes popover cleanly
      await coverBtn.click();
      await coverPopover.waitFor();
      await el(".library-header .h1").click();
      assert.equal(await coverPopover.count(), 0);

      // Re-open & test real-time mouse drag on slider (updates --library-cover-w live WITHOUT spamming save_config_cmd, saves once on release)
      await coverBtn.click();
      await coverPopover.waitFor();
      const saveCountBeforeDrag = (await calls("save_config_cmd")).length;
      const sliderBox = await coverSlider.boundingBox();
      await p.mouse.move(sliderBox.x + sliderBox.width * 0.3, sliderBox.y + sliderBox.height / 2);
      await p.mouse.down();
      await p.mouse.move(sliderBox.x + sliderBox.width * 0.65, sliderBox.y + sliderBox.height / 2, { steps: 6 });
      const midDragCss = (await measureGrid()).cssVar;
      const midDragVal = parseInt(midDragCss, 10);
      assert.ok(midDragVal > 168 && midDragVal <= 300, `expected real-time drag cssVar > 168px, got ${midDragCss}`);
      assert.equal(
        (await calls("save_config_cmd")).length,
        saveCountBeforeDrag,
        "dragging slider must not spam save_config_cmd before release",
      );
      await p.mouse.up();
      assert.equal((await calls("save_config_cmd")).length, saveCountBeforeDrag + 1, "release persists once");
      assert.equal((await calls("save_config_cmd")).at(-1).config.ui.cover_width, midDragVal);
      assert.equal(await coverBtn.getAttribute("title"), `Cover width: ${midDragVal}px`);

      // Test 1px slider step (odd value 169)
      await coverSlider.fill("169");
      assert.equal((await measureGrid()).cssVar, "169px");
      assert.equal(await coverNumInput.inputValue(), "169");
      assert.ok(await coverResetBtn.isEnabled());

      // Test direct typed numeric input live update (245) + clamping on blur (50 -> 110) & Enter (999 -> 300) + exact odd 111
      await coverNumInput.fill("245");
      assert.equal((await measureGrid()).cssVar, "245px", "typing valid width updates grid live");
      assert.equal(await coverSlider.inputValue(), "245");

      await coverNumInput.fill("50");
      await coverNumInput.blur();
      assert.equal(await coverNumInput.inputValue(), "110");
      assert.equal(await coverSlider.inputValue(), "110");
      assert.equal((await measureGrid()).cssVar, "110px");
      assert.equal((await calls("save_config_cmd")).at(-1).config.ui.cover_width, 110);

      await coverNumInput.fill("999");
      await coverNumInput.press("Enter");
      assert.equal(await coverNumInput.inputValue(), "300");
      assert.equal(await coverSlider.inputValue(), "300");
      assert.equal((await measureGrid()).cssVar, "300px");
      assert.equal((await calls("save_config_cmd")).at(-1).config.ui.cover_width, 300);

      await coverNumInput.fill("111");
      await coverNumInput.blur();
      assert.equal(await coverNumInput.inputValue(), "111");
      assert.equal((await calls("save_config_cmd")).at(-1).config.ui.cover_width, 111);

      const compactM = await measureGrid();
      assert.equal(compactM.cssVar, "111px");
      assert.ok(Math.abs(compactM.ratio - expectedRatio) < 0.06, `compact ratio ${compactM.ratio}`);
      await check("grid 111px 940x640");

      // Set 280px via numeric input + Enter -> check 940x640 and 1120x780 with popover open
      await coverNumInput.fill("280");
      await coverNumInput.press("Enter");
      assert.equal((await calls("save_config_cmd")).at(-1).config.ui.cover_width, 280);
      const largeM = await measureGrid();
      assert.equal(largeM.cssVar, "280px");
      assert.ok(largeM.width > compactM.width, "larger width grows cards");
      assert.ok(largeM.cols < compactM.cols, "larger width reduces columns");
      assert.ok(Math.abs(largeM.ratio - expectedRatio) < 0.06, `large ratio ${largeM.ratio}`);
      await check("grid 280px 940x640");

      await p.setViewportSize({ width: 1120, height: 780 });
      await check("grid 280px 1120x780");
      await checkSingleRowHeader("grid 280px 1120x780");
      await checkCoverPopoverGeometry("grid 280px 1120x780");
      const largeWide = await measureGrid();
      assert.ok(Math.abs(largeWide.ratio - expectedRatio) < 0.06, `wide ratio ${largeWide.ratio}`);

      // Reset to 168px inside popover -> verify Grid, input, slider, button state & config persistence
      await coverResetBtn.click();
      assert.equal(await coverNumInput.inputValue(), "168");
      assert.equal(await coverSlider.inputValue(), "168");
      assert.equal((await measureGrid()).cssVar, "168px");
      assert.ok(await coverResetBtn.isDisabled());
      assert.equal((await calls("save_config_cmd")).at(-1).config.ui.cover_width, 168);
      await esc();
      assert.equal(await coverPopover.count(), 0);
      assert.equal(await coverBtn.getAttribute("data-active"), "false");
      assert.equal(await coverBtn.getAttribute("title"), "Cover width: 168px");

      // 3. Expanded + Existing Filters (switch back to list view -> slider button hidden)
      await viewBtn.click();
      await el(".library-table tbody tr").first().waitFor();
      assert.equal(await coverBtn.count(), 0, "cover width button hidden again in List view");
      const filterCases = [
        ["all", defaultOrder],
        ["manual", ["Zeta", "Alpha", "Gamma", "Delta", "Epsilon"]],
        ["vndb_list", ["Zeta", "Beta", "Delta"]],
        ["both", ["Zeta", "Delta"]],
        ["vndb_only", ["Beta"]],
        ["linked", ["Zeta", "Alpha", "Gamma", "Delta", "Epsilon"]],
        ["unlinked", ["Beta"]],
        ["Playing", ["Zeta"]],
        ["Finished", ["Beta"]],
        ["Wishlist", ["Delta"]],
        ["played", ["Zeta", "Gamma", "Delta", "Epsilon"]],
        ["never_played", ["Alpha", "Beta"]],
        ["missing_cover", ["Alpha"]],
        ["custom_cover", ["Gamma", "Delta"]],
        ["missing_vndb_id", ["Alpha"]],
        ["missing_ratings", ["Alpha", "Gamma", "Beta", "Delta"]],
      ];
      for (const [fKey, expected] of filterCases) {
        await filterSel.selectOption(fKey);
        assert.deepEqual(await rowTitles(), expected, `filter ${fKey}`);
        const expectedDisabled = fKey === "all" || fKey === "manual" ? "false" : "true";
        assert.equal(
          await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"),
          expectedDisabled,
          `filter ${fKey} reorder eligibility`,
        );
      }
      await filterSel.selectOption("all");
      assert.equal((await calls("save_games_cmd")).length, 0, "filters & sorts never mutate games.json");

      // 3b. Drag-to-reorder enabled in BOTH All and Manual (preserving non-manual entries in Manual), disabled in other filters & search
      const dragRow = async (fromIdx, toIdx) => {
        const a = await el(".library-table tbody tr").nth(fromIdx).boundingBox();
        const b = await el(".library-table tbody tr").nth(toIdx).boundingBox();
        await p.mouse.move(a.x + 24, a.y + a.height * 0.35);
        await p.mouse.down();
        await p.mouse.move(b.x + 24, b.y + b.height * 0.35, { steps: 8 });
        await p.mouse.up();
      };

      // Reorder in All view (drag Zeta[0] -> Gamma[2]) then restore
      await dragRow(0, 2);
      assert.deepEqual(await rowTitles(), ["Alpha", "Gamma", "Zeta", "Beta", "Delta", "Epsilon"]);
      assert.deepEqual(
        (await calls("save_games_cmd")).at(-1).games.map((g) => g.title),
        ["Alpha", "Gamma", "Zeta", "Beta", "Delta", "Epsilon"],
      );
      await dragRow(2, 0);
      assert.deepEqual(await rowTitles(), defaultOrder);

      // Reorder in Manual view: visible=[Zeta, Alpha, Gamma, Delta, Epsilon], hidden non-manual Beta at full index 3
      await filterSel.selectOption("manual");
      assert.equal(await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"), "false");
      await dragRow(0, 3);
      assert.deepEqual(await rowTitles(), ["Alpha", "Gamma", "Delta", "Zeta", "Epsilon"]);
      // Full games array MUST preserve Beta at exact index 3!
      assert.deepEqual(
        (await calls("save_games_cmd")).at(-1).games.map((g) => g.title),
        ["Alpha", "Gamma", "Delta", "Beta", "Zeta", "Epsilon"],
        "Manual reorder keeps non-manual Beta undisturbed at index 3",
      );
      await filterSel.selectOption("all");
      assert.deepEqual(await rowTitles(), ["Alpha", "Gamma", "Delta", "Beta", "Zeta", "Epsilon"]);
      // Restore original order via Manual view drag (Zeta[3] -> index 0)
      await filterSel.selectOption("manual");
      await dragRow(3, 0);
      assert.deepEqual(
        (await calls("save_games_cmd")).at(-1).games.map((g) => g.title),
        defaultOrder,
        "Reverse Manual reorder restores exact order and preserves Beta at index 3",
      );

      // Verify drag is disabled when search is active or under non-reorderable filters (e.g., played)
      const saveCountBeforeBlocked = (await calls("save_games_cmd")).length;
      await searchInput.fill("a");
      assert.equal(await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"), "true");
      assert.match(
        await el(".library-table tbody tr").first().getAttribute("title"),
        /Default \(Add order\)/,
      );
      await searchInput.fill("");
      await filterSel.selectOption("played");
      assert.equal(await el(".library-table tbody tr").first().getAttribute("data-reorder-disabled"), "true");
      await dragRow(0, 2);
      assert.equal((await calls("save_games_cmd")).length, saveCountBeforeBlocked, "played filter blocks drag reorder");
      await filterSel.selectOption("all");

      // 4. Folder-Title VN Auto-Import modal (pick folder, progress, results tabs, Auto .exe + Folder only, Unsure Add manually prefill, Already in Library, DIR_ONLY Start safety)
      await click("Import folder…");
      await el(".folder-import-modal").waitFor();
      await click("Choose folder…");
      assert.equal(
        await el(".folder-import-modal input[type=text]").inputValue(),
        "C:\\Fixture\\GalgameShelf",
      );
      await click("Start import");
      await el(".folder-import-tabs").waitFor();
      await el(".folder-import-tab").nth(0).filter({ hasText: "Imported (2)" }).waitFor();
      await el(".folder-import-tab").nth(1).filter({ hasText: "Unsure / Skipped (2)" }).waitFor();
      await el(".folder-import-tab").nth(2).filter({ hasText: "Already in Library (1)" }).waitFor();
      await el('.folder-import-badge[data-kind="auto_exe"]').filter({ hasText: "Auto .exe" }).waitFor();
      await el('.folder-import-badge[data-kind="folder_only"]').filter({ hasText: "Folder only" }).waitFor();
      // Check Already in Library tab
      await el(".folder-import-tab").nth(2).click();
      await el(".folder-import-list").getByText("ExistingVN").waitFor();
      await el(".folder-import-list").getByText("Matched by VNDB ID").waitFor();
      // Check Unsure tab + "Add manually…" prefill into AddGameDialog
      await el(".folder-import-tab").nth(1).click();
      await el(".folder-import-list").getByText("[20250418] AmbiguousTitle (CHS)").waitFor();
      await el(".folder-import-manual-btn").first().click();
      await el(".modal-dialog").getByText("Add game", { exact: true }).waitFor();
      assert.equal(
        await el('.modal-dialog input[placeholder*="Path to the game"]').inputValue(),
        "C:\\Fixture\\GalgameShelf\\[20250418] AmbiguousTitle (CHS)",
      );
      assert.equal(
        await el('.modal-dialog input[placeholder*="Search by title"]').inputValue(),
        "AmbiguousTitle",
      );
      const unsure = el(".folder-import-tab").nth(1);
      const imported = el(".folder-import-tab").first();
      const list = el(".folder-import-list");
      const original = await list.textContent();
      assert.equal(await el(".modal-dialog").count(), 2);
      await esc();
      await el(".folder-import-modal:not([inert])").waitFor();
      assert.equal(await unsure.getAttribute("aria-selected"), "true");
      assert.equal(await list.textContent(), original);
      await el(".folder-import-manual-btn").first().click();
      await click("Cancel");
      assert.equal(await list.textContent(), original);
      await el(".folder-import-manual-btn").first().click();
      await click("Browse…");
      assert.equal((await calls("pick_file_cmd")).at(-1).filters[0].pattern, "*.exe;*.lnk;*.bat");
      await el('input[placeholder*="v64038"]').fill("v903");
      await click("Add");
      await unsure.filter({hasText: "Unsure / Skipped (1)"}).waitFor();
      assert.equal(await imported.textContent(), "Imported (3)");
      assert.equal(await unsure.getAttribute("aria-selected"), "true");
      assert.doesNotMatch(await list.textContent(), /AmbiguousTitle/);
      await el(".folder-import-manual-btn").click();
      await el('input[placeholder*="Path to the game"]').fill("C:\\Fixture\\VN\\Play.bat");
      await click("Add");
      await unsure.filter({hasText: "Unsure / Skipped (0)"}).waitFor();
      assert.equal(await imported.textContent(), "Imported (4)");
      await imported.click();
      const manualRows = el('.folder-import-row[data-path-kind="manual"]');
      assert.equal(await manualRows.count(), 2);
      assert.match(await manualRows.first().innerText(), /Manual Link.*v903/s);
      assert.match(await manualRows.last().innerText(), /Play.*Manual/s);
      assert.doesNotMatch(await manualRows.last().innerText(), /\(\)/);
      assert.deepEqual((await calls("save_games_cmd")).at(-1).games.slice(-2).map(g=>g.exe),
        ["C:\\Fixture\\Desktop\\Manual Link.lnk", "C:\\Fixture\\VN\\Play.bat"]);
      await click("Done");

      // Verify newly imported MultiExe VN (folder-only) appears in library and triggers friendly DIR_ONLY dialog on Start
      await el(".library-table tbody tr").filter({ hasText: "MultiExe VN" }).first().click();
      await el(".library-toolbar .btn-primary").click();
      await el(".context-menu").getByText("Start (normal)", { exact: true }).click();
      await el(".modal-dialog").getByText(/linked to a folder only/i).waitFor();
      await click("Yes");
      await el(".modal-dialog").getByText("Game Details", { exact: true }).waitFor();
      await el(".modal-dialog").getByText(/Folder only — click Browse/i).waitFor();
      await el(".form-grid").getByRole("button", {name:"Browse…",exact:true}).first().click();
      assert.equal((await calls("pick_file_cmd")).at(-1).filters[0].pattern, "*.exe;*.lnk;*.bat");
      await esc();

      // 5. All 4 themes x 3 locales in Grid view at both 940x640 and 1120x780 -> single-row header, 0 overflow, 0 errors
      await viewBtn.click();
      await el(".cover-card").first().waitFor();
      for (const vp of [{ width: 940, height: 640 }, { width: 1120, height: 780 }]) {
        await p.setViewportSize(vp);
        for (const theme of ["dark", "light", "m3e_dark", "m3e_light"]) {
          await nav(5);
          await el("select:has(option[value=dark])").first().selectOption(theme);
          for (const lang of Object.keys(locales)) {
            await el("select:has(option[value=en])").first().selectOption(lang);
            await nav(0);
            await el(".cover-card").first().waitFor();
            await coverBtn.click();
            await coverPopover.waitFor();
            await check(`lib-enhance ${vp.width}x${vp.height} ${theme} ${lang}`);
            await checkSingleRowHeader(`lib-enhance ${vp.width}x${vp.height} ${theme} ${lang}`);
            await checkCoverPopoverGeometry(`lib-enhance ${vp.width}x${vp.height} ${theme} ${lang}`);
            await esc();
            assert.equal(await coverPopover.count(), 0);
            await nav(5);
          }
        }
      }
      console.log("PASS single-row header + custom sort menu, All/Manual drag-to-reorder, Library footer cover-width popover (1px real-time drag/typed/reset + 4x3 themes/locales), 16 filters, folder auto-import modal + DIR_ONLY start safety at 940x640 & 1120x780");
      return;
    }
    if (process.env.HYGGER_HOOK_PARITY_TEST) {
      await nav(4);
      await el(".th-thread-row").first().waitFor();
      assert.equal(await el(".th-thread-row").count(), 3);
      assert.equal(await el(".th-embed-badge").count(), 2);
      await el(".th-ctx-badge").filter({ hasText: "ctx 0x1111" }).waitFor();
      await el(".th-ctx-badge").filter({ hasText: "ctx 0xFEDCBA9876543211" }).waitFor();
      await el(".th-ctx-badge").filter({ hasText: "ctx 0x2222" }).waitFor();
      await el(".th-ctx-badge").filter({ hasText: "ctx2 0x2" }).waitFor();

      // Checkbox multi-select across two threads sharing the same hookcode
      const checkboxes = el(".th-thread-checkbox");
      await checkboxes.nth(0).check();
      await el(".texthook-threads-card").getByText("1 selected", { exact: true }).waitFor();
      await checkboxes.nth(1).check();
      await el(".texthook-threads-card").getByText("2 selected", { exact: true }).waitFor();
      await el(".texthook-subbar").getByText("2 threads selected").waitFor();
      assert.ok(await checkboxes.nth(0).isChecked());
      assert.ok(await checkboxes.nth(1).isChecked());

      // Uncheck second, then click "Select all with same hookcode"
      await checkboxes.nth(1).uncheck();
      await el(".texthook-threads-card").getByText("1 selected", { exact: true }).waitFor();
      await el(".th-select-same-btn").first().click();
      await el(".texthook-threads-card").getByText("2 selected", { exact: true }).waitFor();
      assert.equal((await calls("texthook_select_all_hookcode_cmd")).at(-1).hookCode, "EDNHS8@1CC90:DC2TYC.exe");

      // Multiple saved custom hook codes visible & removable
      assert.equal(await el(".th-code-chip").count(), 2);
      await el(".th-code-chip-x").nth(1).click();
      assert.equal(await el(".th-code-chip").count(), 1);

      // Toggle auto-select new matching contexts
      await p.getByRole("checkbox", { name: "Auto-select new contexts matching saved hookcodes" }).check();
      assert.equal((await calls("texthook_update_settings_cmd")).at(-1).settings.auto_select_matching_contexts, true);

      // Advanced HOOK Settings MUST be collapsed by default
      const advToggle = el(".th-advanced-toggle:not(.th-filters-toggle)");
      assert.equal(await advToggle.getAttribute("aria-expanded"), "false");
      assert.equal(await el(".th-advanced-body:not(.th-filters-body)").count(), 0);

      // Text Processing Filter Chain MUST also be collapsed by default
      const filterToggle = el(".th-filters-toggle");
      assert.equal(await filterToggle.getAttribute("aria-expanded"), "false");
      assert.equal(await el(".th-filters-body").count(), 0);

      // Expand Advanced HOOK Settings and test per-game override + Win32 generic hooks + Reset
      await advToggle.click();
      assert.equal(await advToggle.getAttribute("aria-expanded"), "true");
      await el(".th-advanced-body:not(.th-filters-body)").waitFor();

      const customToggle = p.getByRole("checkbox", { name: "Use custom HOOK settings for this game" });
      assert.ok(!(await customToggle.isChecked()));
      await customToggle.check();
      assert.ok(await customToggle.isChecked());
      await advToggle.getByText("Per-game", { exact: true }).waitFor();
      assert.equal((await calls("texthook_update_game_hook_settings_cmd")).at(-1).useCustom, true);
      assert.equal((await calls("texthook_update_game_hook_settings_cmd")).at(-1).hostSettings, null);
      assert.equal((await calls("texthook_update_game_hook_settings_cmd")).at(-1).textFilters, null);

      const win32Toggle = p.getByRole("checkbox", { name: "Win32 generic hooks (GDI / D3DX / String)" });
      await win32Toggle.check();
      assert.equal((await calls("texthook_update_game_hook_settings_cmd")).at(-1).hostSettings.win32_generic_hooks, true);

      await click("Reset to Global Defaults");
      assert.equal((await calls("texthook_reset_game_hook_settings_cmd")).length, 1);
      assert.ok(!(await customToggle.isChecked()));
      assert.equal(await advToggle.getByText("Per-game", { exact: true }).count(), 0);

      // Expand Text Processing Filter Chain and test all 18 filters, toggling, reordering & string_replace validation
      await filterToggle.click();
      assert.equal(await filterToggle.getAttribute("aria-expanded"), "true");
      await el(".th-filters-body").waitFor();
      const filterRows = el(".th-filter-row");
      assert.equal(await filterRows.count(), 18);
      assert.equal(await filterRows.nth(0).getAttribute("data-kind"), "dedup_char_repeat");
      assert.equal(await filterRows.nth(1).getAttribute("data-kind"), "dedup_line_repeat");

      // Move filter #1 down -> dedup_line_repeat becomes #1, dedup_char_repeat becomes #2
      await filterRows.nth(0).locator(".th-filter-move-btn").nth(1).click();
      assert.equal(await filterRows.nth(0).getAttribute("data-kind"), "dedup_line_repeat");
      assert.equal(await filterRows.nth(1).getAttribute("data-kind"), "dedup_char_repeat");

      // Toggle filter_line_breaks in the chain -> quick top toggle "Merge Line Breaks" syncs automatically
      const lbRow = el('.th-filter-row[data-kind="filter_line_breaks"]');
      await lbRow.locator('.th-filter-check input[type="checkbox"]').check();
      assert.ok(await p.getByRole("checkbox", { name: "Merge Line Breaks", exact: true }).isChecked());

      // Reset Default Order restores dedup_char_repeat to #1 while preserving enabled filter flags
      await el(".th-reset-filters-btn").click();
      assert.equal(await filterRows.nth(0).getAttribute("data-kind"), "dedup_char_repeat");
      assert.ok(await p.getByRole("checkbox", { name: "Merge Line Breaks", exact: true }).isChecked());

      // Edit string_replace rules & test inline invalid regex error feedback
      const srRow = el('.th-filter-row[data-kind="string_replace"]');
      await srRow.locator('.th-filter-check input[type="checkbox"]').check();
      await srRow.locator(".th-add-replace-btn").click();
      await srRow.locator(".th-replace-rule-item").first().waitFor();
      await srRow.getByRole("checkbox", { name: "Regex", exact: true }).check();
      const patInput = srRow.locator(".th-replace-input").nth(0);
      await patInput.fill("[unclosed");
      await srRow.locator(".th-regex-error").waitFor();
      await patInput.fill("(?i)hello");
      await srRow.locator(".th-regex-error").waitFor({ state: "detached" });

      const checkDialogue = async (cp, expected) => {
        await p.evaluate((code) => window.setHookCodepage(code), cp);
        await p.waitForFunction((stack) =>
          [".th-thread-preview", ".th-history-text"].every((selector) => {
            const node = document.querySelector(selector);
            return node && getComputedStyle(node).fontFamily === stack;
          }), expected);
      };
      await checkDialogue(950, stacks.zh_TW);
      await checkDialogue(932, stacks.en);
      await checkDialogue(936, stacks.zh_CN);
      await checkDialogue(65001, stacks.en);
      await nav(5);
      await fontPicker.selectOption("Fixture Sans");
      await saveSettings();
      await nav(4);
      await checkDialogue(950, stacks.en.replace('"Segoe UI"', '"Segoe UI", "Fixture Sans"'));
      // One IPC delivery may contain multiple lines, a growing tail, and a stale game.
      await p.evaluate(() => {
        const line = (id, text, replaces_tail = false, game_key = "v1") => ({
          game_key, replaces_tail, file_size_bytes: id + 80,
          entry: { id, ts: 1700000000000, session: "a", text },
        });
        window.emit("texthook://history-append", [
          line(20, "First"), line(100, "Second"), line(100, "Second line", true),
          line(180, "Wrong game", false, "v2"),
        ]);
      });
      await p.waitForFunction(() => document.querySelectorAll(".th-history-text").length === 3);
      assert.deepEqual(await el(".th-history-text").allTextContents(), ["終のステラ", "First", "Second line"]);
      console.log("PASS batched selected dialogue, tail replacement and game isolation");
      await check("hook parity");

      // A history read or a tab refresh can complete after the next live batch.
      await p.goto("http://localhost/?hook-race");
      await el(".library-table tbody tr").first().waitFor();
      await nav(4);
      await el(".th-thread-row").first().waitFor();
      await p.waitForFunction(() => !!window.releaseHistory);
      await p.evaluate(() => {
        window.emit("texthook://history-append", [
          { game_key: "v1", file_size_bytes: 90, entry: { id: 20, ts: 1700000000000, session: "a", text: "星空" } },
          { game_key: "v1", file_size_bytes: 99, replaces_tail: true,
            entry: { id: 20, ts: 1700000000000, session: "a", text: "星空を見よう" } },
        ]);
        window.releaseHistory();
      });
      await el(".th-history-text").filter({ hasText: "終のステラ" }).waitFor();
      const liveHistory = await el(".th-history-text").allTextContents();
      await nav(5);
      await el(".settings-tabs-host").getByText("Updates", { exact: true }).click();
      await el("#tool-settings").waitFor();
      await p.evaluate(() => { window.delayHookState = true; });
      await nav(4);
      await p.waitForFunction(() => !!window.releaseState);
      await p.evaluate(async () => {
        window.setHookCodepage(950, "星空を見よう");
        window.releaseState();
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      });
      const livePreview = await el(".th-thread-preview").first().textContent();
      assert.deepEqual({ liveHistory, livePreview }, {
        liveHistory: ["終のステラ", "星空を見よう"], livePreview: "星空を見よう",
      });
      console.log("PASS live history and preview survive stale page and state replies");

      for (const scenario of ["missing-font", "no-fonts"]) {
        await p.goto("http://localhost/?" + scenario);
        await el(".library-table tbody tr").first().waitFor();
        await nav(5);
        await fontPicker.locator("optgroup").first().waitFor({ state: "attached" });
        if (scenario === "missing-font") {
          assert.equal(await fontPicker.inputValue(), "Absent Family");
          await fontPicker.selectOption("");
          await fontPicker.selectOption("Absent Family");
        } else {
          await fontPicker.selectOption("Yu Gothic UI");
        }
      }
      console.log("PASS Text Hook codepage fonts, custom override, unavailable font and preset fallback");
      console.log("PASS multi-thread selection, hex/Embed badges, saved codes, per-game Advanced HOOK Settings, and 18-filter chain UI");
      return;
    }
    if (process.env.HYGGER_TOOLS_TEST) {
      const badge = n => el(".tool-count").filter({ hasText: String(n) }).waitFor({timeout: 8000});
      const card = key => el('[data-component="' + key + '"]');
      const button = (key, name) => card(key).getByRole("button", {name, exact:true});
      await badge(3);
      assert.equal((await calls("check_tool_update")).filter(x => !x.manual).length, 2);
      await click("Dismiss LunaHook v2");
      await badge(2);
      assert.equal((await calls("update_config_section_cmd")).at(-1).values.lunahook.skipped_version, "v2");
      await click("Open Settings");
      await el('#tool-settings .tool-badge').filter({hasText: "0.1.4 → v0.1.5"}).waitFor();
      assert.equal(await el(".settings-tabs-host [aria-selected=true]").first().innerText(), "Updates");
      assert.equal(await el("#tool-settings input[type=checkbox]").count(), 6);
      await button("lunahook", "Clear skipped version").click();
      await badge(3);
      await save("tool-settings");
      for (const key of ["app","lunahook","wordcount"]) {
        const boxes = card(key).getByRole("checkbox");
        await boxes.first().uncheck();
        await boxes.last().check();
        assert.deepEqual((await calls("update_config_section_cmd")).at(-1).values[key],
          {check_on_startup:false,auto_update:true,skipped_version:""});
      }
      await click("Dismiss Hygger Presence 3.0.0");
      await badge(2);
      await button("wordcount", "Check now").click();
      await button("wordcount", "Update now").click();
      await badge(1);
      assert.ok(await button("wordcount", "Update now").isDisabled());
      await tab(0);
      assert.equal(await el("#tool-settings").count(), 0);
      await nav(4);
      await el(".texthook-subbar").waitFor();
      const header = el(".texthook-header-card");
      const cleaning = el(".texthook-settings-card").filter({hasText: "Text Cleaning & Clipboard"});
      const toggle = (name) => cleaning.getByRole("checkbox", {name, exact: true});
      for (const name of ["Merge Line Breaks", "Remove Spaces"]) {
        assert.equal(await header.getByText(name, {exact: true}).count(), 0);
        assert.equal(await p.getByRole("checkbox", {name, exact: true, includeHidden: true}).count(), 1);
        assert.ok(!(await toggle(name).isChecked()));
        await toggle(name).check();
        assert.ok(await toggle(name).isChecked());
      }
      assert.equal(await header.locator(".texthook-subbar > :first-child.th-subbar-muted").count(), 1);
      await toggle("Merge Line Breaks").uncheck();
      const {settings} = (await calls("texthook_update_settings_cmd")).at(-1);
      assert.equal(settings.merge_line_breaks, false);
      assert.equal(settings.remove_spaces, true);
      await save("tool-hook");
      assert.equal(await p.getByText("Check & Update", {exact:true}).count(), 0);
      const version = header.locator(".hook-version");
      await version.locator(".tool-badge").filter({hasText: "1 → v2"}).waitFor();
      await header.scrollIntoViewIfNeeded();
      await save("hook-update-pending");
      await version.click();
      assert.equal(await el(".settings-tabs-host [aria-selected=true]").first().innerText(), "Updates");
      await button("lunahook","Check now").click();
      await button("lunahook","Update now").click();
      await el(".tool-banner").waitFor({state:"detached"});
      assert.equal(await el(".tool-count").count(), 0);
      assert.deepEqual((await calls("check_tool_update")).filter(x => x.manual).map(x => x.tool), ["wordcount", "lunahook"]);
      assert.equal((await calls("texthook_install_runtime_cmd")).length, 1);
      await nav(4);
      await version.filter({hasText: "LunaHook v2"}).waitFor();
      assert.ok(await toggle("Remove Spaces").isChecked());
      assert.ok(!(await toggle("Merge Line Breaks").isChecked()));
      const pillStyle = (pill) => pill.evaluate(e => {
        const s = getComputedStyle(e);
        return [s.border, s.borderRadius, s.backgroundColor, s.fontFamily, s.fontSize, s.fontWeight, s.padding, s.height];
      });
      await header.scrollIntoViewIfNeeded();
      await p.mouse.move(0, 0);
      assert.equal(await version.evaluate(e => getComputedStyle(e).appearance), "none");
      assert.deepEqual(await pillStyle(version), await pillStyle(header.locator(".th-badge-idle")));
      await save("hook-idle");
      const background = () => version.evaluate(e => getComputedStyle(e).backgroundColor);
      const idleBackground = await background();
      await version.hover();
      assert.notEqual(await background(), idleBackground);
      await version.focus();
      await p.keyboard.press("Tab");
      await p.keyboard.press("Shift+Tab");
      assert.ok(await version.evaluate(e => e.matches(":focus-visible") && getComputedStyle(e).outlineStyle === "solid"));
      await p.keyboard.press("Enter");
      await card("lunahook").waitFor();
      await check("tool updates and cleanup");
      await p.goto("http://localhost/?auto");
      await badge(1);
      await click("Open Settings");
      await card("app").getByText("Update deferred while a game is being tracked.").waitFor();
      await card("wordcount").getByText("29 supported engines").waitFor({timeout:6000});
      assert.ok(await button("wordcount","Update now").isDisabled());
      assert.deepEqual(await calls("check_tool_update"), [{tool:"wordcount", manual:false}]);
      assert.deepEqual(await calls("updater_check_cmd"), [{automatic:true}]);
      await badge(1);
      await check("auto-install and deferral");
      console.log("PASS tool reminders, dismissal, updates, version pill and panel-only cleanup toggles");
      return;
    }
    if (process.env.HYGGER_RATINGS_TEST) {
      const item = (name) => p.getByRole("menuitem", { name, exact: true }).click();
      const saved = async () => (await calls("save_games_cmd")).at(-1).games[0];
      await p.getByRole("button", { name: /Fetch info & ratings/ }).click();
      await item("Bangumi only");
      const bulk = (await calls("ratings_fetch_bulk_cmd"))[0];
      assert.equal(bulk.site, "bangumi");
      assert.equal(bulk.forceRefresh, true);
      assert.equal(bulk.games[0].bangumi_id, "294837");
      assert.equal((await saved()).bangumi_id, "593796");
      await p.reload();
      await el(".library-table tbody tr").first().dblclick();
      const dialog = el(".modal-dialog");
      const fetchButton = dialog.getByRole("button", { name: /Fetch info/ });
      await fetchButton.click();
      await el("body > .context-menu").waitFor();
      await esc();
      await dialog.waitFor();
      await fetchButton.click();
      await el(".modal-header").click();
      assert.equal(await el(".context-menu").count(), 0);
      for (const [label, site, index, expected] of [
        ["Bangumi only", "bangumi", 1, "#5799 · 22 votes"],
        ["VNDB only", "vndb", 0, "7.12 / 7.20"],
        ["ErogameScape only", "egs", 2, "79 / 78"],
        ["All sites", "all", 0, "6.42 / 6.50"],
      ]) {
        await fetchButton.click();
        await item(label);
        await dialog.getByRole("button", { name: "Fetching…" }).waitFor();
        const request = (await calls("ratings_fetch_all_cmd")).at(-1);
        assert.equal(request.site, site);
        assert.equal(request.forceRefresh, true);
        await p.evaluate(() => window.finishFetch());
        await el(".rating-tile").nth(index).getByText(expected, { exact: true }).waitFor();
        assert.equal((await saved()).bangumi_url, "https://bgm.tv/subject/593796");
      }
      assert.equal((await calls("ratings_fetch_all_cmd")).length, 4);
      await dialog.getByRole("button", { name: /View on/ }).click();
      await item("Bangumi");
      assert.equal((await calls("open_url_cmd")).at(-1).url, "https://bgm.tv/subject/593796");
      const date = el(".date-picker-trigger").first();
      await date.click();
      await el("body > .date-picker-popover").waitFor();
      await esc();
      await date.click();
      await el(".date-picker-popover").getByText("Today", { exact: true }).click();
      assert.equal(await el(".date-picker-popover").count(), 0);
      const input = el(".vndb-vote input");
      const saveVote = async () => {
        await click("Save to VNDB");
        return (await calls("vndb_update_user_entry_cmd")).at(-1);
      };
      assert.equal(await input.inputValue(), "2.5");
      await el(".vndb-list textarea").fill("changed notes");
      await el(".vndb-list input[type=checkbox]").first().check();
      assert.equal("vote" in await saveVote(), false);
      assert.equal((await saved()).vndb_vote, "2.5");
      for (const bad of ["0.9", "10.1", "7.55", "invalid"]) {
        await input.fill(bad);
        assert.ok(await dialog.getByRole("button", { name: "Save to VNDB" }).isDisabled());
      }
      await el(".vndb-vote select").selectOption("7");
      assert.equal((await saveVote()).vote, 70);
      await input.fill("8.4");
      assert.equal((await saveVote()).vote, 84);
      await el(".vndb-vote button").click();
      const cleared = await saveVote();
      assert.equal(cleared.vote, null);
      assert.equal(cleared.clearVote, true);
      assert.equal((await saved()).vndb_vote, "");
      await esc();
      for (const theme of ["dark", "light", "m3e_dark", "m3e_light"]) {
        await nav(5);
        await el("select:has(option[value=dark])").first().selectOption(theme);
        await nav(0);
        await el(".library-table tbody tr").first().dblclick();
        await input.waitFor();
        await input.scrollIntoViewIfNeeded();
        assert.ok(await el(".vndb-vote").evaluate((e) => e.scrollWidth <= e.clientWidth));
        await save("vote-" + theme);
        await esc();
      }

      // Option A: Bangumi token settings (verify success + 401 error + save/clear) & upgraded VNDB/Bangumi token guide dialogs
      await nav(5);
      await tab(0);
      await el("select:has(option[value=dark])").first().selectOption("dark");
      await el("select:has(option[value=en])").first().selectOption("en");
      await tab(2);

      const bgmSection = el('[data-provider="bangumi"]');
      const vndbSection = el('[data-provider="vndb"]');
      const bgmInput = bgmSection.locator("input.settings-token-input");
      assert.equal(await bgmInput.getAttribute("type"), "password");
      await bgmSection.getByRole("button", { name: "Show", exact: true }).click();
      assert.equal(await bgmInput.getAttribute("type"), "text");
      await bgmSection.getByRole("button", { name: "Show", exact: true }).click();
      assert.equal(await bgmInput.getAttribute("type"), "password");

      // 401 error path
      await bgmInput.fill("bad-token");
      await bgmSection.getByRole("button", { name: "Verify", exact: true }).click();
      await el(".modal-dialog").getByText(/401/).waitFor();
      await click("OK");
      await bgmSection.locator('.help[data-error="true"]').getByText(/401/).waitFor();

      // Valid token verification + config persistence
      await bgmInput.fill("valid-bgm-token");
      await bgmSection.getByRole("button", { name: "Verify", exact: true }).click();
      await bgmSection.getByText("Linked Bangumi account: BgmNick (@bgmuser)").waitFor();
      const savedAfterVerify = (await calls("save_config_cmd")).at(-1).config;
      assert.equal(savedAfterVerify.bangumi_token, "valid-bgm-token");
      assert.equal(savedAfterVerify.bangumi_username, "bgmuser");
      assert.equal(savedAfterVerify.bangumi_nickname, "BgmNick");

      // Clear token via Save
      await bgmInput.fill("");
      await el(".settings-save-bar .btn-primary").click();
      const savedAfterClear = (await calls("save_config_cmd")).at(-1).config;
      assert.equal(savedAfterClear.bangumi_token, "");

      // Upgraded VNDB token guide modal: 4 steps, scope chips, clickable hyperlink via open_url_cmd
      await vndbSection.getByRole("button", { name: "How to get a token?", exact: true }).click();
      const vndbGuide = el('.token-guide-body[data-provider="vndb"]');
      await vndbGuide.waitFor();
      assert.equal(await vndbGuide.locator(".token-guide-step").count(), 4);
      await vndbGuide.locator(".token-scope-chip", { hasText: "listread" }).waitFor();
      await vndbGuide.locator(".token-scope-chip", { hasText: "listwrite" }).waitFor();
      await vndbGuide.locator("a.token-guide-link").click();
      assert.equal((await calls("open_url_cmd")).at(-1).url, "https://vndb.org/u/tokens");
      assert.ok(p.url().startsWith("http://localhost/"), "guide link must not navigate WebView2");
      await esc();

      // Upgraded Bangumi token guide modal: 4 steps, scope chips, tip note, clickable hyperlink via open_url_cmd
      await bgmSection.getByRole("button", { name: "How to get a token?", exact: true }).click();
      const bgmGuide = el('.token-guide-body[data-provider="bangumi"]');
      await bgmGuide.waitFor();
      assert.equal(await bgmGuide.locator(".token-guide-step").count(), 4);
      await bgmGuide.locator(".token-scope-chip", { hasText: "read:user" }).waitFor();
      await bgmGuide.locator(".token-scope-chip", { hasText: "write:*" }).waitFor();
      await bgmGuide.locator(".token-guide-tip").waitFor();
      await bgmGuide.locator("a.token-guide-link").click();
      assert.equal(
        (await calls("open_url_cmd")).at(-1).url,
        "https://next.bgm.tv/demo/access-token/create",
      );
      assert.ok(p.url().startsWith("http://localhost/"), "guide link must not navigate WebView2");
      await esc();

      // 0 layout overflow across all 4 themes x 3 locales at 940x640 and 1120x780 for Settings tab 2 & both guides
      const assertNoOverflow = async (selector, label) => {
        const res = await el(selector).evaluate((root) => {
          const r = root.getBoundingClientRect();
          const overflowX = root.scrollWidth > root.clientWidth + 1;
          const clipped = [...root.querySelectorAll("button, input, a, code, .token-guide-step")]
            .filter((node) => {
              const nr = node.getBoundingClientRect();
              return nr.width > 0 && nr.height > 0 && (nr.right > r.right + 2 || nr.left < r.left - 2);
            })
            .map((node) => `${node.tagName}.${node.className}`);
          return { overflowX, scrollW: root.scrollWidth, clientW: root.clientWidth, clipped };
        });
        assert.equal(
          res.overflowX,
          false,
          `${label}: horizontal overflow ${res.scrollW} > ${res.clientW}`,
        );
        assert.deepEqual(res.clipped, [], `${label}: clipped elements`);
      };

      for (const vp of [
        { width: 940, height: 640 },
        { width: 1120, height: 780 },
      ]) {
        await p.setViewportSize(vp);
        for (const theme of ["dark", "light", "m3e_dark", "m3e_light"]) {
          await tab(0);
          await el("select:has(option[value=dark])").first().selectOption(theme);
          for (const lang of ["en", "zh_TW", "zh_CN"]) {
            await tab(0);
            await el("select:has(option[value=en])").first().selectOption(lang);
            await tab(2);
            const tag = `${theme}/${lang}/${vp.width}x${vp.height}`;
            await assertNoOverflow(".settings-scroll-body", `settings-tab2 ${tag}`);

            await vndbSection.locator(".settings-token-row button").last().click();
            await el('.token-guide-body[data-provider="vndb"]').waitFor();
            await assertNoOverflow(".modal-dialog", `vndb-guide ${tag}`);
            await esc();

            await bgmSection.locator(".settings-token-row button").last().click();
            await el('.token-guide-body[data-provider="bangumi"]').waitFor();
            await assertNoOverflow(".modal-dialog", `bgm-guide ${tag}`);
            await esc();
          }
        }
      }
      await p.setViewportSize({ width: 1120, height: 780 });
      await tab(0);
      await el("select:has(option[value=dark])").first().selectOption("dark");
      await el("select:has(option[value=en])").first().selectOption("en");

      await check("ratings");
      console.log("PASS bulk and four modal fetches, loading, tiles, View on, calendar, decimal edits, Bangumi token & token guides in all themes/locales");
      return;
    }
    if (process.env.HYGGER_READING_TEST) {
      const verifyLayout = async (selector, label) => {
        const box = el(selector);
        const result = await box.evaluate(root => {
          const bounds = root.getBoundingClientRect();
          const clipped = [root, ...root.querySelectorAll("*")].filter(e => {
            const rect = e.getBoundingClientRect();
            if (!e.getClientRects().length) return false;
            return (e.clientWidth && e.scrollWidth > e.clientWidth) ||
              (e.clientHeight && e.scrollHeight > e.clientHeight) ||
              rect.left < Math.max(0, bounds.left) - 0.5 ||
              rect.right > Math.min(innerWidth, bounds.right) + 0.5 ||
              rect.top < bounds.top - 0.5 || rect.bottom > bounds.bottom + 0.5;
          }).map(e => [e.className || e.tagName, e.textContent, e.clientWidth, e.scrollWidth]);
          const styles = [...root.querySelectorAll(".reading-rates b")].map(e => {
            const { fontSize, fontWeight, lineHeight, color, fontVariantNumeric } = getComputedStyle(e);
            return { fontSize, fontWeight, lineHeight, color, fontVariantNumeric };
          });
          return { clipped, styles };
        });
        const context = label + " " + selector;
        assert.deepEqual(result.clipped, [], context);
        assert.equal(result.styles.length, selector === ".texthook-analytics-card" ? 4 : 2, context);
        for (const style of result.styles) {
          assert.equal(style.fontVariantNumeric, "tabular-nums", context);
          assert.deepEqual(style, result.styles[0], context);
        }
        await check(context);
      };
      const verifyCards = async (t, label, values) => {
        const row = el(".th-metrics-row");
        await row.locator(".reading-rates b").first().filter({hasText:values[0]}).waitFor();
        assert.deepEqual(await row.locator(".th-metric-label").allTextContents(),
          ["Session Chars", "Session (chars/hr)", "Average (chars/hr)", "Unique Chars", "Skip Filtered"]
            .map(key => t[key]), label);
        const cards = row.locator(".th-metric-box");
        for (const index of [1, 2]) {
          const rows = cards.nth(index).locator(".reading-rates > span");
          assert.deepEqual(await rows.allTextContents(), ["No symbols", "With symbols"].map(
            (key, i) => t[key] + " " + values[2 * (index - 1) + i]), label);
        }
        const rects = await cards.evaluateAll(nodes => nodes.map(e => {
          const { top, width, height } = e.getBoundingClientRect();
          const rows = [...e.querySelectorAll(".reading-rates b")].map(b => b.getBoundingClientRect().top);
          return { top, width, height, rows };
        }));
        assert.ok(rects.every(r => r.top === rects[0].top && r.height === rects[0].height), label);
        assert.ok(Math.abs(rects[1].width - rects[2].width) < 1, label);
        assert.deepEqual(rects[1].rows, rects[2].rows, label);
        await verifyLayout(".texthook-analytics-card", label);
        return rects[0].height;
      };
      for (const theme of ["dark", "light", "m3e_dark", "m3e_light"]) {
        await p.goto("http://localhost/?" + theme);
        await el(".library-table tbody tr").first().waitFor();
        await nav(1);
        await p.evaluate(() => window.emit("engine://state", window.readingState = {
          sequence: 10, status: "Reading", sampled_at: Date.now()/1000,
          game:{title:"Alpha",exe:"C:\\Fixture\\Alpha.exe",vndb_id:"v1"},
          preview:{title:"Alpha",status:"Reading"},record_time:true,presence_enabled:true,
        }));
        await el(".detection-info-col .h2").filter({hasText:"Alpha"}).waitFor();
        assert.equal(await el(".detection-reading").count(), 0);
        assert.deepEqual(await p.evaluate(() => calls.filter(([cmd]) => cmd.startsWith("texthook_"))), []);
        await nav(4);
        await p.waitForFunction(() => calls.some(([cmd]) => cmd === "texthook_state_cmd"));
        await p.evaluate(() => window.hookState({}));
        await nav(1);
        const hero = el(".detection-reading");
        await hero.filter({hasText:"Unique Chars"}).waitFor();
        assert.equal(await hero.locator('[role="progressbar"]').count(), 0);
        await p.evaluate(() => window.hookState({progress_mode:"local_scan", progress_language:"zh_cn",
          is_estimated:true, target_chars:50000, progress_percent:25, session_speed_cph:16000, session_speed_with_punct_cph:19000,
          overall_speed_cph:14000, overall_speed_with_punct_cph:17000}));
        await hero.filter({hasText:"~Est."}).waitFor();
        assert.match(await hero.textContent(), /25\.0%.*12,500 \/ 50,000.*ZH-CN.*Local Scan.*16,000 chars\/hr/);
        await check(theme);
        await save("reading-" + theme);
        const heights = await el(".detection-info-card").evaluate(card =>
          [...card.children].map(c => c.getBoundingClientRect().height));
        assert.ok(Math.abs(heights[0] - heights[1]) < 1);
        await nav(0);
        await el(".library-table tbody tr").first().dblclick();
        await el(".wordcount-row").filter({hasText:"50,000 characters (ZH-CN)"}).waitFor();
        await el('[data-testid="wordcount-known-db-badge"]').filter({hasText:"Known DB"}).waitFor();
        await el(".wordcount-language").selectOption("zh_tw");
        await el(".wordcount-row").filter({hasText:"50,010 characters (ZH-TW)"}).waitFor();
        assert.match(await el(".wordcount-rates").innerText(), /40,008/);
        assert.doesNotMatch(await el(".wordcount-rates").innerText(), /With symbols|NaN/);
        await el(".wordcount-language").selectOption("jp");
        await el(".wordcount-row").filter({hasText:"100,000 characters (JP)"}).waitFor();
        await esc();
        await nav(1);
        await hero.filter({hasText:"12.5%"}).waitFor();
        assert.equal(await hero.locator(".th-est-badge").count(),0);
        await nav(4);
        assert.match(await el(".th-analytics-progress-left").innerText(), /100,000/);
        await el(".th-mode-select").selectOption("chinese_chars_only");
        await nav(1);
        await hero.filter({hasText:"Unique Chars"}).waitFor();
        await p.evaluate(() => window.hookState({unique_chars_read:14000}));
        await hero.filter({hasText:"14,000"}).waitFor();
        for (const vp of [{ width:940, height:640 }, { width:1120, height:780 }]) {
          await p.setViewportSize(vp);
          for (const [lang, t] of Object.entries(locales)) {
            const label = [theme, lang, vp.width].join(" ");
            const verifyRates = async (selector, plain, full) => {
              const rows = el(selector).locator(".reading-rates > span");
              await rows.nth(1).filter({hasText:t["With symbols"]}).waitFor();
              assert.deepEqual(await rows.allTextContents(), [
                t["No symbols"] + " " + plain + " " + t["chars/hr"],
                t["With symbols"] + " " + full + " " + t["chars/hr"],
              ], label);
              await verifyLayout(selector, label);
            };
            await nav(5);
            await el("select:has(option[value=en])").first().selectOption(lang);
            await nav(4);
            const height = await verifyCards(t, label, ["16,000", "19,000", "14,000", "17,000"]);
            await save("rates-" + theme + "-" + lang + "-" + vp.width);
            await p.evaluate(() => window.hookState({
              session_speed_cph:null, session_speed_with_punct_cph:null, overall_speed_with_punct_cph:null,
            }));
            assert.equal(await verifyCards(t, label, ["—", "—", "14,000", "—"]), height, label);
            await p.evaluate(() => window.hookState({
              session_speed_cph:16000, session_speed_with_punct_cph:19000, overall_speed_with_punct_cph:17000,
            }));
            await verifyCards(t, label, ["16,000", "19,000", "14,000", "17,000"]);
            await nav(2);
            await el(".stats-game").filter({hasText:"Alpha"}).click();
            await verifyRates(".stats-rates", "16,000","19,000");
            await nav(0);
            await el(".library-table tbody tr").first().dblclick();
            await el(".wordcount-language").selectOption("zh_cn");
            await verifyRates(".wordcount-rates", "40,000","48,000");
            await esc();
            await nav(1);
            await verifyRates(".detection-reading", "16,000","19,000");
          }
        }
        await p.setViewportSize({width:940,height:640});
        await p.evaluate(() => window.hookState({}, false));
        await hero.waitFor({state:"detached"});
        await check(theme);
      }
      console.log("PASS reading speed layout and unavailable rates (4 themes × 3 locales × 2 sizes), gating, scans and estimates");
      return;
    }
    if (process.env.HYGGER_CLOCK_TEST) {
      // One sample, then no Rust events. A component setInterval restarted by
      // each snapshot would drift or freeze under the burst below.
      const send = (status, seconds, sequence, enabled = true, revision = 0) =>
        p.evaluate(({status, seconds, sequence, enabled, revision}) => {
          const now = Date.now() / 1000;
          const game = {title:"Alpha", original:"Alpha", exe:"C:\\Fixture\\Alpha.exe", vndb_id:"v1"};
          window.emit("engine://state", {
            sequence, status, game, sampled_at:now, status_since:now,
            session_seconds:seconds, total_seconds:10 + seconds, pending_seconds:seconds,
            stats_revision:revision, record_time:enabled, presence_enabled:true,
            clock_running:enabled && status === "Reading",
            preview:{title:"Alpha",status,start:status === "Reading" ? Math.floor(now-seconds) : null},
          });
        }, {status, seconds, sequence, enabled, revision});
      const expectText = async (selector, text) => p.waitForFunction(
        ([sel, part]) => document.querySelector(sel)?.textContent.includes(part), [selector, text]);
      await nav(1);
      await send("Reading", 2.5, 10);
      await expectText(".pv-timer-row", "0:03");
      await expectText(".detection-info-col", "13s");
      await expectText(".status-bar", "Session 3s");
      await send("Paused", 3.4, 11);
      await send("Reading", 20, 9);
      await expectText(".pv-timer-row", "0:01");
      assert.match(await el(".status-bar").innerText(), /Paused.*Session 3s.*Total 13s/);
      await send("Idle", 3.4, 12);
      await expectText(".pv-timer-row", "0:00");
      const statsReads = () => p.evaluate(() => window.calls.filter(([cmd]) => cmd.startsWith("stats_")).length);
      const beforeIdle = await statsReads();
      await p.waitForTimeout(2100);
      assert.equal(await statsReads(), beforeIdle, "no idle statistics reads");
      await send("Reading", 3.4, 13, false);
      await p.waitForTimeout(1050);
      assert.equal(await el(".pv-timer-row").count(), 0);
      assert.match(await el(".status-bar").innerText(), /Session 3s.*Total 13s/);
      await nav(0);
      await send("Reading", 3.5, 14);
      await expectText(".library-table tbody tr", "14s");
      await nav(2);
      await send("Reading", 4.2, 15);
      await expectText(".kpi0", "1m 04s");
      const reads = (await calls("stats_total_cmd")).length;
      await expectText(".kpi0", "1m 06s");
      assert.equal((await calls("stats_total_cmd")).length, reads);
      await send("Paused", 6.2, 16, true, 1);
      await p.waitForFunction(n => window.calls.filter(([cmd]) => cmd === "stats_total_cmd").length > n, reads);
      await nav(1);
      const ticks = await p.evaluate(async () => {
        const result = [];
        const start = performance.now();
        const bar = document.querySelector(".status-bar");
        const observer = new MutationObserver(() => {
          const second = Number(bar.textContent.match(/Session\s+(\d+)s/)?.[1]);
          if (!Number.isFinite(second) || result.at(-1)?.second === second) return;
          result.push({second, ms: Math.round(performance.now() - start)});
        });
        observer.observe(bar, {characterData:true, subtree:true, childList:true});
        let sequence = 20;
        const publish = () => {
          const age = (performance.now() - start) / 1000;
          const now = Date.now() / 1000;
          window.emit("engine://state", {
            sequence: sequence++, status:"Reading", sampled_at:now, status_since:now-age,
            session_seconds:age, total_seconds:10+age, pending_seconds:age, stats_revision:1,
            record_time:true, presence_enabled:true, clock_running:true,
            game:{title:"Alpha", original:"Alpha", exe:"C:\\Fixture\\Alpha.exe", vndb_id:"v1"},
            preview:{title:"Alpha",status:"Reading",start:Math.floor(now-age)},
          });
        };
        publish();
        const timer = setInterval(publish, 125);
        await new Promise(resolve => setTimeout(resolve, 2500));
        clearInterval(timer);
        // Stop events halfway through. The local clock must continue on its own.
        await new Promise(resolve => setTimeout(resolve, 2750));
        observer.disconnect();
        return result;
      });
      console.log("Status clock changes", JSON.stringify(ticks));
      assert.deepEqual(ticks.map(t => t.second), [0, 1, 2, 3, 4, 5]);
      await expectText(".pv-timer-row", "0:05");
      await expectText(".detection-info-col", "15s");
      assert.equal(errors.length, 0, errors.join("\n"));
      console.log("PASS live timers, out-of-order reply, pause, idle, recording off, library, stats and commit invalidation");
      return;
    }
    if (benchmark) {
      // Time synthetic click through React's DOM commit, then the next frame callback.
      // This excludes pixel presentation and native database/IPC latency.
      for (let i = 1; i <= 5; i++) await nav(i % 5);
      await p.waitForTimeout(350);
      const samples = await p.evaluate(async (rapid) => {
        const buttons = [...document.querySelectorAll(".btn-nav")];
        const panels = [...document.querySelectorAll(".page-panel")];
        const frame = () => new Promise(resolve => requestAnimationFrame(() => resolve(performance.now())));
        const records = [];
        // Four step sizes cover all 20 directed pairs, starting and ending at Library.
        let from = 0;
        for (let i = 0; i < (rapid ? 155 : 160); i++) {
          const tab = (from + 1 + (rapid ? 0 : Math.floor(i / 5) % 4)) % 5;
          if (!rapid) await new Promise(resolve => setTimeout(resolve, 80));
          await frame();
          const start = performance.now();
          buttons[tab].click();
          await Promise.resolve();
          if (panels[tab].dataset.active !== "true") throw Error("Tab did not commit");
          const commit = performance.now() - start;
          const next = (await frame()) - start;
          if (!rapid || i >= 5) records.push({from, tab, commit, next});
          from = tab;
        }
        return records;
      }, process.env.HYGGER_RAPID === "1");
      assert.equal(errors.length, 0, errors.join("\n"));
      fs.writeFileSync(benchmark, JSON.stringify({version:browser.version(), samples}));
      console.log("PASS", samples.length, "warm tab switches on 160 games");
      return;
    }
    await save("library");
    await el(".library-table tbody tr").first().click({button: "right"});
    await el(".context-menu").getByText("Change cover…", {exact: true}).click();
    await click("Choose local image…");
    await click("Apply cover");
    await el('.cover-upload-status[data-phase="fallback"]').waitFor();
    assert.match(await el(".cover-upload-status").innerText(), /VNDB cover/);
    const savedCover = async () => (await calls("save_games_cmd")).at(-1).games
      .find((g) => g.image === "C:\\Fixture\\full.png");
    assert.equal((await savedCover()).custom_cover_url, "");
    assert.match((await savedCover()).vndb_image, /^https:\/\/example\.invalid\/\d+$/);
    await click("Retry upload");
    await el(".cover-crop-layout").waitFor({state: "detached"});
    assert.equal((await savedCover()).custom_cover_url, "https://example.invalid/verified.png");
    assert.equal((await calls("save_custom_cover_file_cmd")).length, 1);
    const crops = await calls("upload_custom_cover_bytes_cmd");
    assert.equal(crops.length, 2);
    for (const header of crops) {
      const png = Buffer.from(header);
      assert.equal(png.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
      assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [600, 600]);
    }
    console.log("PASS cover fallback, full local image, 600x600 PNG and retry");
    await nav(1);
    await check("Detection");
    await save("detection");
    assert.ok(!(await el(".status-bar").innerText()).includes("Detection error"));
    await nav(2);
    await el(".stats-game").first().waitFor();
    await save("stats");
    await nav(3);
    await el(".shot-folder").first().waitFor();
    await save("shots");
    await nav(5);
    await fontPicker.locator("optgroup").first().waitFor({state: "attached"});
    assert.equal((await calls("list_system_fonts_cmd")).length, 1);
    assert.equal(await fontPicker.inputValue(), "");
    assert.equal(await applyAll.isDisabled(), true);
    assert.deepEqual(await fontPicker.locator("optgroup").evaluateAll((groups) =>
      groups.map((group) => [group.label, ...Array.from(group.children, (o) => o.value)])), [
      ["Recommended CJK", "Yu Gothic UI", "Meiryo UI"],
      ["All installed fonts", "Arial", "Fixture Sans", "Meiryo UI", "Yu Gothic UI"],
    ]);
    assert.equal(await appFont(), stacks.en);
    assert.match(await preview.innerText(), /終のステラ.*繁體中文.*简体中文.*Reading 12,345/);
    await fontPicker.selectOption("Fixture Sans");
    const cjkOnly = stacks.en.replace('"Segoe UI"', '"Segoe UI", "Fixture Sans"');
    const full = '"Fixture Sans", ' + stacks.en;
    assert.equal(await computedFont(preview), cjkOnly);
    assert.equal(await appFont(), stacks.en);
    await saveSettings();
    assert.equal(await appFont(), cjkOnly);
    assert.equal((await calls("save_config_cmd")).at(-1).config.ui.font_apply_all, false);
    await applyAll.check();
    assert.equal(await computedFont(preview), full);
    assert.equal(await appFont(), cjkOnly);
    await saveSettings();
    assert.equal(await appFont(), full);
    assert.equal(await computedFont(el("body")), full);
    const fontEvents = (await calls("plugin:event|emit")).filter((args) => args.event === "config://font");
    assert.equal(fontEvents.at(-1).payload, full);
    const savedUI = (await calls("save_config_cmd")).at(-1).config.ui;
    assert.equal(savedUI.font_family, "Fixture Sans");
    assert.equal(savedUI.font_apply_all, true);
    await applyAll.uncheck();
    await fontPicker.selectOption("");
    await saveSettings();
    assert.equal(await appFont(), stacks.en);
    console.log("PASS lazy font picker, CJK and full UI drafts, persistence and Auto reset");
    for (const theme of ["dark", "light", "m3e_dark", "m3e_light"]) {
      await el("select:has(option[value=dark])").first().selectOption(theme);
      for (const lang of Object.keys(locales)) {
        await el("select:has(option[value=en])").first().selectOption(lang);
        await p.waitForFunction(
          (t) => document.querySelector(".btn-nav")?.textContent.includes(t),
          locales[lang].Library || "Library",
        );
        assert.equal(await appFont(), stacks[lang]);
        assert.equal(await computedFont(preview), stacks[lang]);
        for (const mode of ["auto", "cjk", "full"]) {
          if (mode === "cjk") await fontPicker.selectOption("Yu Gothic UI");
          if (mode === "full") {
            await applyAll.check();
            assert.equal(await computedFont(preview), '"Yu Gothic UI", ' + stacks[lang]);
          }
          for (const [width, height] of [[1120, 780], [940, 640]]) {
            await p.setViewportSize({width, height});
            await preview.scrollIntoViewIfNeeded();
            const overflow = await el(".settings-page").evaluate((page) => {
              const nodes = [page, ...page.querySelectorAll(
                ".settings-tab-pane, .settings-scroll-body, .settings-field-group, .settings-font > *, .settings-save-bar"
              )];
              return nodes.filter((n) => n.scrollWidth > n.clientWidth ||
                (!n.matches(".settings-scroll-body") && n.scrollHeight > n.clientHeight))
                .map((n) => [n.className, n.scrollWidth - n.clientWidth, n.scrollHeight - n.clientHeight]);
            });
            assert.deepEqual(overflow, [], [theme, lang, mode, width, height, JSON.stringify(overflow)].join(" "));
          }
        }
        await applyAll.uncheck();
        await fontPicker.selectOption("");
        assert.equal(await appFont(), stacks[lang]);
        for (let i = 0; i < 6; i++) {
          await nav(i);
          await check(theme + lang + " page " + i);
        }
        for (let i = 0; i < 6; i++) {
          await tab(i);
          await check("Settings " + i);
          if (i === 4) {
            const card = el('[data-component="wordcount"]');
            await card.getByText(locales[lang]["Not installed"], {exact:true}).waitFor();
            assert.ok(await card.getByRole("button", {name: locales[lang]["Install now"], exact:true}).isEnabled());
            assert.equal(await el("#tool-settings .update-card").count(), 3);
          }
          if (theme === "m3e_dark" && lang === "en") await save("settings" + i);
          if (i === 1)
            for (let j = 0; j < 5; j++) {
              await el(".settings-subtabs-host .tab").nth(j).click();
              await check("Presence " + j);
              if (theme === "m3e_dark" && lang === "en") await save("presence" + j);
            }
        }
        await tab(0);
      }
      console.log(
        "PASS all six pages, six Settings tabs and five Presence subtabs",
        theme,
        "en zh_TW zh_CN",
      );
    }
    await el("select:has(option[value=en])").first().selectOption("en");
    await nav(2);
    await el(".btn-range").selectOption("7d");
    await el(".bar-slot").nth(6).waitFor();
    assert.equal(await el(".bar-slot").count(), 7);
    await el(".bar-slot").last().hover();
    await el(".chart-tip").waitFor();
    await el(".stats-chart select").selectOption("accent");
    await el(".stats-legend button").first().click();
    await el(".color-preview-chip").waitFor();
    await esc();
    await click("All Sessions…");
    await el(".history-table tbody tr").first().waitFor();
    await click("Next ›");
    await el(".history-table tbody tr").first().waitFor();
    await el(".history .input").fill("Beta");
    await p.waitForTimeout(250);
    const rows = el(".history-table tbody tr");
    assert.equal(await rows.count(), 14);
    await rows.first().click();
    await rows.nth(1).click({ modifiers: ["Control"] });
    await click("Delete selected");
    await click("Delete");
    await p.waitForTimeout(150);
    assert.equal((await calls("stats_delete_sessions_cmd")).at(-1).ids.length, 2);
    await esc();
    await click("All Sessions…");
    await el(".history-table tbody tr").first().waitFor();
    await click("Delete whole range");
    await click("Delete");
    await p.waitForTimeout(80);
    assert.equal((await calls("stats_delete_range_cmd")).length, 1);
    await esc();
    await el(".stats-game").first().dblclick();
    await el(".history-table tbody tr").first().waitFor();
    await click("Delete whole range");
    await click("Delete");
    await p.waitForTimeout(80);
    assert.equal((await calls("stats_delete_range_for_cmd")).at(-1).vndbId, "v1");
    await esc();
    await el(".btn-range").selectOption("90d");
    await p.waitForFunction(() =>
      document.querySelector(".stats-chart .caps").textContent.includes("MONTH"),
    );
    await el(".btn-range").selectOption("30d");
    await p.waitForFunction(() => document.querySelectorAll(".bar-slot").length === 30);
    await click("Share…");
    await el(".share-board canvas").waitFor();
    await save("share");
    for (const [label, width] of [
      ["2-Column", 1040],
      ["Wide Banner", 1120],
      ["Stacked", 880],
    ]) {
      await click(label);
      assert.equal(await el("canvas").getAttribute("width"), String(width));
    }
    await el(".share-work").focus();
    await p.keyboard.press("ArrowRight");
    await p.keyboard.press("Control+z");
    await click("Copy image");
    await click("Save PNG…");
    await click("Export CSV…");
    await p.waitForTimeout(200);
    const sent = await calls("share_export_cmd");
    assert.deepEqual(
      sent.map((x) => x[0]),
      ["copy", "png", "csv"],
    );
    assert.deepEqual(sent[0].slice(2), [137, 80, 78, 71]);
    await esc();
    console.log("PASS range, chart, sessions and share binary payloads");
    await nav(3);
    await el(".shots-head input").fill("Alpha");
    assert.equal(await el(".shot-folder").count(), 1);
    await el(".shot-folder").dblclick();
    await el(".shot-thumb").first().waitFor();
    assert.equal(await el(".shot-thumb").count(), 60);
    await el(".shots-scroll > .btn").click();
    const cards = el(".shot-thumb");
    assert.equal(await cards.count(), 64);
    await cards.first().click();
    await cards.nth(2).click({ modifiers: ["Shift"] });
    await p.keyboard.press("Control+c");
    assert.equal((await calls("screenshot_copy_files_cmd")).at(-1).paths.length, 3);
    await cards.nth(4).click({ button: "right" });
    await el(".context-menu").getByText("Reveal in Explorer", { exact: true }).click();
    assert.equal((await calls("screenshot_reveal_cmd")).length, 1);
    await cards.first().dblclick();
    await click("Next ›");
    await el(".lightbox select").selectOption("2");
    await p.keyboard.press("Delete");
    await esc();
    await el(".lightbox").waitFor();
    await p.keyboard.press("Delete");
    await click("Delete");
    await p.waitForTimeout(100);
    assert.equal((await calls("screenshot_delete_cmd")).length, 1);
    if (await el(".lightbox").count()) await esc();
    await esc();
    await el(".shot-folder").first().waitFor();
    const n = (await calls("screenshot_games_cmd")).length;
    await p.evaluate(() => window.emit("screenshots://changed"));
    await p.waitForTimeout(500);
    assert.ok((await calls("screenshot_games_cmd")).length > n);
    console.log("PASS gallery, selection, clipboard arguments, lightbox, watcher");
    await nav(0);
    await el(".library-search-input").fill("Gamma");
    await p.waitForTimeout(300);
    assert.equal(await el(".library-table tbody tr").count(), 1);
    await el(".library-search-input").fill("");
    await p.waitForTimeout(300);
    await el(".library-table thead tr").click({ button: "right" });
    await el(".context-menu").getByText("Show all columns").waitFor();
    await esc();
    await el(".library-table tbody tr").first().click({ button: "right" });
    await el(".context-menu").getByText("Edit…").waitFor();
    await esc();
    await click("Add game");
    await el(".modal-dialog").last().waitFor();
    await esc();
    await el(".library-table tbody tr").first().dblclick();
    await el(".vndb-list").waitFor();
    await el(".vndb-list select:has(option[value=r1])").selectOption("r1");
    await click("Add");
    await el(".vndb-list textarea").fill("test edited");
    await el(".vndb-list input[type=checkbox]").first().check();
    await click("Save to VNDB");
    await p.waitForTimeout(100);
    assert.equal((await calls("vndb_update_release_status_cmd")).at(-1).status, 2);
    const edit = (await calls("vndb_update_user_entry_cmd")).at(-1);
    assert.deepEqual(edit.labelIds, [1]);
    assert.equal(edit.notes, "test edited");
    await click("Remove from VNDB List");
    await click("Yes");
    assert.equal((await calls("vndb_delete_user_entry_cmd")).length, 1);
    await esc();
    await check("editor");
    console.log("PASS VNDB list and release request");
    await nav(1);
    await el(".detection-toggle-btn").first().click();
    assert.equal((await calls("engine_set_record_time_cmd")).at(-1).enabled,false);
    await el(".detection-toggle-btn").last().click();
    assert.equal((await calls("engine_set_presence_enabled_cmd")).at(-1).enabled,false);
    await nav(5);await tab(0);
    await click("Import 1.x data…");
    await el(".modal-dialog").getByText(/Imported.*games.json/).waitFor();await click("OK");
    await tab(2);
    await el('[data-provider="vndb"]').getByRole("button",{name:"Verify",exact:true}).click();
    assert.equal((await calls("vndb_verify_token_cmd")).length,1);
    await el('[data-provider="bangumi"] input.settings-token-input').fill("sample-bgm-tok");
    await el('[data-provider="bangumi"]').getByRole("button",{name:"Verify",exact:true}).click();
    assert.equal((await calls("bangumi_verify_token_cmd")).length,1);
    await el('[data-provider="bangumi"]').getByRole("button",{name:"How to get a token?",exact:true}).click();
    await el('.token-guide-body[data-provider="bangumi"] a.token-guide-link').click();
    assert.equal((await calls("open_url_cmd")).at(-1).url,"https://next.bgm.tv/demo/access-token/create");
    await esc();
    await tab(3);await el(".settings-launchers-body").getByText("Add…",{exact:true}).click();await el(".context-menu").getByText("Custom command…").click();
    await el(".modal-dialog").last().waitFor();await click("Cancel");
    await tab(4);await el('[data-component="app"]').getByText("Check now").click();await click("Later");await click("Yes");
    assert.equal((await calls("update_config_section_cmd")).at(-1).values.app.skipped_version,"3.0.0");
    await tab(5);await click("Set…");await p.keyboard.press("Control+F9");await p.waitForTimeout(100);
    await el(".modal-dialog").getByRole("button",{name:"Save",exact:true}).click();
    assert.match((await calls("hotkey_set_cmd")).at(-1).spec,/F9/i);
    await click("Test");assert.ok((await calls("screenshot_play_sound_cmd")).length);
    // Regression: custom screenshot folder persistence across Browse, manual edit + sibling toggle + tab switch + Save + reload + ScreenshotsPage + Reset
    const shotInput = el("#shot-folder-input");
    const shotSection = el('[data-section="screenshot-folder"]');
    assert.equal(await shotInput.inputValue(), "");
    assert.equal(await shotInput.getAttribute("placeholder"), "C:\\Users\\Fixture\\Pictures\\HyggerPresence");
    assert.equal(await shotSection.getByRole("button", { name: "Reset", exact: true }).isDisabled(), true);
    await shotSection.getByRole("button", { name: "Browse…", exact: true }).click();
    await p.waitForTimeout(80);
    assert.equal(await shotInput.inputValue(), "C:\\Fixture\\GalgameShelf");
    assert.equal((await calls("save_config_cmd")).at(-1).config.screenshot.path, "C:\\Fixture\\GalgameShelf");
    const customCjkPath = "D:\\VN Shots\\截圖 テスト";
    await p.evaluate(() => sessionStorage.setItem("__hygger_persist_config", "1"));
    await shotInput.fill('  "' + customCjkPath + '"  ');
    // Immediately click sibling Hide cursor checkbox while input is focused (verifies zero blur/sibling race clobber)
    await el(".settings-tab-pane").getByText("Hide cursor when taking screenshots", { exact: true }).click();
    await p.waitForTimeout(80);
    assert.equal(await shotInput.inputValue(), customCjkPath);
    // Switch to another Settings tab before clicking Save and verify custom folder persists intact
    await tab(0);
    await saveSettings();
    await p.waitForTimeout(80);
    const savedShotCfg = (await calls("save_config_cmd")).at(-1).config.screenshot;
    assert.equal(savedShotCfg.path, customCjkPath);
    assert.equal(savedShotCfg.hide_cursor, true);
    // Verify ScreenshotsPage immediately picks up the new folder
    await nav(3);
    await el(".shot-folder").filter({ hasText: "CustomShotGame" }).first().waitFor();
    assert.equal(await el(".shot-folder").first().innerText(), "CustomShotGame\n3 Screenshot(s)");
    // Full page reload simulating app restart: verify custom folder remains displayed (not reverted to default)
    await p.reload();
    await el(".library-table tbody tr").first().waitFor();
    await nav(5);
    await tab(5);
    assert.equal(await el("#shot-folder-input").inputValue(), customCjkPath);
    assert.equal(await el('[data-section="screenshot-folder"]').getByRole("button", { name: "Reset", exact: true }).isDisabled(), false);
    await check("settings screenshots custom folder");
    // Reset back to default and verify input clears cleanly (never snaps back to shotDir)
    await el('[data-section="screenshot-folder"]').getByRole("button", { name: "Reset", exact: true }).click();
    await p.waitForTimeout(80);
    assert.equal(await el("#shot-folder-input").inputValue(), "");
    assert.equal((await calls("save_config_cmd")).at(-1).config.screenshot.path, "");
    await p.evaluate(() => {
      sessionStorage.removeItem("__hygger_persist_config");
      sessionStorage.removeItem("__hygger_test_config");
    });
    await check("settings actions");console.log("PASS detection toggles, import summary, token, launcher, update skip, hotkey, sound and custom screenshot folder requests");
  } catch (e) {
    console.error(errors, await elText(p));
    await save("failure");
    throw e;
  } finally {
    await browser.close();
  }
}
async function elText(p) {
  return (await p.locator("body").innerText()).slice(-430);
}
run().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
