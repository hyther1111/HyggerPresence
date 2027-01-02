## What’s new in 2.4.15

- **Fixed random `0xC0000005` (`ntdll.dll`) crashes after hours of play**:
  - Root-caused via Windows Page Heap to Windows' legacy `DINPUT.DLL` (`DINPUT.DLL+0xFB52` heap over-read/corruption), which was loaded whenever non-XInput controller idle detection polled `winmm.dll!joyGetPosEx` during active game sessions.
  - Completely removed legacy `winmm.dll!joyGetPosEx` polling and replaced it with modern Windows Raw Input (`WM_INPUT` + `hid.dll` HID parsing with deadzone filtering and hot-plug cleanup) alongside `XInputGetState`. Controller idle detection continues working for both Xbox/XInput and HID gamepads (DualSense, DualShock, Switch Pro, etc.) without ever loading `DINPUT.DLL`.

## Windows x64

Download the standalone `HyggerPresence.exe`.

## SHA-256

```text
7B3F0A133866114AB132C177A28B648A8990EE950F47CE8C011BD7E983737796  HyggerPresence.exe
```
