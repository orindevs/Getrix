// Mobile layout + build-flavor detection (Android Phase 1, Workstream B).
//
// Flavor is a build-time flag: the Play-safe AAB is built with
// VITE_GETRIX_FLAVOR=play, the Full (GitHub) APK with =full (default).
// This is a UI gate only — the Rust side must enforce the same rule at
// compile time (see deliverables/ANDROID_FEASIBILITY.md §4); a webview
// check alone is not a policy boundary.
import { isTauriRuntime } from "./transport";

export type GetrixFlavor = "full" | "play";

const rawFlavor = (import.meta.env["VITE_GETRIX_FLAVOR"] as string | undefined)
  ?.trim()
  .toLowerCase();

export const GETRIX_FLAVOR: GetrixFlavor = rawFlavor === "play" ? "play" : "full";
export const IS_PLAY_SAFE = GETRIX_FLAVOR === "play";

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
