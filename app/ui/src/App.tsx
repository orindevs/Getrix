import { listen } from "@tauri-apps/api/event";
import { shortcutBlocked } from "./lib/keyboard";
import { plainErrorLine } from "./lib/plainError";
import * as Tooltip from "@radix-ui/react-tooltip";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { toast } from "sonner";
import { GetrixToaster } from "./components/GetrixToaster";
import { AddDownloadDialog } from "./components/AddDownloadDialog";
import { LogoMark } from "./components/Logo";
import { Banners } from "./components/Banners";
import { WhenDoneBanner } from "./components/WhenDoneBanner";
import { CommandPalette } from "./components/CommandPalette";
import { DetailsPanel } from "./components/DetailsPanel";
import { ConfirmDialog, ShortcutsDialog } from "./components/Dialogs";
import { DownloadTable } from "./components/DownloadTable";
import { EmptyState, FilterEmptyState } from "./components/EmptyState";
import { DownloadDetailView } from "./components/DownloadDetailView";
import { MediaView } from "./components/MediaView";
import { TorrentsView } from "./components/TorrentsView";
import { Onboarding } from "./components/Onboarding";
import { QueuesView, RulesView } from "./components/Views";
import { SettingsView } from "./components/SettingsView";
import { SchedulerView } from "./components/SchedulerView";
import { Sidebar } from "./components/Sidebar";
import { StatToolbar, type SortKey } from "./components/StatsBar";
import { StatusBar } from "./components/StatusBar";
import { TopBar } from "./components/TopBar";
import { ConceptHome } from "./components/ConceptHome";
import { Button } from "./components/Button";
import { hostOf, parseSizeInput } from "./lib/format";
import { resolveThemePref, useStore } from "./lib/store";
import { errText, getTransport } from "./lib/transport";
import { csvCell } from "./lib/csv";
import { clearThumbnailCache } from "./lib/thumbCache";
import type { SidebarFilter, ViewDownload, ViewName } from "./lib/types";

// ---------- search query language (docs/04 §4.2) ----------
interface ParsedQuery {
  terms: string[];
  status?: string;
  queueName?: string;
  site?: string;
  type?: string;
  sizeOp?: ">" | "<" | ">=" | "<=" | "=";
  sizeValue?: number;
}

const TYPE_GROUPS: Record<string, string[]> = {
  video: ["mp4", "webm", "mkv", "mov", "avi", "m4v"],
  audio: ["mp3", "flac", "wav", "ogg", "m4a", "opus"],
  image: ["jpg", "jpeg", "png", "gif", "webp", "svg", "avif"],
  archive: ["zip", "tar", "gz", "xz", "7z", "rar", "iso", "img"],
  app: ["exe", "msi", "dmg", "pkg", "deb", "rpm", "apk", "appimage"],
};

function parseQuery(q: string): ParsedQuery {
  const out: ParsedQuery = { terms: [] };
  for (const tok of q.trim().split(/\s+/).filter(Boolean)) {
    const m = /^([a-z]+):(.+)$/i.exec(tok);
    if (m) {
      const key = (m[1] ?? "").toLowerCase();
      const val = (m[2] ?? "").toLowerCase();
      if (key === "status") out.status = val;
      else if (key === "queue") out.queueName = val;
      else if (key === "site") out.site = val;
      else if (key === "type") out.type = val;
      else if (key === "size") {
        const sm = /^(>=|<=|>|<|=)?(.+)$/.exec(val);
        if (sm) {
          out.sizeOp = (sm[1] as ParsedQuery["sizeOp"]) ?? "=";
          out.sizeValue = parseSizeInput(sm[2] ?? "") ?? undefined;
        }
      } else out.terms.push(tok.toLowerCase());
    } else {
      out.terms.push(tok.toLowerCase());
    }
  }
  return out;
}

