// Central UI state (Zustand). Snapshots arrive at ≤10 Hz from the shell;
// speeds/ETAs are derived client-side by diffing `downloaded` between
// snapshots (docs/08 §5: the UI interpolates, never per-chunk events).
import { listen } from "@tauri-apps/api/event";
import { toast } from "sonner";
import { create } from "zustand";
import { clockTime, nameFromUrl } from "./format";
import { pushNotification } from "./notifications";
import { errText, getTransport, setDeveloperDetail } from "./transport";
import type {
  BackendSettings, CategoryRow, DensityPref, DownloadRow, LogEntry, ModePref,
  MotionPref, QueueRow, RawSnapshot, RuleRow, SavedFilter, SegmentRow,
  SidebarFilter, ThemePref, UiEvent, ViewDownload, ViewName, MediaJob, ExternalTorrent } from "./types";

export interface ConfirmState {
  title: string;
  body: string;
  confirmLabel: string;
  danger?: boolean;
  onConfirm: () => void;
}

export interface BatchAddResult {
  added: DownloadRow[];
  failed: { url: string; code: string; message: string; existing_id?: string }[];
}

export interface AddDialogState {
  initialUrl?: string;
  initialSavePath?: string;
  initialFilename?: string;
  reDownload?: boolean;
  deferProbe?: boolean;
}

interface SpeedTrack {
  downloaded: number;
  t: number;
  speed: number | null;
  state: DownloadRow["state"];
}

interface State {
  // data
  downloads: ViewDownload[];
  total: number;
  segments: SegmentRow[];
  selectedId: string | null;
  selectionSyncStatus: "ready" | "pending" | "unavailable";
  detailId: string | null;
  checkedIds: string[];
  anchorId: string | null;
  logs: Record<string, LogEntry[]>;
  globalSpeedHistory: number[];
  selectedSpeedHistory: number[];
  mediaJobs: MediaJob[];
  mediaJobsStatus: "loading" | "ready" | "unavailable";
  // backend settings + lists
  settings: BackendSettings | null;
  lastKnownSettings: BackendSettings | null;
  settingsStatus: "loading" | "ready" | "unavailable";
  queues: QueueRow[];
  categories: CategoryRow[];
  rules: RuleRow[];
  listsStatus: "loading" | "ready" | "unavailable";
  autostart: boolean | null;
  autostartBusy: boolean;
  diskFreeBytes: number | null;
  // ui prefs
  theme: ThemePref;
  motion: MotionPref;
  mode: ModePref;
  density: DensityPref;
  accent: string;
  /** Developer options (Settings → Advanced): show technical details. */
  developer: boolean;
  clipboardWatch: boolean | null;
  notifications: boolean | null;
  privacyPreferencesBusy: boolean;
  uiSettingsUnavailable: boolean;
  // navigation
  view: ViewName;
  settingsSection: string;
  sidebarFilter: SidebarFilter;
  searchQuery: string;
  // dialogs / banners
  addDialog: AddDialogState | null;
  pendingDeepLinks: string[];
  reviewPendingDeepLink: () => void;
  externalTorrent: ExternalTorrent | null;
  pendingExternalTorrents: ExternalTorrent[];
  reviewPendingExternalTorrent: () => void;
  clearExternalTorrent: () => void;
  openTorrentFlow: (url: string) => void;
  paletteOpen: boolean;
  shortcutsOpen: boolean;
  onboardingOpen: boolean;
  confirm: ConfirmState | null;
  clipboardUrl: string | null;
  clipboardDismissed: boolean;
  interrupted: number;
  recoveryDismissed: boolean;
  safeMode: boolean;
  startupError: string | null;
  snapshotUnavailable: boolean;
  snapshotListenerFailed: boolean;
  eventListenerFailures: ("clipboard suggestions" | "completion notices" | "failure notices" | "notification actions")[];
  trayNavigationStatus: "ready" | "retrying" | "unavailable";
  bulkAction: "pause" | "resume" | null;
  ready: boolean;
  // actions
  init: () => Promise<void>;
  initDialog: () => Promise<void>;
  handleDialogNavigate: (view: string, url?: string, id?: string) => void;
  applySnapshot: (raw: RawSnapshot) => void;
  refreshSnapshot: () => Promise<void>;
  handleEvent: (e: UiEvent) => void;
  setSelected: (id: string | null) => void;
  toggleChecked: (id: string) => void;
  rangeSelect: (toId: string, orderedIds: string[]) => void;
  clearChecked: () => void;
  setView: (view: ViewName, settingsSection?: string) => void;
  applyHash: () => void;
  openDownload: (id: string) => void;
  closeDownload: () => void;
  setSidebarFilter: (f: SidebarFilter) => void;
  setSearchQuery: (q: string) => void;
  setTheme: (t: ThemePref) => Promise<void>;
  setMotion: (m: MotionPref) => Promise<void>;
  setAccent: (a: string) => Promise<void>;
  savedFilters: SavedFilter[];
  saveFilter: (query: string) => Promise<void>;
  removeFilter: (id: string) => Promise<void>;
  toggleFilterPin: (id: string) => Promise<void>;
  setMode: (m: ModePref) => Promise<void>;
  setDensity: (d: DensityPref) => Promise<void>;
  setDeveloper: (enabled: boolean) => Promise<void>;
  language: string;
  setLanguage: (lng: string) => Promise<void>;
  setClipboardWatch: (on: boolean) => Promise<void>;
  setNotifications: (on: boolean) => Promise<void>;
  refreshPrivacyPreferences: () => Promise<void>;
  setAutostart: (on: boolean) => Promise<void>;
  refreshAutostart: () => Promise<void>;
  updateSettings: (values: Record<string, unknown>) => Promise<void>;
  refreshBackendSettings: () => Promise<void>;
  refreshLists: () => Promise<void>;
  refreshDiskFree: () => Promise<void>;
  openAdd: (initialUrl?: string, options?: Omit<AddDialogState, "initialUrl">) => void;
  closeAdd: () => void;
  setPaletteOpen: (open: boolean) => void;
  setShortcutsOpen: (open: boolean) => void;
  setOnboardingOpen: (open: boolean) => void;
  askConfirm: (c: ConfirmState | null) => void;
  dismissClipboard: () => void;
  dismissRecovery: () => void;
  finishOnboarding: () => void;
  pause: (id: string) => Promise<void>;
  mediaUrlDraft: string | null;
  setMediaUrlDraft: (url: string | null) => void;
  refreshMediaJobs: () => Promise<void>;
  resume: (id: string) => Promise<void>;
  cancel: (id: string) => Promise<void>;
  remove: (ids: string[], deleteFile: boolean) => Promise<void>;
  undoLastRemoval: () => Promise<void>;
  lastRemoval: { rows: Array<Pick<DownloadRow, "url" | "save_path" | "filename" | "queue_id" | "category_id" | "connections" | "speed_limit_bps" | "referer" | "priority">> } | null;
  runBulkAction: (action: "pause" | "resume") => Promise<void>;
  pauseAll: () => Promise<void>;
  resumeAll: () => Promise<void>;
  addDownload: (params: Record<string, unknown>) => Promise<DownloadRow>;
  addBatch: (urls: string[], params: Record<string, unknown>) => Promise<BatchAddResult>;
}

