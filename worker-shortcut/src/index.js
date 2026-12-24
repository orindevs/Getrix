// Getrix iOS Shortcut backend — Cloudflare Worker.
//
// POST /extract {url} + header x-getrix-token -> {ok, platform, title, ...}
// GET  /dl?d=<sealed>  -> proxied video bytes (see below)
//
// Security model (audit 2026-12-24, findings 20/21/22 + Worker lows):
// - The token is PUBLIC to anyone with the Shortcut: abuse friction only.
//   So /extract is NOT a general fetcher: platform hosts are allowlisted
//   (dot-boundary match), and the generic fallback only fetches https
//   public hosts (no private/metadata/link-local literals, no credentials,
//   no non-443 ports), with every redirect re-validated.
// - Auth FAILS CLOSED: no GETRIX_TOKEN secret -> 503, never open.
// - /dl never carries the token or cookies in plaintext query params.
//   /extract returns an AES-GCM-sealed, expiring (15 min) payload
//   {u, c?, ua?, exp} keyed from the token, so the existing Shortcut
//   (which just GETs the returned URL, no headers) keeps working while
//   logs/history never see the token or the TikTok page cookie.
//   Legacy ?t=&u=&c=&ua= links are rejected; the Shortcut mints a fresh
//   link on every run, so nothing user-visible breaks.
// - /dl only proxies https URLs on allowlisted CDN suffixes (dot
//   boundary), re-validates redirects, ignores caller cookie/UA, filters
//   response headers, and caps bytes. Non-CDN generic media is returned
//   as a direct link for the device to fetch, never proxied.
// - Upstream bodies are size-capped, every fetch has a timeout, errors
//   shown to callers are plain and carry no upstream status/host detail.
// - Rate limiting here is best-effort per isolate (bounded maps); real
//   enforcement needs a Cloudflare rate-limiting rule / binding — see
//   wrangler.toml. If a RATE_LIMITER binding exists it is used too.
// - No URL logging. YouTube results fetched with user cookies are never
//   cached or shared across callers.
const UA = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1";
const UA_DESK = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
const MAX_PAGE_BYTES = 2_000_000;
const MAX_JSON_BYTES = 1_000_000;
const MAX_REQ_BYTES = 16_384;
const MAX_DL_BYTES = 512 * 1024 * 1024;
const DL_TTL_MS = 15 * 60_000;

class UserError extends Error {}
const plain = (msg) => new UserError(msg);

// ---------- rate limiting (best-effort, bounded) ----------
const hits = new Map();
function rateOk(bucket, ip, max, windowMs = 60_000) {
  const now = Date.now();
  const key = bucket + ":" + ip;
  let a = (hits.get(key) || []).filter((t) => now - t < windowMs);
  if (a.length >= max) { hits.set(key, a); return false; }
  a.push(now);
  hits.set(key, a);
  if (hits.size > 5000) { // bound map growth: drop expired, then oldest
    for (const [k, v] of hits) if (!v.length || now - v[v.length - 1] >= windowMs) hits.delete(k);
    while (hits.size > 5000) hits.delete(hits.keys().next().value);
  }
  return true;
}
async function cfRateOk(env, ip) {
  // Optional Cloudflare rate-limiting binding (wrangler.toml); absent = skip.
  try {
    if (env.RATE_LIMITER && typeof env.RATE_LIMITER.limit === "function") {
      const { success } = await env.RATE_LIMITER.limit({ key: ip });
      return success !== false;
    }
  } catch { /* binding misconfig must not open or break the service */ }
  return true;
}

