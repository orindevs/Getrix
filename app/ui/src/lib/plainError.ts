// Plain-language errors: every failure the user can act on says what
// happened in ordinary words and what to do next (Retry / Choose
// another folder / Check the link / Sign in / Free up space / Check
// your connection), instead of surfacing a raw Rust/debug string in
// cards, rows, toasts or notifications. The raw backend message is
// kept only as `technical`, for the detail view / log / developer
// mode — never appended to the friendly text.
//
// This module is the single mapper shared by mobile and desktop.
// `errText` in transport.ts routes through it, so every existing
// toast/setError call site is friendly without per-site changes.

export interface PlainError {
  /** Short plain-language headline, e.g. "The link has expired". */
  title: string;
  /** One line: what to do next. Empty only for pass-through messages. */
  detail: string;
  /** True when trying the same action again could plausibly work. */
  retryable: boolean;
  /** Raw backend code + message, for detail view / log only. */
  technical: string;
}

interface Parsed {
  code: string;
  message: string;
  hint: string;
}

function parse(e: unknown): Parsed {
  if (e && typeof e === "object") {
    const o = e as { code?: unknown; message?: unknown; hint?: unknown };
    if (typeof o.message === "string" && o.message) {
      return {
        code: typeof o.code === "string" && o.code ? o.code : "error",
        message: o.message,
        hint: typeof o.hint === "string" ? o.hint : "",
      };
    }
  }
  if (e instanceof Error) return { code: "error", message: e.message, hint: "" };
  if (typeof e === "string") return { code: "error", message: e, hint: "" };
  return { code: "error", message: "", hint: "" };
}

/** Redact signed URLs, credentials and home paths from technical
 *  text so even developer detail cannot leak them in a screenshot. */
