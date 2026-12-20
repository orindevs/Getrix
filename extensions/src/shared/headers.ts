// Per-download header construction (docs/05 section 4). Cookies are
// forwarded only when the user enabled "Send cookies" AND granted the
// optional cookies permission. Headers sent to the app may be forwarded to
// the download origin; do not assume URLs, headers or cookies are non-sensitive.

import {
  cookiesForUrl,
  permissionsContains,
} from "./platform";
import type { ExtensionSettings } from "./settings";

export async function buildHeaders(
  url: string,
  opts: { referer?: string; settings: ExtensionSettings },
): Promise<Record<string, string>> {
  const headers: Record<string, string> = {};
  if (opts.settings.sendUserAgent) {
    headers["User-Agent"] = navigator.userAgent;
  }
  if (opts.referer) {
    headers["Referer"] = opts.referer;
  }
  if (opts.settings.sendCookies) {
    const granted = await permissionsContains({ permissions: ["cookies"] });
    if (granted) {
      const cookies = await cookiesForUrl(url);
      if (cookies.length > 0) {
        headers["Cookie"] = cookies
          .map((c) => `${c.name}=${c.value}`)
          .join("; ");
      }
    }
  }
  return headers;
}
