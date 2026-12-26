## What’s new in 2.4.13

- **Fixed custom Screenshot folder not saving reliably (`Settings → Screenshots`)**:
  - Custom screenshot folders selected via **Browse…**, typed, or pasted (including paths with spaces, Unicode/CJK characters, or quotes from Windows Explorer **Copy as path**) now persist reliably to `config.json` across restarts and tab switches.
  - Removed the effect that snapped an empty Screenshot folder field back to the default `Pictures\HyggerPresence` path, displayed the default folder cleanly as a placeholder, and added a **Reset** button to return to the default folder at any time.
  - Eliminated stale-config race conditions between typing a folder path and clicking **Save**, **Open folder**, or toggling sibling Screenshot options (**Trim black bars**, **Copy to clipboard**, **Hide cursor**, **Hotkey**, **Sound**), as well as premature hydration on partial startup config events.
  - Changing the Screenshot folder now takes effect immediately without restarting: new captures save to the new directory, the live filesystem watcher retargets cleanly without leaking old watches, and the **Screenshots** gallery refreshes right away.

## Windows x64

Download the standalone `HyggerPresence.exe`.

## SHA-256

```text
2BACF5CEE5919CDA5A400D1509A7DEB66D519CC43C44230CF157029309761B88  HyggerPresence.exe
```