export function redactTechnical(text: string): string {
  return text
    .replace(/https?:\/\/[^\s"'<>]+/gi, (m) => {
      try {
        const u = new URL(m);
        return `${u.protocol}//${u.host}/…`;
      } catch {
        return "https://…";
      }
    })
    .replace(/magnet:\?[^\s"'<>]+/gi, "magnet:?…")
    .replace(/\b(cookie|token|password|authorization|secret|api[_-]?key)\b\s*[:=]\s*[^\s;,]+/gi, "$1=…")
    .replace(/(\/(?:home|Users|data|storage)\/)[^\s"'<>]+/g, "$1…")
    .replace(/[a-z]:\\users\\[^\s"'<>]+/gi, "C:\\Users\\…")
    .slice(0, 300);
}

/** Technical text for developer-gated detail only. Redacted, and
 *  callers must gate on developer mode (audit UI low). */
export function technicalDetail(e: unknown): string {
  const { code, message } = parse(e);
  const first = redactTechnical((message.split("\n")[0] ?? "").trim());
  if (!first) return code === "error" ? "" : code;
  return code === "error" ? first : `${code}: ${first}`;
}

interface Rule {
  test: RegExp;
  title: string;
  action: string;
  retryable: boolean;
}

// Matched against "<code> <message>" lower-cased, first hit wins.
// Order matters: specific causes (destination, sign-in, expiry)
// before generic network/timeout/invalid fallbacks.
const RULES: Rule[] = [
  // Destination collisions normally auto-rename (file (1).bin) in the
  // engine; these cover stored errors from before that fix and the
  // exhausted-rename case. Never show WouldBlock/lock debug text.
  { test: /destination_busy|destination is in use|could not be locked|wouldblock|resource temporarily unavailable|another download is (already )?using this file name/, title: "That file name is already in use", action: "Retry — Getrix will save it with a new name, like file (1).bin.", retryable: true },
  { test: /file_exists|a file (named|with this name).*already exists|destination file already exists|output file already exists/, title: "A file with that name already exists", action: "Retry — Getrix will save it with a new name, like file (1).bin.", retryable: true },
  { test: /no_space|no space|disk (is )?full|enospc|insufficient (disk|storage)|not enough (disk )?space/, title: "Not enough space", action: "Free up space or choose another folder, then retry.", retryable: true },
  { test: /permission_denied|permission denied|access (is )?denied|eacces|eperm|read.only|cannot write|can't write/, title: "Getrix can't write there", action: "Choose another folder, or check the folder's permissions, then retry.", retryable: true },
  { test: /path_too_long|name too long|path or file name is too long|filename too long/, title: "That file name is too long", action: "Choose a folder with a shorter path, or a shorter file name, then retry.", retryable: true },
  { test: /destination_missing|download (folder|file) no longer exists|save folder.*(missing|no longer|does not exist)|folder.*no longer exists/, title: "The save folder is missing", action: "Choose another folder, then retry.", retryable: true },
  { test: /completion_unconfirmed|recovery_required|publication could not be confirmed|could not confirm/, title: "Getrix couldn't confirm this finished", action: "Check the save folder first. If the file isn't there, retry.", retryable: true },
  { test: /invalid_proxy|invalid proxy|proxy.*(invalid|failed|refused|unreachable)/, title: "Check your proxy settings", action: "Fix the proxy in Settings, or turn it off, then retry.", retryable: true },
  { test: /\b403\b|forbidden|login_required|\bsign[ -]?in\b|\blog[ -]?in\b|private video|age.?restricted|cookies (are )?(required|needed|expired)/, title: "Sign in required", action: "Sign in in your browser, then retry. For media, pick that browser under Sign-in.", retryable: true },
  { test: /\b401\b|unauthorized|authentication (failed|required)/, title: "The site refused the download", action: "The link may need a signed-in browser session. Open it in your browser first, then retry.", retryable: true },
  { test: /\b410\b|link (has )?expired|expired link|url expired|signed url.*expired/, title: "The link has expired", action: "Open the page again and copy a fresh link, then retry.", retryable: false },
  { test: /\b404\b|http_404|file not found on|not found on (the )?server/, title: "The file isn't there anymore", action: "Check the link still works in your browser. If it moved, add the new link.", retryable: false },
  { test: /\b429\b|rate.?limit|too many requests/, title: "The site is asking us to slow down", action: "Wait a minute, then retry.", retryable: true },
  { test: /\b5\d\d\b|server error|bad gateway|service unavailable/, title: "The site's server had a problem", action: "This is usually temporary. Retry in a few minutes.", retryable: true },
  { test: /checksum.*(mismatch|does not match|failed)|hash mismatch/, title: "The file didn't download correctly", action: "Retry to download a fresh copy.", retryable: true },
  { test: /invalid_torrent|not a (valid )?torrent|magnet link.*(invalid|malformed)/, title: "That torrent link doesn't look usable", action: "Copy the full magnet link, or pick the .torrent file again.", retryable: false },
  { test: /no peers|no seeds|metadata.*(timed out|timeout|unavailable)|torrent.*(timed out|no peers)/, title: "Couldn't find anyone sharing this", action: "Wait and retry — a peer may come online. Check the magnet link is complete.", retryable: true },
  { test: /yt-dlp.*(update|install|download).*(fail|error)|media tools?.*(update|install).*(fail|error)|components_missing/, title: "Couldn't update the media tools", action: "Check your connection, then retry from Settings → Downloads.", retryable: true },
  { test: /not supported in this build|supported platforms/, title: "That site isn't supported in this version", action: "See Supported platforms in the Add sheet for sites that work here. Direct file links and torrents still work.", retryable: false },
  { test: /yt-dlp|media tool|extractor|unsupported url|no formats|no video formats|no downloadable/, title: "Couldn't read this media page", action: "Check the link opens a video page. If it does, update the media tools in Settings → Downloads and retry.", retryable: true },
  { test: /unsupported_scheme|unsupported (url )?scheme|not supported by the download engine|ftp downloads are not supported/, title: "That link type isn't supported", action: "Use an http/https link, a magnet link, or a media page link.", retryable: false },
  { test: /duplicate|already in (the |your )?download list|already in your list/, title: "That's already in your list", action: "Open the existing download instead of adding it again.", retryable: false },
  { test: /database_(unavailable|corrupt)|database.*(corrupt|unavailable|locked)/, title: "Getrix couldn't open its library", action: "Restart Getrix, then retry. Your downloaded files are not affected.", retryable: true },
  { test: /open_failed|could not open|failed to open/, title: "Couldn't open that file", action: "It may have been moved or deleted. Open the save folder to check, or download it again.", retryable: true },
  { test: /remote_unavailable|app_unreachable|not running|could not be started|manager is shutting down|still starting|not_ready/, title: "Getrix isn't responding", action: "Wait a moment and retry. If it keeps happening, restart Getrix.", retryable: true },
  { test: /conflict|changed while|busy|already (running|in progress)/, title: "That changed just now", action: "Wait a moment, then retry.", retryable: true },
  { test: /probe_timeout|timed out|timeout|deadline|download stalled|too many retries/, title: "That took too long", action: "Check your connection, then retry. The site may just be slow right now.", retryable: true },
  { test: /dns|name resolution|unknown host|no such host|nodename|bad_host/, title: "Couldn't find that site", action: "Check the link for typos and that you're online, then retry.", retryable: true },
  { test: /certificate|\btls\b|\bssl\b|secure connection (failed|error)|handshake (failed|error)/, title: "The secure connection failed", action: "Check your system clock and connection, then retry. If the site works in your browser, copy a fresh link.", retryable: true },
  { test: /connection (refused|reset|closed|aborted|error)|error sending request|client error \(connect\)|network|offline|unreachable|econn|failed to fetch|request failed|read failed|download incomplete/, title: "Connection lost", action: "Check you're online, then retry. Getrix resumes from where it stopped.", retryable: true },
  { test: /probe_failed|fetch_failed|http_\d|server returned http|ranges_refused/, title: "Couldn't reach that file", action: "Check the link still works in your browser and that you're online, then retry.", retryable: true },
  { test: /io_error|io error|os error \d|input\/output error/, title: "Getrix couldn't save the file", action: "Check the save folder exists, has space, and can be written to, then retry.", retryable: true },
  { test: /invalid (url|link|host|address)|malformed|not a (valid|supported) (url|link)|bad_request/, title: "That link doesn't look usable", action: "Copy the full link from your browser's address bar and try again.", retryable: false },
  { test: /cancel/, title: "Cancelled", action: "Nothing was changed. Retry when you're ready.", retryable: true },
];

// App-authored messages that are already plain and specific (e.g.
// "Queue name already exists") pass through unchanged. Anything that
// smells like a debug string — paths, OS/Rust errors, stack text,
// long URLs — never does.
const DEBUG_SMELL =
  /::|\{|\}|wouldblock|errno|os error|stack|panic|undefined|\bnull\b|reqwest|hyper|sqlite|rusqlite|tauri|invoke|error_kind|\/home\/|\/data\/|\/storage\/|[a-z]:\\|https?:\/\/|magnet:\?|cookie|token|password|authorization|bearer|debug|backtrace/i;

function isPlainMessage(message: string): boolean {
  const m = message.trim();
  return m.length > 0 && m.length <= 160 && !m.includes("\n") && !DEBUG_SMELL.test(m);
}

/** Map any thrown value / backend error object to plain language. */
export function plainError(e: unknown, fallbackTitle = "Something went wrong"): PlainError {
  const { code, message } = parse(e);
  const technical = technicalDetail(e);
  const hay = `${code} ${message}`.toLowerCase();
  for (const rule of RULES) {
    if (rule.test.test(hay)) {
      return { title: rule.title, detail: rule.action, retryable: rule.retryable, technical };
    }
  }
  if (isPlainMessage(message) && !message.startsWith("Something went wrong.")) {
    return { title: message.replace(/\.$/, ""), detail: "", retryable: true, technical };
  }
  return {
    title: fallbackTitle,
    detail: "Check your connection and the save folder, then retry. If it keeps happening, restart Getrix.",
    retryable: true,
    technical,
  };
}

/** One-line plain summary with its action, for cards / rows / toasts. */
export function plainErrorLine(e: unknown, fallbackTitle = "Download failed"): string {
  const p = plainError(e, fallbackTitle);
  return p.detail ? `${p.title} — ${p.detail}` : p.title;
}
