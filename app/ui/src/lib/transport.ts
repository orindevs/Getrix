// The UI uses the real Tauri IPC backend only.
// The store only ever talks to this interface (docs/08 §5 data contracts).
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type {
  AppInfo, BrowserStatus, DmErrorJson, RawSnapshot,
  StartupState, UiEvent, ExternalTorrent,
} from "./types";

export interface Transport {
  readonly kind: "tauri";
  command<T>(cmd: string, payload?: Record<string, unknown>): Promise<T>;
  getSnapshot(selectedId?: string | null): Promise<RawSnapshot>;
  onSnapshot(cb: (s: RawSnapshot) => void, onError: () => void): () => void;
  onSnapshotUnavailable(cb: () => void, onError: () => void): () => void;
  onEvent(cb: (e: UiEvent) => void): () => void;
  setSelected(id: string | null): Promise<void>;
  getUiSettings(): Promise<Record<string, string>>;
  setUiSetting(key: string, value: string): Promise<void>;
  getStartupState(): Promise<StartupState>;
  finishStartup(): Promise<void>;
  quitApp(): Promise<void>;
  showMainWindow(id?: string): Promise<void>;
  diskFree(path: string): Promise<number | null>;
  appInfo(): Promise<AppInfo>;
  openFile(id: string): Promise<void>;
  revealInFolder(id: string): Promise<void>;
  getAutostart(): Promise<boolean>;
  setAutostart(enabled: boolean): Promise<void>;
  browserStatus(): Promise<BrowserStatus>;
  repairManifests(): Promise<number>;
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

class TauriTransport implements Transport {
  readonly kind = "tauri" as const;
  private selectionUpdate: Promise<void> = Promise.resolve();

  async command<T>(cmd: string, payload: Record<string, unknown> = {}): Promise<T> {
    return invoke<T>("command", { cmdType: cmd, payload });
  }

  async getSnapshot(selectedId?: string | null): Promise<RawSnapshot> {
    return invoke<RawSnapshot>("get_snapshot", { selectedId: selectedId ?? null });
  }

  onSnapshot(cb: (s: RawSnapshot) => void, onError: () => void): () => void {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    // Scope to this window's label: an unscoped listen() matches events
    // emitted to any label, so main would also receive the tray window's
    // stripped snapshot (and vice versa) and the later one would win.
    listen<RawSnapshot>("snapshot", (e) => cb(e.payload), { target: getCurrentWindow().label }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    }).catch(() => { if (!cancelled) onError(); });
    return () => { cancelled = true; unlisten?.(); };
  }

