// Link classification for the Add / quick-download sheets — mirror
// of crates/dm-media/src/link_kind.rs. Only supported media sites
// (Play 32-platform allowlist in store flavors; known yt-dlp sites
// plus a backend `media_supported` check in Full) get the media
// quality flow. Direct file URLs, unknown links and file-host
// pages go to the direct download flow (filename/size/save/start).
// File hosts classify as "grabber": the direct flow shows them and
// the site-grabber panel resolves their file links — never a
// media quality picker.
import { GETRIX_FLAVOR, IS_IOS_SAFE, IS_PLAY_SAFE, SUPPORTED_PLATFORMS } from "./platform";

export type LinkKind = "media" | "direct" | "grabber" | "torrent";

export const FILE_HOST_HOSTS = [
  "mediafire.com",
  "dropbox.com",
  "dropboxusercontent.com",
  "drive.google.com",
  "docs.google.com",
  "gofile.io",
];

export function isFileHost(host: string): boolean {
  const h = host.toLowerCase().replace(/\.$/, "");
  return FILE_HOST_HOSTS.some((d) => h === d || h.endsWith(`.${d}`));
}

export const DIRECT_EXT =
  /\.(zip|rar|7z|tar|gz|bz2|xz|iso|img|dmg|pkg|exe|msi|apk|aab|deb|rpm|appimage|pdf|epub|mobi|docx?|xlsx?|pptx?|csv|txt|mp3|flac|wav|ogg|m4a|mp4|mkv|webm|mov|avi|jpg|jpeg|png|gif|webp|svg|bin|dat|ova|vmdk|qcow2)$/i;

// Play allowlist hosts incl. aliases/short domains (mirror of
// PLAY_SAFE_ALLOWED_HOSTS in crates/dm-media/src/probe.rs).
const PLAY_MEDIA_HOSTS = [
  ...SUPPORTED_PLATFORMS.map((p) => p.domain),
  "fb.watch", "fb.com", "threads.com", "vm.tiktok.com", "twitter.com", "t.co",
  "redd.it", "pinterest.co.uk", "pinterest.ca", "pinterest.de", "pinterest.fr",
  "pinterest.es", "pinterest.it", "pinterest.com.au", "pin.it", "flic.kr",
  "tilvids.com", "diode.zone", "makertube.net", "spectra.video",
  "tube.tchncs.de", "video.blender.org", "peertube.wtf", "video.hardlimit.com",
  "lbry.tv", "lnkd.in", "mastodon.online", "mstdn.social", "fosstodon.org",
  "hachyderm.io", "pixelfed.de", "pixelfed.art", "pixelfed.online",
  "vkvideo.ru",
];

// Well-known yt-dlp media sites for the Full flavor's instant
// (synchronous) classification. Anything else starts as direct and
// is upgraded to media only when the backend `media_supported`
// host list confirms it — never by a generic page probe.
const FULL_MEDIA_HOSTS = [
  ...PLAY_MEDIA_HOSTS,
  "youtube.com", "youtu.be", "youtube-nocookie.com", "twitch.tv",
  "soundcloud.com", "dailymotion.com", "dai.ly", "bilibili.com",
  "nicovideo.jp", "bandcamp.com", "mixcloud.com", "wistia.com",
  "brightcove.com", "kick.com", "odysee.com", "rumble.com",
];

const IOS_MEDIA_HOSTS = ["archive.org", "wikimedia.org"];

function hostMatches(host: string, domains: string[]): boolean {
  const h = host.toLowerCase().replace(/^www\./, "").replace(/\.$/, "");
  return domains.some((d) => h === d || h.endsWith(`.${d}`));
}

/** True when this flavor treats the host as a media site. */
export function isMediaHost(host: string): boolean {
  if (IS_IOS_SAFE) return hostMatches(host, IOS_MEDIA_HOSTS);
  if (IS_PLAY_SAFE) return hostMatches(host, PLAY_MEDIA_HOSTS);
  return hostMatches(host, FULL_MEDIA_HOSTS);
}

export interface ClassifiedLink {
  kind: LinkKind;
  label: string;
  host: string;
  /** Unknown http(s) page in Full flavor: starts direct, may be
   *  upgraded to media by the backend host list. */
  maybeMedia: boolean;
}

/** Classify one pasted/shared link (synchronous, no network). */
export function classifyLink(text: string): ClassifiedLink | null {
  const t = text.trim();
  if (!t) return null;
  if (/^magnet:/i.test(t)) {
    return { kind: "torrent", label: "Magnet link", host: "", maybeMedia: false };
  }
  const first = t.split(/\s+/)[0] ?? "";
  if (!/^https?:\/\//i.test(first)) return null;
  let host = "";
  let path = "";
  try {
    const u = new URL(first);
    host = u.hostname.toLowerCase();
    path = u.pathname;
  } catch {
    return null;
  }
  const shownHost = host.replace(/^www\./, "");
  if (/\.torrent$/i.test(path)) {
    return { kind: "torrent", label: ".torrent link", host, maybeMedia: false };
  }
  if (isFileHost(host)) {
    return {
      kind: "grabber",
      label: `File host · ${shownHost} — direct file download`,
      host,
      maybeMedia: false,
    };
  }
  if (DIRECT_EXT.test(path)) {
    return { kind: "direct", label: `Direct file · ${shownHost}`, host, maybeMedia: false };
  }
  if (t.split(/\s+/).filter(Boolean).length > 1 || /\[\d+-\d+\]/.test(t)) {
    return { kind: "direct", label: "Direct link(s)", host, maybeMedia: false };
  }
  if (isMediaHost(host)) {
    return { kind: "media", label: `Video / audio page · ${shownHost}`, host, maybeMedia: false };
  }
  // Unknown / unsupported site: direct file flow (filename, size,
  // save location, Start). Full flavor may upgrade via backend.
  return {
    kind: "direct",
    label: `Direct file · ${shownHost}`,
    host,
    maybeMedia: GETRIX_FLAVOR === "full",
  };
}
