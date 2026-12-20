// YouTube page classification for the in-page button. The button
// belongs on a video, not on the homepage/search/channel pages where
// there is nothing single to download.

const YOUTUBE_HOSTS = [
  "youtube.com",
  "youtu.be",
  "youtube-nocookie.com",
  "youtubekids.com",
];

export function isYouTubeHost(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/\.$/, "");
  return YOUTUBE_HOSTS.some((h) => host === h || host.endsWith(`.${h}`));
}

/** True only for pages with one main video: watch, shorts, live,
 *  embed, youtu.be/<id>. Homepage, search, channel, playlist-only
 *  and feed pages return false. */
export function isYouTubeVideoPage(rawUrl: string): boolean {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return false;
  }
  if (!isYouTubeHost(url.hostname)) return false;
  const path = url.pathname;
  if (url.hostname.toLowerCase().endsWith("youtu.be")) {
    return /^\/[\w-]{6,}/.test(path);
  }
  if (path === "/watch") return Boolean(url.searchParams.get("v"));
  return /^\/(shorts|live|embed|v|clip)\/[\w-]+/.test(path);
}

/** YouTube page where the button must NOT show at all. */
export function isYouTubeNonVideoPage(rawUrl: string): boolean {
  try {
    const url = new URL(rawUrl);
    return isYouTubeHost(url.hostname) && !isYouTubeVideoPage(rawUrl);
  } catch {
    return false;
  }
}
