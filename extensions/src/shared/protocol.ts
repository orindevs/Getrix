// Native-messaging client for com.getrix.host (docs/05 sections 1+6).
// One long-lived port; requests matched to replies by envelope id.
// Port death rejects everything pending with a retryable
// `app_unreachable` so callers (takeover) can fall back fast.

import { browserId } from "./browserId";
import { api } from "./platform";
import { isHttpUrl, isSendableManualUrl } from "./urlSafety";
import type {
  AddDownloadParams,
  DownloadRowLite,
  NmEnvelope,
  NmErrorPayload,
} from "./types";

export class NmRequestError extends Error {
  readonly code: string;
  readonly retryable: boolean;
  constructor(code: string, message: string, retryable: boolean) {
    super(message);
    this.code = code;
    this.retryable = retryable;
  }
}

interface Pending {
  resolve: (v: unknown) => void;
  reject: (e: NmRequestError) => void;
  timer: ReturnType<typeof setTimeout>;
}

const HOST = "com.getrix.host";
let port: {
  postMessage: (m: unknown) => void;
  disconnect: () => void;
  onMessage: { addListener: (f: (m: NmEnvelope) => void) => void };
  onDisconnect: { addListener: (f: () => void) => void };
} | null = null;
let seq = 0;
const pending = new Map<string, Pending>();
type PushHandler = (msg: NmEnvelope) => void;
const pushHandlers = new Map<string, Set<PushHandler>>();

/** Subscribes to unsolicited app pushes (docs/05 §6: settings_changed,
 *  download_state, …). Returns an unsubscribe function. */
export function onPush(type: string, handler: PushHandler): () => void {
  let set = pushHandlers.get(type);
  if (!set) {
    set = new Set();
    pushHandlers.set(type, set);
  }
  set.add(handler);
  return () => {
    set?.delete(handler);
  };
}

function ensurePort(): typeof port {
  if (port) return port;
  const p = api.runtime.connectNative(HOST);
  port = p;
  p.onMessage.addListener((msg: NmEnvelope) => {
    const entry = pending.get(msg.id);
    if (!entry) {
      // Unsolicited push from the app (no correlation id, G6).
      for (const h of pushHandlers.get(msg.type) ?? []) {
        try {
          h(msg);
        } catch {
          /* isolated */
        }
      }
      return;
    }
    pending.delete(msg.id);
    clearTimeout(entry.timer);
    if (msg.type === "error") {
      const e = (msg.payload ?? {}) as Partial<NmErrorPayload>;
      entry.reject(
        new NmRequestError(
          e.code ?? "app_error",
          e.message ?? "app returned an error",
          e.retryable ?? false,
        ),
      );
    } else {
      entry.resolve(msg.payload);
    }
  });
  p.onDisconnect.addListener(() => {
    // Consume runtime.lastError: when the native host isn't registered
    // yet (Getrix app not installed/launched) Chrome disconnects with
    // "Specified native messaging host not found" and logs it as an
    // "Unchecked runtime.lastError" extension error unless a listener
    // reads it. The failure itself is handled below either way.
    void api.runtime?.lastError;
    port = null;
    const err = new NmRequestError(
      "app_unreachable",
      "Getrix is not running",
      true,
    );
    for (const [id, entry] of pending) {
      clearTimeout(entry.timer);
      entry.reject(err);
      pending.delete(id);
    }
  });
  return port;
}

export function request<T>(
  type: string,
  payload: unknown,
  timeoutMs = 8000,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    let p: typeof port;
    try {
      p = ensurePort();
    } catch {
      reject(
        new NmRequestError("app_unreachable", "Getrix is not running", true),
      );
      return;
    }
    if (!p) {
      reject(
        new NmRequestError("app_unreachable", "Getrix is not running", true),
      );
      return;
    }
    // C-19: the NM frame cap is 1 MiB and oversize kills the host;
    // fail locally with a typed error instead of posting it.
    let frameBytes = 0;
    try { frameBytes = JSON.stringify(payload ?? {}).length; } catch { frameBytes = 0; }
    if (frameBytes > 900_000) {
      reject(new NmRequestError("too_large", `${type} payload exceeds the native-messaging size limit`, false));
      return;
    }
    const id = `e${++seq}-${Date.now().toString(36)}`;
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(
        new NmRequestError("timeout", `${type} timed out`, true),
      );
    }, timeoutMs);
    pending.set(id, { resolve: resolve as (v: unknown) => void, reject, timer });
    try {
      // `browser` lets the app track per-browser last-seen (P0 heartbeat);
      // omitted when the browser cannot be identified honestly.
      const browser = browserId();
      p.postMessage({ v: 1, id, type, payload, ...(browser ? { browser } : {}) });
    } catch {
      pending.delete(id);
      clearTimeout(timer);
      reject(
        new NmRequestError("app_unreachable", "Getrix is not running", true),
      );
    }
  });
}

// --- typed wrappers over the app protocol (docs/05 section 6) ---------

export interface HelloAck {
  protocol: number;
  features: string[];
  app: string;
}

export function hello(timeoutMs = 4000): Promise<HelloAck> {
  return request<HelloAck>("hello", {}, timeoutMs);
}

export function openApp(timeoutMs = 4000): Promise<{ started: boolean }> {
  return request("open_app", {}, timeoutMs);
}