function matchesQuery(d: ViewDownload, pq: ParsedQuery, queueNames: Map<string, string>): boolean {
  if (pq.status) {
    const want = pq.status === "downloading" ? ["downloading", "probing"] : [pq.status];
    if (!want.includes(d.state)) return false;
  }
  if (pq.queueName) {
    const name = (queueNames.get(d.queue_id) ?? "").toLowerCase();
    if (!name.includes(pq.queueName)) return false;
  }
  if (pq.site) {
    const host = hostOf(d.final_url ?? d.url).toLowerCase();
    if (!(host === pq.site || host.endsWith(`.${pq.site}`))) return false;
  }
  if (pq.type) {
    const exts = TYPE_GROUPS[pq.type];
    const ext = (d.name.split(".").pop() ?? "").toLowerCase();
    if (exts ? !exts.includes(ext) : ext !== pq.type) return false;
  }
  if (pq.sizeOp && pq.sizeValue !== undefined) {
    if (d.size === null) return false;
    const v = pq.sizeValue;
    const ok = pq.sizeOp === ">" ? d.size > v : pq.sizeOp === "<" ? d.size < v : pq.sizeOp === ">=" ? d.size >= v : pq.sizeOp === "<=" ? d.size <= v : d.size === v;
    if (!ok) return false;
  }
  const hay = `${d.name} ${d.url}`.toLowerCase();
  return pq.terms.every((t) => hay.includes(t));
}

function filterDownloads(
  downloads: ViewDownload[],
  filter: SidebarFilter,
  pq: ParsedQuery,
  historyMode: boolean,
  queueNames: Map<string, string>,
): ViewDownload[] {
  return downloads.filter((d) => {
    if (historyMode && !(d.state === "completed" || d.state === "failed" || d.state === "cancelled")) return false;
    if (!historyMode) {
      if (filter.kind === "state") {
        const want = filter.state === "downloading" ? ["downloading", "probing"] : [filter.state];
        if (!want.includes(d.state)) return false;
      } else if (filter.kind === "unfinished") {
        // Everything still open: active, queued, paused, failed — but not
        // completed or user-cancelled rows.
        if (d.state === "completed" || d.state === "cancelled") return false;
      } else if (filter.kind === "category") {
        if (d.category_id !== filter.id) return false;
      } else if (filter.kind === "queue") {
        if (d.queue_id !== filter.id) return false;
      }
    }
    return matchesQuery(d, pq, queueNames);
  });
}

function sortDownloads(items: ViewDownload[], key: SortKey, dir: 1 | -1): ViewDownload[] {
  const val = (d: ViewDownload): number | string => {
    switch (key) {
      case "created": return d.created_at;
      case "name": return d.name.toLowerCase();
      case "size": return d.size ?? -1;
      case "progress": return d.progress ?? -1;
      case "speed": return d.speedBps ?? -1;
      case "state": return d.state;
    }
  };
  return [...items].sort((a, b) => {
    const va = val(a);
    const vb = val(b);
    const cmp = typeof va === "string" ? va.localeCompare(String(vb)) : Number(va) - Number(vb);
    if (cmp !== 0) return cmp * dir;
    return a.created_at - b.created_at;
  });
}

const SORT_DEFAULT_DIR: Record<SortKey, 1 | -1> = {
  created: -1, name: 1, size: -1, progress: -1, speed: -1, state: 1,
};

function isTypingTarget(e: KeyboardEvent): boolean {
  const t = e.target as HTMLElement | null;
  if (!t) return false;
  return t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.tagName === "SELECT" || t.isContentEditable || Boolean(t.closest("[contenteditable]"));
}

// P9: g-then-key Go menu. Second key -> sidebar view (c = scheduler,
// s = settings, so the two s-views stay unambiguous).
const GO_TARGETS: Record<string, { view: ViewName; label: string }> = {
  d: { view: "downloads", label: "Downloads" },
  h: { view: "history", label: "History" },
  m: { view: "media", label: "Media" },
  t: { view: "torrents", label: "Torrents" },
  q: { view: "queues", label: "Queues" },
  r: { view: "rules", label: "Rules" },
  c: { view: "scheduler", label: "Scheduler" },
  s: { view: "settings", label: "Settings" },
};

// P8: sidebar order, so the view transition slides in the direction of
// travel through the sidebar instead of always from the same side.
const VIEW_ORDER: ViewName[] = ["downloads", "history", "media", "torrents", "queues", "rules", "scheduler", "settings"];

// Media job states that still occupy the pipeline (mirrors MediaView).
const MEDIA_ACTIVE_STATES = new Set([
  "queued",
  "extracting",
  "downloading_video",
  "downloading_audio",
  "merging",
  "post_processing",
]);

