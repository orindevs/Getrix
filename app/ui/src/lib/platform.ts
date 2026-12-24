// Mobile layout + build-flavor detection (Android Phase 1, Workstream B).
//
// Flavor is a build-time flag: the Play-safe AAB is built with
// VITE_GETRIX_FLAVOR=play, the Full (GitHub) APK with =full.
// Fail closed (finding 29): a missing flag on a phone/tablet
// webview defaults to the store-safe flavor, and an unrecognised
// value defaults to play everywhere — a forgotten switch must
// never silently produce a full-featured store build. Desktop
// (non-mobile UA, no flag) keeps full, as before.
// This is a UI gate only — the Rust side must enforce the same rule at
// compile time (see deliverables/ANDROID_FEASIBILITY.md §4); a webview
// check alone is not a policy boundary.
import { isTauriRuntime } from "./transport";

export type GetrixFlavor = "full" | "play" | "ios";

const rawFlavor = (import.meta.env["VITE_GETRIX_FLAVOR"] as string | undefined)
  ?.trim()
  .toLowerCase();

export function resolveFlavor(
  raw: string | undefined,
  userAgent: string,
): GetrixFlavor {
  if (raw === "play" || raw === "ios" || raw === "full") return raw;
  const mobile = /Android|iPhone|iPad|iPod/i.test(userAgent);
  if (raw) return "play"; // unrecognised value: fail closed
  if (!mobile) return "full"; // desktop build, no flag
  return /iPhone|iPad|iPod/i.test(userAgent) ? "ios" : "play";
}

export const GETRIX_FLAVOR: GetrixFlavor = resolveFlavor(
  rawFlavor,
  typeof navigator === "undefined" ? "" : navigator.userAgent ?? "",
);
/** Play + iOS store flavors share the fail-closed allowlist UI. */
export const IS_PLAY_SAFE = GETRIX_FLAVOR !== "full";
/** iOS App Store flavor: no torrent, no social-media downloading
 *  (Guideline 5.2.3) — direct links + public archives only. */
export const IS_IOS_SAFE = GETRIX_FLAVOR === "ios";

export const PLAY_YOUTUBE_MESSAGE =
  "YouTube downloads aren't available in the Google Play version of Getrix. " +
  "Direct links, torrents and media from other sites you have rights to still work here.";

const YOUTUBE_HOSTS = new Set([
  "youtube.com",
  "www.youtube.com",
  "m.youtube.com",
  "music.youtube.com",
  "youtube-nocookie.com",
  "www.youtube-nocookie.com",
  "youtu.be",
  "www.youtu.be",
]);

export function isYouTubeUrl(input: string): boolean {
  const text = input.trim();
  if (!text) return false;
  try {
    return YOUTUBE_HOSTS.has(new URL(text).hostname.toLowerCase());
  } catch {
    // Bare host pasted without a scheme, e.g. "youtu.be/abc".
    return /^(www\.|m\.|music\.)?(youtube\.com|youtube-nocookie\.com|youtu\.be)(\/|$|\?)/i.test(text);
  }
}

/** True when this build must refuse the URL before it reaches the backend. */
export function playBlocksUrl(input: string): boolean {
  return IS_PLAY_SAFE && isYouTubeUrl(input);
}

/**
 * Decide mobile vs desktop layout once at startup.
 * Order: explicit override (build flag / ?ui= for previews), then a mobile
 * user agent (Tauri Android/iOS webviews report one), then a narrow
 * coarse-pointer viewport. A desktop window merely resized narrow with a
 * mouse keeps the desktop UI.
 */
export function detectMobileLayout(): boolean {
  if (typeof window === "undefined") return false;
  const override =
    (import.meta.env["VITE_GETRIX_UI"] as string | undefined)?.trim().toLowerCase() ||
    new URLSearchParams(window.location.search).get("ui")?.toLowerCase();
  if (override === "mobile") return true;
  if (override === "desktop") return false;

  const ua = navigator.userAgent ?? "";
  if (/Android|iPhone|iPad|iPod/i.test(ua)) return true;

  const coarse = window.matchMedia?.("(pointer: coarse)").matches ?? false;
  const width = window.innerWidth || 0;
  if (coarse && width > 0 && width <= 900) return true;
  // Tauri shell on an unknown touch device: width alone is the last signal.
  if (isTauriRuntime() && width > 0 && width <= 640) return true;
  return false;
}

