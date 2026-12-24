// Cross-browser shim over chrome.* (Chromium MV3) and browser.*
// (Firefox MV3 event page). One dual callback/promise helper covers
// both API styles; everything else is a thin typed wrapper.

// `browser` exists only on Firefox; `chrome` on both. Read them off
// globalThis so importing this module outside an extension context
// (unit tests) cannot throw a ReferenceError.
const g = globalThis as any;
export const api: any = g.browser ?? g.chrome;
export const isFirefox: boolean = !!g.browser?.runtime?.getBrowserInfo;

function lastError(): string | null {
  try {
    const e = api.runtime?.lastError;
    return e ? String(e.message ?? e) : null;
  } catch {
    return null;
  }
}

/** Invokes a WebExtension API in whichever style the browser prefers. */
export function call<T>(
  thunk: (cb?: (r: T) => void) => unknown,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    let settled = false;
    const ok = (v: T) => {
      if (!settled) {
        settled = true;
        resolve(v);
      }
    };
    const fail = (e: unknown) => {
      if (!settled) {
        settled = true;
        reject(e instanceof Error ? e : new Error(String(e)));
      }
    };
    try {
      const r = thunk((v: T) => {
        const err = lastError();
        if (err) fail(new Error(err));
        else ok(v);
      });
      if (r && typeof (r as { then?: unknown }).then === "function") {
        (r as Promise<T>).then(ok, fail);
      }
    } catch (e) {
      fail(e);
    }
  });
}

// --- storage -----------------------------------------------------------

export function storageGet<T>(key: string): Promise<T | undefined> {
  return call<T | undefined>((cb) =>
    cb ? api.storage.local.get(key, cb) : api.storage.local.get(key),
  ).then((r) => (r as Record<string, T> | undefined)?.[key]);
}

export function storageSet(obj: Record<string, unknown>): Promise<void> {
  return call<void>((cb) =>
    cb ? api.storage.local.set(obj, cb) : api.storage.local.set(obj),
  );
}

/** storage.session (MV3): survives service-worker eviction, not browser restart. */
export function sessionGet<T>(key: string): Promise<T | undefined> {
  if (!api?.storage?.session) return Promise.resolve(undefined);
  return call<T | undefined>((cb) =>
    cb ? api.storage.session.get(key, cb) : api.storage.session.get(key),
  ).then((r) => (r as Record<string, T> | undefined)?.[key]).catch(() => undefined);
}

export function sessionSet(obj: Record<string, unknown>): Promise<void> {
  if (!api?.storage?.session) return Promise.resolve();
  return call<void>((cb) =>
    cb ? api.storage.session.set(obj, cb) : api.storage.session.set(obj),
  ).catch(() => undefined);
}

export function onStorageChanged(
  cb: (changes: Record<string, { newValue?: unknown }>) => void,
): void {
  api.storage.onChanged.addListener(
    (changes: Record<string, { newValue?: unknown }>, area: string) => {
      if (area === "local") cb(changes);
    },
  );
}

// --- downloads ---------------------------------------------------------

export function downloadsPause(id: number): Promise<void> {
  return call<void>((cb) =>
    cb ? api.downloads.pause(id, cb) : api.downloads.pause(id),
  );
}

export function downloadsResume(id: number): Promise<void> {
  return call<void>((cb) =>
    cb ? api.downloads.resume(id, cb) : api.downloads.resume(id),
  );
}

export function downloadsCancel(id: number): Promise<void> {
  return call<void>((cb) =>
    cb ? api.downloads.cancel(id, cb) : api.downloads.cancel(id),
  );
}

export function downloadsSearch(id: number): Promise<Array<{ id: number; state?: string; filename?: string; finalUrl?: string; url?: string; danger?: string; paused?: boolean; error?: string }>> {
  return call((cb) =>
    cb ? api.downloads.search({ id }, cb) : api.downloads.search({ id }),
  );
}

export function downloadsRemoveFile(id: number): Promise<void> {
  return call<void>((cb) =>
    cb ? api.downloads.removeFile(id, cb) : api.downloads.removeFile(id),
  );
}

export function downloadsErase(id: number): Promise<void> {
  return call<void>((cb) =>
    cb
      ? api.downloads.erase({ id }, cb)
      : api.downloads.erase({ id }),
  );
}

// --- cookies -----------------------------------------------------------

export async function cookiesForUrl(
  url: string,
): Promise<Array<{ name: string; value: string }>> {
  try {
    const cookies = await call<Array<{ name: string; value: string }>>((cb) =>
      cb ? api.cookies.getAll({ url }, cb) : api.cookies.getAll({ url }),
    );
    return Array.isArray(cookies) ? cookies : [];
  } catch {
    return [];
  }
}

// --- tabs --------------------------------------------------------------

export function tabsQuery(
  query: Record<string, unknown>,
): Promise<Array<Record<string, unknown>>> {
  return call((cb) => (cb ? api.tabs.query(query, cb) : api.tabs.query(query)));
}

export function tabsCreate(props: Record<string, unknown>): Promise<unknown> {
  return call((cb) =>
    cb ? api.tabs.create(props, cb) : api.tabs.create(props),
  );
}

export async function tabsSendMessage<T>(
  tabId: number,
  message: unknown,
): Promise<T | null> {
  try {
    return await call<T>((cb) =>
      cb
        ? api.tabs.sendMessage(tabId, message, cb)
        : api.tabs.sendMessage(tabId, message),
    );
  } catch {
    return null;
  }
}

/**
 * Runs a self-contained function in a tab via scripting.executeScript
 * (MV3 in every supported browser; needs the `scripting` permission
 * plus host access). Throws on failure — callers must surface it
 * instead of rendering an empty result (C-04). The MV2 string-code
 * tabs.executeScript path is gone.
 */