  onSnapshotUnavailable(cb: () => void, onError: () => void): () => void {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen("snapshot-unavailable", () => cb(), { target: getCurrentWindow().label }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    }).catch(() => { if (!cancelled) onError(); });
    return () => { cancelled = true; unlisten?.(); };
  }

  onEvent(cb: (e: UiEvent) => void): () => void {
    const unlisteners: (() => void)[] = [];
    let cancelled = false;
    const sub = <T>(name: string, event: "clipboard suggestions" | "completion notices" | "failure notices" | "notification actions", map: (p: T) => UiEvent) => {
      listen<T>(name, (e) => cb(map(e.payload))).then((fn) => {
        if (cancelled) fn();
        else unlisteners.push(fn);
      }).catch(() => { if (!cancelled) cb({ type: "event_listener_error", event }); });
    };
    sub<{ url: string }>("clipboard_url_detected", "clipboard suggestions", (p) => ({ type: "clipboard_url_detected", url: p.url }));
    sub<{ names: string[]; ids: string[]; count: number }>("download_completed", "completion notices", (p) => ({ type: "download_completed", names: p.names, ids: p.ids ?? [], count: p.count }));
    sub<{ names: string[]; count: number }>("download_failed", "failure notices", (p) => ({ type: "download_failed", names: p.names, count: p.count }));
    sub<{ action: string; ids: string[] }>("notification_action", "notification actions", (p) => ({ type: "notification_action", action: p.action, ids: p.ids ?? [] }));
    // Cosmetic drop notice: safe to miss, so it skips failure bookkeeping.
    listen("file_drop_unsupported", () => cb({ type: "file_drop_unsupported" })).then((fn) => {
      if (cancelled) fn();
      else unlisteners.push(fn);
    }).catch(() => { /* cosmetic notice; safe to miss */ });
    // Links remain in the backend until this listener registers and drains
    // them. Serialize drains so bursts cannot reorder batches.
    let linkDrain: Promise<void> = Promise.resolve();
    let linkRetry: number | undefined;
    let linkDrainFailed = false;
    const drainLinks = () => {
      linkDrain = linkDrain.then(async () => {
        if (cancelled) return;
        const batch = await invoke<{ links: string[]; dropped: number }>("take_pending_deep_links");
        if (cancelled) return;
        linkDrainFailed = false;
        batch.links.forEach((url) => cb({ type: "deep_link_add", url }));
        if (batch.dropped > 0) cb({ type: "deep_link_overflow", count: batch.dropped });
      }).catch(() => {
        if (cancelled) return;
        if (!linkDrainFailed) cb({ type: "deep_link_delivery_error", retrying: true });
        linkDrainFailed = true;
        if (linkRetry === undefined) linkRetry = window.setTimeout(() => { linkRetry = undefined; drainLinks(); }, 3000);
      });
    };
    listen("deep_link_available", drainLinks).then((fn) => {
      if (cancelled) fn(); else { unlisteners.push(fn); drainLinks(); }
    }).catch(() => { if (!cancelled) cb({ type: "deep_link_delivery_error", retrying: false }); });
    let addDrain: Promise<void> = Promise.resolve();
    let addRetry: number | undefined;
    let addDrainFailed = false;
    const drainAdd = () => {
      addDrain = addDrain.then(async () => {
        if (cancelled) return;
        const requested = await invoke<boolean>("take_pending_add_dialog");
        if (cancelled) return;
        addDrainFailed = false;
        if (requested) cb({ type: "open_add_dialog" });
      }).catch(() => {
        if (cancelled) return;
        if (!addDrainFailed) cb({ type: "add_dialog_delivery_error", retrying: true });
        addDrainFailed = true;
        if (addRetry === undefined) addRetry = window.setTimeout(() => { addRetry = undefined; drainAdd(); }, 3000);
      });
    };
    listen("add_dialog_available", drainAdd).then((fn) => {
      if (cancelled) fn(); else { unlisteners.push(fn); drainAdd(); }
    }).catch(() => { if (!cancelled) cb({ type: "add_dialog_delivery_error", retrying: false }); });
    // The last tray selection stays in the backend until a registered main
    // listener drains it. Serialize drains to preserve navigation ordering.
    let trayDrain: Promise<void> = Promise.resolve();
    let trayRetry: number | undefined;
    let trayFailed = false;
    const drainTray = () => {
      trayDrain = trayDrain.then(async () => {
        if (cancelled) return;
        const id = await invoke<string | null>("take_tray_selection");
        if (cancelled) return;
        if (trayFailed) cb({ type: "tray_navigation_status", status: "ready" });
        trayFailed = false;
        if (id) cb({ type: "tray_open_download", id });
      }).catch(() => {
        if (cancelled) return;
        if (!trayFailed) cb({ type: "tray_navigation_status", status: "retrying" });
        trayFailed = true;
        if (trayRetry === undefined) trayRetry = window.setTimeout(() => { trayRetry = undefined; drainTray(); }, 3000);
      });
    };
    listen("tray-navigation-available", drainTray).then((fn) => {
      if (cancelled) fn(); else { unlisteners.push(fn); drainTray(); }
    }).catch(() => { if (!cancelled) cb({ type: "tray_navigation_status", status: "unavailable" }); });
    let torrentDrain: Promise<void> = Promise.resolve();
    let torrentRetry: number | undefined;
    let torrentDrainFailed = false;
    const drainExternal = () => {
      torrentDrain = torrentDrain.then(async () => {
        if (cancelled) return;
        const batch = await invoke<{ items: ExternalTorrent[]; rejected: number }>("take_external_torrents");
        if (cancelled) return;
        torrentDrainFailed = false;
        batch.items.forEach((input) => cb({ type: "external_torrent", input }));
        if (batch.rejected > 0) cb({ type: "external_torrent_rejected", count: batch.rejected });
      }).catch(() => {
        if (cancelled) return;
        if (!torrentDrainFailed) cb({ type: "external_torrent_delivery_error", retrying: true });
        torrentDrainFailed = true;
        if (torrentRetry === undefined) torrentRetry = window.setTimeout(() => { torrentRetry = undefined; drainExternal(); }, 3000);
      });
    };
    listen("external_torrent_available", drainExternal).then((fn) => {
      if (cancelled) fn(); else { unlisteners.push(fn); drainExternal(); }
    }).catch(() => { if (!cancelled) cb({ type: "external_torrent_delivery_error", retrying: false }); });
    return () => { cancelled = true; if (linkRetry !== undefined) window.clearTimeout(linkRetry); if (torrentRetry !== undefined) window.clearTimeout(torrentRetry); if (addRetry !== undefined) window.clearTimeout(addRetry); if (trayRetry !== undefined) window.clearTimeout(trayRetry); unlisteners.forEach((fn) => fn()); };
  }

  async setSelected(id: string | null): Promise<void> {
    // Preserve selection order even if multiple IPC calls overlap.
    const pending = this.selectionUpdate.then(() => invoke<void>("set_selected", { id }));
    this.selectionUpdate = pending.catch(() => undefined);
    await pending;
  }

  async getUiSettings(): Promise<Record<string, string>> {
    return invoke<Record<string, string>>("get_ui_settings");
  }

  async setUiSetting(key: string, value: string): Promise<void> {
    await invoke("set_ui_setting", { key, value });
  }

  async getStartupState(): Promise<StartupState> {
    return invoke<StartupState>("get_startup_state");
  }

  async finishStartup(): Promise<void> { await invoke("finish_startup"); }
  async quitApp(): Promise<void> { await invoke("quit_app"); }
  async showMainWindow(id?: string): Promise<void> { await invoke("show_main_window", { id: id ?? null }); }
  async diskFree(path: string): Promise<number | null> { return invoke<number | null>("disk_free", { path }); }
  async appInfo(): Promise<AppInfo> { return invoke<AppInfo>("app_info"); }
  async openFile(id: string): Promise<void> { await invoke("open_file", { id }); }
  async revealInFolder(id: string): Promise<void> { await invoke("reveal_in_folder", { id }); }
  async getAutostart(): Promise<boolean> { return invoke<boolean>("get_autostart"); }
  async setAutostart(enabled: boolean): Promise<void> { await invoke("set_autostart", { enabled }); }
  async browserStatus(): Promise<BrowserStatus> { return invoke<BrowserStatus>("browser_status"); }
  async repairManifests(): Promise<number> { return invoke<number>("repair_manifests"); }
}