/** Deep link into the app's Media view (yt-dlp probe + video tools). */
export function mediaRouteUrl(pageUrl?: string): string {
  return pageUrl && isHttpUrl(pageUrl)
    ? `getrix://media?url=${encodeURIComponent(pageUrl)}`
    : "getrix://media";
}

export function addDownload(
  params: AddDownloadParams,
  timeoutMs = 2800,
): Promise<DownloadRowLite> {
  // Last-line scheme allowlist (finding 19) for every caller.
  if (!isSendableManualUrl(params.url)) {
    return Promise.reject(
      new NmRequestError("unsupported_scheme", "Only web and magnet links can be sent.", false),
    );
  }
  return request<DownloadRowLite>("add_download", params, timeoutMs);
}

export interface BatchResult {
  added: DownloadRowLite[];
  failed: Array<{ url: string; code: string; message: string }>;
}

export async function addBatch(
  urls: string[],
  shared: Omit<AddDownloadParams, "url"> = {},
  timeoutMs = 20000,
): Promise<BatchResult> {
  // A shared filename would name every row identically (C-21); only
  // a single-URL batch may carry one. Chunked so a picker-sized
  // batch cannot exceed the 1 MiB NM frame (C-19).
  urls = urls.filter((u) => isSendableManualUrl(u)).slice(0, 500);
  const { filename, ...rest } = shared;
  const merged: BatchResult = { added: [], failed: [] };
  const CHUNK = 200;
  for (let i = 0; i < urls.length; i += CHUNK) {
    const slice = urls.slice(i, i + CHUNK);
    const part = await request<BatchResult>(
      "add_batch",
      { urls: slice, ...rest, ...(urls.length === 1 && filename ? { filename } : {}) },
      timeoutMs,
    );
    merged.added.push(...(part.added ?? []));
    merged.failed.push(...(part.failed ?? []));
  }
  return merged;
}

export interface AppSettings {
  auto_resume: boolean;
  max_parallel: number;
  default_connections: number;
  default_save_path: string;
  on_complete: string;
  /** Getrix UI language ("" = system default). Shared with the extension. */
  ui_language?: string;
}

export function getAppSettings(): Promise<AppSettings> {
  return request<AppSettings>("get_settings", {}, 5000);
}

export function listDownloads(payload: {
  state?: string;
  limit?: number;
  offset?: number;
}): Promise<{ items: DownloadRowLite[]; total: number }> {
  return request("list", payload, 6000);
}

export interface MediaProbeParams {
  url: string;
  preset?: string;
  open_picker?: boolean;
  /** Bare browser name, only when user enabled "Send cookies":
   *  app may use the signed-in session locally as a last-resort
   *  YouTube bot-check fallback. No cookie values are sent. */
  browser_cookies?: string;
}

/**
 * Wire payload for `media_probe`. The app's extension allowlist is
 * preset-only (A07): any extra key (headers, cookie_header, …) is
 * rejected as `forbidden` before yt-dlp ever runs — that regression
 * made every pill probe fail with a generic error. Build the payload
 * here, from named fields only, so callers cannot reintroduce it.
 */
export function mediaProbePayload(params: MediaProbeParams): MediaProbeParams {
  return {
    url: params.url,
    ...(params.preset ? { preset: params.preset } : {}),
    ...(params.open_picker !== undefined
      ? { open_picker: params.open_picker }
      : {}),
    ...(params.browser_cookies
      ? { browser_cookies: params.browser_cookies }
      : {}),
  };
}

export interface MediaProbeResult {
  probe?: unknown;
  preset?: string;
  open_picker?: boolean;
  job_id?: string;
  started?: boolean;
  /** App reports job-start failure inside an OK reply (C-11). */
  start_error?: string;
}

/**
 * Asks the app whether a page URL has a yt-dlp extractor
 * (docs/05 §11.1): the extension ships only a short popular list,
 * so anything else is answered from the app's full generated list —
 * and with `live: true`, from a real-time yt-dlp probe for the long
 * tail (cached app-side). False on any transport error (fall back to
 * the generic path). Live calls get a longer timeout (probe ≤10 s).
 */
export async function mediaSupported(
  url: string,
  opts?: { live?: boolean; timeoutMs?: number },
): Promise<boolean> {
  if (!isHttpUrl(url)) return false;
  try {
    const res = await request<{ supported?: boolean }>(
      "media_supported",
      opts?.live ? { url, live: true } : { url },
      opts?.timeoutMs ?? 3000,
    );
    return res?.supported === true;
  } catch {
    return false;
  }
}

/** Asks the app to probe a page URL with yt-dlp (docs/05 §11, docs/06 §4). */
export function mediaProbe(params: MediaProbeParams): Promise<MediaProbeResult> {
  if (!isHttpUrl(params.url)) {
    return Promise.reject(
      new NmRequestError("unsupported_scheme", "Only web pages can be probed.", false),
    );
  }
  return request<MediaProbeResult>("media_probe", mediaProbePayload(params), 95000);
}

export interface ProbeUrlResult {
  final_url?: string;
  /** App field name (C-27). */
  total?: number;
  /** Alias of total for callers that expect a size. */
  size?: number;
  accepts_ranges?: boolean;
  etag?: string;
  last_modified?: string;
  filename_hint?: string;
}

export async function probeUrl(url: string): Promise<ProbeUrlResult> {
  const r = await request<ProbeUrlResult>("probe_url", { url }, 8000);
  return { ...r, size: r.size ?? r.total };
}
