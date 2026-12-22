import "./lib/css";
import "./i18n";
import { BackendRequired } from "./components/BackendRequired";
import { StrictMode, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { Button } from "./components/Button";
import { LogoMark } from "./components/Logo";
import { getTransport, isTauriRuntime } from "./lib/transport";
import type { StartupState } from "./lib/types";

const STEP_LABELS: Record<string, string> = {
  database: "Preparing your data",
  restore: "Restoring downloads",
  manifests: "Browser connection",
  api: "Starting services",
  ready: "Ready",
};
const STEP_ORDER = ["database", "restore", "manifests", "api", "ready"];

function Splash() {
  const [state, setState] = useState<StartupState | null>(null);
  const [version, setVersion] = useState("");
  const [startupIssue, setStartupIssue] = useState<string | null>(null);
  const [issueStreak, setIssueStreak] = useState(0);
  const finished = useRef(false);
  const lastIssue = useRef<string | null>(null);

  // A single transient failure (a busy database, a slow first snapshot)
  // must not flash a red error before the app opens: keep the normal
  // progress UI with a muted "Retrying…" line instead, and only escalate
  // once the SAME failure has repeated (≈3 s). The backend's own
  // `state.error` is authoritative and still shows immediately.
  const noteIssue = (msg: string) => {
    setStartupIssue(msg);
    setIssueStreak((n) => (lastIssue.current === msg ? n + 1 : 1));
    lastIssue.current = msg;
  };
  const clearIssue = () => {
    lastIssue.current = null;
    setIssueStreak(0);
    setStartupIssue(null);
  };

  useEffect(() => {
    const t = getTransport();
    t.appInfo().then((i) => setVersion(i.version)).catch(() => undefined);
    let cancelled = false;
    let timer = 0;
    const poll = async () => {
      let delay = 120;
      try {
        const st = await t.getStartupState();
        if (cancelled) return;
        setState(st);
        if (st.ready && !finished.current) {
          try {
            // Read real download data before asking the shell to reveal the
            // main window. The main UI performs its own initial read as well.
            await t.getSnapshot(null);
          } catch {
            if (!cancelled) setStartupIssue("Download data is unavailable. Retrying…");
            delay = 1000;
            if (!cancelled) timer = window.setTimeout(poll, delay);
            return;
          }
          if (cancelled) return;
          setStartupIssue(null);
          finished.current = true;
          try {
            await t.finishStartup();
            return;
          } catch {
            finished.current = false;
            if (!cancelled) setStartupIssue("Could not finish opening Getrix. Retrying…");
            delay = 1000;
          }
        } else {
          setStartupIssue(null);
        }
      } catch {
        if (!cancelled) setStartupIssue("Startup status is unavailable. Retrying…");
        delay = 1000;
      }
      if (!cancelled) timer = window.setTimeout(poll, delay);
    };
    void poll();
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, []);

  const done = state?.stepsDone ?? [];
  const progress = done.length / STEP_ORDER.length;
  const error = state?.error ?? (issueStreak >= 3 ? startupIssue : null);
  const lastLabel = done.length ? STEP_LABELS[done[done.length - 1] ?? ""] : undefined;
  const interruptedNote =
    state && done.includes("restore") && state.interrupted > 0
      ? `${state.interrupted} download${state.interrupted === 1 ? " was" : "s were"} active before startup`
      : undefined;

  return (
    <main className="splash">
      <div className="splash-logo"><LogoMark size={56} /></div>
      <div className="splash-word">Getrix</div>
      <div className="splash-tag">Downloads, at instrument precision.</div>
      <div className="splash-pineapple">🍍 Made in Love with Pineapple</div>

      {error ? (
        <>
          <p className="splash-error" role="alert">{error}</p>
          <div className="splash-actions">
            <Button onClick={() => void getTransport().quitApp()}>Quit</Button>
          </div>
        </>
      ) : (
        <>
          <div className="splash-bar" aria-hidden="true">
            <div className="splash-bar-fill" style={{ transform: `scaleX(${progress})` }} />
          </div>
          <div className="splash-status" role="status">
            {interruptedNote ?? startupIssue ?? (lastLabel ? `${lastLabel}…` : "Starting…")}
          </div>
          <div className="splash-steps" aria-hidden="true">
            {STEP_ORDER.map((s) => (
              <span key={s} className={done.includes(s) ? "done" : undefined}>
                {done.includes(s) ? "✓ " : "- "}{STEP_LABELS[s]}
              </span>
            ))}
          </div>
          {state?.safeMode ? <span className="splash-safe">Safe mode: interrupted downloads are not automatically requeued; queued downloads may still start</span> : null}
        </>
      )}

      <div className="splash-version">{version ? `v${version}` : ""}</div>
    </main>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {isTauriRuntime() ? <Splash /> : <BackendRequired />}
  </StrictMode>,
);