// ---------- auth (constant-time, fail closed) ----------
async function sha256(bytes) { return new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)); }
async function tokenOk(given, expected) {
  if (!expected || typeof given !== "string" || !given || given.length > 512) return false;
  const enc = new TextEncoder();
  const [a, b] = await Promise.all([sha256(enc.encode(given)), sha256(enc.encode(expected))]);
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

// ---------- URL validation ----------
const hostMatches = (host, domain) => host === domain || host.endsWith("." + domain);
function isPrivateHost(host) {
  const h = host.toLowerCase().replace(/\.$/, "");
  if (h === "localhost" || h.endsWith(".localhost") || h.endsWith(".local") ||
      h.endsWith(".internal") || h.endsWith(".intranet") || h.endsWith(".home") ||
      h.endsWith(".lan") || h.endsWith(".corp") || h === "metadata.google.internal") return true;
  const v4 = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])];
    return a === 0 || a === 10 || a === 127 || (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) ||
      (a === 192 && b === 0) || (a === 198 && (b === 18 || b === 19)) ||
      (a === 100 && b >= 64 && b <= 127) || a >= 224;
  }
  if (h.includes(":")) { // IPv6 literal (URL.hostname strips brackets)
    const v = h.toLowerCase();
    return v === "::1" || v === "::" || v.startsWith("fe8") || v.startsWith("fe9") ||
      v.startsWith("fea") || v.startsWith("feb") || v.startsWith("fc") || v.startsWith("fd") ||
      v.startsWith("ff") || v.startsWith("::ffff:127.") || v.startsWith("::ffff:10.") ||
      v.startsWith("::ffff:192.168.") || v.startsWith("::ffff:169.254.");
  }
  return false;
}
// Parse + require https, public host, no credentials, port 443 only.
// NOTE: literal-host check only — DNS rebinding to private space cannot be
// fully excluded inside a Worker (no resolver control); Cloudflare egress
// is not the user's LAN, and platform hosts are allowlisted separately.
function parsePublicHttps(raw, base) {
  let u;
  try { u = base ? new URL(raw, base) : new URL(raw); } catch { return null; }
  if (u.protocol !== "https:") return null;
  if (u.username || u.password) return null;
  if (u.port && u.port !== "443") return null;
  const host = u.hostname.toLowerCase().replace(/\.$/, "");
  if (!host || !host.includes(".")) return null;
  if (isPrivateHost(host)) return null;
  u.hostname = host;
  return u;
}
const PINTEREST_RE = /^([a-z0-9-]+\.)?pinterest\.(com|co\.[a-z]{2}|[a-z]{2,3})$/;
function platformOf(host) {
  const h = host.toLowerCase();
  if (hostMatches(h, "tiktok.com")) return "tiktok";
  if (hostMatches(h, "instagram.com")) return "instagram";
  if (hostMatches(h, "facebook.com") || h === "fb.watch") return "facebook";
  if (h === "x.com" || hostMatches(h, "twitter.com")) return "x";
  if (hostMatches(h, "reddit.com") || h === "redd.it") return "reddit";
  if (PINTEREST_RE.test(h) || h === "pin.it") return "pinterest";
  if (hostMatches(h, "youtube.com") || h === "youtu.be") return "youtube";
  return null;
}
// CDN suffixes /dl may proxy (dot-boundary). Anything else: direct link.
const CDN_DOMAINS = ["tiktok.com", "tiktokcdn.com", "tiktokv.com", "muscdn.com",
  "pinimg.com", "googlevideo.com", "twimg.com", "fbcdn.net", "cdninstagram.com",
  "redditmedia.com", "redd.it"];
const isCdnHost = (host) => CDN_DOMAINS.some((d) => hostMatches(host.toLowerCase(), d));

// ---------- bounded upstream fetch ----------
async function readCapped(stream, maxBytes) {
  if (!stream) return "";
  const reader = stream.getReader();
  const chunks = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > maxBytes) { try { await reader.cancel(); } catch {} throw plain("That page is too large to read."); }
    chunks.push(value);
  }
  const buf = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) { buf.set(c, off); off += c.byteLength; }
  return new TextDecoder().decode(buf);
}
// Fetch with manual, re-validated redirects. redirectOk(host)->bool further
// restricts redirect targets (platform family); null = any public https.
async function safeFetch(rawUrl, opts = {}) {
  const { ua = UA, headers = {}, method = "GET", body, maxBytes = MAX_PAGE_BYTES,
          timeoutMs = 10_000, redirectOk = null, maxRedirects = 5 } = opts;
  let current = parsePublicHttps(rawUrl);
  if (!current) throw plain("That link cannot be opened safely.");
  for (let hop = 0; hop <= maxRedirects; hop++) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), timeoutMs);
    let r;
    try {
      r = await fetch(current.toString(), {
        method: hop === 0 ? method : "GET",
        body: hop === 0 ? body : undefined,
        headers: { "user-agent": ua, "accept-language": "en-US,en;q=0.9", ...headers },
        redirect: "manual",
        signal: ctl.signal,
      });
    } catch { clearTimeout(timer); throw plain("That site did not answer. Try again."); }
    if (r.status >= 300 && r.status < 400 && r.headers.get("location")) {
      const next = parsePublicHttps(r.headers.get("location"), current.toString());
      clearTimeout(timer);
      try { await r.body?.cancel(); } catch {}
      if (!next) throw plain("That link redirects somewhere unsafe.");
      if (redirectOk && !redirectOk(next.hostname)) throw plain("That link redirects to a different site.");
      current = next;
      continue;
    }
    try {
      const text = await readCapped(r.body, maxBytes);
      const sc = r.headers.getSetCookie ? r.headers.getSetCookie() : [r.headers.get("set-cookie")].filter(Boolean);
      const cookie = sc.map((s) => s.split(";")[0]).join("; ").replace(/[\r\n]/g, "").slice(0, 2048);
      return { status: r.status, url: current.toString(), text, cookie };
    } catch (e) {
      if (e instanceof UserError) throw e;
      throw plain("That site did not answer. Try again.");
    } finally { clearTimeout(timer); }
  }
  throw plain("That link redirects too many times.");
}
const familyRedirect = (platform) => (host) => platformOf(host) === platform;
async function getJson(url, opts = {}) {
  const r = await safeFetch(url, { maxBytes: MAX_JSON_BYTES, ...opts });
  let json = null;
  try { json = JSON.parse(r.text); } catch { /* caller decides */ }
  return { ...r, json };
}