let initializing: Promise<void> | null = null;
let listenersInstalled = false;
let dialogInitializing: Promise<void> | null = null;
let listRefreshSequence = 0;
let diskRefreshSequence = 0;
let selectionSequence = 0;
let settingsSequence = 0;
let settingsWrites: Promise<void> = Promise.resolve();
// One-time first-download tip: the synchronous guard prevents a burst of
// completions from racing into duplicate toasts.
let firstDownloadTipPending = false;

const mediaSpeedTracks = new Map<string, { downloaded: number; t: number; speed: number | null }>();
const speedTracks = new Map<string, SpeedTrack>();
const prevStates = new Map<string, string>();
const prevViews = new Map<string, ViewDownload>();
const prevRows = new Map<string, DownloadRow>();
const preferenceWrites = new Map<string, Promise<void>>();

/** Resolve a theme preference against the OS appearance (U0: follow system). */
export function resolveThemePref(pref: ThemePref): "dark" | "light" {
  if (pref === "system") {
    try {
      return window.matchMedia?.("(prefers-color-scheme: light)").matches ? "light" : "dark";
    } catch {
      return "dark";
    }
  }
  return pref;
}

function applyThemeToDom(pref: ThemePref): "dark" | "light" {
  const resolved = resolveThemePref(pref);
  document.documentElement.dataset["theme"] = resolved;
  return resolved;
}

// "default" (or anything unknown) removes the attribute so the theme
// tokens provide the built-in amber accent.
function applyAccentToDom(accent: string): void {
  if (accent && accent !== "default") document.documentElement.dataset["accent"] = accent;
  else delete document.documentElement.dataset["accent"];
}

// Saved views arrive as a JSON string in ui_saved_filters; anything
// malformed degrades to an empty list rather than breaking the sidebar.
function parseSavedFilters(raw: unknown): SavedFilter[] {
  if (typeof raw !== "string" || !raw) return [];
  try {
    const arr: unknown = JSON.parse(raw);
    if (!Array.isArray(arr)) return [];
    return arr
      .filter((f): f is SavedFilter =>
        Boolean(f && typeof f === "object" &&
          typeof (f as SavedFilter).id === "string" &&
          typeof (f as SavedFilter).name === "string" &&
          typeof (f as SavedFilter).query === "string"))
      .slice(0, 50);
  } catch { return []; }
}

// Optimistic preferences (P0 instant feedback): apply to the UI in the
// same tick (<100 ms), serialize the backend writes per key, and roll
// back to the previous value if the write fails — unless a newer change
// for the same key has already superseded this one. Call sites toast the
// failure, so a rollback is never silent.
const preferenceGeneration = new Map<string, number>();
function savePreference(key: string, value: string, apply: () => void, rollback?: () => void): Promise<void> {
  const generation = (preferenceGeneration.get(key) ?? 0) + 1;
  preferenceGeneration.set(key, generation);
  apply();
  const previous = preferenceWrites.get(key) ?? Promise.resolve();
  const operation = previous.catch(() => undefined).then(async () => {
    try {
      await getTransport().setUiSetting(key, value);
    } catch (e) {
      if (rollback && preferenceGeneration.get(key) === generation) rollback();
      throw e;
    }
  });
  preferenceWrites.set(key, operation.catch(() => undefined));
  return operation;
}

// Snapshot rows are JSON values. Compare all backend fields, including nested
// telemetry and errors, before reusing a view; a hand-picked list can hide
// changes to URLs, paths, headers or newly introduced backend fields.
function sameSnapshotValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  return keys.length === Object.keys(right).length && keys.every(
    (key) => Object.prototype.hasOwnProperty.call(right, key) && sameSnapshotValue(left[key], right[key]),
  );
}

function adaptRow(row: DownloadRow, now: number): ViewDownload {
  const prev = speedTracks.get(row.id);
  const active = row.state === "downloading" || row.state === "probing";
  const previouslyActive = prev?.state === "downloading" || prev?.state === "probing";
  let speed: number | null = null;
  if (prev && active && previouslyActive && row.downloaded > prev.downloaded && now > prev.t) {
    const instant = (row.downloaded - prev.downloaded) / ((now - prev.t) / 1000);
    speed = prev.speed === null || prev.speed <= 0 ? instant : prev.speed * 0.6 + instant * 0.4;
    speedTracks.set(row.id, { downloaded: row.downloaded, t: now, speed, state: row.state });
  } else if (prev && active && previouslyActive && row.downloaded >= prev.downloaded) {
    // No new bytes this tick (persist cadence): keep the last
    // measured speed and the original timestamp so the next
    // delta is averaged over the true window. Only a real
    // 2s stall reads as 0.
    speed = now - prev.t >= 2000 ? 0 : prev.speed;
    speedTracks.set(row.id, { ...prev, speed, state: row.state });
  } else {
    speedTracks.set(row.id, { downloaded: row.downloaded, t: now, speed, state: row.state });
  }

  const old = prevViews.get(row.id);
  if (old && old.speedBps === speed && sameSnapshotValue(prevRows.get(row.id), row)) {
    return old;
  }

  const size = row.size;
  const progress = size !== null && size > 0 ? Math.min(1, Math.max(0, row.downloaded / size)) : null;
  const etaSeconds =
    size !== null && speed !== null && speed > 10 ? Math.max(0, (size - row.downloaded) / speed) : null;
  const view: ViewDownload = {
    ...row,
    name: row.filename ?? nameFromUrl(row.final_url ?? row.url),
    progress,
    speedBps: speed,
    etaSeconds,
  };
  prevRows.set(row.id, row);
  prevViews.set(row.id, view);
  return view;
}

