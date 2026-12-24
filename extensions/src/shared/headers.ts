// Per-download header construction (docs/05 section 4; security
// audit 2026-12-24 finding 17). Cookies are forwarded only when the
// user enabled "Send cookies", granted the optional cookies
// permission, AND the target is same-site with the initiating page
// (or the user entered the URL themselves, so there is no separate
// initiator). A public page linking to a CDN/other site therefore
// never causes that other site's cookies — or a full referrer with
// query tokens — to be forwarded. Referrers are trimmed by
// trimReferrer (same-site: origin+path; cross-site: origin only).

import { cookiesForUrl, permissionsContains } from "./platform";
import type { ExtensionSettings } from "./settings";
import { sameSite, trimReferrer } from "./urlSafety";

export { trimReferrer };

const MAX_COOKIES = 50;
const MAX_COOKIE_HEADER = 8192;

export async function buildHeaders(
  url: string,
  opts: { referer?: string; initiator?: string; settings: ExtensionSettings },
): Promise<Record<string, string>> {
  const headers: Record<string, string> = {};
  if (opts.settings.sendUserAgent) {
    headers["User-Agent"] = navigator.userAgent;
  }
  const referer = trimReferrer(opts.referer, url);
  if (referer) headers["Referer"] = referer;
  if (opts.settings.sendCookies) {
    // Initiating origin binding: page-derived sends name their
    // initiator; explicit user-entered sends (popup paste) have
    // none and the target itself is the user's choice.
    const initiator = opts.initiator ?? opts.referer;
    if (!initiator || sameSite(url, initiator)) {
      const granted = await permissionsContains({ permissions: ["cookies"] });
      if (granted) {
        const cookies = await cookiesForUrl(url);
        const pairs: string[] = [];
        let size = 0;
        for (const c of cookies.slice(0, MAX_COOKIES)) {
          // Header-injection guard: cookie names/values from the
          // browser should never carry separators or controls.
          if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(c.name)) continue;
          if (/[\r\n;]/.test(c.value)) continue;
          const pair = `${c.name}=${c.value}`;
          if (size + pair.length > MAX_COOKIE_HEADER) break;
          pairs.push(pair);
          size += pair.length + 2;
        }
        if (pairs.length > 0) headers["Cookie"] = pairs.join("; ");
      }
    }
  }
  return headers;
}
