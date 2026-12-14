# Hygger Presence 2.4.4

**Full native Rust + Tauri v2 standalone Windows rewrite with 100% data compatibility, a 1:1 Discord cover cropper, and improved multi-platform ratings.**

> **Heads up:** Because this is a complete from-scratch rewrite in Rust + Tauri v2, **this version might have tons of bugs**. Backing up your `%APPDATA%\HyggerPresence` folder before upgrading is recommended, and please report any issues you run into!

## What's New
- **Native Rust + Tauri v2 Standalone App:**
  - Complete rewrite from Python/PySide6 to Rust + Tauri v2 + React/TypeScript while preserving full compatibility with existing `%APPDATA%\HyggerPresence` data (`games.json`, `config.json`, `stats.db`, covers, and thumbnails).
  - Significantly smaller single-file executable, faster startup, and lower idle RAM usage.
  - Full feature parity across automatic game detection, Vita3K / Ryujinx / Eden emulator tracking, Discord Rich Presence, VNDB sync & inline list management, Statistics & Share Canvas, Screenshots, Launchers, Themes (Dark, Light, Material 3 Expressive), and EN / 繁體中文 / 简体中文 localization.
- **Uncropped App Cover + 1:1 Discord Cover Cropper:**
  - Displays full uncropped covers in the Library while letting you frame a dedicated 1:1 crop for Discord Rich Presence with side-by-side preview.
- **Improved Multi-Platform Ratings:**
  - Better Bangumi native-title matching and automatic self-healing for mismatched cached subject IDs, plus WebView2-assisted ErogameScape fallback.
