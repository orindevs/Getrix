// Shared types for the Getrix extension core (docs/05).

export interface NmEnvelope<T = unknown> {
  v: number;
  id: string;
  type: string;
  payload: T;
}

export interface NmErrorPayload {
  code: string;
  message: string;
  retryable: boolean;
  hint?: string;
}

/** A download row as returned by the app (`add_download` result). */
export interface DownloadRowLite {
  id: string;
  url: string;
  filename?: string | null;
  state: string;
  size?: number | null;
  downloaded?: number | null;
  created_at?: number | null;
  error?: { code: string; message: string } | null;
  [key: string]: unknown;
}

export interface AddDownloadParams {
  url: string;
  filename?: string;
  referer?: string;
  headers?: Record<string, string>;
}

/** Minimal DownloadItem surface (MV3 common subset). */
export interface DownloadItemLite {
  id: number;
  url: string;
  finalUrl?: string;
  filename?: string;
  mime?: string;
  fileSize?: number;
  referrer?: string;
  state?: string;
  tabId?: number;
  danger?: string;
}

export interface CookieLite {
  name: string;
  value: string;
}

export interface MediaItem {
  url: string;
  kind: "video" | "audio" | "stream" | "file";
  mime?: string;
  size?: number;
  /** Page that embedded/served it (used as referer + fallback). */
  pageUrl: string;
  tabId: number;
  title?: string;
}

export type LinkKind =
  | "video"
  | "audio"
  | "image"
  | "archive"
  | "document"
  | "executable"
  | "other";

export interface PageLink {
  url: string;
  text: string;
  kind: LinkKind;
  size?: number;
  sameDomain: boolean;
}
