## What’s new in 2.4.8

- **Full LunaTranslator HOOK Parity — Multi-Thread Capture & Host Settings (Step 1):**
  - Multi-thread checkbox selection with hex `ctx` / `ctx2` and `Embed` badges, one-click **Select all with same hookcode**, and **Auto-select new contexts matching saved hookcodes**.
  - ASLR-resilient `SavedThreadMatcher` persistence, per-thread isolated debounce buffers (no cross-thread chunk interleaving), and multiple remembered custom hook codes (`H/B`, `E`, `R`, `:JIT:`) per game with seamless migration of `v2.4.7` profiles.
  - Collapsible **Advanced HOOK Settings** (collapsed by default) exposing all 7 LunaTranslator host settings — **Codepage** (presets + custom numeric), **Flush delay**, **Max buffer size**, **Max cache length**, **Max output length** (enforced after cleanup/dedup with pre-cleanup OOM protection), cancellable **Inject delay**, and **Win32 generic hooks** (`Luna_InsertPCHooks`) — with global defaults, per-game overrides, and **Reset to Global Defaults**.
- **Full LunaTranslator Text-Processing Filter Chain (Step 2):**
  - Ordered, toggleable pure-Rust pipeline with all **5 HOOK deduplicators** (`dedup_char_repeat` Auto + `2×–10×` preserving `v2.4.6` `EmbedKrkrZ` jitter collapsing & false-positive guards, `dedup_line_repeat`, `dedup_sentence_repeat`, `dedup_suffix_shrink`, `dedup_prefix_grow`) and all **13 general text filters** (`filter_line_breaks` with optional non-CJK space replacement, `remove_spaces`, `filter_control_chars`, `filter_non_shift_jis`, `strip_ruby_braces`, `strip_html_tags`, `unicode_normalize` NFKC, `extract_brackets_only`, `filter_ascii_punct`, `filter_digits`, `filter_latin_letters`, `truncate_lines`, and `string_replace` with literal, escape, and linear-time regex + live UI validation).
  - Collapsible **Text Processing Filter Chain** UI (collapsed by default) with Move Up / Move Down reordering, **Reset Default Order**, inline parameter editors, seamless sync with the quick top cleanup toggles, and per-game override support.
- **Full i18n Parity:** Complete `en`, `zh_TW`, and `zh_CN` translations across all new HOOK settings and text filters (1,231 keys per locale).

## Windows x64

Download and run the standalone `HyggerPresence.exe`.

## SHA-256

```text
F54782E1D7684B09875FEE3A109717C72740724DBBEE176038494212ED877BF1  HyggerPresence.exe
```