const unesc = (s) => s ? s.replace(/\\u002F/gi, "/").replace(/\\\//g, "/").replace(/&amp;/g, "&").replace(/\\u0026/gi, "&") : s;
const og = (h, p) => { const m = h.match(new RegExp(`<meta[^>]+property=["']${p}["'][^>]+content=["']([^"']+)`, "i")) || h.match(new RegExp(`<meta[^>]+content=["']([^"']+)["'][^>]+property=["']${p}["']`, "i")); return m ? unesc(m[1]) : null; };
const pick = (h, res) => { for (const re of res) { const m = h.match(re); if (m) return unesc(m[1]); } return null; };
const cleanTitle = (t) => t ? String(t).replace(/[\u0000-\u001f\u007f]/g, " ").trim().slice(0, 200) || null : null;
const mediaUrl = (raw, base) => { if (!raw) return null; const u = parsePublicHttps(String(raw).replace(/\\/g, ""), base); return u ? u.toString() : null; };

// ---------- extractors (fixed hosts / family-locked redirects) ----------
async function tiktok(url) {
  const { text, url: final, cookie } = await safeFetch(url, { redirectOk: familyRedirect("tiktok") });
  const video = mediaUrl(pick(text, [/"playAddr":"([^"]+)"/, /"downloadAddr":"([^"]+)"/, /"play_addr":\{"uri":"[^"]*","url_list":\["([^"]+)"/]), final);
  let title = pick(text, [/"desc":"([^"]{1,200})"/]) || og(text, "og:title");
  let thumb = og(text, "og:image");
  if (!video) {
    const o = await getJson("https://www.tiktok.com/oembed?url=" + encodeURIComponent(final),
      { redirectOk: familyRedirect("tiktok") }).catch(() => null);
    if (o?.json) { title = title || o.json.title; thumb = thumb || o.json.thumbnail_url; }
    throw plain("TikTok did not expose a direct video for this link. Try another link.");
  }
  const variants = [...text.matchAll(/"bitrate":(\d+)[^}]*?"play_addr":\{"uri":"[^"]*","url_list":\["([^"]+)"/g)]
    .map((m) => ({ label: Math.round(+m[1] / 1000) + " kbps", height: 0, url: mediaUrl(unesc(m[2]), final) }))
    .filter((v) => v.url);
  // Cookie is server-obtained (TikTok CDN requires it); it travels only
  // inside the sealed /dl payload, never in plaintext query params.
  return { title: cleanTitle(title), thumbnail: mediaUrl(thumb, final), video, quality: "source", _cookie: cookie || undefined, formats: variants.length ? variants : undefined };
}
async function instagram(url) {
  const m = new URL(url).pathname.match(/^\/(?:reel|reels|p|tv)\/([\w-]+)/);
  if (!m) throw plain("That is not an Instagram post or reel link.");
  const code = m[1];
  let { text: raw } = await safeFetch(`https://www.instagram.com/p/${code}/embed/captioned/`,
    { ua: "Mozilla/5.0", redirectOk: familyRedirect("instagram") });
  let text = raw;
  for (let i = 0; i < 4; i++) text = text.replace(/\\"/g, '"').replace(/\\\//g, "/").replace(/\\u0025/g, "%");
  let video = mediaUrl(pick(text, [/"video_url":"([^"]+)"/, /<video[^>]+src="([^"]+)"/]));
  let thumb = pick(text, [/"display_url":"([^"]+)"/]) || og(text, "og:image");
  let title = og(text, "og:title");
  if (!video) {
    const p = await safeFetch(`https://www.instagram.com/reel/${code}/`, { redirectOk: familyRedirect("instagram") });
    video = mediaUrl(og(p.text, "og:video") || og(p.text, "og:video:secure_url"));
    thumb = thumb || og(p.text, "og:image"); title = title || og(p.text, "og:title");
  }
  const versions = [...text.matchAll(/"video_versions":\[(.*?)\]/g)]
    .flatMap((mm) => [...mm[1].matchAll(/\{"type":\d+,"width":(\d+),"height":(\d+),"url":"([^"]+)"/g)]
      .map((v) => ({ width: +v[1], height: +v[2], url: mediaUrl(v[3]) })))
    .filter((v) => v.url);
  const formats = versions.length ? versions.map((v) => ({ label: v.height + "p", height: v.height, url: v.url })) : undefined;
  if (!video) throw plain("Instagram requires login for this post from this server. Public reels sometimes work; private ones never do.");
  return { title: cleanTitle(title), thumbnail: mediaUrl(thumb), video, quality: "source", formats };
}
async function facebook(url) {
  const { text, url: final } = await safeFetch(url, { ua: UA_DESK, redirectOk: familyRedirect("facebook") });
  const video = mediaUrl(pick(text, [/"playable_url_quality_hd":"([^"]+)"/, /"playable_url":"([^"]+)"/, /"browser_native_hd_url":"([^"]+)"/, /"browser_native_sd_url":"([^"]+)"/]) || og(text, "og:video"), final);
  if (!video) throw plain("Facebook did not expose a playable video for this link.");
  return { title: cleanTitle(og(text, "og:title")), thumbnail: mediaUrl(og(text, "og:image"), final), video, quality: "hd/sd" };
}
async function x(url) {
  const m = new URL(url).pathname.match(/\/status\/(\d+)/);
  if (!m) throw plain("That is not an X post link.");
  const id = m[1];
  const token = ((Number(id) / 1e15) * Math.PI).toString(36).replace(/(0+|\.)/g, "");
  const syn = await getJson(`https://cdn.syndication.twimg.com/tweet-result?id=${id}&lang=en&token=${token}`,
    { ua: UA_DESK, redirectOk: (h) => hostMatches(h, "twimg.com") }).catch(() => null);
  if (syn && syn.status === 200 && syn.json) {
    const media = (syn.json.mediaDetails || []).find((v) => v.type === "video" || v.type === "animated_gif");
    if (!media) throw plain("No video in this X post.");
    const vars = (media.video_info?.variants || [])
      .filter((v) => v.content_type === "video/mp4" && mediaUrl(v.url))
      .sort((a, b) => (b.bitrate || 0) - (a.bitrate || 0));
    if (!vars.length) throw plain("This X video has no MP4 version.");
    return { title: cleanTitle((syn.json.text || "").slice(0, 120)), thumbnail: mediaUrl(media.media_url_https),
      video: mediaUrl(vars[0].url), quality: Math.round((vars[0].bitrate || 0) / 1000) + " kbps",
      formats: vars.map((v) => { const h = +(v.url.match(/\/(\d+)x(\d+)\//)?.[2] || 0);
        return { label: h ? h + "p" : Math.round((v.bitrate || 0) / 1000) + " kbps", height: h, url: mediaUrl(v.url) }; }) };
  }
  // Syndication 403s datacenter IPs; FxEmbed, then VxTwitter (fixed hosts).
  const fx = await getJson("https://api.fxtwitter.com/2/thread/" + id,
    { ua: UA_DESK, headers: { accept: "application/json" }, redirectOk: (h) => hostMatches(h, "fxtwitter.com") }).catch(() => null);
  if (fx && fx.status === 200 && fx.json) {
    const st = fx.json.status || fx.json.tweet;
    const vids = (st?.media?.videos || []).filter((v) => mediaUrl(v.url));
    if (!vids.length) throw plain("No video in this X post.");
    const v = vids[0];
    return { title: cleanTitle((st.text || "").slice(0, 120)), thumbnail: mediaUrl(v.thumbnail_url),
      video: mediaUrl(v.url), quality: (v.width || "") + "x" + (v.height || ""),
      formats: (v.formats || v.variants || []).filter((f) => mediaUrl(f.url))
        .map((f) => ({ label: f.height ? f.height + "p" : (f.bitrate ? Math.round(f.bitrate / 1000) + " kbps" : "Best"), height: f.height || 0, url: mediaUrl(f.url) })),
      note: "via FxEmbed fallback (third-party; self-host for production)." };
  }
  const vx = await getJson("https://api.vxtwitter.com/Twitter/status/" + id,
    { ua: UA_DESK, headers: { accept: "application/json" }, redirectOk: (h) => hostMatches(h, "vxtwitter.com") }).catch(() => null);
  if (vx && vx.status === 200 && vx.json) {
    const urls = (vx.json.mediaURLs || []).filter((u) => /\.mp4($|\?)/.test(u) && mediaUrl(u));
    if (!urls.length) throw plain("No video in this X post.");
    return { title: cleanTitle((vx.json.text || "").slice(0, 120)), thumbnail: null,
      video: mediaUrl(urls[0]), quality: "source", note: "via VxTwitter fallback (third-party)." };
  }
  throw plain("X did not return this post. Try again or another link.");
}
async function reddit(url) {
  const u = new URL(url);
  const path = u.pathname.replace(/\/$/, "");
  if (!/^\/r\/[\w-]+\/comments\/[\w-]+/.test(path)) throw plain("That is not a Reddit post link.");
  const r = await getJson("https://www.reddit.com" + path + "/.json?raw_json=1",
    { ua: "Getrix/1.0 (public post metadata)", redirectOk: familyRedirect("reddit") });
  if (r.status !== 200 || !r.json) throw plain("Reddit blocked this request. It requires login from servers like this one.");
  const post = r.json?.[0]?.data?.children?.[0]?.data;
  const rv = post?.media?.reddit_video || post?.secure_media?.reddit_video;
  const video = mediaUrl(rv?.fallback_url);
  if (!video) throw plain("No native Reddit video in this post.");
  return { title: cleanTitle(post.title), thumbnail: mediaUrl(post.thumbnail), video,
    quality: (rv.height || "") + "p",
    note: "Reddit serves video and audio separately; this MP4 may have no audio." };
}
async function pinterest(url) {
  const { text, url: final } = await safeFetch(url, { ua: UA_DESK, redirectOk: familyRedirect("pinterest") });
  const video = mediaUrl(og(text, "og:video") || og(text, "og:video:secure_url") ||
    pick(text, [/"url":"(https:\/\/v1\.pinimg\.com\/videos\/[^"]+\.mp4)"/, /(https:\/\/v1\.pinimg\.com\/videos\/[^\s"']+\.mp4)/]), final);
  if (!video) throw plain("No video on this Pin (image pin or login wall).");
  const all = [...new Set([...text.matchAll(/https:\/\/v1\.pinimg\.com\/videos\/[^\s"']+\.mp4/g)].map((mm) => mediaUrl(mm[0])).filter(Boolean))];
  const formats = all.map((u) => { const h = +(u.match(/(\d{3,4})p/)?.[1] || 0); return { label: h ? h + "p" : "Best", height: h, url: u }; });
  return { title: cleanTitle(og(text, "og:title")), thumbnail: mediaUrl(og(text, "og:image"), final), video, quality: "source", formats: formats.length ? formats : undefined };
}
// YouTube: Innertube client rotation (TV/VR historically need no PO token;
// BotGuard attestation is not feasible in a Worker). Successes are cached
// ONLY when no user cookies were supplied, so one caller's cookie-derived
// result is never served to another. Cache is size-bounded.
const ytCache = new Map();
const YT_CLIENTS = [
  { name: "TVHTML5", version: "7.20250101.00.00", ua: "Mozilla/5.0 (SMART-TV; Linux; Tizen 6.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/6.0 TV Safari/538.1", extra: {} },
  { name: "ANDROID_VR", version: "1.65.10", ua: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip", extra: { deviceMake: "Oculus", deviceModel: "Quest 3", androidSdkVersion: 32 } },
  { name: "WEB", version: "2.20250101.00.00", ua: UA_DESK, extra: {}, clientScreen: "WATCH" },
  { name: "ANDROID", version: "19.09.37", ua: "com.google.android.youtube/19.09.37 (Linux; U; Android 11) gzip", extra: { androidSdkVersion: 30 } },
  { name: "IOS", version: "19.09.3", ua: "com.google.ios.youtube/19.09.3 (iPhone16,2; U; CPU iOS 17_4 like Mac OS X;)", extra: { deviceMake: "Apple", deviceModel: "iPhone16,2" } },
];
const ALLOWED_DL_UAS = new Set([UA, UA_DESK, ...YT_CLIENTS.map((c) => c.ua)]);
async function youtube(url, cookies) {
  const m = url.match(/(?:v=|youtu\.be\/|shorts\/|live\/)([\w-]{11})/);
  if (!m) throw plain("That is not a YouTube video link.");
  const id = m[1];
  if (!cookies) {
    const hit = ytCache.get(id);
    if (hit && Date.now() - hit.at < 10 * 60000) return hit.out;
    if (hit) ytCache.delete(id);
  }
  const deadline = Date.now() + 25_000;
  for (let attempt = 0; attempt < 2; attempt++) {
    for (const c of YT_CLIENTS) {
      if (Date.now() > deadline) throw plain("YouTube blocked this server. Try again later.");
      const headers = { "content-type": "application/json", origin: "https://www.youtube.com" };
      if (cookies) headers.cookie = cookies;
      const r = await getJson("https://www.youtube.com/youtubei/v1/player?prettyPrint=false", {
        method: "POST", ua: c.ua, headers, timeoutMs: 8_000, maxBytes: MAX_PAGE_BYTES,
        redirectOk: familyRedirect("youtube"),
        body: JSON.stringify({ videoId: id, playbackContext: { contentPlaybackContext: { html5Preference: "HTML5_PREF_WANTS" } },
          context: { client: { clientName: c.name, clientVersion: c.version, hl: "en", gl: "US", ...(c.clientScreen ? { clientScreen: c.clientScreen } : {}), ...c.extra } } }),
      }).catch(() => null);
      const j = r?.json || {};
      if (j.playabilityStatus?.status !== "OK") continue;
      const fmts = (j.streamingData?.formats || []).filter((f) => mediaUrl(f.url) && /mp4/.test(f.mimeType || ""));
      if (!fmts.length) continue;
      const best = fmts.sort((a, b) => (b.height || 0) - (a.height || 0))[0];
      // Playback probe (PO-token/SABR often 403s the googlevideo URL).
      const probe = await safeFetch(mediaUrl(best.url), { ua: c.ua, maxBytes: 4096, timeoutMs: 8_000,
        headers: { range: "bytes=0-1023" }, redirectOk: (h) => hostMatches(h, "googlevideo.com") }).catch(() => null);
      if (!probe || (probe.status !== 200 && probe.status !== 206)) continue;
      const aud = (j.streamingData?.adaptiveFormats || []).filter((f) => mediaUrl(f.url) && /audio\/mp4/.test(f.mimeType || ""))
        .sort((a, b) => (b.bitrate || 0) - (a.bitrate || 0))[0];
      const out = { title: cleanTitle(j.videoDetails?.title),
        thumbnail: mediaUrl(j.videoDetails?.thumbnail?.thumbnails?.pop()?.url),
        video: mediaUrl(best.url), quality: best.height + "p", _ua: c.ua,
        formats: [...fmts.map((f) => ({ label: f.height + "p", height: f.height, url: mediaUrl(f.url) })),
                  ...(aud ? [{ label: "Audio only", height: 0, audio: true, url: mediaUrl(aud.url) }] : [])],
        note: "Progressive MP4 max ~720p; higher needs a real backend." };
      if (!cookies) {
        if (ytCache.size >= 100) ytCache.delete(ytCache.keys().next().value);
        ytCache.set(id, { at: Date.now(), out });
      }
      return out;
    }
    if (attempt === 0) await new Promise((res) => setTimeout(res, 800));
  }
  throw plain("YouTube blocked this server (bot check). A Worker cannot pass it; this needs a real backend.");
}
async function generic(url) {
  const u = new URL(url);
  if (/\.(mp4|webm|mov|m4v)$/i.test(u.pathname)) // direct media: no fetch at all
    return { title: null, thumbnail: null, video: u.toString(), quality: "source" };
  const { text, url: final } = await safeFetch(url); // https public only, redirects re-validated
  const video = mediaUrl(og(text, "og:video") || og(text, "og:video:secure_url"), final);
  if (!video) throw plain("No direct video found on this page. Supported: TikTok, Instagram, X, Pinterest.");
  return { title: cleanTitle(og(text, "og:title")), thumbnail: mediaUrl(og(text, "og:image"), final), video, quality: "source" };
}
const EXTRACTORS = { tiktok, instagram, x, facebook, reddit, pinterest, youtube };

// ---------- sealed /dl payloads ----------
const b64url = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const unb64url = (s) => { const b = atob(s.replace(/-/g, "+").replace(/_/g, "/")); return Uint8Array.from(b, (c) => c.charCodeAt(0)); };
async function dlKey(token) {
  const raw = await sha256(new TextEncoder().encode("getrix-dl-v1:" + token));
  return crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]);
}
async function sealDl(token, payload) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const data = new TextEncoder().encode(JSON.stringify({ ...payload, exp: Date.now() + DL_TTL_MS }));
  const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, await dlKey(token), data);
  return b64url(iv) + "." + b64url(ct);
}
async function unsealDl(token, sealed) {
  try {
    if (!sealed || sealed.length > 8192) return null;
    const [ivPart, ctPart] = sealed.split(".");
    if (!ivPart || !ctPart) return null;
    const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv: unb64url(ivPart) }, await dlKey(token), unb64url(ctPart));
    const obj = JSON.parse(new TextDecoder().decode(pt));
    if (!obj || typeof obj.u !== "string" || !(obj.exp > Date.now())) return null;
    return obj;
  } catch { return null; }
}

// ---------- responses ----------
const SEC = { "x-content-type-options": "nosniff", "referrer-policy": "no-referrer",
              "cache-control": "no-store", "content-security-policy": "default-src 'none'; sandbox" };
const json = (obj, status = 200) => Response.json(obj, { status, headers: SEC });
const FAIL = { ok: false, download: "", download_best: "", download_1080: "", download_720: "",
               download_480: "", download_audio: "", error_audio: "", formats: [] };

function page(nonce) {
  return `<!doctype html><meta name=viewport content="width=device-width,initial-scale=1"><title>Getrix</title>
<body style="font-family:-apple-system;background:#121216;color:#F5F1EA;padding:24px">
<h2>Getrix</h2><p>Paste a TikTok / Instagram / X / Pinterest link.</p>
<input id=u style="width:100%;padding:14px;border-radius:12px;border:1px solid #444;background:#1C1B19;color:#fff" placeholder="https://...">
<button id=b style="width:100%;padding:14px;margin-top:12px;border:0;border-radius:12px;background:#F5A524;font-weight:700">Get video</button>
<p id=s></p><video id=v controls playsinline style="width:100%;border-radius:12px"></video>
<p><a id=d style="color:#F5A524"></a></p><p style="opacity:.6">On iPhone: play, then long-press video / share to save. Best: use the Getrix Shortcut — it saves straight to Photos.</p>
<script nonce="${nonce}">
// Token arrives in the URL fragment (#t=...), never the query string, so it
// is not sent to the server or written to logs; it is kept in sessionStorage
// only (cleared when the tab closes), not persistent storage.
const fromHash = new URLSearchParams(location.hash.slice(1)).get('t');
if (fromHash) { sessionStorage.t = fromHash; history.replaceState(null, '', location.pathname); }
const T = sessionStorage.t || '';
const safeHttps = (x) => { try { const u = new URL(x, location.origin); return u.protocol === 'https:' ? u.href : ''; } catch { return ''; } };
b.onclick = async () => {
  s.textContent = 'Working…';
  const r = await fetch('/extract', { method: 'POST', headers: { 'content-type': 'application/json', 'x-getrix-token': T }, body: JSON.stringify({ url: u.value }) });
  const j = await r.json().catch(() => ({}));
  if (!j.ok) { s.textContent = j.error || 'Could not get this video.'; return; }
  s.textContent = j.title || '';
  const vid = safeHttps(j.video), dl = safeHttps(j.download);
  if (vid) v.src = vid; else v.removeAttribute('src');
  if (dl) { d.href = dl; d.textContent = 'Download video'; } else { d.removeAttribute('href'); d.textContent = ''; }
};
</script>`;
}

// ---------- /dl proxy ----------
async function handleDl(req, env, url, ip) {
  if (!env.GETRIX_TOKEN) return json({ ok: false, error: "Service not configured." }, 503);
  if (!rateOk("dl", ip, 60) || !(await cfRateOk(env, ip)))
    return json({ ok: false, error: "Too many requests, wait a minute." }, 429);
  // Reject legacy plaintext credential params outright.
  if (url.searchParams.has("t") || url.searchParams.has("c") || url.searchParams.has("ua"))
    return json({ ok: false, error: "This download link has expired. Run Getrix again." }, 401);
  let target = null, cookie = "", ua = UA;
  const sealed = url.searchParams.get("d");
  if (sealed) {
    const obj = await unsealDl(env.GETRIX_TOKEN, sealed);
    if (!obj) return json({ ok: false, error: "This download link has expired. Run Getrix again." }, 401);
    target = obj.u;
    cookie = typeof obj.c === "string" ? obj.c.replace(/[\r\n]/g, "").slice(0, 2048) : "";
    if (typeof obj.ua === "string" && ALLOWED_DL_UAS.has(obj.ua)) ua = obj.ua;
  } else if (url.searchParams.get("u")) {
    // Header-authenticated manual use only; caller cookie/UA never accepted.
    if (!(await tokenOk(req.headers.get("x-getrix-token") || "", env.GETRIX_TOKEN))) {
      rateOk("authfail", ip, 10);
      return json({ ok: false, error: "Bad token." }, 401);
    }
    target = url.searchParams.get("u");
  } else {
    return json({ ok: false, error: "This download link has expired. Run Getrix again." }, 401);
  }
  let current = parsePublicHttps(target);
  if (!current || !isCdnHost(current.hostname))
    return json({ ok: false, error: "Host not allowed." }, 403);
  const range = req.headers.get("range");
  if (range && !/^bytes=\d{0,15}-\d{0,15}$/.test(range))
    return json({ ok: false, error: "Bad range." }, 416);
  const referer = hostMatches(current.hostname, "tiktok.com") || hostMatches(current.hostname, "tiktokcdn.com")
    ? "https://www.tiktok.com/"
    : hostMatches(current.hostname, "googlevideo.com") ? "https://www.youtube.com/"
    : hostMatches(current.hostname, "cdninstagram.com") || hostMatches(current.hostname, "fbcdn.net")
      ? "https://www.instagram.com/" : undefined;
  let up = null;
  for (let hop = 0; hop <= 3; hop++) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), 15_000); // headers deadline only
    try {
      up = await fetch(current.toString(), {
        headers: { "user-agent": ua, ...(referer ? { referer } : {}),
                   ...(cookie ? { cookie } : {}), ...(range ? { range } : {}) },
        redirect: "manual", signal: ctl.signal,
      });
    } catch { clearTimeout(timer); return json({ ok: false, error: "Download failed. Try again." }, 502); }
    clearTimeout(timer); // body may stream long; byte cap below bounds it
    if (up.status >= 300 && up.status < 400 && up.headers.get("location")) {
      const next = parsePublicHttps(up.headers.get("location"), current.toString());
      try { await up.body?.cancel(); } catch {}
      if (!next || !isCdnHost(next.hostname))
        return json({ ok: false, error: "Host not allowed." }, 403);
      current = next; up = null; continue;
    }
    break;
  }
  if (!up || (up.status !== 200 && up.status !== 206)) {
    try { await up?.body?.cancel(); } catch {}
    return json({ ok: false, error: "Download failed. Try again." }, 502);
  }
  const declared = Number(up.headers.get("content-length") || 0);
  if (declared > MAX_DL_BYTES) {
    try { await up.body?.cancel(); } catch {}
    return json({ ok: false, error: "That video is too large." }, 413);
  }
  // Header allowlist only: no set-cookie, no upstream cache policy, etc.
  const ct = (up.headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
  const h = new Headers(SEC);
  h.set("content-type", /^(video|audio)\//.test(ct) || ct === "application/octet-stream" ? ct : "application/octet-stream");
  h.set("content-disposition", 'attachment; filename="getrix-video.mp4"');
  for (const name of ["content-length", "content-range", "accept-ranges"]) {
    const v = up.headers.get(name);
    if (v && /^[\w\s\-/.,:;*=]+$/.test(v)) h.set(name, v);
  }
  let seen = 0;
  const capped = up.body.pipeThrough(new TransformStream({
    transform(chunk, controller) {
      seen += chunk.byteLength;
      if (seen > MAX_DL_BYTES) { controller.error(new Error("too large")); return; }
      controller.enqueue(chunk);
    },
  }));
  return new Response(capped, { status: up.status, headers: h });
}

// ---------- main ----------
export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    const ip = req.headers.get("cf-connecting-ip") || "unknown";
    if (url.pathname === "/" || url.pathname === "/index.html") {
      const nonce = b64url(crypto.getRandomValues(new Uint8Array(16)));
      return new Response(page(nonce), { headers: {
        "content-type": "text/html;charset=utf-8",
        "x-content-type-options": "nosniff", "referrer-policy": "no-referrer",
        "cache-control": "no-store",
        "content-security-policy":
          `default-src 'none'; script-src 'nonce-${nonce}'; style-src 'unsafe-inline'; ` +
          "img-src https:; media-src https: blob:; connect-src 'self'; base-uri 'none'; " +
          "form-action 'none'; frame-ancestors 'none'",
      } });
    }
    if (url.pathname === "/health") return json({ ok: true, service: "getrix-shortcut" });
    if (url.pathname === "/dl") {
      if (req.method !== "GET" && req.method !== "HEAD")
        return json({ ok: false, error: "Method not allowed." }, 405);
      return handleDl(req, env, url, ip);
    }
    if (url.pathname !== "/extract" || req.method !== "POST")
      return json({ ...FAIL, error: "POST /extract {url}" }, 404);
    if (!env.GETRIX_TOKEN) // fail closed: deploy-then-secret window stays shut
      return json({ ...FAIL, error: "Service not configured." }, 503);
    if (!(await tokenOk(req.headers.get("x-getrix-token") || "", env.GETRIX_TOKEN))) {
      if (!rateOk("authfail", ip, 10))
        return json({ ...FAIL, error: "Too many requests, wait a minute." }, 429);
      return json({ ...FAIL, error: "Bad token." }, 401);
    }
    if (!rateOk("extract", ip, 20) || !(await cfRateOk(env, ip)))
      return json({ ...FAIL, error: "Too many requests, wait a minute." }, 429);
    let body;
    try { body = JSON.parse(await readCapped(req.body, MAX_REQ_BYTES)); }
    catch { return json({ ...FAIL, error: "Send JSON {url}." }, 400); }
    const targetRaw = typeof body?.url === "string" ? body.url.trim().slice(0, 2048) : "";
    const target = parsePublicHttps(targetRaw);
    if (!target)
      return json({ ...FAIL, error: "That is not a valid https link." }, 400);
    const platform = platformOf(target.hostname) || "web";
    const fn = EXTRACTORS[platform] || generic;
    const ytCookies = platform === "youtube"
      ? (req.headers.get("x-yt-cookies") || "").replace(/[\r\n]/g, "").slice(0, 4096) || undefined
      : undefined;
    try {
      const out = await fn(target.toString(), ytCookies);
      if (!out.video || !parsePublicHttps(out.video)) throw plain("Could not get this video. Try another link.");
      // Proxy only allowlisted CDN media (sealed link); anything else is a
      // direct link the device fetches itself — never an open proxy.
      const mkDl = async (u) => {
        const parsed = parsePublicHttps(u);
        if (!parsed) return "";
        if (!isCdnHost(parsed.hostname)) return parsed.toString();
        const d = new URL("/dl", url.origin);
        d.searchParams.set("d", await sealDl(env.GETRIX_TOKEN,
          { u: parsed.toString(), ...(out._cookie ? { c: out._cookie } : {}),
            ...(out._ua ? { ua: out._ua } : {}) }));
        return d.toString();
      };
      let fmts = (out.formats || []).filter((f) => f && parsePublicHttps(f.url)).slice(0, 12);
      if (!fmts.some((f) => !f.audio)) fmts = [{ label: "Best", height: 0, url: out.video }, ...fmts.filter((f) => f.audio)];
      const vids = fmts.filter((f) => !f.audio).sort((a, b) => (b.height || 0) - (a.height || 0));
      const aud = fmts.find((f) => f.audio);
      const pickQ = (max) => vids.find((f) => (f.height || 0) && f.height <= max) || vids[vids.length - 1] || vids[0];
      const formats = [];
      for (const f of fmts)
        formats.push({ label: String(f.label || "Best").slice(0, 32), height: f.height || 0,
                       audio: !!f.audio, download: await mkDl(f.url) });
      const { _cookie, _ua, formats: _f, ...pub } = out;
      return json({ ok: true, platform, ...pub, error: "", formats,
        download: await mkDl(vids[0].url), download_best: await mkDl(vids[0].url),
        download_1080: await mkDl(pickQ(1080).url), download_720: await mkDl(pickQ(720).url),
        download_480: await mkDl(pickQ(480).url),
        download_audio: aud ? await mkDl(aud.url) : "",
        error_audio: aud ? "" : "Audio only is not available for this platform/link.",
        filename: ((out.title || "video").replace(/[^\w\- ]+/g, "").trim().slice(0, 60) || "video") + " - " + platform + ".mp4" });
    } catch (e) {
      const msg = e instanceof UserError ? e.message : "Could not get this video. Try another link.";
      return json({ ...FAIL, platform, error: msg }, 422);
    }
  },
};
// Exported for local unit tests only (no runtime effect).
export const __test = { parsePublicHttps, platformOf, isCdnHost, isPrivateHost, tokenOk, sealDl, unsealDl, rateOk };