function parseHash(): { view: ViewName; section: string; detailId: string | null } {
  const h = window.location.hash.replace(/^#\/?/, "");
  const [head, section] = h.split("/");
  switch (head) {
    case "download": return { view: "downloads", section: "", detailId: section || null };
    case "settings": return { view: "settings", section: section || "general", detailId: null };
    case "queues": return { view: "queues", section: "", detailId: null };
    case "rules": return { view: "rules", section: "", detailId: null };
    case "history": return { view: "history", section: "", detailId: null };
    case "media": return { view: "media", section: "", detailId: null };
    case "torrents": return { view: "torrents", section: "", detailId: null };
    case "scheduler": return { view: "scheduler", section: "", detailId: null };
    default: return { view: "downloads", section: "", detailId: null };
  }
}

let mediaRefreshInFlight = false;
const downloadActionsInFlight = new Set<string>();

async function runDownloadAction(command: "pause" | "resume" | "cancel", id: string, refreshOnFailure = true): Promise<void> {
  if (downloadActionsInFlight.has(id)) throw new Error("Another action for this download is still pending. Wait and check its status.");
  downloadActionsInFlight.add(id);
  // Optimistic (P0): reflect the action in the same tick; the next
  // snapshot confirms or corrects it, and a failed request rolls back
  // to the previous row and refreshes. Resume shows "queued" (honest:
  // it may wait for a slot) rather than pretending bytes are flowing.
  const optimisticState = command === "pause" ? "paused" : command === "cancel" ? "cancelled" : "queued";
  const previous = useStore.getState().downloads.find((d) => d.id === id);
  if (previous && previous.state !== optimisticState) {
    useStore.setState((s) => ({
      downloads: s.downloads.map((d) =>
        d.id === id
          ? { ...d, state: optimisticState, speedBps: null, etaSeconds: null, error: command === "resume" ? null : d.error }
          : d),
    }));
  }
  try {
    await getTransport().command(command, { id });
  } catch (e) {
    if (previous) {
      useStore.setState((s) => ({
        downloads: s.downloads.map((d) => (d.id === id && d.state === optimisticState ? previous : d)),
      }));
    }
    if (refreshOnFailure) void useStore.getState().refreshSnapshot();
    throw new Error(`${errText(e).replace(/\.$/, "")}. The request outcome may be unknown; check the download status before retrying.`);
  } finally {
    downloadActionsInFlight.delete(id);
  }
}

export const useStore = create<State>()((set, get) => ({
  downloads: [],
  total: 0,
  segments: [],
  detailId: null,
  selectedId: null,
  selectionSyncStatus: "ready",
  checkedIds: [],
  anchorId: null,
  logs: {},
  globalSpeedHistory: [],
  selectedSpeedHistory: [],
  mediaJobs: [],
  mediaJobsStatus: "loading",
  settings: null,
  lastKnownSettings: null,
  settingsStatus: "loading",
  queues: [],
  categories: [],
  rules: [],
  listsStatus: "loading",
  autostart: null,
  autostartBusy: false,
  diskFreeBytes: null,
  theme: "system",
  language: "en",
  motion: "full",
  mode: "advanced",
  density: "comfortable",
  accent: "default",
  savedFilters: [],
  developer: false,
  clipboardWatch: null,
  notifications: null,
  privacyPreferencesBusy: false,
  uiSettingsUnavailable: false,
  view: "downloads",
  settingsSection: "general",
  sidebarFilter: { kind: "all" },
  searchQuery: "",
  addDialog: null,
  pendingDeepLinks: [],
  reviewPendingDeepLink: () => set((s) => {
    const next = s.pendingDeepLinks[0];
    if (s.addDialog || next === undefined) return s;
    return { addDialog: { initialUrl: next, deferProbe: true }, pendingDeepLinks: s.pendingDeepLinks.slice(1) };
  }),
  externalTorrent: null,
  pendingExternalTorrents: [],
  reviewPendingExternalTorrent: () => {
    const state = get();
    const next = state.pendingExternalTorrents[0];
    if (state.addDialog || state.externalTorrent || next === undefined) return;
    set({ externalTorrent: next, pendingExternalTorrents: state.pendingExternalTorrents.slice(1) });
    get().setView("torrents");
  },
  clearExternalTorrent: () => set({ externalTorrent: null }),
  openTorrentFlow: (url: string) => {
    // Add-dialog auto-detect (docs/04 §7.3): a magnet routes into the
    // torrent flow with its add dialog prefilled.
    set({ addDialog: null, externalTorrent: { kind: "magnet", url } });
    get().setView("torrents");
  },
  mediaUrlDraft: null,
  setMediaUrlDraft: (url: string | null) => set({ mediaUrlDraft: url }),
  paletteOpen: false,
  shortcutsOpen: false,
  onboardingOpen: false,
  confirm: null,
  lastRemoval: null,
  clipboardUrl: null,
  clipboardDismissed: false,
  interrupted: 0,
  recoveryDismissed: false,
  safeMode: false,
  startupError: null,
  snapshotUnavailable: false,
  snapshotListenerFailed: false,
  eventListenerFailures: [],
  trayNavigationStatus: "ready",
  bulkAction: null,
  ready: false,

  init: () => {
    if (initializing) return initializing;
    const run = async () => {
      set({ startupError: null, ready: false });
      const t = getTransport();
      try {
        const ui = await t.getUiSettings();
        const theme = (ui["ui_theme"] as ThemePref) || "system";
        const motion = (ui["ui_motion"] as MotionPref) || "full";
        const mode = (ui["ui_mode"] as ModePref) || "advanced";
        const density = (ui["ui_density"] as DensityPref) || "comfortable";
        const accent = (ui["ui_accent"] as string) || "default";
        const savedFilters = parseSavedFilters(ui["ui_saved_filters"]);
        const developer = ui["ui_developer"] === "1";
        setDeveloperDetail(developer);
        set({
          theme, motion, mode, density, accent, savedFilters, developer,
          clipboardWatch: ui["ui_clipboard_watch"] !== "0",
          notifications: ui["ui_notifications"] !== "0",
        });
        const root = document.documentElement;
        applyThemeToDom(theme);
        root.dataset["motion"] = motion;
        root.dataset["density"] = density;
        applyAccentToDom(accent);
      } catch { set({ uiSettingsUnavailable: true }); }

      // Do not expose a usable shell until startup and the first real snapshot succeed.
      try {
        // First launch can take a while (migrations, seeding, manifest
        // repair), and the very first IPC answers can be rejected while
        // the main thread finishes wiring. Retry a rejected status read
        // for up to ~15 s instead of failing straight into the error
        // page; the splash keeps the user informed either way.
        let st: Awaited<ReturnType<typeof t.getStartupState>> | null = null;
        for (let i = 0; i < 60 && !st; i++) {
          try {
            st = await t.getStartupState();
          } catch {
            await new Promise((r) => setTimeout(r, 250));
          }
        }
        if (!st) {
          set({ startupError: "Getrix could not reach its desktop services. Quit and restart Getrix; reinstall the app if this keeps happening." });
          return;
        }
        // Wait for readiness for up to ~20 s as before; the splash keeps
        // the user informed.
        for (let i = 0; i < 100 && !st.ready && !st.error; i++) {
          await new Promise((r) => setTimeout(r, 200));
          st = await t.getStartupState();
        }
        if (st.error) {
          set({ startupError: st.error, safeMode: st.safeMode });
          return;
        }
        if (!st.ready) {
          set({ startupError: "The desktop backend is still starting. Try again, or quit and restart Getrix." });
          return;
        }
        const snapshot = await t.getSnapshot(get().selectedId);
        get().applySnapshot(snapshot);
        await t.finishStartup();
        const ui = await t.getUiSettings().catch(() => null);
        if (ui) {
          const theme = (ui["ui_theme"] as ThemePref) || "system";
          const motion = (ui["ui_motion"] as MotionPref) || "full";
          const mode = (ui["ui_mode"] as ModePref) || "advanced";
          const density = (ui["ui_density"] as DensityPref) || "comfortable";
          const accent = (ui["ui_accent"] as string) || "default";
          applyThemeToDom(theme);
          document.documentElement.dataset["motion"] = motion;
          document.documentElement.dataset["density"] = density;
          applyAccentToDom(accent);
          const raw = ui["ui_language"];
          const lng = typeof raw === "string" ? raw : "en";
          void import("../i18n").then((m) => m.setLanguage(lng));
          const developer = ui["ui_developer"] === "1";
          setDeveloperDetail(developer);
          set({ theme, motion, mode, density, accent, savedFilters: parseSavedFilters(ui["ui_saved_filters"]), language: lng, developer });
        }
        set({
          interrupted: st.interrupted, safeMode: st.safeMode, ready: true,
          uiSettingsUnavailable: !ui,
          clipboardWatch: ui ? ui["ui_clipboard_watch"] !== "0" : null,
          notifications: ui ? ui["ui_notifications"] !== "0" : null,
          onboardingOpen: ui ? ui["ui_onboarded"] !== "1" : false,
        });
      } catch {
        set({ startupError: "Getrix could not finish opening or read download data. Try again, or quit and restart Getrix." });
        return;
      }

      await get().refreshBackendSettings();
      await get().refreshLists();
      await get().refreshDiskFree();
      try { await get().refreshAutostart(); } catch { /* settings view reports unavailable */ }

      get().applyHash();
      // Listeners are process-lifetime: a remount/second init must not
      // double-register them (duplicate toasts and deep-link handling).
      if (!listenersInstalled) {
        listenersInstalled = true;
        const listenerFailed = () => set({ snapshotListenerFailed: true });
        t.onSnapshot((raw) => get().applySnapshot(raw), listenerFailed);
        t.onSnapshotUnavailable(() => set({ snapshotUnavailable: true }), listenerFailed);
        t.onEvent((e) => get().handleEvent(e));
        listen<{ view: string; url?: string; id?: string }>("dialog_navigate", (e) => {
          const p = e.payload;
          get().handleDialogNavigate(p.view, p.url, p.id);
        }).catch(() => { /* a dropped routing event only skips a view switch */ });
      }
      try {
        const snap = await t.getSnapshot(get().selectedId);
        get().applySnapshot(snap);
      } catch { /* snapshot events will follow */ }
    };
    initializing = run().finally(() => { initializing = null; });
    return initializing;
  },

  // Standalone dialog windows (add/finish) load just enough to render the
  // form: theme, categories, queues and save path — no snapshot, no startup
  // handshake, no listeners.
  initDialog: () => {
    if (dialogInitializing) return dialogInitializing;
    const run = async () => {
      const t = getTransport();
      try {
        const ui = await t.getUiSettings();
        const theme = (ui["ui_theme"] as ThemePref) || "system";
        const motion = (ui["ui_motion"] as MotionPref) || "full";
        const density = (ui["ui_density"] as DensityPref) || "comfortable";
        const accent = (ui["ui_accent"] as string) || "default";
        applyThemeToDom(theme);
        document.documentElement.dataset["motion"] = motion;
        document.documentElement.dataset["density"] = density;
        applyAccentToDom(accent);
        const raw = ui["ui_language"];
        const lng = typeof raw === "string" ? raw : "en";
        void import("../i18n").then((m) => m.setLanguage(lng));
        const developer = ui["ui_developer"] === "1";
        setDeveloperDetail(developer);
        set({
          theme, motion, density, accent, savedFilters: parseSavedFilters(ui["ui_saved_filters"]), language: lng, developer,
          clipboardWatch: ui["ui_clipboard_watch"] !== "0",
          notifications: ui["ui_notifications"] !== "0",
        });
      } catch { /* the dialog still works with defaults */ }
      await get().refreshBackendSettings();
      await get().refreshLists();
      await get().refreshDiskFree();
    };
    dialogInitializing = run().finally(() => { dialogInitializing = null; });
    return dialogInitializing;
  },

  // The standalone add dialog routes torrent/media/downloads navigation
  // back into the main window over an event instead of mutating this
  // window's store.
  handleDialogNavigate: (view, url, id) => {
    if (view === "torrents" && url) get().openTorrentFlow(url);
    else if (view === "media" && url) { get().setMediaUrlDraft(url); get().setView("media"); }
    else if (view === "downloads") {
      get().setView("downloads");
      get().setSidebarFilter({ kind: "all" });
      if (id) get().setSelected(id);
    }
  },

  applySnapshot: (raw) => {
    const now = Date.now();
    const views = raw.downloads.map((r) => adaptRow(r, now));
    const seen = new Set(views.map((v) => v.id));
    for (const id of [...prevViews.keys()]) if (!seen.has(id)) { prevViews.delete(id); prevRows.delete(id); speedTracks.delete(id); prevStates.delete(id); }

    const { selectedId, logs } = get();
    let nextLogs = logs;
    for (const v of views) {
      const prev = prevStates.get(v.id);
      if (prev !== v.state) {
        const entry: LogEntry = {
          t: now,
          text: prev ? `${prev} → ${v.state}` : `state: ${v.state}`,
        };
        const arr = [...(nextLogs[v.id] ?? []), entry].slice(-60);
        nextLogs = { ...nextLogs, [v.id]: arr };
        prevStates.set(v.id, v.state);
      }
    }

    const activeViews = views.filter((v) => v.state === "downloading" || v.state === "probing");
    const globalSpeed = raw.total > views.length || activeViews.some((v) => v.speedBps === null)
      ? null : activeViews.reduce((sum, v) => sum + (v.speedBps ?? 0), 0);
    const selected = selectedId ? views.find((v) => v.id === selectedId) : undefined;
    set((s) => ({
      downloads: views,
      snapshotUnavailable: false,
      total: raw.total,
      segments: selectedId && seen.has(selectedId)
        ? (raw.segments && raw.selected_id === selectedId ? raw.segments.filter((segment) => segment.download_id === selectedId) : s.segments)
        : [],
      logs: nextLogs,
      globalSpeedHistory: globalSpeed === null ? s.globalSpeedHistory : [...s.globalSpeedHistory, globalSpeed].slice(-600),
      selectedSpeedHistory: selected?.speedBps == null ? s.selectedSpeedHistory : [...s.selectedSpeedHistory, selected.speedBps].slice(-600),
      // A limited or late snapshot is not proof that the selected record was removed.
      selectedId,
      checkedIds: s.checkedIds.filter((id) => seen.has(id)),
    }));
  },

  refreshSnapshot: async () => {
    try {
      const snapshot = await getTransport().getSnapshot(get().selectedId);
      get().applySnapshot(snapshot);
    } catch {
      set({ snapshotUnavailable: true });
    }
  },

  handleEvent: (e) => {
    switch (e.type) {
      case "external_torrent":
        if (get().pendingExternalTorrents.length >= 16) {
          toast.error("Too many torrent inputs are waiting for review. This incoming item was not kept.");
        } else {
          set((s) => ({ pendingExternalTorrents: [...s.pendingExternalTorrents, e.input] }));
        }
        break;
      case "external_torrent_rejected":
        toast.error(`${e.count} torrent input${e.count === 1 ? " was" : "s were"} not kept. The queue may be full, the input too large, or the file unreadable.`);
        break;
      case "external_torrent_delivery_error":
        toast.error(e.retrying ? "Torrent input delivery failed and will retry. Check existing inputs before resending." : "Torrent input listening is unavailable. Restart Getrix to retry.");
        break;
      case "clipboard_url_detected":
        if (get().clipboardWatch) set({ clipboardUrl: e.url, clipboardDismissed: false });
        break;
      case "file_drop_unsupported":
        toast.info("Only links and .torrent files can be dropped here.");
        break;
      case "download_completed": {
        pushNotification("completed",
          e.count === 1 ? "Download complete" : `${e.count} downloads completed`,
          e.names.slice(0, 3).join(", "),
          `completed:${e.ids.join(",")}`);
        // The Notifications toggle covers native notices and in-app toasts
        // alike (settings copy); errors always surface regardless.
        if (get().notifications === false) break;
        const desc = e.names.slice(0, 3).join(", ") + (e.names.length > 3 ? ` +${e.names.length - 3} more` : "");
        const first = e.ids[0];
        if (e.count === 1 && first) {
          // Actions act on the real record behind this notice; the backend
          // event supplies the id, so names are never re-matched.
          toast.success("Download complete", {
            description: desc,
            action: { label: "Open file", onClick: () => { void getTransport().openFile(first).catch((err) => toast.error(errText(err))); } },
            cancel: { label: "Open folder", onClick: () => { void getTransport().revealInFolder(first).catch((err) => toast.error(errText(err))); } },
          });
        } else {
          toast.success(`${e.count} downloads completed`, {
            description: desc,
            action: { label: "Open", onClick: () => { get().setView("downloads"); } },
            ...(first
              ? { cancel: { label: "Open folder", onClick: () => { void getTransport().revealInFolder(first).catch((err) => toast.error(errText(err))); } } }
              : {}),
          });
        }
        // One-time first-download tip: persisted so it ever shows once.
        if (!firstDownloadTipPending) {
          firstDownloadTipPending = true;
          void (async () => {
            try {
              const ui = await getTransport().getUiSettings();
              if (ui["ui_first_download_tip_shown"] === "1") return;
              await getTransport().setUiSetting("ui_first_download_tip_shown", "1");
              toast.info("Tip: right-click a download to set its speed limit or priority.", { duration: 9000 });
            } catch {
              firstDownloadTipPending = false; // retry on the next completion
            }
          })();
        }
        break;
      }
      case "download_failed": {
        const names = e.names.slice(0, 3).join(", ") + (e.names.length > 3 ? ` +${e.names.length - 3} more` : "");
        pushNotification("failed",
          e.count === 1 ? "Download failed" : `${e.count} downloads failed`,
          names,
          `failed:${e.names.join(",")}`);
        toast.error(e.count === 1 ? "Download failed" : `${e.count} downloads failed`, {
          id: `download-failed:${e.names.join(",")}`,
          description: `${names} — open the download to see what to do, or retry.`,
        });
        break;
      }
      case "notification_action": {
        // Native notification buttons and body clicks (docs/04 §7.9). A
        // missing or evicted target falls back to the list, never a guess.
        if (e.action === "dismiss") break;
        const first = e.ids[0];
        if (e.action === "reveal" && first) {
          void getTransport().revealInFolder(first).catch((err) => toast.error(errText(err)));
        } else if (first) {
          get().openDownload(first);
        } else {
          get().setView("downloads");
        }
        break;
      }
      case "deep_link_add": {
        // Seal-style quick sheet (native QuickShareActivity) confirmed
        // a download: start it directly, no add sheet / main UI review.
        if (e.url.startsWith("getrixquick:")) {
          try {
            const q = JSON.parse(e.url.slice("getrixquick:".length)) as {
              kind?: string; url?: string; preset?: string; entries?: string[];
              format_selector?: string; format_ids?: string[]; merge_output_format?: string;
              title?: string; thumbnail?: string;
            };
            const preset = q.preset ?? "best";
            void (async () => {
              try {
                if (q.kind === "media" && q.url) {
                  const urls = q.entries?.length ? q.entries : [q.url];
                  for (const u of urls) {
                    await getTransport().command("media_download", {
                      url: u, preset,
                      // Real probed quality from the quick sheet:
                      // selector already carries its audio leg.
                      ...(q.format_selector ? { format_selector: q.format_selector } : {}),
                      ...(q.format_ids?.length ? { format_ids: q.format_ids } : {}),
                      ...(q.title ? { title: q.title } : {}),
                      ...(q.thumbnail ? { thumbnail: q.thumbnail } : {}),
                      merge_output_format: q.merge_output_format ?? (preset !== "audio" ? "mp4" : undefined),
                      mode: "delegate",
                    });
                  }
                  toast.success(urls.length > 1 ? `${urls.length} downloads added` : "Download added");
                } else if (q.kind === "torrent" && q.url) {
                  await getTransport().command(
                    q.url.startsWith("magnet:") ? "torrent_add_magnet" : "torrent_add_url",
                    q.url.startsWith("magnet:") ? { magnet: q.url } : { url: q.url });
                  toast.success("Torrent added");
                } else if (q.url) {
                  await get().addDownload({ url: q.url });
                  toast.success("Download added");
                }
                void get().refreshMediaJobs?.();
              } catch (err) { toast.error(errText(err)); }
            })();
          } catch { toast.error("Couldn't start that download"); }
          break;
        }
        // In-app routes from the extension/browser (getrix://media,
        // getrix://settings/…) navigate instead of offering a download.
        let url = e.url;
        if (url.startsWith("getrix://")) {
          let parsed: URL | null = null;
          try { parsed = new URL(url); } catch { parsed = null; }
          const host = parsed?.host ?? "";
          if (host === "media") {
            const target = parsed?.searchParams.get("url") ?? undefined;
            if (target) get().handleDialogNavigate("media", target);
            else get().setView("media");
            break;
          }
          if (host === "settings") {
            const section = (parsed?.pathname ?? "").replace(/^\//, "") || "general";
            get().setView("settings", section);
            break;
          }
          // Legacy link capture: getrix://?url=… → plain download URL.
          const legacy = parsed?.searchParams.get("url");
          if (!legacy) break;
          url = legacy;
        }
        if (get().addDialog || get().pendingDeepLinks.length > 0) {
          if (get().pendingDeepLinks.length >= 16) {
            toast.error("Too many links are waiting for review. This incoming link was not kept.");
          } else {
            set((s) => ({ pendingDeepLinks: [...s.pendingDeepLinks, url] }));
          }
        } else {
          set({ addDialog: { initialUrl: url, deferProbe: true } });
        }
        break;
      }
      case "deep_link_overflow":
        toast.error(`${e.count} incoming link${e.count === 1 ? " was" : "s were"} not kept because the waiting queue was full or the link was too long.`);
        break;
      case "deep_link_delivery_error":
        toast.error(e.retrying ? "Incoming link delivery failed and will retry. Check existing links before resending." : "Incoming link listening is unavailable. Restart Getrix to retry.");
        break;
      case "open_add_dialog":
        if (get().addDialog) {
          toast.info("Finish or close the current add dialog first.");
        } else {
          set({ addDialog: { initialUrl: get().clipboardUrl ?? undefined, deferProbe: true } });
        }
        break;
      case "add_dialog_delivery_error":
        toast.error(e.retrying ? "The tray add request could not be read and will retry. Check before repeating it." : "Tray add requests are unavailable. Restart Getrix to retry.");
        break;
      case "tray_open_download":
        get().openDownload(e.id);
        break;
      case "tray_navigation_status":
        set({ trayNavigationStatus: e.status });
        break;
      case "event_listener_error":
        set((s) => ({ eventListenerFailures: s.eventListenerFailures.includes(e.event) ? s.eventListenerFailures : [...s.eventListenerFailures, e.event] }));
        break;
    }
  },

  setSelected: (id) => {
    if (get().selectedId !== id) {
      set({ selectedId: id, anchorId: id, segments: [], selectedSpeedHistory: [] });
    } else {
      set({ anchorId: id });
    }
    const sequence = ++selectionSequence;
    set({ selectionSyncStatus: "pending" });
    void Promise.resolve().then(() => getTransport().setSelected(id)).then(() => {
      if (sequence === selectionSequence) set({ selectionSyncStatus: "ready" });
    }).catch(() => {
      if (sequence === selectionSequence) set({ selectionSyncStatus: "unavailable" });
    });
  },

  toggleChecked: (id) => {
    set((s) => ({
      checkedIds: s.checkedIds.includes(id) ? s.checkedIds.filter((x) => x !== id) : [...s.checkedIds, id],
      anchorId: id,
    }));
  },

  rangeSelect: (toId, orderedIds) => {
    const { anchorId } = get();
    if (!anchorId) { get().toggleChecked(toId); return; }
    const a = orderedIds.indexOf(anchorId);
    const b = orderedIds.indexOf(toId);
    if (a < 0 || b < 0) return;
    const [lo, hi] = a < b ? [a, b] : [b, a];
    set({ checkedIds: orderedIds.slice(lo, hi + 1) });
  },

  clearChecked: () => set({ checkedIds: [] }),

  setView: (view, section) => {
    const hash = view === "settings" ? `#/settings/${section ?? "general"}` : view === "downloads" ? "#/" : `#/${view}`;
    if (window.location.hash !== hash) window.location.hash = hash;
    else get().applyHash();
  },

  applyHash: () => {
    const { view, section, detailId } = parseHash();
    set({ view, settingsSection: section, detailId });
  },

  openDownload: (id) => {
    get().setSelected(id);
    const hash = `#/download/${id}`;
    if (window.location.hash !== hash) window.location.hash = hash;
    else get().applyHash();
  },

  closeDownload: () => {
    if (window.location.hash !== "#/") window.location.hash = "#/";
    else get().applyHash();
  },

  setSidebarFilter: (f) => set({ sidebarFilter: f }),
  setSearchQuery: (q) => set({ searchQuery: q }),

  setTheme: (theme) => {
    const prev = get().theme;
    return savePreference("ui_theme", theme, () => {
      applyThemeToDom(theme);
      set({ theme });
    }, () => { applyThemeToDom(prev); set({ theme: prev }); });
  },
  setMotion: (motion) => {
    const prev = get().motion;
    return savePreference("ui_motion", motion, () => {
      document.documentElement.dataset["motion"] = motion;
      set({ motion });
    }, () => { document.documentElement.dataset["motion"] = prev; set({ motion: prev }); });
  },
  setAccent: (accent) => {
    const prev = get().accent;
    return savePreference("ui_accent", accent, () => {
      applyAccentToDom(accent);
      set({ accent });
    }, () => { applyAccentToDom(prev); set({ accent: prev }); });
  },
  saveFilter: async (query) => {
    const q = query.trim();
    if (!q) return;
    const current = get().savedFilters;
    if (current.some((f) => f.query === q)) return;
    const next = [...current, { id: `sf-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`, name: q, query: q }];
    await getTransport().setUiSetting("ui_saved_filters", JSON.stringify(next));
    set({ savedFilters: next });
  },
  removeFilter: async (id) => {
    const next = get().savedFilters.filter((f) => f.id !== id);
    await getTransport().setUiSetting("ui_saved_filters", JSON.stringify(next));
    set({ savedFilters: next });
  },
  toggleFilterPin: async (id) => {
    const next = get().savedFilters.map((f) => (f.id === id ? { ...f, pinned: !f.pinned } : f));
    await getTransport().setUiSetting("ui_saved_filters", JSON.stringify(next));
    set({ savedFilters: next });
  },
  setMode: (mode) => {
    const prev = get().mode;
    return savePreference("ui_mode", mode, () => set({ mode }), () => set({ mode: prev }));
  },
  setDeveloper: (enabled) => {
    const prev = get().developer;
    return savePreference("ui_developer", enabled ? "1" : "0", () => {
      setDeveloperDetail(enabled);
      set({ developer: enabled });
    }, () => { setDeveloperDetail(prev); set({ developer: prev }); });
  },
  setDensity: (density) => {
    const prev = get().density;
    return savePreference("ui_density", density, () => {
      document.documentElement.dataset["density"] = density;
      set({ density });
    }, () => { document.documentElement.dataset["density"] = prev; set({ density: prev }); });
  },
  setLanguage: (lng) => {
    const prev = get().language;
    const apply = (v: string) => {
      set({ language: v });
      void import("../i18n").then((m) => m.setLanguage(v));
    };
    // Browser extension reads ui_language via get_settings on its next sync.
    return savePreference("ui_language", lng, () => apply(lng), () => apply(prev));
  },
  refreshPrivacyPreferences: async () => {
    if (get().privacyPreferencesBusy) throw new Error("A preference update is already in progress.");
    set({ privacyPreferencesBusy: true });
    try {
      const ui = await getTransport().getUiSettings();
      const watching = ui["ui_clipboard_watch"] !== "0";
      set({ clipboardWatch: watching, notifications: ui["ui_notifications"] !== "0", ...(watching ? {} : { clipboardUrl: null, clipboardDismissed: true }) });
    } catch (e) { set({ clipboardWatch: null, notifications: null, clipboardUrl: null, clipboardDismissed: true }); throw e; }
    finally { set({ privacyPreferencesBusy: false }); }
  },
  setClipboardWatch: async (on) => {
    if (get().privacyPreferencesBusy) throw new Error("A preference update is already in progress.");
    const prev = get().clipboardWatch;
    // Optimistic: flip now, roll back if the write fails.
    set({ privacyPreferencesBusy: true, clipboardWatch: on, ...(on ? {} : { clipboardUrl: null, clipboardDismissed: true }) });
    try {
      await getTransport().setUiSetting("ui_clipboard_watch", on ? "1" : "0");
    } catch (e) { set({ clipboardWatch: prev, clipboardUrl: null, clipboardDismissed: true }); throw e; }
    finally { set({ privacyPreferencesBusy: false }); }
  },
  setNotifications: async (on) => {
    if (get().privacyPreferencesBusy) throw new Error("A preference update is already in progress.");
    const prev = get().notifications;
    set({ privacyPreferencesBusy: true, notifications: on });
    try {
      await getTransport().setUiSetting("ui_notifications", on ? "1" : "0");
    } catch (e) { set({ notifications: prev }); throw e; }
    finally { set({ privacyPreferencesBusy: false }); }
  },
  refreshAutostart: async () => {
    if (get().autostartBusy) throw new Error("The login startup setting is already being checked.");
    set({ autostartBusy: true });
    try { set({ autostart: await getTransport().getAutostart() }); }
    catch (e) { set({ autostart: null }); throw e; }
    finally { set({ autostartBusy: false }); }
  },
  setAutostart: async (on) => {
    if (get().autostartBusy) throw new Error("The login startup setting is already being checked.");
    // Optimistic flip; reconciled against the OS value below.
    set({ autostartBusy: true, autostart: on });
    let observed: boolean | null = null;
    try {
      const t = getTransport();
      await t.setAutostart(on);
      observed = await t.getAutostart();
      set({ autostart: observed });
      if (observed !== on) throw new Error("The operating system reports a different startup setting.");
    } catch (e) { set({ autostart: observed }); throw e; }
    finally { set({ autostartBusy: false }); }
  },

  refreshBackendSettings: () => {
    const operation = settingsWrites.then(async () => {
      const sequence = ++settingsSequence;
      set({ settingsStatus: "loading" });
      try {
        const settings = await getTransport().command<BackendSettings>("get_settings");
        if (sequence !== settingsSequence) return;
        const pathChanged = get().settings?.default_save_path !== settings.default_save_path;
        set({ settings, lastKnownSettings: settings, settingsStatus: "ready", ...(pathChanged ? { diskFreeBytes: null } : {}) });
        if (pathChanged) void get().refreshDiskFree();
      } catch {
        if (sequence === settingsSequence) {
          ++diskRefreshSequence;
          set({ settings: null, settingsStatus: "unavailable", diskFreeBytes: null });
        }
      }
    });
    settingsWrites = operation.catch(() => undefined);
    return operation;
  },
  updateSettings: (values) => {
    const operation = settingsWrites.then(async () => {
      const sequence = ++settingsSequence;
      set({ settingsStatus: "loading" });
      try {
        const previousPath = get().settings?.default_save_path;
        const next = await getTransport().command<BackendSettings>("set_settings", { values });
        const pathChanged = previousPath !== next.default_save_path;
        if (sequence === settingsSequence) {
          set({ settings: next, lastKnownSettings: next, settingsStatus: "ready", ...(pathChanged ? { diskFreeBytes: null } : {}) });
          if (pathChanged) void get().refreshDiskFree();
        }
      } catch (e) {
        if (sequence === settingsSequence) {
          ++diskRefreshSequence;
          set({ settings: null, settingsStatus: "unavailable", diskFreeBytes: null });
        }
        throw e;
      }
    });
    settingsWrites = operation.catch(() => undefined);
    return operation;
  },

  refreshLists: async () => {
    const sequence = ++listRefreshSequence;
    const t = getTransport();
    set({ listsStatus: "loading" });
    try {
      const [q, c, r] = await Promise.all([
        t.command<{ items: QueueRow[] }>("queue_list"),
        t.command<{ items: CategoryRow[] }>("category_list"),
        t.command<{ items: RuleRow[] }>("rule_list"),
      ]);
      if (sequence === listRefreshSequence) set({ queues: q.items, categories: c.items, rules: r.items, listsStatus: "ready" });
    } catch {
      if (sequence === listRefreshSequence) set({ listsStatus: "unavailable" });
    }
  },

  refreshDiskFree: async () => {
    const sequence = ++diskRefreshSequence;
    const path = get().settings?.default_save_path;
    if (!path) { set({ diskFreeBytes: null }); return; }
    try {
      const free = await getTransport().diskFree(path);
      if (sequence === diskRefreshSequence && get().settings?.default_save_path === path) set({ diskFreeBytes: free });
    } catch {
      if (sequence === diskRefreshSequence && get().settings?.default_save_path === path) set({ diskFreeBytes: null });
    }
  },

  openAdd: (initialUrl, options) => {
    if (get().addDialog) {
      toast.info("Finish or close the current add dialog first.");
      return;
    }
    set({ addDialog: { ...options, ...(initialUrl ? { initialUrl } : {}) }, clipboardDismissed: true });
  },
  closeAdd: () => set({ addDialog: null }),
  setPaletteOpen: (open) => set({ paletteOpen: open }),
  setShortcutsOpen: (open) => set({ shortcutsOpen: open }),
  setOnboardingOpen: (open) => set({ onboardingOpen: open }),
  askConfirm: (c) => set({ confirm: c }),
  dismissClipboard: () => set({ clipboardUrl: null, clipboardDismissed: true }),
  dismissRecovery: () => set({ recoveryDismissed: true }),
  finishOnboarding: () => {
    set({ onboardingOpen: false });
    getTransport().setUiSetting("ui_onboarded", "1").catch(() => toast.error("Could not save welcome-screen preference", { description: "The welcome screen may appear again next time." }));
  },

  pause: (id) => runDownloadAction("pause", id),
  refreshMediaJobs: async () => {
    if (mediaRefreshInFlight) return;
    mediaRefreshInFlight = true;
    try {
      const res = await getTransport().command<{ items: MediaJob[] }>("media_jobs");
      if (!res || !Array.isArray(res.items)) throw new Error("Media jobs were not returned");
      const now = Date.now();
      const prevById = new Map(get().mediaJobs.map((j) => [j.id, j]));
      const items = res.items.map((job) => {
        const prev = prevById.get(job.id);
        if (!prev) { mediaSpeedTracks.set(job.id, { downloaded: job.progress.downloaded_bytes ?? 0, t: now, speed: job.progress.speed }); return job; }
        const activeStates = ["queued", "extracting", "downloading_video", "downloading_audio", "merging", "post_processing", "paused"];
        const bothActive = activeStates.includes(prev.state) && activeStates.includes(job.state);
        const progress = { ...job.progress };
        if (bothActive) {
          // Monotonic: estimates/stream switches must not move
          // the card backwards.
          if (prev.progress.overall_percent != null && progress.overall_percent != null) {
            progress.overall_percent = Math.max(prev.progress.overall_percent, progress.overall_percent);
          }
          if (prev.progress.downloaded_bytes != null && progress.downloaded_bytes != null) {
            progress.downloaded_bytes = Math.max(prev.progress.downloaded_bytes, progress.downloaded_bytes);
          }
        }
        // Speed: yt-dlp's field is often 0/null early; derive from
        // the byte delta over the real window instead of 0 B/s.
        const track = mediaSpeedTracks.get(job.id);
        const downloaded = progress.downloaded_bytes ?? 0;
        if (track && downloaded > track.downloaded && now > track.t) {
          const instant = (downloaded - track.downloaded) / ((now - track.t) / 1000);
          const derived = track.speed && track.speed > 0 ? track.speed * 0.6 + instant * 0.4 : instant;
          mediaSpeedTracks.set(job.id, { downloaded, t: now, speed: derived });
          if (!progress.speed || progress.speed <= 0) progress.speed = derived;
        } else if (!track) {
          mediaSpeedTracks.set(job.id, { downloaded, t: now, speed: progress.speed });
        } else if ((!progress.speed || progress.speed <= 0) && track.speed && now - track.t < 2000) {
          progress.speed = track.speed;
        }
        if ((!progress.eta_seconds || progress.eta_seconds <= 0)
          && progress.speed && progress.speed > 10
          && progress.total_bytes && progress.downloaded_bytes != null
          && progress.total_bytes > progress.downloaded_bytes) {
          progress.eta_seconds = (progress.total_bytes - progress.downloaded_bytes) / progress.speed;
        }
        return { ...job, progress };
      });
      set({ mediaJobs: items, mediaJobsStatus: "ready" });
    } catch {
      set({ mediaJobsStatus: "unavailable" });
    } finally {
      mediaRefreshInFlight = false;
    }
  },
  resume: (id) => runDownloadAction("resume", id),
  cancel: (id) => runDownloadAction("cancel", id),

  remove: async (ids, deleteFile) => {
    const t = getTransport();
    const uniqueIds = [...new Set(ids)];
    const byId = new Map(get().downloads.map((d) => [d.id, d]));
    const succeeded = new Set<string>();
    let failures = 0;
    let firstError = "";
    for (const id of uniqueIds) {
      try {
        await t.command("remove", { id, delete_file: deleteFile });
        succeeded.add(id);
      } catch (e) {
        failures += 1;
        if (!firstError) firstError = errText(e);
      }
    }
    if (succeeded.size > 0) {
      set((s) => ({ checkedIds: s.checkedIds.filter((id) => !succeeded.has(id)) }));
      const selected = get().selectedId;
      if (selected && succeeded.has(selected)) get().setSelected(null);
      const count = succeeded.size;
      // Spec §1.5: list-only removal is undoable for 8s; file deletion confirms first.
      if (!deleteFile) {
        const rows = [...succeeded]
          .map((id) => byId.get(id))
          .filter((d): d is NonNullable<typeof d> => Boolean(d))
          .map((d) => ({
            url: d.url,
            save_path: d.save_path,
            filename: d.filename,
            queue_id: d.queue_id,
            category_id: d.category_id,
            connections: d.connections,
            speed_limit_bps: d.speed_limit_bps,
            referer: d.referer,
            priority: d.priority,
          }));
        set({ lastRemoval: { rows } });
        toast.success(`${count} download${count === 1 ? "" : "s"} removed from the list`, {
          description: "Files stay on disk. Undo restores the list entries.",
          duration: 8000,
          action: {
            label: "Undo",
            onClick: () => { void get().undoLastRemoval(); },
          },
        });
      } else {
        toast.success(`${count} download${count === 1 ? "" : "s"} removed`, {
          description: "File cleanup was attempted; files may remain on disk.",
        });
      }
    }
    if (failures > 0) {
      toast.error(failures === 1 ? "Couldn't remove that download" : `Couldn't remove ${failures} downloads`, {
        description: firstError || "Try again in a moment.",
      });
      void get().refreshSnapshot();
    }
  },

  undoLastRemoval: async () => {
    const last = get().lastRemoval;
    if (!last || last.rows.length === 0) {
      toast.error("Nothing to undo");
      return;
    }
    const t = getTransport();
    let restored = 0;
    let failed = 0;
    let firstError = "";
    for (const row of last.rows) {
      try {
        await t.command("add_download", {
          url: row.url,
          save_path: row.save_path || undefined,
          filename: row.filename || undefined,
          queue_id: row.queue_id || undefined,
          category_id: row.category_id || undefined,
          connections: row.connections,
          speed_limit_bps: row.speed_limit_bps,
          referer: row.referer || undefined,
          priority: row.priority,
        });
        restored += 1;
      } catch (e) {
        failed += 1;
        if (!firstError) firstError = errText(e);
      }
    }
    set({ lastRemoval: null });
    void get().refreshSnapshot();
    if (restored > 0) {
      toast.success(`${restored} download${restored === 1 ? "" : "s"} restored to the list`);
    }
    if (failed > 0) {
      toast.error(`${failed} entr${failed === 1 ? "y" : "ies"} could not be restored`, {
        description: firstError,
      });
    }
  },

  runBulkAction: async (action) => {
    const state = get();
    if (state.bulkAction) return;
    if (!state.ready || state.snapshotUnavailable || state.snapshotListenerFailed) {
      toast.error("Download status is unavailable", { description: "Reconnect updates before using a bulk action." });
      return;
    }
    if (state.total > state.downloads.length) {
      toast.error("The full download list is unavailable", { description: "Bulk actions are disabled; use individual controls." });
      return;
    }
    const targets = state.downloads.filter((d) => action === "pause"
      ? d.state === "downloading" || d.state === "probing"
      : d.state === "paused" || d.state === "failed" || d.state === "cancelled");
    if (targets.length === 0) return;
    set({ bulkAction: action });
    try {
      let failed = 0;
      for (const d of targets) {
        try { await runDownloadAction(action, d.id, false); }
        catch { failed += 1; }
      }
      if (failed > 0) {
        toast.error(`${failed} ${action} request${failed === 1 ? "" : "s"} could not be confirmed`, {
          description: "Some outcomes may be unknown. Check each download's status before retrying.",
        });
        void get().refreshSnapshot();
      }
    } finally {
      set({ bulkAction: null });
    }
  },

  pauseAll: () => get().runBulkAction("pause"),
  resumeAll: () => get().runBulkAction("resume"),

  addDownload: async (params) => {
    return getTransport().command<DownloadRow>("add_download", params);
  },

  addBatch: async (urls, params) => {
    return getTransport().command<BatchAddResult>("add_batch", { ...params, urls });
  },
}));