/** Supported media platforms shown in-app. This mirrors the Rust
 *  PLAY_SAFE_ALLOWED_HOSTS gate (crates/dm-media/src/probe.rs) — the
 *  backend is the enforcement point; this list is display/guidance.
 *  Full builds additionally support the full yt-dlp site list. */
export type Platform = {
  name: string;
  domain: string;
  category: "Social" | "Video" | "Photos & GIFs" | "Open & archive";
  blurb: string;
};

/** iOS: only public-archive sources (5.2.3-safe). */
export const IOS_PLATFORMS: Platform[] = [
  { name: "Archive.org", domain: "archive.org", category: "Open & archive", blurb: "Public archive media" },
  { name: "Wikimedia Commons", domain: "commons.wikimedia.org", category: "Open & archive", blurb: "Free-licensed media" },
];

export const SUPPORTED_PLATFORMS: Platform[] = [
  { name: "Facebook", domain: "facebook.com", category: "Social", blurb: "Videos and reels" },
  { name: "Instagram", domain: "instagram.com", category: "Social", blurb: "Reels and posts" },
  { name: "Threads", domain: "threads.net", category: "Social", blurb: "Posts with video" },
  { name: "TikTok", domain: "tiktok.com", category: "Social", blurb: "Short videos" },
  { name: "X (Twitter)", domain: "x.com", category: "Social", blurb: "Posts with video" },
  { name: "Reddit", domain: "reddit.com", category: "Social", blurb: "Post videos and GIFs" },
  { name: "Pinterest", domain: "pinterest.com", category: "Photos & GIFs", blurb: "Pins and idea videos" },
  { name: "LinkedIn", domain: "linkedin.com", category: "Social", blurb: "Public post videos" },
  { name: "Snapchat", domain: "snapchat.com", category: "Social", blurb: "Public stories and Spotlight" },
  { name: "Tumblr", domain: "tumblr.com", category: "Social", blurb: "Blog videos and GIFs" },
  { name: "Vimeo", domain: "vimeo.com", category: "Video", blurb: "Creator videos" },
  { name: "Rumble", domain: "rumble.com", category: "Video", blurb: "Creator videos" },
  { name: "Odysee", domain: "odysee.com", category: "Video", blurb: "Creator videos" },
  { name: "Streamable", domain: "streamable.com", category: "Video", blurb: "Shared clips" },
  { name: "PeerTube", domain: "peertube.social", category: "Video", blurb: "Public instances incl. Tilvids, Diode Zone, MakerTube" },
  { name: "Imgur", domain: "imgur.com", category: "Photos & GIFs", blurb: "Images and GIFs" },
  { name: "Flickr", domain: "flickr.com", category: "Photos & GIFs", blurb: "Photos and videos" },
  { name: "Archive.org", domain: "archive.org", category: "Open & archive", blurb: "Public archive media" },
  { name: "Wikimedia Commons", domain: "commons.wikimedia.org", category: "Open & archive", blurb: "Free-licensed media" },
  { name: "Bluesky", domain: "bsky.app", category: "Social", blurb: "Posts with video" },
  { name: "Mastodon", domain: "mastodon.social", category: "Social", blurb: "Public instances incl. mastodon.online, Fosstodon, Hachyderm" },
  { name: "Pixelfed", domain: "pixelfed.social", category: "Photos & GIFs", blurb: "Public instances incl. pixelfed.de, pixelfed.art" },
  { name: "Giphy", domain: "giphy.com", category: "Photos & GIFs", blurb: "GIFs and clips" },
  { name: "Tenor", domain: "tenor.com", category: "Photos & GIFs", blurb: "GIFs" },
  { name: "9GAG", domain: "9gag.com", category: "Social", blurb: "Memes and videos" },
  { name: "iFunny", domain: "ifunny.co", category: "Social", blurb: "Memes and videos" },
  { name: "Coub", domain: "coub.com", category: "Video", blurb: "Loops and clips" },
  { name: "Likee", domain: "likee.video", category: "Social", blurb: "Short videos" },
  { name: "VK", domain: "vk.com", category: "Social", blurb: "Public videos" },
  { name: "Weibo", domain: "weibo.com", category: "Social", blurb: "Post videos" },
  { name: "Douyin", domain: "douyin.com", category: "Social", blurb: "Short videos" },
  { name: "Audius", domain: "audius.co", category: "Video", blurb: "Creator audio" },
];
