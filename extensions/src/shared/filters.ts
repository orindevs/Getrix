// Pure takeover/filter logic (docs/05 sections 3+5). No browser APIs
// here so it can be unit-tested under plain node.

import type { ExtensionSettings } from "./settings";
import type { LinkKind } from "./types";

export interface TakeoverCandidate {
  url: string;
  filename: string;
  mime?: string;
  fileSize?: number;
}

export type Verdict =
  | { action: "takeover" }
  | { action: "skip"; reason: string };

export function isMagnetLink(url: string): boolean {
  return url.startsWith("magnet:?") && url.length <= 65_536;
}

export function hostOf(url: string): string {
  try {
    return new URL(url).hostname.toLowerCase();
  } catch {
    return "";
  }
}

export function extOf(nameOrUrl: string): string {
  let base = nameOrUrl;
  try {
    base = new URL(nameOrUrl).pathname;
  } catch {
    /* treat as a bare filename */
  }
  const file = base.split("/").pop() ?? "";
  const dot = file.lastIndexOf(".");
  if (dot <= 0) return "";
  return file.slice(dot + 1).toLowerCase();
}

export function basename(path: string): string {
  const clean = path.split(/[\\/]/).pop() ?? path;
  try {
    return decodeURIComponent(clean);
  } catch {
    return clean;
  }
}

export function decideTakeover(
  c: TakeoverCandidate,
  s: ExtensionSettings,
  bypassed: boolean,
): Verdict {
  if (!s.takeoverEnabled) return { action: "skip", reason: "takeover disabled" };
  if (bypassed) return { action: "skip", reason: "alt-click bypass" };

  let protocol: string;
  try {
    protocol = new URL(c.url).protocol;
  } catch {
    return { action: "skip", reason: "unparseable url" };
  }
  // blob:/data: cannot be fetched by the app — the browser keeps them.
  if (protocol !== "http:" && protocol !== "https:") {
    return { action: "skip", reason: `scheme ${protocol}` };
  }

  const host = hostOf(c.url);
  const site = s.siteOverrides[host];
  if (site === "bypass") return { action: "skip", reason: "site override" };

  const ext = extOf(c.filename) || extOf(c.url);
  if (ext && s.denyExtensions.includes(ext)) {
    return { action: "skip", reason: `extension .${ext} denied` };
  }

  if (
    s.minSizeBytes > 0 &&
    c.fileSize !== undefined &&
    c.fileSize > 0 &&
    c.fileSize < s.minSizeBytes
  ) {
    return { action: "skip", reason: "below minimum size" };
  }

  return { action: "takeover" };
}

// --- classification ----------------------------------------------------

const VIDEO_EXT = ["mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "mpg", "mpeg"];
const AUDIO_EXT = ["mp3", "flac", "wav", "ogg", "m4a", "aac", "opus", "aiff"];
const IMAGE_EXT = ["png", "jpg", "jpeg", "gif", "webp", "svg", "avif", "bmp", "ico"];
const ARCHIVE_EXT = ["zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst", "iso", "dmg"];
const DOC_EXT = ["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "rtf", "epub", "csv", "md"];
const EXEC_EXT = ["exe", "msi", "dmg", "pkg", "deb", "rpm", "apk", "appimage", "bat", "sh"];

export function classifyLink(url: string): LinkKind {
  const ext = extOf(url);
  if (VIDEO_EXT.includes(ext)) return "video";
  if (AUDIO_EXT.includes(ext)) return "audio";
  if (IMAGE_EXT.includes(ext)) return "image";
  if (ARCHIVE_EXT.includes(ext)) return "archive";
  if (DOC_EXT.includes(ext)) return "document";
  if (EXEC_EXT.includes(ext)) return "executable";
  return "other";
}

export function isStreamUrl(url: string): boolean {
  try {
    const path = new URL(url).pathname.toLowerCase();
    return path.endsWith(".m3u8") || path.endsWith(".mpd");
  } catch {
    return false;
  }
}

/** Media kind from a response Content-Type, or null when not media. */
export function mediaKindFromMime(
  mime: string | undefined,
  url: string,
): "video" | "audio" | "stream" | null {
  if (isStreamUrl(url)) return "stream";
  if (!mime) return null;
  const m = mime.split(";")[0]!.trim().toLowerCase();
  if (m === "application/x-mpegurl" || m === "application/vnd.apple.mpegurl" || m === "application/dash+xml") {
    return "stream";
  }
  if (m.startsWith("video/")) return "video";
  if (m.startsWith("audio/")) return "audio";
  return null;
}

export function formatBytes(n: number | undefined): string {
  if (n === undefined || n < 0) return "—";
  if (n < 1024) return `${n} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(v >= 100 ? 0 : 1)} ${units[i]}`;
}