let cached: Transport | undefined;
export function getTransport(): Transport {
  if (!cached) {
    if (!isTauriRuntime()) throw new Error("Getrix requires the desktop application and its backend.");
    cached = new TauriTransport();
  }
  return cached;
}

// Developer options (Settings → Advanced): when off, raw technical
// exceptions are replaced with a friendly message; the app's own
// backend messages stay visible because they are written for people.
let developerDetail = false;
export function setDeveloperDetail(enabled: boolean): void {
  developerDetail = enabled;
}

const FRIENDLY_TECHNICAL_ERROR =
  "Something went wrong. Turn on Developer options in Settings → Advanced to see technical details.";

/** Human-readable text from an unknown thrown value (DmErrorJson or Error). */
export function errText(e: unknown): string {
  if (e && typeof e === "object") {
    const o = e as Partial<DmErrorJson>;
    if (typeof o.message === "string" && o.message) return o.message; // app-authored backend message
  }
  const raw = e instanceof Error ? e.message : String(e);
  return developerDetail ? raw : FRIENDLY_TECHNICAL_ERROR;
}

export function errCode(e: unknown): string {
  if (e && typeof e === "object") {
    const o = e as Partial<DmErrorJson>;
    if (typeof o.code === "string" && o.code) return o.code;
  }
  return "error";
}