export default function App() {
  const init = useStore((s) => s.init);
  const downloads = useStore((s) => s.downloads);
  const total = useStore((s) => s.total);
  const snapshotUnavailable = useStore((s) => s.snapshotUnavailable);
  const snapshotListenerFailed = useStore((s) => s.snapshotListenerFailed);
  const view = useStore((s) => s.view);
  const sidebarFilter = useStore((s) => s.sidebarFilter);
  const detailId = useStore((s) => s.detailId);
  const searchQuery = useStore((s) => s.searchQuery);
  const selectedId = useStore((s) => s.selectedId);
  const queues = useStore((s) => s.queues);
  const startupError = useStore((s) => s.startupError);
  const ready = useStore((s) => s.ready);
  const theme = useStore((s) => s.theme);
  const setView = useStore((s) => s.setView);
  const askConfirm = useStore((s) => s.askConfirm);
  const mediaJobs = useStore((s) => s.mediaJobs);
  const refreshMediaJobs = useStore((s) => s.refreshMediaJobs);
  const activeMediaCount = mediaJobs.filter((j) => MEDIA_ACTIVE_STATES.has(j.state)).length;

  // Keep the chip count honest while jobs run and the user is elsewhere
  // in the app (MediaView's own 1s poll only runs while it is mounted).
  useEffect(() => {
    if (view !== "downloads" || activeMediaCount === 0) return;
    const timer = window.setInterval(() => void refreshMediaJobs(), 2000);
    return () => window.clearInterval(timer);
  }, [view, activeMediaCount, refreshMediaJobs]);

  const [sortKey, setSortKey] = useState<SortKey>("created");
  const [sortDir, setSortDir] = useState<1 | -1>(-1);
  const [detailsOpen, setDetailsOpen] = useState(true);
  const [dragOver, setDragOver] = useState(false);
  const dragCount = useRef(0);
  const orderedIdsRef = useRef<string[]>([]);
  // P9: pending "g" prefix for the Go menu (ref for the key handler,
  // state for the hint strip, timer so a stray g never lingers).
  const [goPending, setGoPending] = useState(false);
  const goPendingRef = useRef(false);
  const goTimerRef = useRef<number | undefined>(undefined);
  // P8: current pane + slide direction (direction of travel through
  // the sidebar; detail opens forward, closes back). Adjusted during
  // render when the pane changes so the animation class stays stable
  // across the frequent download-snapshot re-renders.
  const paneKey = detailId ? `detail:${detailId}` : view;
  const [pane, setPane] = useState<{ key: string; dir: 1 | -1 }>({ key: paneKey, dir: 1 });
  if (pane.key !== paneKey) {
    const dir: 1 | -1 = detailId
      ? 1
      : pane.key.startsWith("detail:")
        ? -1
        : VIEW_ORDER.indexOf(view) >= VIEW_ORDER.indexOf(pane.key as ViewName) ? 1 : -1;
    setPane({ key: paneKey, dir });
  }

  useEffect(() => {
    // Desktop concept theme scope (styles/concept.css); mobile never
    // mounts this component, so its styles stay untouched.
    document.documentElement.classList.add("getrix-desktop-concept");
    void init();
    const onHash = () => useStore.getState().applyHash();
    window.addEventListener("hashchange", onHash);
    const onOpenDetails = () => setDetailsOpen(true);
    window.addEventListener("getrix:open-details", onOpenDetails);
    const onToggleDetails = () => setDetailsOpen((v) => !v);
    window.addEventListener("getrix:toggle-details", onToggleDetails);

    // Follow-system theme: re-resolve when the OS appearance changes.
    const mq = window.matchMedia?.("(prefers-color-scheme: light)");
    const onScheme = () => {
      const s = useStore.getState();
      if (s.theme === "system") {
        document.documentElement.dataset["theme"] = resolveThemePref("system");
      }
    };
    mq?.addEventListener?.("change", onScheme);

    // Native menu bar commands (U1): App/File/Edit/View/Help on all platforms.
    let unmenu: (() => void) | undefined;
    let menuDisposed = false;
    void listen<string>("menu_action", (e) => {
      const s = useStore.getState();
      switch (e.payload) {
        case "new_download":
          s.openAdd(s.clipboardUrl ?? undefined, { deferProbe: Boolean(s.clipboardUrl) });
          break;
        case "settings":
        case "settings_general":
          s.setView("settings");
          break;
        case "settings_appearance":
          s.setView("settings", "appearance");
          break;
        case "settings_notifications":
          s.setView("settings", "notifications");
          break;
        case "about":
          s.setView("settings", "about");
          break;
        case "palette":
          s.setPaletteOpen(true);
          break;
        case "shortcuts":
          s.setShortcutsOpen(true);
          break;
        case "toggle_details":
          window.dispatchEvent(new CustomEvent("getrix:toggle-details"));
          break;
        case "pause_resume_all": {
          const anyActive = s.downloads.some((d) => d.state === "downloading" || d.state === "probing");
          void (anyActive ? s.pauseAll() : s.resumeAll());
          break;
        }
        case "theme_system":
          void s.setTheme("system").catch((err) => toast.error(errText(err)));
          break;
        case "theme_dark":
          void s.setTheme("dark").catch((err) => toast.error(errText(err)));
          break;
        case "theme_light":
          void s.setTheme("light").catch((err) => toast.error(errText(err)));
          break;
        case "go_downloads":
          s.setView("downloads");
          s.setSidebarFilter({ kind: "all" });
          break;
        case "go_history":
          s.setView("history");
          break;
        case "go_media":
          s.setView("media");
          break;
        case "go_torrents":
          s.setView("torrents");
          break;
        case "go_queues":
          s.setView("queues");
          break;
        case "edit_cut":
          document.execCommand("cut");
          break;
        case "edit_copy":
          document.execCommand("copy");
          break;
        case "edit_paste":
          // Best effort: paste into the focused editable when permitted.
          document.execCommand("paste");
          break;
        case "edit_select_all":
          document.execCommand("selectAll");
          break;
        default:
          break;
      }
    }).then((fn) => { if (menuDisposed) fn(); else unmenu = fn; }).catch(() => { /* menu events optional */ });

    return () => {
      document.documentElement.classList.remove("getrix-desktop-concept");
      window.removeEventListener("hashchange", onHash);
      window.removeEventListener("getrix:open-details", onOpenDetails);
      window.removeEventListener("getrix:toggle-details", onToggleDetails);
      mq?.removeEventListener?.("change", onScheme);
      menuDisposed = true;
      unmenu?.();
    };
  }, [init]);

  // Add download always uses the in-app modal (by request): the separate
  // IDM-style dialog window is reserved for the tray and deep links.

  const parsed = useMemo(() => parseQuery(searchQuery), [searchQuery]);
  const queueNames = useMemo(() => new Map(queues.map((q) => [q.id, q.name])), [queues]);
  const historyMode = view === "history";

  // History actions: CSV export streams the archived entries through a Blob
  // (no backend file handling), clear asks first because it is permanent.
  const exportHistory = async () => {
    try {
      const res = await getTransport().command<{ items: { url: string; filename: string; size: number | null; completed_at: number }[] }>(
        "history_search",
        { q: "", limit: 100000 },
      );
      const rows = res?.items ?? [];
      if (rows.length === 0) {
        toast.info("No history to export");
        return;
      }
      const esc = (v: unknown) => {
        const s = String(v ?? "");
        return /[",\n]/.test(s) ? `"${s.replace(/"/g, "\"\"")}"` : s;
      };
      const csv = [
        "url,filename,size,completed_at",
        ...rows.map((r) =>
          [r.url, r.filename, r.size ?? "", new Date(r.completed_at).toISOString()].map(esc).join(","),
        ),
      ].join("\n");
      const blob = new Blob([csv], { type: "text/csv;charset=utf-8" });
      const href = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = href;
      a.download = "getrix-history.csv";
      a.click();
      URL.revokeObjectURL(href);
      toast.success(`Exported ${rows.length} history entr${rows.length === 1 ? "y" : "ies"}`);
    } catch (e) {
      toast.error(errText(e));
    }
  };

  const clearHistory = () => {
    askConfirm({
      title: "Clear history?",
      body: "Removes all saved history entries used for search and CSV export. Finished downloads stay in your list.",
      confirmLabel: "Clear history",
      danger: true,
      onConfirm: () => {
        void getTransport()
          .command("history_clear", {})
          .then(() => { clearThumbnailCache(); toast.success("History cleared"); })
          .catch((e) => toast.error(errText(e)));
      },
    });
  };
  const items = useMemo(() => {
    const filtered = filterDownloads(downloads, sidebarFilter, parsed, historyMode, queueNames);
    return sortDownloads(filtered, sortKey, sortDir);
  }, [downloads, sidebarFilter, parsed, historyMode, queueNames, sortKey, sortDir]);

  useEffect(() => {
    orderedIdsRef.current = items.map((i) => i.id);
  }, [items]);

  // A pending g prefix never survives a view change (click or key).
  useEffect(() => {
    goPendingRef.current = false;
    setGoPending(false);
    window.clearTimeout(goTimerRef.current);
  }, [view, detailId]);


  const selected = selectedId ? downloads.find((d) => d.id === selectedId) : undefined;
  const showDetails = detailsOpen && Boolean(selected) && (view === "downloads" || view === "history");

  const onSort = (k: SortKey) => {
    if (k === sortKey) setSortDir((d) => (d === 1 ? -1 : 1));
    else {
      setSortKey(k);
      setSortDir(SORT_DEFAULT_DIR[k]);
    }
  };

  const removeSelection = (deleteFile: boolean) => {
    const s = useStore.getState();
    const ids = s.checkedIds.length > 0 ? s.checkedIds : s.selectedId ? [s.selectedId] : [];
    if (ids.length === 0) return;
    // Spec: list-only removal uses an 8s undo toast; only file deletion confirms.
    if (!deleteFile) {
      void s.remove(ids, false).catch((e) => toast.error(errText(e)));
      return;
    }
    s.askConfirm({
      title: "Remove downloads and attempt file deletion?",
      body: `${ids.length} download${ids.length === 1 ? "" : "s"} will be removed. File cleanup is best effort and files may remain. This cannot be undone.`,
      confirmLabel: "Remove and delete files",
      danger: true,
      onConfirm: () => void s.remove(ids, true).catch((e) => toast.error(errText(e))),
    });
  };

  // ---------- keyboard shortcuts (docs/04 §4.3) ----------
  useEffect(() => {
    // P9 helpers: Go-menu prefix state and j/k row movement. Row
    // movement mirrors DownloadTable's arrow keys (same visible order,
    // clamped, scrolls the virtualized list) without editing that file.
    const setGo = (on: boolean) => {
      goPendingRef.current = on;
      setGoPending(on);
      window.clearTimeout(goTimerRef.current);
      if (on) {
        goTimerRef.current = window.setTimeout(() => {
          goPendingRef.current = false;
          setGoPending(false);
        }, 1500);
      }
    };
    const moveRow = (delta: 1 | -1) => {
      const ids = orderedIdsRef.current;
      if (ids.length === 0) return;
      const s = useStore.getState();
      const cur = s.selectedId ? ids.indexOf(s.selectedId) : -1;
      const next = cur < 0
        ? (delta > 0 ? 0 : ids.length - 1)
        : Math.min(ids.length - 1, Math.max(0, cur + delta));
      const id = ids[next];
      if (!id) return;
      s.setSelected(id);
      window.requestAnimationFrame(() => {
        const scroller = document.querySelector<HTMLElement>(".table-scroll");
        const row = scroller?.querySelector<HTMLElement>(".drow.is-selected");
        if (row) {
          row.scrollIntoView({ block: "nearest" });
        } else if (scroller) {
          // Target row is outside the virtual window: jump the scroller
          // to its slot (total height / row count = row height), then
          // settle on the freshly rendered row.
          const inner = scroller.firstElementChild as HTMLElement | null;
          const rowH = inner && ids.length > 0 ? inner.scrollHeight / ids.length : 0;
          if (rowH > 0) scroller.scrollTop = Math.max(0, next * rowH - scroller.clientHeight / 2);
          window.requestAnimationFrame(() => {
            scroller.querySelector<HTMLElement>(".drow.is-selected")?.scrollIntoView({ block: "nearest" });
          });
        }
      });
    };

    const onKey = (e: KeyboardEvent) => {
      if (shortcutBlocked(e)) return;
      const s = useStore.getState();
      // The detail view owns these keys; do not issue duplicate commands.
      if (s.detailId && (e.key === " " || (e.altKey && e.key === "ArrowLeft"))) return;
      const mod = e.ctrlKey || e.metaKey;
      const mac = /Mac/i.test(navigator.platform);

      if (mod && e.key.toLowerCase() === "k") {
        e.preventDefault();
        s.setPaletteOpen(!s.paletteOpen);
        return;
      }
      if (s.paletteOpen) return;

      // P9: second key of the g-then-key Go menu. Plain keys are
      // swallowed (matched or not, Escape cancels) so a stray g can
      // never fall through into Delete/Space/etc.; modified keys
      // cancel the prefix and keep their normal meaning.
      if (goPendingRef.current) {
        if (mod || e.altKey || isTypingTarget(e)) {
          setGo(false);
        } else {
          e.preventDefault();
          setGo(false);
          const target = GO_TARGETS[e.key.toLowerCase()];
          if (target) {
            if (target.view === "downloads") s.setSidebarFilter({ kind: "all" });
            s.setView(target.view);
          }
          return;
        }
      }

      // Undo last list-only removal (docs/04 §4.3 Ctrl+Z / Cmd+Z).
      if (mod && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "z" && !isTypingTarget(e)) {
        e.preventDefault();
        void s.undoLastRemoval();
        return;
      }

      if (mod && e.key.toLowerCase() === "n") {
        e.preventDefault();
        s.openAdd(s.clipboardUrl ?? undefined, { deferProbe: Boolean(s.clipboardUrl) });
        return;
      }
      if (mod && e.key.toLowerCase() === "f") {
        e.preventDefault();
        document.getElementById("topbar-search")?.focus();
        return;
      }
      if (mod && e.key === ",") {
        e.preventDefault();
        s.setView("settings");
        return;
      }
      if (mod && e.shiftKey && e.key.toLowerCase() === "p") {
        e.preventDefault();
        const anyActive = s.downloads.some((d) => d.state === "downloading" || d.state === "probing");
        void (anyActive ? s.pauseAll() : s.resumeAll());
        return;
      }
      if (mod && e.key.toLowerCase() === "i") {
        e.preventDefault();
        setDetailsOpen((v) => !v);
        return;
      }
      if (mod && e.key.toLowerCase() === "a" && !isTypingTarget(e)) {
        e.preventDefault();
        useStore.setState({ checkedIds: [...orderedIdsRef.current] });
        return;
      }

      if (isTypingTarget(e)) return;

      if (e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey) {
        e.preventDefault();
        s.setShortcutsOpen(true);
        return;
      }
      if (e.altKey && e.key === "ArrowLeft") { e.preventDefault(); window.history.back(); return; }
      if (e.altKey && e.key === "ArrowRight") { e.preventDefault(); window.history.forward(); return; }

      // P9: vim-style keys (plain, unmodified, never while typing —
      // the isTypingTarget guard above already returned).
      if (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
        const inList = !s.detailId && (s.view === "downloads" || s.view === "history");
        if (e.key === "g") {
          e.preventDefault();
          setGo(true);
          return;
        }
        if (inList && (e.key === "j" || e.key === "k")) {
          e.preventDefault();
          moveRow(e.key === "j" ? 1 : -1);
          return;
        }
        if (inList && e.key === "e" && s.selectedId) {
          // e = details: open the full detail view for the selected row
          // (Ctrl+I still toggles the side details panel).
          e.preventDefault();
          s.openDownload(s.selectedId);
          return;
        }
      }

      const target = e.target as HTMLElement | null;
      const inTable = Boolean(target?.closest(".table-scroll"));
      const sel = s.selectedId ? s.downloads.find((d) => d.id === s.selectedId) : undefined;

      if (e.key === " " && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && !inTable && !target?.closest("button, a, select, [role='button']")) {
        if (sel) {
          e.preventDefault();
          const fn = sel.state === "downloading" || sel.state === "probing" ? s.pause : s.resume;
          fn(sel.id).catch((err) => toast.error(errText(err)));
        }
        return;
      }
      if (e.key === "Delete" || (mac && e.key === "Backspace")) {
        e.preventDefault();
        removeSelection(e.shiftKey);
        return;
      }
      if (e.key === "Enter" && sel && !target?.closest("button, a")) {
        e.preventDefault();
        const t = getTransport();
        if (e.ctrlKey || e.metaKey) t.revealInFolder(sel.id).catch((err) => toast.error(errText(err)));
        else if (e.altKey) s.openDownload(sel.id);
        else if (sel.state === "completed") t.openFile(sel.id).catch((err) => toast.error(errText(err)));
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.clearTimeout(goTimerRef.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ---------- paste-to-add + drag & drop ----------
  useEffect(() => {
    const onPaste = (e: ClipboardEvent) => {
      const s = useStore.getState();
      if (s.paletteOpen || shortcutBlocked(e) || isTypingTarget(e as unknown as KeyboardEvent)) return;
      const text = e.clipboardData?.getData("text") ?? "";
      if (/https?:\/\//i.test(text)) {
        e.preventDefault();
        // Let the user review the exact input before probing or adding.
        s.openAdd(text, { deferProbe: true });
      }
    };

    const hasDragData = (e: DragEvent) => {
      const types = e.dataTransfer?.types ?? [];
      return Array.from(types).some((t) => t === "Files" || t === "text/uri-list" || t === "text/plain" || t === "application/x-getrix-ids");
    };
    const onDragEnter = (e: DragEvent) => {
      if (!hasDragData(e) || shortcutBlocked(e)) return;
      e.preventDefault();
      dragCount.current += 1;
      setDragOver(true);
    };
    const onDragLeave = () => {
      dragCount.current -= 1;
      if (dragCount.current <= 0) { dragCount.current = 0; setDragOver(false); }
    };
    const onDragOver = (e: DragEvent) => { if (hasDragData(e) && !shortcutBlocked(e)) e.preventDefault(); };
    const onDrop = (e: DragEvent) => {
      if (!hasDragData(e)) return;
      dragCount.current = 0;
      setDragOver(false);
      if (shortcutBlocked(e)) return;
      e.preventDefault();
      const s = useStore.getState();
      const uriList = e.dataTransfer?.getData("text/uri-list") ?? "";
      const text = uriList
        ? uriList.split(/\r?\n/).filter((line) => !line.startsWith("#")).join("\n")
        : (e.dataTransfer?.getData("text/plain") ?? "");
      if (/https?:\/\//i.test(text)) {
        s.openAdd(text, { deferProbe: true });
      } else if ((e.dataTransfer?.files.length ?? 0) > 0) {
        toast.info("Only links and .torrent files can be dropped here.");
      }
    };
    const onDragEnd = () => { dragCount.current = 0; setDragOver(false); };

    window.addEventListener("paste", onPaste);
    window.addEventListener("dragenter", onDragEnter);
    window.addEventListener("dragleave", onDragLeave);
    window.addEventListener("dragover", onDragOver);
    window.addEventListener("drop", onDrop);
    window.addEventListener("dragend", onDragEnd);
    return () => {
      window.removeEventListener("paste", onPaste);
      window.removeEventListener("dragenter", onDragEnter);
      window.removeEventListener("dragleave", onDragLeave);
      window.removeEventListener("dragover", onDragOver);
      window.removeEventListener("drop", onDrop);
      window.removeEventListener("dragend", onDragEnd);
    };
  }, []);

  if (startupError) {
    return (
      <main className="startup-error" aria-labelledby="startup-error-title">
        <div className="card">
          <h1 id="startup-error-title">Getrix couldn’t start</h1>
          <p className="msg" role="alert">{plainErrorLine(startupError, "Getrix couldn't start")}</p>
          <p className="startup-guidance">Try Retry first. If it keeps failing, quit and restart Getrix, and do not delete or replace your database without a verified backup.</p>
          <div className="actions">
            <Button variant="primary" onClick={() => void init()}>Retry</Button>
            <Button onClick={() => void navigator.clipboard.writeText(startupError).then(() => toast.success("Copied")).catch(() => toast.error("Could not copy diagnostics"))}>Copy error</Button>
            <Button variant="ghost" onClick={() => void getTransport().quitApp()}>Quit</Button>
          </div>
        </div>
        <GetrixToaster position="bottom-right" theme={resolveThemePref(theme)} />
      </main>
    );
  }

  if (!ready) {
    return (
      <main className="startup-loading" aria-busy="true" aria-label="Starting Getrix">
        <div className="startup-loading-inner">
          <LogoMark size={72} />
          <p className="muted-note" role="status">Starting Getrix…</p>
          <div className="startup-skel" aria-hidden="true">
            {Array.from({ length: 5 }, (_, i) => (
              <div className="skel-row" key={i}>
                <div className="skel" style={{ width: `${58 - i * 5}%` }} />
                <div className="skel" style={{ width: `${80 - i * 4}%`, height: 3 }} />
              </div>
            ))}
          </div>
        </div>
      </main>
    );
  }

  const shellCls = [
    "shell",
    showDetails ? "" : "shell--nodetails",
    showDetails ? "shell--details-open" : "",
  ].filter(Boolean).join(" ");

  const incompleteDownloads = total > downloads.length;
  const staleDownloads = snapshotUnavailable || snapshotListenerFailed;
  // P5: every empty branch is illustrated with a primary CTA — All
  // keeps the P0 drop-zone EmptyState, other filters/history/search/
  // stale get FilterEmptyState keyed to the active filter.
  const emptyState = (() => {
    if (incompleteDownloads || staleDownloads) {
      return (
        <FilterEmptyState
          variant="stale"
          staleText={staleDownloads ? "Download updates are unavailable, so this result may be out of date." : "Only part of the download list is loaded; other matches may exist."}
        />
      );
    }
    if (view === "history" && !searchQuery) {
      const noneCompleted = !incompleteDownloads && !staleDownloads && downloads.length === 0;
      if (noneCompleted || items.length === 0) {
        return <FilterEmptyState variant="history" />;
      }
    }
    if (view !== "history" && downloads.length === 0 && !searchQuery) {
      // P0 empty state: drop zone, Paste link, live extension status,
      // recent downloads (see EmptyState; every read times out honestly).
      return <EmptyState />;
    }
    if (searchQuery) {
      return <FilterEmptyState variant="search" />;
    }
    return <FilterEmptyState variant="filter" />;
  })();

  const tableArea = (
    <>
      {view === "downloads" && activeMediaCount > 0 ? (
        <div style={{ padding: "10px 24px 0" }}>
          <Button size="sm" onClick={() => setView("media")}>
            {activeMediaCount} media job{activeMediaCount === 1 ? "" : "s"} running. View
          </Button>
        </div>
      ) : null}
      {incompleteDownloads ? <p className="muted-note" style={{ padding: "0 24px" }} role="status">Showing a loaded portion of downloads; search and filters cover only this portion.</p> : null}
      {items.length === 0 ? (
        // No skeleton here: the shell only renders once `ready`, and
        // store.init sets that only after the first snapshot succeeds
        // (the pre-ready screen above covers loading). An empty list at
        // this point is genuinely empty, not still loading — a skeleton
        // keyed on downloads/total being 0 would never clear.
        emptyState
      ) : (
        <DownloadTable
          items={items}
          terms={parsed.terms}
          onPlainSelect={() => setDetailsOpen(true)}
          onToggleDetails={() => setDetailsOpen((v) => !v)}
          sortKey={sortKey}
          sortDir={sortDir}
        />
      )}
    </>
  );

  let mainContent: ReactNode;
  if (detailId) {
    mainContent = <DownloadDetailView key={detailId} id={detailId} />;
  } else switch (view) {
    case "settings":
      mainContent = <SettingsView />;
      break;
    case "queues":
      mainContent = <QueuesView />;
      break;
    case "rules":
      mainContent = <RulesView />;
      break;
    case "media":
      mainContent = <MediaView />;
      break;
    case "torrents":
      mainContent = <TorrentsView />;
      break;
    case "scheduler":
      mainContent = <SchedulerView />;
      break;
    case "history":
      mainContent = (
        <>
          <div className="list-head" style={{ padding: "16px 24px 0", marginBottom: 0 }}>
            <h1 className="set-title" style={{ marginBottom: 0 }}>History</h1>
            <span className="muted-note">Completed, failed, and cancelled downloads. Search filters this list too.</span>
            <span className="spacer" />
            <Button size="sm" onClick={() => void exportHistory()}>Export CSV</Button>
            <Button size="sm" variant="ghost" onClick={clearHistory}>Clear history</Button>
          </div>
          {tableArea}
        </>
      );
      break;
    default:
      mainContent = (
        <>
          <ConceptHome filtered={sidebarFilter.kind !== "all" || searchQuery.trim() !== ""} />
          <StatToolbar sort={sortKey} sortDir={sortDir} onSort={onSort} onRemove={() => removeSelection(false)} />
          {tableArea}
        </>
      );
  }

  return (
    <Tooltip.Provider delayDuration={500} skipDelayDuration={100}>
      <div className={shellCls}>
        <TopBar />
        <div className="banner-stack">
          <WhenDoneBanner />
          <Banners />
        </div>
        <Sidebar />
        <div className="maincol">
          {/* P8: keyed pane so switching sidebar views (or opening a
              detail) slides/fades the new view in; reduced-motion and
              the Motion setting disable it in CSS. */}
          <div key={paneKey} className={`view-pane${pane.dir < 0 ? " view-pane--back" : ""}`}>
            {mainContent}
          </div>
        </div>
        {showDetails && selected ? (
          <DetailsPanel download={selected} onClose={() => setDetailsOpen(false)} />
        ) : null}
        <StatusBar />
      </div>
      {dragOver ? (
        <div className="drop-overlay" aria-hidden="true">
          <span className="drop-label">Drop links or .torrent files to add them</span>
        </div>
      ) : null}
      {goPending ? (
        <div className="go-hint" role="status" aria-label="Go to: press d downloads, h history, m media, t torrents, q queues, r rules, c scheduler, s settings, Escape to cancel">
          <span className="go-hint-title">Go</span>
          {Object.entries(GO_TARGETS).map(([key, target]) => (
            <span className="go-hint-item" key={key}>
              <span className="kbd">{key}</span> {target.label}
            </span>
          ))}
        </div>
      ) : null}
      <AddDownloadDialog />
      <CommandPalette />
      <ShortcutsDialog />
      <ConfirmDialog />
      <Onboarding />
      <GetrixToaster position="bottom-right" theme={resolveThemePref(theme)} />
    </Tooltip.Provider>
  );
}
