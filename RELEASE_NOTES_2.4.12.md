## What’s new in 2.4.12

- **Text Hook** now keeps longer narration that contains familiar names or short replies, including on WillPlus / AdvHD. The backlog filter requires at least two distinct recent lines of eight or more countable characters each, covering at least 60% of the incoming text without overlap. Hook Log shows the thread, match count and coverage for each suppressed replay.
- **Live preview and history** keep new dialogue when an earlier page load or tab refresh finishes late.
- **Text Hook** keeps the window and tray responsive during bursts from engines such as BGI/Ethornell. Preview and history updates arrive in batches, and the burst limiter no longer discards selected dialogue.
- **Playtime** saves confirmed reading time every 60 seconds while recording. Your session timer and Discord start time continue uninterrupted. Time since the last input stays pending so idle time can still be rolled back.
- **Hang diagnostics** now work with debug logging off. If the window or tracking loop stops responding for 15 seconds, Hygger Presence records a short entry in `crash.log`, at most once per minute.

## Windows x64

Download the standalone `HyggerPresence.exe`.

## SHA-256

```text
5B8259638FC4DA5F3C900D5EE35FF53681189ED752A4F82175CB09ED13D5E956  HyggerPresence.exe
```
