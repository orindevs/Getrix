// Proper empty state (P0): when the download list is genuinely empty the
// user gets a working starting point — a drop zone for links/.torrent
// files, one-tap Paste link, live browser-extension connection status,
// and recent downloads from history — instead of a bare message. Every
// async read here has a timeout and an honest unavailable state with
// Retry: no skeleton-forever, no silent waits.
import { useCallback, useEffect, useRef, useState } from "react";
import { displayUrlHost } from "../lib/urlPrivacy";
import { toast } from "sonner";
import { formatBytes } from "../lib/format";
import { plainError } from "../lib/plainError";
import { useStore } from "../lib/store";
import { getTransport } from "../lib/transport";
import type { BrowserStatus } from "../lib/types";
import { Button } from "./Button";
import { LinkIcon } from "./icons";
import type { ReactNode } from "react";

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
        <EmptyIllustration variant="all" />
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
                  title={`Download again: ${r.filename || displayUrlHost(r.url)}`}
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

/** P5 illustration: muted rim line-art — a download list panel with the
 *  filter's glyph badged on its corner. Hairlines and ink mixes only,
 *  no glow, no filled colour fields; decorative (aria-hidden). */
export function EmptyIllustration({ variant }: { variant: string }) {
  const glyph: Record<string, ReactNode> = {
    all: <path d="M12 4v10M7 10l5 5 5-5M4 20h16" />,
    downloading: <path d="M4 15a8 8 0 1 1 16 0M12 15l3.5-3.5M3 19h18" />,
    queued: <><circle cx="12" cy="12" r="8.5" /><path d="M12 7.5V12l3 2" /></>,
    unfinished: <circle cx="12" cy="12" r="8.5" strokeDasharray="4.5 3.5" />,
    completed: <path d="M5 12.5l4.5 4.5L19 7.5" />,
    failed: <path d="M6 6l12 12M18 6L6 18" />,
    category: <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />,
    queue: <path d="M12 3l9 5-9 5-9-5 9-5zM3 13l9 5 9-5" />,
    history: <><path d="M3.5 12a8.5 8.5 0 1 0 2.5-6L3.5 8.5" /><path d="M3.5 3.5v5h5M12 7.5V12l3 2" /></>,
    search: <><circle cx="11" cy="11" r="7" /><path d="M21 21l-4.5-4.5" /></>,
    stale: <><path d="M12 4l9.5 16h-19z" /><path d="M12 10v4.5M12 17.2h.01" /></>,
    torrent: <><path d="M6 4v7a6 6 0 0 0 12 0V4" /><path d="M6 4h5v5H6zM13 4h5v5h-5z" /></>,
    media: <><rect x="3" y="4" width="18" height="16" /><path d="M7.5 4v16M16.5 4v16M3 8.5h4.5M3 15.5h4.5M16.5 8.5H21M16.5 15.5H21" /></>,
  };
  return (
    <svg className="es-illustration" viewBox="0 0 96 72" fill="none" aria-hidden="true">
      <rect x="14" y="8" width="62" height="56" className="es-ill-panel" />
      <path d="M14 22h62M14 36h62M14 50h62" className="es-ill-rule" />
      <rect x="20" y="13" width="7" height="4" className="es-ill-tile" />
      <rect x="20" y="27" width="7" height="4" className="es-ill-tile" />
      <rect x="20" y="41" width="7" height="4" className="es-ill-tile" />
      <path d="M32 15h30M32 29h22M32 43h26" className="es-ill-line" />
      <path d="M32 18.5h38M32 32.5h30M32 46.5h34" className="es-ill-line is-faint" />
      <g transform="translate(58 40) scale(1.25)">
        <rect x="0" y="0" width="24" height="24" className="es-ill-badge" />
        <g className="es-ill-glyph" strokeWidth={1.9} strokeLinecap="square" strokeLinejoin="miter">
          {glyph[variant] ?? glyph["all"]}
        </g>
      </g>
    </svg>
  );
}

interface EmptyCopy { variant: string; title: string; text: string; }

/** P5: illustrated empty state with a primary CTA for every filter —
 *  not just All. Reads the active filter/view/search from the store so
 *  App only has to mount it where the bare messages used to be. */
