import { useEffect, useRef } from "react";

/** Run a callback on an interval without resetting the timer on every render. */
export function usePolling(callback: () => void | Promise<void>, intervalMs: number, enabled = true) {
  const saved = useRef(callback);
  saved.current = callback;

  useEffect(() => {
    if (!enabled || intervalMs <= 0) return;
    const tick = () => {
      if (document.visibilityState === "visible") void saved.current();
    };
    const timer = window.setInterval(tick, intervalMs);
    return () => window.clearInterval(timer);
  }, [enabled, intervalMs]);
}
