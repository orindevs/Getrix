// Short popular-sites fast path (docs/05 section 11.1): the pill
// activates immediately on these hosts. Every other site goes
// through the generic <video>/.m3u8 path, and the popup/picker ask
// the app `media_supported {url}` (full generated list lives in
// crates/dm-media/src/site_allowlist.rs). scripts/check-allowlist
// verifies every host below still has a yt-dlp extractor.

export const SITE_HOSTS: readonly string[] = [
  "youtube.com",
  "youtu.be",
  "tiktok.com",
  "instagram.com",
  "facebook.com",
  "x.com",
  "twitter.com",
  "vimeo.com",
  "twitch.tv",
  "soundcloud.com",
  "dailymotion.com",
  "reddit.com",
  "imgur.com",
  "streamable.com",
  "bilibili.com",
  "nicovideo.jp",
  "bandcamp.com",
  "mixcloud.com",
  "rutube.ru",
  "ok.ru",
  "vk.com",
  "tumblr.com",
  "9gag.com",
  "bitchute.com",
  "rumble.com",
  "odysee.com",
  "ted.com",
  "pinterest.com",
  "linkedin.com",
];

const HOST_SET = new Set(SITE_HOSTS);

/** True when the URL's host (or a parent domain) is a popular site. */
export function isAllowlisted(url: string): boolean {
  let host: string;
  try {
    host = new URL(url).hostname.toLowerCase();
  } catch {
    return false;
  }
  if (HOST_SET.has(host)) return true;
  const parts = host.split(".");
  for (let i = 1; i + 1 < parts.length; i++) {
    if (HOST_SET.has(parts.slice(i).join("."))) return true;
  }
  return false;
}
