import { createContext, useContext, useEffect, useMemo, useReducer, type ReactNode } from "react";
import type { EngineStateSnapshot } from "../types";

const stopped = { session: 0, total: 0, pending: 0, preview: null as number | null };
const Live = createContext(stopped);
const Inactive = createContext(stopped);

/** Only the visible timer consumers subscribe. Rust owns recorded time. */
export function usePlayback(active = true) {
  return useContext(active ? Live : Inactive);
}

export function PlaybackClock({ engine, children }: {
  engine: EngineStateSnapshot | null;
  children: ReactNode;
}) {
  const [, wake] = useReducer((n: number) => n + 1, 0);
  // Account for IPC delivery once. Subsequent ticks use monotonic elapsed
  // time, so a delayed callback catches up without counting timer firings.
  const origin = useMemo(() => {
    const delay = engine?.sampled_at ? Math.max(0, Date.now() - engine.sampled_at * 1000) : 0;
    return performance.now() - delay;
  }, [engine]);
  const age = Math.max(0, (performance.now() - origin) / 1000);
  const counting = Boolean(engine?.record_time && !engine?.time_suppressed_finished);
  const running = Boolean(engine?.clock_running && counting && engine?.game);
  const elapsed = running ? age : 0;
  const session = Math.max(0, (engine?.session_seconds ?? 0) + elapsed);
  const total = Math.max(session, (engine?.total_seconds ?? 0) + elapsed);
  const pending = Math.max(0, (engine?.pending_seconds ?? 0) + elapsed);
  const paused = Boolean(counting && engine?.game && engine?.preview &&
    (engine.status === "Paused" || engine.status === "Idle"));
  const pauseTime = paused && engine ? Math.max(0, engine.sampled_at - engine.status_since + age) : 0;
  const preview = paused ? Math.floor(pauseTime) :
    counting && engine?.preview?.start ? Math.floor(session) : null;
  const displaySession = Math.floor(session);
  const displayTotal = Math.max(displaySession, Math.floor(total));
  const displayPending = Math.floor(pending);
  const value = useMemo(() => ({
    session: displaySession, total: displayTotal, pending: displayPending, preview,
  }), [displaySession, displayTotal, displayPending, preview]);

  // Schedule only the next visible second boundary. Sampling after waking
  // also corrects a throttled WebView immediately when restored from tray.
  const remaining = (seconds: number) => 1 - (seconds % 1);
  const wait = running ? Math.min(remaining(session), remaining(total), remaining(pending))
    : paused ? remaining(pauseTime) : 0;
  const deadline = performance.now() + wait * 1000;
  useEffect(() => {
    if (!wait) return;
    const resume = () => { if (!document.hidden) wake(); };
    document.addEventListener("visibilitychange", resume);
    const id = window.setTimeout(wake, Math.max(1, Math.ceil(deadline - performance.now())));
    return () => {
      clearTimeout(id);
      document.removeEventListener("visibilitychange", resume);
    };
  }, [deadline, wait]);
  return <Live.Provider value={value}>{children}</Live.Provider>;
}
