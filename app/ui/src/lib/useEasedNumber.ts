// Eased display numbers (P0 instant feedback): speeds arrive in ≤10 Hz
// snapshots; rendering each raw value makes the number jump. This hook
// glides the displayed value toward the latest target with an exponential
// ease (~180 ms to settle), so motion reads smooth without hiding the
// real value for long. Reduced/off motion and null targets snap.
import { useEffect, useRef, useState } from "react";

function motionOff(): boolean {
  if (typeof document === "undefined") return true;
  const pref = document.documentElement.dataset["motion"];
  if (pref === "off" || pref === "reduced") return true;
  return typeof window !== "undefined"
    && Boolean(window.matchMedia?.("(prefers-reduced-motion: reduce)").matches);
}

export function useEasedNumber(target: number | null): number | null {
  const [shown, setShown] = useState<number | null>(target);
  const shownRef = useRef<number | null>(target);
  const rafRef = useRef<number | undefined>(undefined);

  useEffect(() => {
    if (target === null || motionOff()) {
      if (rafRef.current !== undefined) cancelAnimationFrame(rafRef.current);
      shownRef.current = target;
      setShown(target);
      return;
    }
    if (shownRef.current === null) {
      shownRef.current = target;
      setShown(target);
      return;
    }
    let last = performance.now();
    const tick = (now: number) => {
      const dt = Math.min(100, now - last);
      last = now;
      const cur = shownRef.current ?? target;
      // Exponential approach: ~63% of the gap every 90 ms.
      const next = cur + (target - cur) * (1 - Math.exp(-dt / 90));
      if (Math.abs(target - next) <= Math.max(1, Math.abs(target) * 0.005)) {
        shownRef.current = target;
        setShown(target);
        return;
      }
      shownRef.current = next;
      setShown(next);
      rafRef.current = requestAnimationFrame(tick);
    };
    rafRef.current = requestAnimationFrame(tick);
    return () => {
      if (rafRef.current !== undefined) cancelAnimationFrame(rafRef.current);
    };
  }, [target]);

  return shown;
}
