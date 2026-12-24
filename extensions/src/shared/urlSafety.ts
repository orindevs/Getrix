// URL safety for page-derived sends (security audit 2026-12-24,
// findings 17/19). Pure helpers, unit-tested under node.
//
// Model: a public web page must never be able to make the extension
// hand the app a file:/ftp:/LAN/private target, nor receive another
// site's cookies/referrer. A target on a private/LAN host is only
// sendable when the initiating page is itself on that same site
// (the user is already browsing their NAS/router and clicked) —
// never because a public page linked or redirected there.

export const MAX_URL_LEN = 8192;

const MULTI_LABEL_SUFFIXES = new Set([
  "ac.uk", "co.uk", "gov.uk", "org.uk", "com.au", "net.au", "org.au",
  "co.nz", "com.br", "com.mx", "com.ar", "com.co", "com.pe", "com.ve",
  "co.jp", "co.kr", "com.tw", "com.hk", "com.sg", "com.my", "co.id",
  "co.in", "com.pk", "com.bd", "com.np", "com.lk", "com.eg", "com.sa",
  "com.ae", "com.qa", "com.kw", "com.bh", "com.om", "co.za", "com.ng",
  "com.gh", "com.ke", "com.tr", "com.ua", "com.pl", "com.vn", "com.ph",
]);

/** Registrable domain (eTLD+1, small built-in suffix list). */
export function registrableDomain(host: string): string {
  const h = host.toLowerCase().replace(/\.$/, "");
  const parts = h.split(".").filter(Boolean);
  if (parts.length <= 2) return h;
  const last2 = parts.slice(-2).join(".");
  return MULTI_LABEL_SUFFIXES.has(last2) ? parts.slice(-3).join(".") : last2;
}

function parse(raw: string): URL | null {
  if (!raw || raw.length > MAX_URL_LEN) return null;
  try {
    return new URL(raw);
  } catch {
    return null;
  }
}

/** True for loopback/private/link-local/reserved/CGNAT/local names. */
export function isPrivateHost(hostname: string): boolean {
  const h = hostname.toLowerCase().replace(/^\[|\]$/g, "").replace(/\.$/, "");
  if (
    h === "localhost" || h.endsWith(".localhost") || h.endsWith(".local") ||
    h.endsWith(".internal") || h.endsWith(".home.arpa") || h.endsWith(".lan") ||
    h.endsWith(".intranet") || h.endsWith(".corp") || !h.includes(".") && !h.includes(":")
  ) {
    return true; // bare intranet names are never public targets
  }
  if (h.includes(":")) {
    // IPv6 literal (URL parser has normalised it).
    if (h === "::1" || h === "::") return true;
    if (/^fe[89ab]/.test(h)) return true; // link-local fe80::/10
    if (/^f[cd]/.test(h)) return true; // unique-local fc00::/7
    if (h.startsWith("ff")) return true; // multicast
    const mapped = h.match(/^::ffff:(\d+\.\d+\.\d+\.\d+)$/);
    if (mapped) return isPrivateHost(mapped[1]!);
    if (/^::ffff:[0-9a-f]{1,4}:/.test(h)) return true; // mapped, hex form
    if (/^2001:db8:/.test(h)) return true; // documentation
    return false;
  }
  const m = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (!m) return false;
  const [a, b, c] = [Number(m[1]), Number(m[2]), Number(m[3])];
  if (a === 0 || a === 10 || a === 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 192 && (b === 168 || (b === 0 && c === 0))) return true;
  if (a === 198 && (b === 18 || b === 19)) return true;
  if (a === 192 && b === 0 && c === 2) return true; // TEST-NET-1
  if (a === 198 && b === 51 && c === 100) return true; // TEST-NET-2
  if (a === 203 && b === 0 && c === 113) return true; // TEST-NET-3
  if (a === 100 && b >= 64 && b <= 127) return true; // CGNAT / Tailscale
  if (a >= 224) return true; // multicast + reserved + broadcast
  return false;
}

export function isHttpUrl(raw: string): boolean {
  const u = parse(raw);
  return !!u && (u.protocol === "http:" || u.protocol === "https:") && !!u.hostname;
}

/** Same site = same registrable domain (or identical private host). */
export function sameSite(a: string, b: string): boolean {
  const ua = parse(a);
  const ub = parse(b);
  if (!ua || !ub) return false;
  const ha = ua.hostname.toLowerCase();
  const hb = ub.hostname.toLowerCase();
  if (ha === hb) return true;
  if (isPrivateHost(ha) || isPrivateHost(hb)) return false;
  return registrableDomain(ha) === registrableDomain(hb);
}

/**
 * Page-derived target check: http/https only, no embedded
 * credentials, public host — or a private host only when the
 * initiating page is on that very host/site.
 */
export function isSendablePageUrl(raw: string, initiator?: string): boolean {
  const u = parse(raw);
  if (!u || (u.protocol !== "http:" && u.protocol !== "https:") || !u.hostname) return false;
  if (u.username || u.password) return false;
  if (!isPrivateHost(u.hostname)) return true;
  return !!initiator && sameSite(raw, initiator);
}

/** Explicit user-entered target (popup paste / context-menu click):
 *  http/https or magnet; LAN allowed because the user chose it. */
export function isSendableManualUrl(raw: string): boolean {
  if (raw.startsWith("magnet:?")) return raw.length <= 65_536;
  return isHttpUrl(raw);
}

/**
 * Referrer to forward for `target`: same-site keeps origin+path
 * (hotlink checks), cross-site is trimmed to the origin, and
 * userinfo/query/fragment (tokens) never leave the browser.
 */
export function trimReferrer(referrer: string | undefined, target: string): string | undefined {
  if (!referrer) return undefined;
  const r = parse(referrer);
  if (!r || (r.protocol !== "http:" && r.protocol !== "https:") || !r.hostname) return undefined;
  if (sameSite(referrer, target)) return `${r.origin}${r.pathname}`;
  return `${r.origin}/`;
}
