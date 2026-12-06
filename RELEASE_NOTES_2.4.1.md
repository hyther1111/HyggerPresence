# Hygger Presence 2.4.1

**Zero-false-positive console emulator support (Vita3K & Ryujinx / Ryubing), controller-aware idle detection, non-blocking Add Game fetching, and snappier focus switching.**

## Highlights

### Console Emulator Support (Vita3K & Ryujinx / Ryubing)
Track playtime and Discord Rich Presence for console visual novels without false detections on emulator menus:
- **Vita3K (PS Vita):** Matches strictly by the exact 9-character PS Vita Title ID (e.g. `PCSG00181`) in visible running game windows. Menu and loading screens are ignored, focusing Vita3K's main/settings window cleanly pauses the timer, and **Start** launches `Vita3K.exe -r <TitleID>` directly.
- **Ryujinx / Ryubing (Nintendo Switch):** Matches strictly by the exact 16-character Switch Title ID (e.g. `0100CA7025EB0000`) using an ultra-lightweight (~0.03 ms) incremental log reader that tracks game launch, `Action → Pause` / `Resume`, and `Action → Stop Emulation` with ~0% idle CPU usage.
- **Emulator Dropdown & Detect Button:** Pick **Emulator** (`None (PC game)`, `Vita3K (PS Vita)`, or `Ryujinx (Nintendo Switch)`) in **Add game** or **Game Details**, then click **Detect running…** while a game is running to auto-fill the `.exe`, Title ID, and VNDB search query.
- **Zero False Positives:** No bare-exe fallback when an emulator is sitting at the game list, and closing a game clears to *Waiting for a game…* within ~1 second.

### Controller-Aware Idle Detection
- Playing with a gamepad no longer falsely triggers **Idle**: Hygger Presence now polls **XInput** controllers (tracking packet counters so even brief button taps register) with a low-overhead **DirectInput/HID** (`winmm`) fallback.

### Responsiveness & Quality of Life
- **Non-blocking Add Game:** Clicking **Add** now fetches VNDB/Bangumi/ErogameScape metadata & ratings in the background without freezing the dialog (with live status text and a working **Cancel** button).
- **Instant Left-Click Focus Switching:** Fixed a delay where left-clicking directly onto Hygger Presence's own window waited up to 1 second to flip `Reading → Paused` (now just as instant as Alt-Tabbing).
- **Full Translations:** Updated English, Traditional Chinese (`繁體中文`), and Simplified Chinese (`简体中文`) locales.
