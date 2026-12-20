// Proper empty state (P0): when the download list is genuinely empty the
// user gets a working starting point — a drop zone for links/.torrent
// files, one-tap Paste link, live browser-extension connection status,
// and recent downloads from history — instead of a bare message. Every
// async read here has a timeout and an honest unavailable state with
// Retry: no skeleton-forever, no silent waits.
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { formatBytes } from "../lib/format";
import { plainError } from "../lib/plainError";
import { useStore } from "../lib/store";
import { getTransport } from "../lib/transport";
import type { BrowserStatus } from "../lib/types";
import { Button } from "./Button";
import { DownloadIcon, LinkIcon } from "./icons";

interface RecentItem {
  url: string;
  filename: string;
  size: number | null;
  completed_at: number;
}

type Load<T> =
  | { kind: "loading" }
  | { kind: "ready"; value: T }
  | { kind: "unavailable"; message: string };

const LOAD_TIMEOUT_MS = 4000;

function withTimeout<T>(p: Promise<T>): Promise<T> {
  return Promise.race([
    p,
    new Promise<never>((_, reject) =>
      window.setTimeout(
        () => reject({ code: "timeout", message: "This is taking longer than expected." }),
        LOAD_TIMEOUT_MS,
      ),
    ),
  ]);
}

function ageText(secs: number): string {
  if (secs < 60) return `${secs}s ago`;
  if (secs < 3600) return `${Math.round(secs / 60)}m ago`;
  return `${Math.round(secs / 3600)}h ago`;
}

export function EmptyState() {
  const openAdd = useStore((s) => s.openAdd);
  const setView = useStore((s) => s.setView);
  const [dragOver, setDragOver] = useState(false);
  const [pasting, setPasting] = useState(false);
  const [ext, setExt] = useState<Load<BrowserStatus>>({ kind: "loading" });
  const [recent, setRecent] = useState<Load<RecentItem[]>>({ kind: "loading" });
  const seq = useRef(0);

  const loadExt = useCallback(async (silent = false) => {
    const mine = ++seq.current;
    if (!silent) setExt({ kind: "loading" });
    try {
      const status = await withTimeout(getTransport().browserStatus());
      if (seq.current === mine) setExt({ kind: "ready", value: status });
    } catch (e) {
      if (seq.current === mine && !silent) {
        setExt({ kind: "unavailable", message: plainError(e).title });
      }
    }
  }, []);

  const loadRecent = useCallback(async () => {
    setRecent({ kind: "loading" });
    try {
      const res = await withTimeout(
        getTransport().command<{ items: RecentItem[] }>("history_search", { q: "", limit: 5 }),
      );
      setRecent({ kind: "ready", value: Array.isArray(res?.items) ? res.items : [] });
    } catch (e) {
      setRecent({ kind: "unavailable", message: plainError(e).title });
    }
  }, []);

  useEffect(() => {
    void loadExt();
    void loadRecent();
    // Live extension status while the empty state is on screen (the
    // heartbeat goes stale as MV3 backgrounds sleep).
    const id = window.setInterval(() => void loadExt(true), 5000);
    return () => {
      window.clearInterval(id);
      ++seq.current;
    };
  }, [loadExt, loadRecent]);

  const pasteLink = async () => {
    if (pasting) return;
    setPasting(true);
    try {
      const text = (await navigator.clipboard.readText()).trim();
      if (/https?:\/\/|magnet:/i.test(text)) {
        // Review-first: the add dialog shows the exact link before
        // anything is fetched.
        openAdd(text, { deferProbe: true });
      } else {
        toast.info("No link on your clipboard", {
          description: "Copy a download link in your browser, then paste it here.",
        });
        openAdd();
      }
    } catch {
      // Clipboard read can be denied by the OS/webview; fall back to the
      // manual paste path instead of failing silently.
      toast.info("Couldn't read your clipboard", {
        description: "Paste the link with Ctrl+V in the box that just opened.",
      });
      openAdd();
    } finally {
      setPasting(false);
    }
  };

  const extStatus = ext.kind === "ready" ? ext.value.extension : undefined;
  const extLine =
    ext.kind === "loading"
      ? "Checking browser extension…"
      : ext.kind === "unavailable"
        ? "Extension status unavailable"
        : extStatus?.connected
          ? "Browser extension connected"
          : extStatus?.last_seen_secs != null
            ? `Browser extension last seen ${ageText(extStatus.last_seen_secs)}`
            : "Browser extension not seen yet";

  return (
    <div className="empty-state empty-state--p0">
      <div
        className={`drop-zone ${dragOver ? "is-over" : ""}`}
        role="region"
        aria-label="Drop links or torrent files here"
        onDragEnter={(e) => { e.preventDefault(); setDragOver(true); }}
        onDragOver={(e) => { e.preventDefault(); setDragOver(true); }}
        onDragLeave={() => setDragOver(false)}
        onDrop={() => setDragOver(false)}
      >
        <DownloadIcon width={28} height={28} />
        <div className="es-title">Drop a link or .torrent file here</div>
        <p className="es-text">
          Or paste a link — downloads split across parallel connections and
          resume after interruptions.
        </p>
        <div className="es-actions">
          <Button variant="primary" loading={pasting} onClick={() => void pasteLink()}>
            <LinkIcon width={16} height={16} /> Paste link
          </Button>
          <Button onClick={() => openAdd()}>Add download</Button>
        </div>
      </div>

      <div className="es-ext" role="status">
        <span className={`status-pill ${extStatus?.connected ? "is-ok" : ""}`}>{extLine}</span>
        {ext.kind === "unavailable" ? (
          <Button size="sm" variant="ghost" onClick={() => void loadExt()}>Retry</Button>
        ) : (
          <Button size="sm" variant="ghost" onClick={() => setView("settings", "browsers")}>
            {extStatus?.connected ? "Browser settings" : "Install extension"}
          </Button>
        )}
      </div>

      <div className="es-recent">
        <div className="es-recent-head">
          <span>Recent downloads</span>
          {recent.kind === "ready" && recent.value.length > 0 ? (
            <Button size="sm" variant="ghost" onClick={() => setView("history")}>View history</Button>
          ) : null}
        </div>
        {recent.kind === "loading" ? (
          <p className="muted-note" role="status">Loading recent downloads…</p>
        ) : recent.kind === "unavailable" ? (
          <p className="muted-note" role="alert">
            Recent downloads unavailable ({recent.message}).{" "}
            <Button size="sm" variant="ghost" onClick={() => void loadRecent()}>Retry</Button>
          </p>
        ) : recent.value.length === 0 ? (
          <p className="muted-note">Nothing here yet — finished downloads will show up for quick re-download.</p>
        ) : (
          <ul className="es-recent-list">
            {recent.value.map((r, i) => (
              <li key={`${r.url}-${r.completed_at}-${i}`}>
                <button
                  type="button"
                  className="es-recent-row press"
                  title={`Download again: ${r.filename || r.url}`}
                  onClick={() => openAdd(r.url, { deferProbe: true })}
                >
                  <span className="es-recent-name">{r.filename || r.url}</span>
                  <span className="es-recent-meta">
                    {r.size != null ? `${formatBytes(r.size)} · ` : ""}
                    {new Date(r.completed_at).toLocaleDateString()}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
