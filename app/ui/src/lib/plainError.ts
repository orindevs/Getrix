// Plain-language errors (P0): every failure the user can act on says what
// happened in ordinary words and what to do next, instead of surfacing a
// raw code/message. The backend message is kept as the detail line when it
// adds information; developer mode still shows technical text via errText.
import { errCode, errText } from "./transport";

export interface PlainError {
  /** Short plain-language headline, e.g. "The link has expired". */
  title: string;
  /** One line: what to do next (and the backend detail when useful). */
  detail: string;
  /** True when trying the same action again could plausibly work. */
  retryable: boolean;
}

interface Rule {
  test: RegExp;
  title: string;
  action: string;
  retryable: boolean;
}

// Matched against "<code> <message>" lower-cased, first hit wins. Order
// matters: specific causes before generic network/timeout fallbacks.
const RULES: Rule[] = [
  { test: /no space|disk (is )?full|enospc|insufficient (disk|storage)/, title: "Not enough disk space", action: "Free up space or choose a different save folder, then retry.", retryable: true },
  { test: /permission denied|access (is )?denied|eacces|eperm|read.only/, title: "Getrix can't write there", action: "Choose a different save folder, or check the folder's permissions, then retry.", retryable: true },
  { test: /\b410\b|gone|link (has )?expired|expired link|url expired/, title: "The link has expired", action: "Open the page again and copy a fresh link, then retry.", retryable: false },
  { test: /\b404\b|not found on|file not found|no such file/, title: "The file isn't there anymore", action: "Check the link still works in your browser. If it moved, add the new link.", retryable: false },
  { test: /\b403\b|forbidden|login_required|sign.?in|log ?in|private video|age.?restricted|cookies/, title: "The site needs you signed in", action: "Sign in in your browser, then retry. For media, pick that browser under Sign-in.", retryable: true },
  { test: /\b401\b|unauthorized|authentication/, title: "The site refused the download", action: "The link may need a signed-in browser session. Open it in your browser first, then retry.", retryable: true },
  { test: /\b429\b|rate.?limit|too many requests/, title: "The site is asking us to slow down", action: "Wait a minute, then retry.", retryable: true },
  { test: /\b5\d\d\b|server error|bad gateway|service unavailable/, title: "The site's server had a problem", action: "This is usually temporary. Retry in a few minutes.", retryable: true },
  { test: /yt-dlp|media tool|extractor|unsupported url|no formats|no video formats/, title: "Couldn't read this media page", action: "Check the link opens a video page. If it does, update the media tools in Settings → Downloads and retry.", retryable: true },
  { test: /probe_timeout|timed out|timeout|deadline/, title: "That took too long", action: "Check your connection, then retry. The site may just be slow right now.", retryable: true },
  { test: /dns|name resolution|unknown host|no such host|nodename/, title: "Couldn't find that site", action: "Check the link for typos and that you're online, then retry.", retryable: true },
  { test: /certificate|tls|ssl|https.*(error|fail)/, title: "The secure connection failed", action: "Check your system clock and connection, then retry. If the site works in your browser, copy a fresh link.", retryable: true },
  { test: /connection (refused|reset|closed|aborted)|network|offline|unreachable|econn/, title: "Connection lost", action: "Check you're online, then retry. Getrix resumes from where it stopped.", retryable: true },
  { test: /app_unreachable|not running|could not be started/, title: "Getrix isn't responding", action: "Restart Getrix, then retry.", retryable: true },
  { test: /already exists|duplicate/, title: "That's already in your list", action: "Open the existing download instead of adding it again.", retryable: false },
  { test: /invalid|malformed|not a (valid|supported)/, title: "That link doesn't look usable", action: "Copy the full link from your browser's address bar and try again.", retryable: false },
  { test: /cancel/, title: "Cancelled", action: "Nothing was changed. Retry when you're ready.", retryable: true },
];

/** Map any thrown value / backend error object to plain language. */
export function plainError(e: unknown, fallbackTitle = "Something went wrong"): PlainError {
  const code = errCode(e);
  const message = errText(e);
  const hay = `${code} ${message}`.toLowerCase();
  for (const rule of RULES) {
    if (rule.test.test(hay)) {
      // Keep the backend detail when it says more than the headline, but
      // never repeat the generic friendly-technical placeholder.
      const detail = message && !message.startsWith("Something went wrong.")
        ? `${rule.action} (${message})`
        : rule.action;
      return { title: rule.title, detail, retryable: rule.retryable };
    }
  }
  const detail = message && !message.startsWith("Something went wrong.")
    ? message
    : "Try again. If it keeps happening, restart Getrix.";
  return { title: fallbackTitle, detail, retryable: true };
}

/** One-line plain summary for row sub-text / tooltips. */
export function plainErrorLine(e: unknown): string {
  const p = plainError(e, "Download failed");
  return p.title;
}