export function FilterEmptyState({ variant = "filter", staleText }: {
  variant?: "filter" | "history" | "search" | "stale";
  staleText?: string;
}) {
  const filter = useStore((s) => s.sidebarFilter);
  const categories = useStore((s) => s.categories);
  const queues = useStore((s) => s.queues);
  const view = useStore((s) => s.view);
  const searchQuery = useStore((s) => s.searchQuery);
  const openAdd = useStore((s) => s.openAdd);
  const setView = useStore((s) => s.setView);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);
  const setSearchQuery = useStore((s) => s.setSearchQuery);

  const viewAll = () => { setSidebarFilter({ kind: "all" }); setView("downloads"); };

  let copy: EmptyCopy;
  let primary: ReactNode;
  let secondary: ReactNode = null;

  if (variant === "search") {
    copy = { variant: "search", title: "Nothing matches this search",
      text: "Try different terms, or search finished downloads in History." };
    primary = <Button variant="primary" onClick={() => setSearchQuery("")}>Clear search</Button>;
    secondary = view !== "history"
      ? <Button onClick={() => setView("history")}>Search history instead</Button>
      : <Button onClick={() => openAdd()}>Add download</Button>;
  } else if (variant === "history") {
    copy = { variant: "history", title: "No history yet",
      text: "Completed, failed, and cancelled downloads will appear here." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={viewAll}>View downloads</Button>;
  } else if (variant === "stale") {
    copy = { variant: "stale", title: "No matches in the loaded data",
      text: staleText ?? "Only part of the download list is loaded; other matches may exist." };
    primary = searchQuery
      ? <Button variant="primary" onClick={() => setSearchQuery("")}>Clear search</Button>
      : <Button variant="primary" onClick={viewAll}>View all downloads</Button>;
    secondary = searchQuery ? <Button onClick={viewAll}>View all downloads</Button> : null;
  } else if (filter.kind === "state" && filter.state === "downloading") {
    copy = { variant: "downloading", title: "Nothing downloading",
      text: "Active transfers will appear here with live speed and time left." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={viewAll}>View all downloads</Button>;
  } else if (filter.kind === "state" && filter.state === "queued") {
    copy = { variant: "queued", title: "The queue is empty",
      text: "Downloads waiting for a free slot will line up here." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={() => { setSidebarFilter({ kind: "state", state: "downloading" }); setView("downloads"); }}>View downloading</Button>;
  } else if (filter.kind === "state" && filter.state === "completed") {
    copy = { variant: "completed", title: "No completed downloads yet",
      text: "Finished files will land here, ready to open or reveal." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={() => { setSidebarFilter({ kind: "unfinished" }); setView("downloads"); }}>View unfinished</Button>;
  } else if (filter.kind === "state" && filter.state === "failed") {
    copy = { variant: "failed", title: "No failed downloads",
      text: "Nothing needs retrying. Failed transfers would appear here with their error." };
    primary = <Button variant="primary" onClick={viewAll}>View all downloads</Button>;
    secondary = <Button onClick={() => openAdd()}>Add download</Button>;
  } else if (filter.kind === "unfinished") {
    copy = { variant: "unfinished", title: "Nothing unfinished",
      text: "Everything is either done or not started. Add a download to get going." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={() => setView("history")}>View history</Button>;
  } else if (filter.kind === "category") {
    const name = categories.find((c) => c.id === filter.id)?.name;
    copy = { variant: "category", title: name ? `Nothing in ${name} yet` : "Nothing in this category yet",
      text: "Downloads assigned to this category will appear here." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={viewAll}>View all downloads</Button>;
  } else if (filter.kind === "queue") {
    const name = queues.find((q) => q.id === filter.id)?.name;
    copy = { variant: "queue", title: name ? `Nothing in the ${name} queue` : "Nothing in this queue",
      text: "Downloads assigned to this queue will run under its limits." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={() => setView("queues")}>Manage queues</Button>;
  } else if (filter.kind === "state") {
    copy = { variant: "all", title: `No ${filter.state} downloads`,
      text: "Items matching this filter will appear here." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={viewAll}>View all downloads</Button>;
  } else {
    copy = { variant: "all", title: "No downloads here yet",
      text: "Items matching this filter will appear here." };
    primary = <Button variant="primary" onClick={() => openAdd()}>Add download</Button>;
    secondary = <Button onClick={() => setView("history")}>View history</Button>;
  }

  return (
    <div className="empty-state empty-state--filter">
      <EmptyIllustration variant={copy.variant} />
      <div className="es-title">{copy.title}</div>
      <p className="es-text">{copy.text}</p>
      <div className="es-actions">{primary}{secondary}</div>
    </div>
  );
}
