import { useEffect, useState } from "react";

/** A shared timestamp per render; avoid reading the wall clock in render or memo callbacks. */
export function useClock(periodMs = 15_000): number {
  const [now, setNow] = useState(0);
  useEffect(() => {
    const tick = () => setNow(Date.now());
    tick();
    const timer = window.setInterval(tick, periodMs);
    return () => window.clearInterval(timer);
  }, [periodMs]);
  return now;
}