export async function executeInTab<T>(
  tabId: number,
  fn: (...args: never[]) => T,
  args: unknown[] = [],
): Promise<T | null> {
  if (!api.scripting?.executeScript) {
    throw new Error("scripting API unavailable (missing scripting permission?)");
  }
  const results = await call<Array<{ result: T }>>((cb) =>
    cb
      ? api.scripting.executeScript({ target: { tabId }, func: fn, args }, cb)
      : api.scripting.executeScript({ target: { tabId }, func: fn, args }),
  );
  return results?.[0]?.result ?? null;
}

/**
 * Copies text to the clipboard (C-13). MV3 service workers have no
 * Clipboard API/document, so prefer running in the user's tab
 * (needs clipboardWrite + host access); fall back to
 * navigator.clipboard in contexts that have one (Firefox event page,
 * extension pages). Returns whether the copy succeeded.
 */
export async function copyText(text: string, tabId?: number): Promise<boolean> {
  if (tabId !== undefined) {
    try {
      const ok = await executeInTab<boolean>(
        tabId,
        ((t: string) =>
          navigator.clipboard.writeText(t).then(() => true, () => false)) as never,
        [text],
      );
      if (ok) return true;
    } catch {
      /* fall through to local clipboard */
    }
  }
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* blocked */
  }
  return false;
}

// --- permissions -------------------------------------------------------

export function permissionsContains(perms: Record<string, unknown>): Promise<boolean> {
  return call<boolean>((cb) =>
    cb
      ? api.permissions.contains(perms, cb)
      : api.permissions.contains(perms),
  ).catch(() => false);
}

export function permissionsRequest(perms: Record<string, unknown>): Promise<boolean> {
  return call<boolean>((cb) =>
    cb
      ? api.permissions.request(perms, cb)
      : api.permissions.request(perms),
  ).catch(() => false);
}

export function permissionsRemove(perms: Record<string, unknown>): Promise<boolean> {
  return call<boolean>((cb) =>
    cb
      ? api.permissions.remove(perms, cb)
      : api.permissions.remove(perms),
  ).catch(() => false);
}

// --- context menus -----------------------------------------------------

export function menusCreate(props: Record<string, unknown>): Promise<boolean> {
  return call<void>((cb) =>
    cb ? api.contextMenus.create(props, cb) : api.contextMenus.create(props),
  ).then(() => true).catch(() => false);
}

export function menusRemoveAll(): Promise<void> {
  return call<void>((cb) =>
    cb ? api.contextMenus.removeAll(cb) : api.contextMenus.removeAll(),
  ).catch(() => undefined);
}

export function menusUpdate(
  id: string,
  update: Record<string, unknown>,
): Promise<void> {
  return call<void>((cb) =>
    cb
      ? api.contextMenus.update(id, update, cb)
      : api.contextMenus.update(id, update),
  ).catch(() => undefined);
}

// --- action badge ------------------------------------------------------

export function setBadge(text: string, tabId?: number): void {
  const target = api.action ?? api.browserAction;
  if (!target?.setBadgeText) return;
  try {
    const r = target.setBadgeText(tabId === undefined ? { text } : { text, tabId });
    if (r && typeof r.catch === "function") r.catch(() => undefined);
  } catch {
    /* badge is cosmetic */
  }
}

export function setBadgeColor(color: string): void {
  const target = api.action ?? api.browserAction;
  try {
    target?.setBadgeBackgroundColor?.({ color });
  } catch {
    /* ignore */
  }
}

// --- notifications -----------------------------------------------------

export function notify(title: string, message: string): void {
  try {
    const r = api.notifications?.create({
      type: "basic",
      iconUrl: api.runtime.getURL("icons/icon-128.png"),
      title,
      message,
    });
    if (r && typeof r.catch === "function") r.catch(() => undefined);
  } catch {
    /* notifications are optional */
  }
}

// --- misc --------------------------------------------------------------

export function getURL(path: string): string {
  return api.runtime.getURL(path);
}

export function openOptionsPage(): void {
  try {
    const r = api.runtime.openOptionsPage?.();
    if (r && typeof r.catch === "function") r.catch(() => undefined);
  } catch {
    /* ignore */
  }
}

// --- side panel (A4) ----------------------------------------------------

/** True when a docked side panel can be opened: Chromium
 * chrome.sidePanel (needs the `sidePanel` permission, C-03) or
 * sidebar_action (Firefox + Opera, C-07). Feature-detected. */
export function sidePanelSupported(): boolean {
  return !!(api?.sidePanel?.open || api?.sidebarAction?.open);
}

/**
 * Open the docked side panel (docs/05 §8). sidebarAction (Firefox/
 * Opera) is tried generically — not gated on isFirefox — and must be
 * called inside the user gesture. For Chromium, pass windowId when
 * the caller already knows it so no await precedes sidePanel.open
 * (transient-activation loss, C-22); otherwise the current window
 * is looked up. Returns whether it opened.
 */
export async function openSidePanel(windowId?: number): Promise<boolean> {
  if (api?.sidebarAction?.open && !api?.sidePanel?.open) {
    try {
      await api.sidebarAction.open();
      return true;
    } catch {
      return false;
    }
  }
  if (!api?.sidePanel?.open) return false;
  try {
    let id = windowId;
    if (typeof id !== "number") {
      const win = await api.windows.getCurrent();
      id = win?.id;
    }
    if (typeof id !== "number") return false;
    await api.sidePanel.open({ windowId: id });
    return true;
  } catch {
    return false;
  }
}
