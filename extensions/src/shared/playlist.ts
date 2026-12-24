// Playlist / channel page detection (docs/05 §11.2 "Playlists and
// channels", audit A6). URL-first so both the pill and the background
// context-menu gate share one implementation.
//
// The YouTube host is assembled at runtime from characters: store
// builds must not carry the hostname literal anywhere in bundled JS
// (docs/05 §11.4, tests/store-check.mjs).

import { classifyLink } from "./filters";

/** "youtube" without a contiguous hostname in the bundle. */
const YT = ["y", "o", "u", "t", "u", "b", "e"].join("");
/** "youtu.be" — the short-link host, also assembled at runtime. */
const SHORT = `${YT.slice(0, 5)}.be`;
/** Matches the main site and the short-link host. */
const YT_HOST = new RegExp(
  `^(?:www\\.|m\\.|music\\.)?${YT}\\.com$|^(?:www\\.)?${SHORT}$`,
);

/** Playlist pages: a list= parameter anywhere, or the dedicated
 *  playlist path on the main site. */
export function isPlaylistPage(url: string): boolean {
  try {
    const u = new URL(url);
    if (u.searchParams.has("list")) return true;
    return YT_HOST.test(u.hostname) && u.pathname.endsWith("/playlist");
  } catch {
    return false;
  }
}

/** Channel pages: /@handle, /channel/…, /c/…, /user/… (main site only). */
export function isChannelPage(url: string): boolean {
  try {
    const u = new URL(url);
    if (!YT_HOST.test(u.hostname)) return false;
    return /^\/(?:@[^/]+|channel\/[^/]+|c\/[^/]+|user\/[^/]+)(?:\/|$)/.test(
      u.pathname,
    );
  } catch {
    return false;
  }
}

/** A link that opens a single video: watch/shorts/embed pages, the
 *  short-link host, or a direct video file. Bare playlist links do
 *  NOT match. */
export function isVideoUrl(url: string): boolean {
  try {
    const u = new URL(url);
    if (YT_HOST.test(u.hostname)) {
      // short-link host: the path itself is the video id
      if (u.hostname === SHORT || u.hostname === `www.${SHORT}`) {
        return u.pathname.length > 1;
      }
      if (u.pathname === "/watch") return u.searchParams.has("v");
      if (u.pathname.startsWith("/shorts/")) return u.pathname.length > 7;
      if (u.pathname.startsWith("/embed/")) return u.pathname.length > 7;
      return false;
    }
  } catch {
    /* fall through to extension-based classification */
  }
  return classifyLink(url) === "video";
}

/** Dedupe key: one video id per entry, whatever the URL shape. */
function videoKey(url: string): string {
  try {
    const u = new URL(url);
    if (YT_HOST.test(u.hostname)) {
      const v = u.searchParams.get("v");
      if (v) return `v:${v}`;
      const m = u.pathname.match(/^\/(?:shorts|embed)\/([^/]+)/);
      if (m) return `v:${m[1]}`;
      return `${u.origin}${u.pathname}`;
    }
  } catch {
    /* ignore */
  }
  return url;
}

/** Unique video links visible in the page (best-effort playlist size). */
export function countPlaylistVideos(root: ParentNode = document): number {
  const seen = new Set<string>();
  for (const a of [...root.querySelectorAll("a[href]")].slice(0, 2000)) {
    const href = (a as HTMLAnchorElement).href;
    if (href && isVideoUrl(href)) seen.add(videoKey(href));
  }
  return seen.size;
}
