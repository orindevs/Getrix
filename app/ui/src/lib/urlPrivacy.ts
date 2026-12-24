/** Display the network origin without userinfo, path, query or fragment.
 * Full addresses may contain credentials or signed tokens in any of those parts.
 * This is presentation-only: requests and explicit copy actions use the original.
 */
export function privateUrlSummary(raw: string): string {
  try {
    const url = new URL(raw);
    if (["http:", "https:", "ftp:"].includes(url.protocol) && url.host) {
      return `${url.protocol}//${url.host} — address details hidden`;
    }
  } catch {
    // An unparseable value may itself contain secrets; do not display it.
  }
  return "Address hidden";
}

/** Short banner/tooltip label: host only, never path/query/tokens. */
export function displayUrlHost(raw: string): string {
  if (/^magnet:\?/i.test(raw)) return "Magnet link";
  try {
    const url = new URL(raw);
    if ((url.protocol === "http:" || url.protocol === "https:") && url.hostname) {
      return url.hostname;
    }
  } catch {
    /* fall through */
  }
  return "Link";
}

/** Loopback/private/link-local/reserved/CGNAT/local names. */
export function isPrivateHost(hostname: string): boolean {
  const h = hostname.toLowerCase().replace(/^\[|\]$/g, "").replace(/\.$/, "");
  if (
    h === "localhost" || h.endsWith(".localhost") || h.endsWith(".local") ||
    h.endsWith(".internal") || h.endsWith(".home.arpa") || h.endsWith(".lan") ||
    h.endsWith(".intranet") || h.endsWith(".corp") ||
    (!h.includes(".") && !h.includes(":"))
  ) {
    return true;
  }
  if (h.includes(":")) {
    if (h === "::1" || h === "::") return true;
    if (/^fe[89ab]/.test(h) || /^f[cd]/.test(h) || h.startsWith("ff")) return true;
    const mapped = h.match(/^::ffff:(\d+\.\d+\.\d+\.\d+)$/);
    if (mapped) return isPrivateHost(mapped[1]!);
    if (/^::ffff:[0-9a-f]{1,4}:/.test(h) || /^2001:db8:/.test(h)) return true;
    return false;
  }
  const m = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (!m) return false;
  const [a, b, c] = [Number(m[1]), Number(m[2]), Number(m[3])];
  if (a === 0 || a === 10 || a === 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 192 && (b === 168 || (b === 0 && (c === 0 || c === 2)))) return true;
  if (a === 198 && (b === 18 || b === 19 || (b === 51 && c === 100))) return true;
  if (a === 203 && b === 0 && c === 113) return true;
  if (a === 100 && b >= 64 && b <= 127) return true;
  if (a >= 224) return true;
  return false;
}

const SENSITIVE_PARAM =
  /^(sig|signature|token|access_token|auth|expires?|expiry|key|api_key|password|secret|x-amz-.*|x-goog-.*|policy|credential|session|jwt)$/i;

/** True when a URL's query looks signed/credentialed. */
export function hasSensitiveQuery(raw: string): boolean {
  try {
    const url = new URL(raw);
    for (const k of url.searchParams.keys()) if (SENSITIVE_PARAM.test(k)) return true;
    return !!url.username || !!url.password;
  } catch {
    return true;
  }
}

/**
 * Thumbnail URL the WebView may fetch directly (finding 24):
 * https public hosts only (no LAN/private, no credentials), or a
 * bounded data:image from the native side. http, file, blob and
 * private targets are refused so rendering a row can never probe
 * the LAN or leak the device IP to a plaintext endpoint.
 */
export function safeThumbnailUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  if (raw.startsWith("data:")) {
    return raw.length <= 2_000_000 &&
      /^data:image\/(png|jpe?g|gif|webp|avif);base64,[a-z0-9+/=]+$/i.test(raw)
      ? raw
      : null;
  }
  if (raw.length > 8192) return null;
  try {
    const url = new URL(raw);
    if (url.protocol !== "https:" || !url.hostname) return null;
    if (url.username || url.password) return null;
    if (isPrivateHost(url.hostname)) return null;
    return raw;
  } catch {
    return null;
  }
}

/** A thumbnail that may be persisted: safe + not signed. */
export function persistableThumbnailUrl(raw: string | null | undefined): string | null {
  const safe = safeThumbnailUrl(raw);
  if (!safe || safe.startsWith("data:")) return null;
  return hasSensitiveQuery(safe) ? null : safe;
}
