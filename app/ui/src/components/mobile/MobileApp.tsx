// Mobile layout: bottom nav + center FAB, bottom sheets, download cards.
// Reuses the desktop store/transport — every action below calls the same
// backend commands as the desktop UI (Wi-Fi-only via the ui_wifi_only UI
// setting, battery/system status and the SAF/MediaStore storage
// destination via the android_* Tauri commands).
import "../../styles/mobile.css";
import "../../styles/mobile-density.css";
import "../../styles/mobile-concept.css";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "sonner";
import { GetrixToaster } from "../GetrixToaster";
import { formatBytes, formatEta, formatSpeed, hostOf } from "../../lib/format";
import { GETRIX_FLAVOR, IS_IOS_SAFE, IS_PLAY_SAFE, IOS_PLATFORMS, PLAY_YOUTUBE_MESSAGE, SUPPORTED_PLATFORMS, playBlocksUrl, type Platform } from "../../lib/platform";
import { resolveThemePref, useStore } from "../../lib/store";
import { errText, getTransport, isDeveloperDetail, isTauriRuntime } from "../../lib/transport";
import { plainError, plainErrorLine } from "../../lib/plainError";
import { cachedThumbnail, clearThumbnailCache, dismissedLinkHash, saveThumbnail } from "../../lib/thumbCache";
import { displayUrlHost, hasSensitiveQuery, safeThumbnailUrl } from "../../lib/urlPrivacy";
import type { MediaFormat, MediaProbeInfo, QualityOption, ThemePref, ViewDownload } from "../../lib/types";
import { classifyLink, DIRECT_EXT } from "../../lib/linkKind";
import { LogoMark } from "../Logo";
import {
  AlertIcon, BellIcon, CalendarIcon, CheckCircleIcon, CheckIcon, ChevronLeftIcon, ChevronRightIcon, CopyIcon, DownloadIcon,
  DotsIcon, FilmIcon, FolderIcon, GaugeIcon, LayersIcon, LinkIcon, ListIcon,
  GlobeIcon, GridIcon, HomeIcon, MagnetIcon, PauseIcon, PlayIcon, PlusIcon, RetryIcon, SearchIcon, SlidersIcon, TrashIcon, XIcon,
} from "../icons";
import { OrganizeView } from "./Organize";
import { NotificationPanel } from "../NotificationPanel";
import { fileKind } from "../FileTypeIcon";
import { ArchiveIcon, CodeIcon, FileIcon, FileTextIcon, ImageIcon, MusicIcon, PackageIcon } from "../icons";
import { pushNotification, useNotifications } from "../../lib/notifications";
import { lockScroll } from "../../lib/scrollLock";
import { MediaToolsPanel } from "./MediaToolsPanel";
import { CardListSkeleton, FileListSkeleton, HomeSkeleton, ProbeSkeleton, SettingsSkeleton, Skel, Thumb } from "./Skeleton";

type Tab = "home" | "settings";
type SettingsCategory = "all" | "downloads" | "quick" | "network" | "media"
  | "torrents" | "appearance" | "organize" | "updates" | "notifications" | "about";

type QuickSettings = {
  enabled: boolean; defaultQuality: string; autoStart: boolean;
  autoProbe: boolean; showThumbnail: boolean; closeAfterStart: boolean;
};
const QUICK_DEFAULTS: QuickSettings = {
  enabled: true, defaultQuality: "best", autoStart: false,
  autoProbe: true, showThumbnail: true, closeAfterStart: true,
};
const QUICK_KEYS: Record<keyof QuickSettings, string> = {
  enabled: "ui_quick_enabled", defaultQuality: "ui_quick_quality",
  autoStart: "ui_quick_auto_start", autoProbe: "ui_quick_auto_probe",
  showThumbnail: "ui_quick_thumbnail", closeAfterStart: "ui_quick_close_after_start",
};
function quickFromUi(ui: Record<string, string>): QuickSettings {
  const bool = (k: string, d: boolean) => ui[k] === undefined ? d : ui[k] === "1";
  return {
    enabled: bool(QUICK_KEYS.enabled, true),
    defaultQuality: ["best","1080p","720p","audio"].includes(ui[QUICK_KEYS.defaultQuality] ?? "")
      ? ui[QUICK_KEYS.defaultQuality] as string : "best",
    autoStart: bool(QUICK_KEYS.autoStart, false),
    autoProbe: bool(QUICK_KEYS.autoProbe, true),
    showThumbnail: bool(QUICK_KEYS.showThumbnail, true),
    closeAfterStart: bool(QUICK_KEYS.closeAfterStart, true),
  };
}
async function loadQuickSettings(): Promise<QuickSettings> {
  try {
    const cached = localStorage.getItem("getrix-quick-settings");
    if (!isTauriRuntime() && cached) return { ...QUICK_DEFAULTS, ...JSON.parse(cached) };
  } catch { /* ignore */ }
  if (!isTauriRuntime()) return QUICK_DEFAULTS;
  const q = quickFromUi(await getTransport().getUiSettings());
  try { localStorage.setItem("getrix-quick-settings", JSON.stringify(q)); } catch { /* ignore */ }
  return q;
}
type AddSource = "manual" | "share" | "clipboard";


const ACTIVE = new Set(["queued", "probing", "downloading", "merging", "verifying"]);
const STATE_LABEL: Record<string, string> = {
  queued: "Queued", probing: "Checking link", downloading: "Downloading",
  paused: "Paused", merging: "Merging", verifying: "Verifying",
  completed: "Completed", failed: "Failed", cancelled: "Cancelled",
};

/** Live connectivity: browser online/offline events plus the Android
 *  system status polled in MobileApp (airplane mode may not fire a
 *  WebView online/offline event). */
let lastKnownOnline = typeof navigator === "undefined" ? true : navigator.onLine;
function useOnline(): boolean {
  const [online, setOnline] = useState(lastKnownOnline);
  useEffect(() => {
    const set = (v: boolean) => { lastKnownOnline = v; setOnline(v); };
    const on = () => set(true);
    const off = () => set(false);
    const custom = (e: Event) => set(Boolean((e as CustomEvent).detail));
    window.addEventListener("online", on);
    window.addEventListener("offline", off);
    window.addEventListener("getrix-connectivity", custom);
    return () => {
      window.removeEventListener("online", on);
      window.removeEventListener("offline", off);
      window.removeEventListener("getrix-connectivity", custom);
    };
  }, []);
  return online;
}
const OFFLINE_MSG = "You're offline — check your connection, then retry.";

/** Open a finished download in the system player/viewer (online or
 *  offline). Missing file -> simple message with Remove / Re-download. */
function openFinishedDownload(d: ViewDownload, remove: (ids: string[], del: boolean) => Promise<void>,
  resume: (id: string) => Promise<void>) {
  void getTransport().openFile(d.id).catch((e: unknown) => {
    const text = errText(e);
    if (/no longer|file_missing|not found/i.test(text)) {
      toast.error("This file is no longer on your device", {
        description: "It may have been moved or deleted.",
        duration: 9000,
        action: { label: "Re-download", onClick: () => { void resume(d.id).catch((err: unknown) => toast.error(errText(err))); } },
        cancel: { label: "Remove", onClick: () => { void remove([d.id], false).catch((err: unknown) => toast.error(errText(err))); } },
      });
    } else {
      toast.error(plainErrorLine(e, "Couldn't open this file"));
    }
  });
}
function openFinishedMedia(job: MediaJobRow) {
  void invoke("open_media_file", { id: job.id }).catch((e: unknown) => {
    const text = errText(e);
    if (/no longer|file_missing|not found/i.test(text)) {
      toast.error("This file is no longer on your device", {
        description: "It may have been moved or deleted. Add the link again to re-download it.",
        duration: 9000,
      });
    } else {
      toast.error(plainErrorLine(e, "Couldn't open this file"));
    }
  });
}

async function pasteFromClipboard(): Promise<string | null> {
  // Android WebView denies navigator.clipboard.readText(), so the
  // Paste button did nothing on the phone. Read natively via
  // ClipboardManager first (Getrix is foreground on tap), fall
  // back to the web API (desktop/browser preview).
  let text = "";
  if (isTauriRuntime()) {
    text = await invoke<string>("android_clipboard_text").catch(() => "");
  }
  if (!text.trim()) {
    text = await navigator.clipboard?.readText().catch(() => "") ?? "";
  }
  if (text.trim()) return text.trim();
  toast.info("Clipboard is empty", {
    description: "Copy a link first, then tap Paste.",
  });
  return null;
}

async function fileToBase64(file: File): Promise<string> {
  const data = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let i = 0; i < data.length; i += 16_384) {
    binary += String.fromCharCode(...data.subarray(i, i + 16_384));
  }
  return btoa(binary);
}

/** IDM-style numeric pattern expansion: file[01-20].zip / file[1-9].zip.
 *  Zero-pads when the range start has a leading zero, supports several
 *  patterns per link (cartesian), caps the whole batch at 100 links and
 *  rejects malformed / reversed ranges instead of guessing. */
const PATTERN_CAP = 100;
function expandPatterns(text: string): { urls: string[]; error: string | null } {
  const tokens = text.split(/\s+/).map((u) => u.trim()).filter(Boolean);
  const urls: string[] = [];
  for (const token of tokens) {
    const matches = [...token.matchAll(/\[(\d+)-(\d+)\]/g)];
    if (matches.length === 0) {
      // Only near-patterns are errors; other brackets (IPv6 hosts,
      // ?a[]=1) are legitimate URL characters and pass through.
      if (/\[(\d+-|-\d+)\]/.test(token)) {
        return { urls: [], error: `“${token}” has a malformed pattern — use [01-20] or [1-9].` };
      }
      urls.push(token);
      continue;
    }
    let variants = [token];
    // Expand right-to-left so earlier match offsets stay valid.
    for (const m of [...matches].reverse()) {
      const [whole, startStr, endStr] = m as unknown as [string, string, string];
      const start = Number(startStr); const end = Number(endStr);
      if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || end < start) {
        return { urls: [], error: `Pattern ${whole} is invalid — the end must be at least the start.` };
      }
      if (end - start + 1 > PATTERN_CAP) {
        return { urls: [], error: `Pattern ${whole} expands to ${end - start + 1} links; the limit is ${PATTERN_CAP}.` };
      }
      const width = startStr.length > 1 && startStr.startsWith("0") ? startStr.length : 0;
      const at = m.index ?? 0;
      const next: string[] = [];
      for (const v of variants) {
        for (let n = start; n <= end; n += 1) {
          next.push(v.slice(0, at) + String(n).padStart(width, "0") + v.slice(at + whole.length));
          if (next.length > PATTERN_CAP) {
            return { urls: [], error: `That expands to more than ${PATTERN_CAP} links; narrow the range.` };
          }
        }
      }
      variants = next;
    }
    urls.push(...variants);
    if (urls.length > PATTERN_CAP) {
      return { urls: [], error: `That expands to ${urls.length} links; the limit is ${PATTERN_CAP}.` };
    }
  }
  return { urls, error: null };
}

/** Stack of open modal layers (sheets + onboarding), topmost last.
 *  Only the topmost layer answers Escape / traps Tab, so a confirm sheet
 *  over a detail sheet never closes both at once. */
const modalStack: symbol[] = [];

function focusables(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(
    'button:not(:disabled), input:not(:disabled), textarea:not(:disabled), select:not(:disabled), a[href], [tabindex]:not([tabindex="-1"])',
  )).filter((el) => el.offsetParent !== null || el === document.activeElement);
}

/** Modal behaviour for sheets/onboarding: move focus in on open (heading,
 *  so no keyboard pops up), trap Tab inside, restore focus to the opener
 *  on close, Escape closes only when this layer is topmost. */
function useModalLayer<T extends HTMLElement>(onClose: () => void) {
  const ref = useRef<T | null>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useEffect(() => {
    const unlock = lockScroll();
    const id = Symbol("modal");
    modalStack.push(id);
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const root = ref.current;
    root?.querySelector<HTMLElement>("[data-modal-heading]")?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (modalStack[modalStack.length - 1] !== id || !root) return;
      if (e.key === "Escape") { e.preventDefault(); closeRef.current(); return; }
      if (e.key !== "Tab") return;
      const items = focusables(root);
      if (items.length === 0) { e.preventDefault(); return; }
      const first = items[0] as HTMLElement;
      const last = items[items.length - 1] as HTMLElement;
      const active = document.activeElement;
      if (e.shiftKey && (active === first || !root.contains(active))) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && active === last) {
        e.preventDefault(); first.focus();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      unlock();
      window.removeEventListener("keydown", onKey, true);
      const i = modalStack.indexOf(id);
      if (i >= 0) modalStack.splice(i, 1);
      if (opener && document.contains(opener)) opener.focus();
    };
  }, []);
  return ref;
}

function Sheet({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useModalLayer<HTMLElement>(onClose);
  const titleId = useId();
  return (
    <div className="m-sheet-backdrop" onClick={onClose}>
      <section
        ref={ref}
        className="m-sheet" role="dialog" aria-modal="true" aria-labelledby={titleId}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="m-sheet-grab" aria-hidden="true" />
        <header className="m-sheet-head">
          <h2 id={titleId} tabIndex={-1} data-modal-heading>{title}</h2>
          <button type="button" className="m-icon-btn" aria-label="Close" onClick={onClose}>
            <XIcon width={18} height={18} />
          </button>
        </header>
        <div className="m-sheet-body">{children}</div>
      </section>
    </div>
  );
}


const PLATFORM_CATEGORIES = ["Social", "Video", "Photos & GIFs", "Open & archive"] as const;

function platformIcon(category: Platform["category"]) {
  if (category === "Video") return <FilmIcon width={20} height={20} />;
  if (category === "Photos & GIFs") return <ImageIcon width={20} height={20} />;
  if (category === "Open & archive") return <ArchiveIcon width={20} height={20} />;
  return <GlobeIcon width={20} height={20} />;
}

/** All supported media platforms. Play builds list the Play-supported
 *  set (the backend gate enforces it); Full builds show the same
 *  featured list plus the full yt-dlp catalogue note. Tapping a
 *  platform returns to the Add sheet with paste guidance. */
function PlatformsSheet({ onClose, onPick }: {
  onClose: () => void; onPick: (platform: Platform) => void;
}) {
  const [query, setQuery] = useState("");
  const [category, setCategory] = useState<string>("All");
  const q = query.trim().toLowerCase();
  const visible = (IS_IOS_SAFE ? IOS_PLATFORMS : SUPPORTED_PLATFORMS).filter((pl) =>
    (category === "All" || pl.category === category)
    && (!q || pl.name.toLowerCase().includes(q) || pl.domain.includes(q)
      || pl.blurb.toLowerCase().includes(q)));
  return (
    <Sheet title={IS_IOS_SAFE ? "Supported sources" : "Supported platforms"} onClose={onClose}>
      <p className="m-note">
        {IS_IOS_SAFE
          ? "Direct file links always work. Media pages from these public archives also work, with thumbnail and title fetched in the app."
          : IS_PLAY_SAFE
            ? "Media links from these platforms work in this version. Direct file links and torrents always work too."
            : "Featured platforms below — the Full version also supports the full yt-dlp site list (1,000+ sites, including YouTube). Direct file links and torrents always work too."}
      </p>
      <label className="m-field">
        <span>{IS_IOS_SAFE ? "Search sources" : "Search platforms"}</span>
        <span className="m-input-row">
          <input value={query} autoCapitalize="off" autoCorrect="off"
            placeholder={IS_IOS_SAFE ? "Search — e.g. archive, commons" : "Search — e.g. TikTok, archive, GIF"}
            aria-label={IS_IOS_SAFE ? "Search sources" : "Search platforms"}
            onChange={(e) => setQuery(e.target.value)} />
        </span>
      </label>
      <div className="m-chip-row" role="radiogroup" aria-label="Platform category">
        {(IS_IOS_SAFE ? ["All", "Open & archive"] : ["All", ...PLATFORM_CATEGORIES]).map((c) => (
          <button key={c} type="button" role="radio" aria-checked={category === c}
            className={category === c ? "m-chip m-chip-on" : "m-chip"}
            onClick={() => setCategory(c)}>{c}</button>
        ))}
      </div>
      {visible.length === 0 && (
        <p className="m-note" role="status">
          No source matches “{query}”.{IS_IOS_SAFE
            ? " Direct file links still work — paste one in Add."
            : IS_PLAY_SAFE
              ? " If it isn't listed, media links from it won't work in this version — direct file links still do."
              : " It may still work — Full supports the full yt-dlp list. Paste the link in Add to try."}
        </p>
      )}
      <div className="m-platform-list">
        {visible.map((pl) => (
          <button key={pl.name} type="button" className="m-platform-row"
            aria-label={`Add a ${pl.name} link`}
            onClick={() => onPick(pl)}>
            <span className="m-platform-icon" aria-hidden="true">{platformIcon(pl.category)}</span>
            <span className="m-platform-main">
              <span className="m-platform-name">{pl.name}</span>
              <span className="m-platform-sub">{pl.domain} · {pl.blurb}</span>
            </span>
            <ChevronRightIcon width={18} height={18} />
          </button>
        ))}
      </div>
      <p className="m-note m-platform-rights">
        Only download content you own or have permission to save. Respect
        each source's terms and other people's rights.
      </p>
    </Sheet>
  );
}

function ProgressBar({ value, label, done = false }: { value: number | null; label: string; done?: boolean }) {
  return (
    <div className={done ? "m-progress m-progress-done" : "m-progress"} role="progressbar" aria-label={label}
      aria-valuemin={0} aria-valuemax={100}
      aria-valuenow={value === null ? undefined : Math.round(value * 100)}>
      <div
        className={value === null ? "m-progress-fill m-progress-unknown" : "m-progress-fill"}
        style={value === null ? undefined : { width: `${Math.min(1, Math.max(0, value)) * 100}%` }}
      />
    </div>
  );
}

/** Concept progress ring (48px class, 4px stroke): real percentage in
 *  the middle, ember arc; unknown totals show an em dash on a faint
 *  full track rather than an invented percentage. */
function ProgressRing({ value, done = false }: { value: number | null; done?: boolean }) {
  const frac = value === null ? 0 : Math.min(1, Math.max(0, value));
  const deg = Math.round(frac * 360);
  const arc = done ? "var(--m-success)" : "var(--m-amber)";
  return (
    <span className={done ? "m-ring m-ring-done" : "m-ring"} aria-hidden="true"
      style={{ background: `conic-gradient(from -90deg, ${arc} ${deg}deg, var(--m-line) ${deg}deg)` }}>
      <span className="m-ring-label mono">
        {done ? <CheckIcon width={14} height={14} />
          : value === null ? "—" : `${Math.round(frac * 100)}%`}
      </span>
    </span>
  );
}


/** Concept category chips, classified from the real filename/URL
 *  extension (media jobs without a filename yet count as Video, or
 *  Music when the job mode says audio). */
type CatFilter = "all" | "video" | "music" | "docs" | "images";
const CAT_EXTS: Record<Exclude<CatFilter, "all">, ReadonlySet<string>> = {
  video: new Set(["mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "flv", "wmv", "3gp", "mpg", "mpeg"]),
  music: new Set(["mp3", "m4a", "aac", "flac", "ogg", "opus", "wav", "wma", "aiff"]),
  docs: new Set(["pdf", "doc", "docx", "txt", "md", "epub", "xls", "xlsx", "ppt", "pptx", "csv", "odt", "rtf", "mobi"]),
  images: new Set(["jpg", "jpeg", "png", "gif", "webp", "svg", "bmp", "avif", "heic", "heif", "tiff"]),
};
function extOf(...names: (string | null | undefined)[]): string {
  for (const name of names) {
    if (!name) continue;
    const clean = name.split(/[?#]/)[0] ?? "";
    const base = clean.split(/[\\/]/).pop() ?? "";
    const dot = base.lastIndexOf(".");
    if (dot > 0 && dot < base.length - 1) return base.slice(dot + 1).toLowerCase();
  }
  return "";
}
function catOfExt(ext: string): Exclude<CatFilter, "all"> | null {
  for (const cat of ["video", "music", "docs", "images"] as const) {
    if (CAT_EXTS[cat].has(ext)) return cat;
  }
  return null;
}

/** Private downloads: backend row flag (`private` on add params; the
 *  row may also surface it as `is_private`). Read defensively until the
 *  shared row type carries it. */
function isPrivateRow(d: ViewDownload): boolean {
  const r = d as unknown as { private?: unknown; is_private?: unknown };
  return r.private === true || r.is_private === true;
}
function PrivateBadge() {
  return <span className="m-badge-private">Private</span>;
}
async function copyText(text: string, label: string) {
  // Native first on Android (WebView clipboard is unreliable).
  const nativeOk = isTauriRuntime()
    ? await invoke<boolean>("android_clipboard_set_text", { text }).catch(() => false)
    : false;
  if (nativeOk) { toast.success(`${label} copied`); return; }
  try {
    await navigator.clipboard.writeText(text);
    toast.success(`${label} copied`);
  } catch {
    toast.error(`Could not copy the ${label.toLowerCase()}`);
  }
}

// ── Compact vendored QR encoder (no qrcode dependency, no external
// service — pairing URLs carry a secret code and must never leave the
// device). Byte mode, error-correction level M, versions 1–9 (up to
// 180 bytes: pairing/dashboard URLs are ~60–95). Returns null when the
// text doesn't fit, so callers fall back to showing the code + URL.
// QR-ENCODER-BEGIN
const QR_M: { ec: number; blocks: [number, number][]; align: number[]; remainder: number }[] = [
  { ec: 10, blocks: [[1, 16]], align: [], remainder: 0 },
  { ec: 16, blocks: [[1, 28]], align: [6, 18], remainder: 7 },
  { ec: 26, blocks: [[1, 44]], align: [6, 22], remainder: 7 },
  { ec: 18, blocks: [[2, 32]], align: [6, 26], remainder: 7 },
  { ec: 24, blocks: [[2, 43]], align: [6, 30], remainder: 7 },
  { ec: 16, blocks: [[4, 27]], align: [6, 34], remainder: 7 },
  { ec: 18, blocks: [[4, 31]], align: [6, 22, 38], remainder: 0 },
  { ec: 22, blocks: [[2, 38], [2, 39]], align: [6, 24, 42], remainder: 0 },
  { ec: 22, blocks: [[3, 36], [2, 37]], align: [6, 26, 46], remainder: 0 },
];
const QR_EXP = new Array<number>(512).fill(0);
const QR_LOG = new Array<number>(256).fill(0);
for (let i = 0, x = 1; i < 255; i += 1) {
  QR_EXP[i] = x; QR_LOG[x] = i;
  x <<= 1; if (x & 0x100) x ^= 0x11d;
}
for (let i = 255; i < 512; i += 1) QR_EXP[i] = QR_EXP[i - 255] as number;
function qrMul(a: number, b: number): number {
  return a && b ? (QR_EXP[(QR_LOG[a] as number) + (QR_LOG[b] as number)] as number) : 0;
}
function qrEcBytes(data: number[], ecLen: number): number[] {
  // Reed–Solomon divisor for ∏(x − α^i), i = 0..ecLen−1, coefficients
  // in descending order without the leading 1.
  const divisor = new Array<number>(ecLen).fill(0);
  divisor[ecLen - 1] = 1;
  let root = 1;
  for (let i = 0; i < ecLen; i += 1) {
    for (let j = 0; j < divisor.length; j += 1) {
      divisor[j] = qrMul(divisor[j] as number, root);
      if (j + 1 < divisor.length) divisor[j] = (divisor[j] as number) ^ (divisor[j + 1] as number);
    }
    root = qrMul(root, 0x02);
  }
  const rem = new Array<number>(ecLen).fill(0);
  for (const byte of data) {
    const factor = byte ^ (rem.shift() as number);
    rem.push(0);
    divisor.forEach((coef, j) => {
      rem[j] = (rem[j] as number) ^ qrMul(coef, factor);
    });
  }
  return rem;
}
function qrMatrix(text: string): boolean[][] | null {
  const bytes = [...new TextEncoder().encode(text)];
  const version = QR_M.findIndex((v) =>
    bytes.length + 2 <= v.blocks.reduce((n, [count, len]) => n + count * len, 0)) + 1;
  if (version === 0) return null;
  const spec = QR_M[version - 1] as (typeof QR_M)[number];
  const dataCapacity = spec.blocks.reduce((n, [count, len]) => n + count * len, 0);
  // Bitstream: byte mode (0100) + 8-bit length (versions ≤ 9) + data.
  const bits: number[] = [];
  const push = (value: number, len: number) => {
    for (let i = len - 1; i >= 0; i -= 1) bits.push((value >>> i) & 1);
  };
  push(0b0100, 4); push(bytes.length, 8);
  bytes.forEach((b) => push(b, 8));
  push(0, Math.min(4, dataCapacity * 8 - bits.length));
  while (bits.length % 8) bits.push(0);
  const data: number[] = [];
  for (let i = 0; i < bits.length; i += 8) {
    data.push(bits.slice(i, i + 8).reduce((n, b) => (n << 1) | b, 0));
  }
  for (let pad = 0xec; data.length < dataCapacity; pad ^= 0xec ^ 0x11) data.push(pad);
  // Split into blocks, EC per block, interleave data then EC.
  const blocks: { data: number[]; ec: number[] }[] = [];
  let offset = 0;
  for (const [count, len] of spec.blocks) {
    for (let k = 0; k < count; k += 1) {
      const block = data.slice(offset, offset + len);
      offset += len;
      blocks.push({ data: block, ec: qrEcBytes(block, spec.ec) });
    }
  }
  const codewords: number[] = [];
  const maxData = Math.max(...blocks.map((b) => b.data.length));
  for (let i = 0; i < maxData; i += 1) {
    blocks.forEach((b) => { if (i < b.data.length) codewords.push(b.data[i] as number); });
  }
  for (let i = 0; i < spec.ec; i += 1) {
    blocks.forEach((b) => codewords.push(b.ec[i] as number));
  }
  const stream: number[] = [];
  codewords.forEach((cw) => { for (let i = 7; i >= 0; i -= 1) stream.push((cw >>> i) & 1); });
  for (let i = 0; i < spec.remainder; i += 1) stream.push(0);

  const size = 17 + version * 4;
  const modules: boolean[][] = Array.from({ length: size }, () => new Array<boolean>(size).fill(false));
  const isFunction: boolean[][] = Array.from({ length: size }, () => new Array<boolean>(size).fill(false));
  const setFn = (x: number, y: number, dark: boolean) => {
    if (x >= 0 && x < size && y >= 0 && y < size) {
      (modules[y] as boolean[])[x] = dark;
      (isFunction[y] as boolean[])[x] = true;
    }
  };
  // Timing, finders (+ separators), alignment, dark module.
  for (let i = 0; i < size; i += 1) {
    setFn(6, i, i % 2 === 0);
    setFn(i, 6, i % 2 === 0);
  }
  const finder = (cx: number, cy: number) => {
    for (let dy = -4; dy <= 4; dy += 1) {
      for (let dx = -4; dx <= 4; dx += 1) {
        const dist = Math.max(Math.abs(dx), Math.abs(dy));
        setFn(cx + dx, cy + dy, dist !== 2 && dist !== 4);
      }
    }
  };
  finder(3, 3); finder(size - 4, 3); finder(3, size - 4);
  for (const cy of spec.align) {
    for (const cx of spec.align) {
      const nearFinder = (cx <= 8 && cy <= 8) || (cx >= size - 9 && cy <= 8)
        || (cx <= 8 && cy >= size - 9);
      if (nearFinder) continue;
      for (let dy = -2; dy <= 2; dy += 1) {
        for (let dx = -2; dx <= 2; dx += 1) {
          setFn(cx + dx, cy + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
        }
      }
    }
  }
  // Reserve format-info cells (filled per mask below).
  const formatCells: [number, number][] = [];
  for (let i = 0; i <= 5; i += 1) formatCells.push([8, i]);
  formatCells.push([8, 7], [8, 8], [7, 8]);
  for (let i = 9; i <= 14; i += 1) formatCells.push([14 - i, 8]);
  for (let i = 0; i <= 7; i += 1) formatCells.push([size - 1 - i, 8]);
  for (let i = 8; i <= 14; i += 1) formatCells.push([8, size - 15 + i]);
  formatCells.forEach(([x, y]) => setFn(x, y, false));
  setFn(8, size - 8, true);
  if (version >= 7) {
    let rem = version;
    for (let i = 0; i < 12; i += 1) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const vbits = (version << 12) | rem;
    for (let i = 0; i < 18; i += 1) {
      const dark = ((vbits >>> i) & 1) === 1;
      setFn(size - 11 + (i % 3), Math.floor(i / 3), dark);
      setFn(Math.floor(i / 3), size - 11 + (i % 3), dark);
    }
  }
  // Place data bits in the zigzag, skipping column 6.
  const placed: (number | null)[][] = modules.map((row) => row.map(() => null));
  let bitIndex = 0;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let vert = 0; vert < size; vert += 1) {
      for (let j = 0; j < 2; j += 1) {
        const x = right - j;
        const upward = ((right + 1) & 2) === 0;
        const y = upward ? size - 1 - vert : vert;
        if (!(isFunction[y] as boolean[])[x]) {
          (placed[y] as (number | null)[])[x] = bitIndex < stream.length
            ? (stream[bitIndex] as number) : 0;
          bitIndex += 1;
        }
      }
    }
  }
  const maskBit = (mask: number, x: number, y: number): boolean => {
    switch (mask) {
      case 0: return (x + y) % 2 === 0;
      case 1: return y % 2 === 0;
      case 2: return x % 3 === 0;
      case 3: return (x + y) % 3 === 0;
      case 4: return (Math.floor(y / 2) + Math.floor(x / 3)) % 2 === 0;
      case 5: return ((x * y) % 2) + ((x * y) % 3) === 0;
      case 6: return (((x * y) % 2) + ((x * y) % 3)) % 2 === 0;
      default: return (((x + y) % 2) + ((x * y) % 3)) % 2 === 0;
    }
  };
  // Try every mask; keep the lowest-penalty result (runs + 2×2 blocks
  // + dark proportion — an approximation of the spec scoring, enough
  // for a scannable code since format bits declare the mask used).
  let best: boolean[][] | null = null;
  let bestPenalty = Infinity;
  for (let mask = 0; mask < 8; mask += 1) {
    const candidate = modules.map((row) => [...row]);
    for (let y = 0; y < size; y += 1) {
      for (let x = 0; x < size; x += 1) {
        const bit = (placed[y] as (number | null)[])[x];
        if (bit !== null) {
          (candidate[y] as boolean[])[x] = (bit === 1) !== maskBit(mask, x, y);
        }
      }
    }
    // Format info: EC level M = 00, BCH(15,5), XOR mask 0x5412.
    const formatData = mask;
    let frem = formatData;
    for (let i = 0; i < 10; i += 1) frem = (frem << 1) ^ ((frem >>> 9) * 0x537);
    const fbits = ((formatData << 10) | frem) ^ 0x5412;
    const fbit = (i: number) => ((fbits >>> i) & 1) === 1;
    for (let i = 0; i <= 5; i += 1) (candidate[i] as boolean[])[8] = fbit(i);
    (candidate[7] as boolean[])[8] = fbit(6);
    (candidate[8] as boolean[])[8] = fbit(7);
    (candidate[8] as boolean[])[7] = fbit(8);
    for (let i = 9; i <= 14; i += 1) (candidate[8] as boolean[])[14 - i] = fbit(i);
    for (let i = 0; i <= 7; i += 1) (candidate[8] as boolean[])[size - 1 - i] = fbit(i);
    for (let i = 8; i <= 14; i += 1) (candidate[size - 15 + i] as boolean[])[8] = fbit(i);
    (candidate[size - 8] as boolean[])[8] = true;
    let penalty = 0;
    let dark = 0;
    for (let y = 0; y < size; y += 1) {
      let runX = 1; let runY = 1;
      for (let x = 0; x < size; x += 1) {
        const cell = (candidate[y] as boolean[])[x] as boolean;
        if (cell) dark += 1;
        if (x > 0) {
          if (cell === (candidate[y] as boolean[])[x - 1]) {
            runX += 1;
            if (runX === 5) penalty += 3; else if (runX > 5) penalty += 1;
          } else runX = 1;
        }
        if (y > 0) {
          if (cell === (candidate[y - 1] as boolean[])[x]) {
            runY += 1;
            if (runY === 5) penalty += 3; else if (runY > 5) penalty += 1;
          } else runY = 1;
        }
        if (x > 0 && y > 0
          && cell === (candidate[y] as boolean[])[x - 1]
          && cell === (candidate[y - 1] as boolean[])[x]
          && cell === (candidate[y - 1] as boolean[])[x - 1]) penalty += 3;
      }
    }
    penalty += Math.abs(Math.floor((dark * 100) / (size * size)) - 50) * 2;
    if (penalty < bestPenalty) { bestPenalty = penalty; best = candidate; }
  }
  return best;
}
// QR-ENCODER-END

/** QR rendered locally on canvas (white quiet zone kept in both
 *  themes — scanners need the contrast). Null matrix → renders
 *  nothing; the caller shows the code/URL as text instead. */
function QrCode({ value, label }: { value: string; label: string }) {
  const ref = useRef<HTMLCanvasElement | null>(null);
  const matrix = useMemo(() => qrMatrix(value), [value]);
  useEffect(() => {
    const canvas = ref.current;
    if (!canvas || !matrix) return;
    const quiet = 4;
    const scale = 8;
    const dim = (matrix.length + quiet * 2) * scale;
    canvas.width = dim;
    canvas.height = dim;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.fillStyle = "#ffffff";
    ctx.fillRect(0, 0, dim, dim);
    ctx.fillStyle = "#111111";
    matrix.forEach((row, y) => row.forEach((dark, x) => {
      if (dark) ctx.fillRect((x + quiet) * scale, (y + quiet) * scale, scale, scale);
    }));
  }, [matrix]);
  if (!matrix) return null;
  return (
    <div className="m-qr-wrap">
      <canvas ref={ref} className="m-qr" role="img" aria-label={label} />
    </div>
  );
}

/** Card with swipe-to-reveal actions (left: remove, right: pause/resume)
 *  and long-press / tap for the detail sheet. Buttons stay reachable
 *  without gestures for accessibility. */
function DownloadCard({ d, index = 0, onOpen, showThumbs = true }: { d: ViewDownload; index?: number; onOpen: (id: string) => void; showThumbs?: boolean }) {
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);
  const remove = useStore((s) => s.remove);
  const askConfirm = useStore((s) => s.askConfirm);
  const [dx, setDx] = useState(0);
  const gesture = useRef<{ x: number; y: number; moved: boolean; long: boolean } | null>(null);
  const longTimer = useRef<number | undefined>(undefined);

  const online = useOnline();
  const cardThumb = useFileThumb("download", d.id,
    showThumbs && d.state === "completed"
      && ["video", "image", "audio"].includes(fileKind(d.filename ?? d.name)),
    showThumbs ? thumbFor(d.url, d.name) : null, d.url);
  const isActive = ACTIVE.has(d.state);
  const waitingOffline = !online && (isActive || d.state === "paused");
  const canResume = d.state === "paused" || d.state === "failed" || d.state === "cancelled";
  const toggle = () => {
    const run = isActive ? pause(d.id) : canResume ? resume(d.id) : null;
    if (run) void run.catch((e: unknown) => toast.error(errText(e)));
    setDx(0);
  };
  const confirmRemove = () => {
    setDx(0);
    askConfirm({
      title: "Remove from list?",
      body: "The entry is removed; the downloaded file stays on this device.",
      confirmLabel: "Remove",
      onConfirm: () => { void remove([d.id], false).catch((e: unknown) => toast.error(errText(e))); },
    });
  };

  const clearLong = () => { if (longTimer.current) window.clearTimeout(longTimer.current); };
  return (
    <div className="m-card-wrap" style={{ "--m-delay": `${Math.min(index, 5) * 0.04}s` } as CSSProperties}>
      {dx > 8 && (<div className="m-card-actions m-card-actions-left">
        <button type="button" tabIndex={dx > 8 ? 0 : -1} onClick={toggle} disabled={!isActive && !canResume}>
          {isActive ? <PauseIcon width={18} height={18} /> : <PlayIcon width={18} height={18} />}
          {isActive ? "Pause" : "Resume"}
        </button>
      </div>)}
      {dx < -8 && (<div className="m-card-actions m-card-actions-right">
        <button type="button" tabIndex={dx < -8 ? 0 : -1} onClick={confirmRemove}>
          <TrashIcon width={18} height={18} /> Remove
        </button>
      </div>)}
      <article
        className="m-card"
        style={dx !== 0 ? { transform: `translateX(${dx}px)` } : undefined}
        onPointerDown={(e) => {
          gesture.current = { x: e.clientX, y: e.clientY, moved: false, long: false };
          clearLong();
          longTimer.current = window.setTimeout(() => {
            if (gesture.current && !gesture.current.moved) {
              gesture.current.long = true;
              onOpen(d.id);
            }
          }, 550);
        }}
        onPointerMove={(e) => {
          const g = gesture.current;
          if (!g) return;
          const mx = e.clientX - g.x;
          const my = e.clientY - g.y;
          if (Math.abs(mx) > 10 && Math.abs(mx) > Math.abs(my)) {
            g.moved = true;
            clearLong();
            setDx(Math.max(-96, Math.min(96, mx)));
          }
        }}
        onPointerUp={() => {
          clearLong();
          const g = gesture.current;
          gesture.current = null;
          setDx((cur) => (Math.abs(cur) > 56 ? Math.sign(cur) * 88 : 0));
          if (g && !g.moved && !g.long) {
            // Tap a finished download (thumbnail or card) to open it
            // directly; long-press / dots still open details.
            if (d.state === "completed") openFinishedDownload(d, remove, resume);
            else onOpen(d.id);
          }
        }}
        onPointerCancel={() => { clearLong(); gesture.current = null; setDx(0); }}
        onContextMenu={(e) => { e.preventDefault(); onOpen(d.id); }}
      >
        <div className="m-card-top">
          {showThumbs && cardThumb
            ? (d.state === "completed"
              ? <button type="button" className="m-thumb-btn" aria-label={`Open ${d.name}`}
                  onPointerDown={(e) => e.stopPropagation()}
                  onClick={(e) => { e.stopPropagation(); openFinishedDownload(d, remove, resume); }}>
                  <Thumb className="m-card-thumb" src={cardThumb} />
                </button>
              : <Thumb className="m-card-thumb" src={cardThumb} />)
            : <span className="m-card-kind" aria-hidden="true">
                {d.source === "torrent" ? <MagnetIcon width={18} height={18} />
                  : d.source === "media" ? <FilmIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "video" ? <FilmIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "audio" ? <MusicIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "image" ? <ImageIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "archive" ? <ArchiveIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "document" ? <FileTextIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "code" ? <CodeIcon width={18} height={18} />
                  : fileKind(d.filename ?? d.name) === "app" ? <PackageIcon width={18} height={18} />
                  : <FileIcon width={18} height={18} />}
                {extOf(d.name, d.filename, d.url) && (
                  <span className="m-card-ext">{extOf(d.name, d.filename, d.url).toUpperCase().slice(0, 4)}</span>
                )}
              </span>}
          <div className="m-card-main">
            <p className="m-card-name">{d.name}</p>
            <p className="m-card-sub">
              {isPrivateRow(d) ? "Private · " : ""}
              {formatBytes(d.size ?? d.downloaded)}
              {d.source === "torrent" ? " · Torrent" : d.source === "media" ? " · Media" : ""}
              {` · ${waitingOffline ? "Waiting for connection" : STATE_LABEL[d.state] ?? d.state}`}
              {d.torrent ? ` · ${d.torrent.peers} peers` : hostOf(d.final_url ?? d.url) ? ` · ${hostOf(d.final_url ?? d.url)}` : ""}
            </p>
          </div>
          <ProgressRing value={d.state === "completed" ? 1 : d.progress} done={d.state === "completed"} />
          {(isActive || canResume) && (
            <button type="button" className="m-card-toggle"
              aria-label={isActive ? `Pause ${d.name}` : `Resume ${d.name}`}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => { e.stopPropagation(); toggle(); }}>
              {isActive ? <PauseIcon width={15} height={15} /> : <PlayIcon width={15} height={15} />}
            </button>
          )}
          <button type="button" className="m-icon-btn m-card-dots" aria-label={`Details for ${d.name}`}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => { e.stopPropagation(); onOpen(d.id); }}>
            <DotsIcon width={18} height={18} />
          </button>
        </div>
        <ProgressBar value={d.state === "completed" ? 1 : d.progress}
          label={`Progress: ${d.name}`} done={d.state === "completed"} />
        <p className="m-card-meta mono">
          {d.state === "completed"
            ? <span className="m-meta-done"><CheckIcon width={13} height={13} /> Completed · Tap to open</span>
            : waitingOffline
            ? <span>Waiting for connection — resumes automatically</span>
            : <>
                <span>{formatBytes(d.downloaded)}{d.size !== null ? ` / ${formatBytes(d.size)}` : ""}</span>
                {d.progress !== null && <span>{Math.round(d.progress * 100)}%</span>}
                {isActive && <span>{formatSpeed(d.torrent?.down_speed ?? d.speedBps)}</span>}
                {isActive && d.etaSeconds !== null && <span>ETA {formatEta(d.etaSeconds)}</span>}
                {d.torrent && <span>↑ {formatSpeed(d.torrent.up_speed)}</span>}
              </>}
        </p>
        {d.state === "failed" && d.error && <p className="m-card-error">{plainErrorLine(d.error)}</p>}
      </article>
    </div>
  );
}


/** Real thumbnail: remote URL first, else a frame extracted from the
 *  finished file by the native side (cached), icon only as fallback. */
function useFileThumb(kind: "download" | "media", id: string, enabled: boolean,
  existing: string | null, cacheKey: string): string | null {
  const [thumb, setThumb] = useState<string | null>(existing);
  useEffect(() => { if (existing) setThumb(existing); }, [existing]);
  useEffect(() => {
    if (!enabled || existing || !isTauriRuntime()) return;
    let live = true;
    void invoke<{ thumbnail: string | null }>("file_action",
      { kind, id, action: "thumbnail", newName: null })
      .then((r) => {
        if (live && r?.thumbnail) {
          setThumb(r.thumbnail);
          saveThumb(cacheKey, r.thumbnail);
        }
      })
      .catch(() => { /* icon fallback stays */ });
    return () => { live = false; };
  }, [kind, id, enabled, existing, cacheKey]);
  return thumb;
}

type FileActionResult = {
  name?: string; path?: string | null; location?: string;
  size?: number | null; exists?: boolean; opened?: boolean;
};
function fileAction(kind: "download" | "media", id: string, action: string,
  newName?: string): Promise<FileActionResult> {
  return invoke<FileActionResult>("file_action",
    { kind, id, action, newName: newName ?? null });
}

/** Finished-file actions (1.0.4): Share, Rename, Open location,
 *  Details, Re-download, Remove from history, Delete file.
 *  Open + Copy link live beside it in the detail sheets. */
function FileActionsBlock({ kind, id, name, url, finished, onClose, onChanged, showRemoveDelete = true }: {
  kind: "download" | "media"; id: string; name: string; url: string;
  finished: boolean; onClose: () => void; onChanged: () => void;
  showRemoveDelete?: boolean;
}) {
  const askConfirm = useStore((s) => s.askConfirm);
  const [renaming, setRenaming] = useState(false);
  const [newName, setNewName] = useState(name);
  const [details, setDetails] = useState<FileActionResult | null>(null);
  const [busy, setBusy] = useState("");
  const run = (label: string, p: Promise<unknown>, ok?: string) => {
    setBusy(label);
    void p.then(() => { if (ok) toast.success(ok); onChanged(); })
      .catch((e: unknown) => toast.error(plainErrorLine(e, "That didn't work")))
      .finally(() => setBusy(""));
  };
  if (!finished) return null;
  return (
    <div className="m-detail-section" aria-label="File actions">
      <p className="m-setting-label">File</p>
      <div className="m-btn-row">
        <button type="button" className="m-btn" disabled={busy !== ""}
          onClick={() => run("share", fileAction(kind, id, "share"))}>Share</button>
        <button type="button" className="m-btn" disabled={busy !== ""}
          onClick={() => { setNewName(name); setRenaming((v) => !v); }}>Rename</button>
        <button type="button" className="m-btn" disabled={busy !== ""}
          onClick={() => run("loc", fileAction(kind, id, "open_location").then((r) => {
            toast.info(`Saved in ${r.location ?? "Downloads/Getrix"}`,
              { description: r.opened ? undefined : "Open your Files app → Downloads → Getrix" });
          }))}>
          <FolderIcon width={14} height={14} /> Open folder
        </button>
      </div>
      {renaming && (
        <div className="m-field">
          <span>New name</span>
          <span className="m-input-row">
            <input value={newName} aria-label="New file name" autoCapitalize="off"
              autoCorrect="off" spellCheck={false}
              onChange={(e) => setNewName(e.target.value)} />
            <button type="button" className="m-btn m-btn-small m-btn-primary"
              disabled={busy !== "" || !newName.trim()}
              onClick={() => run("rename",
                fileAction(kind, id, "rename", newName.trim())
                  .then(() => setRenaming(false)), "Renamed")}>
              Save
            </button>
          </span>
          <p className="m-note">Renames the file in Downloads/Getrix and in this list.</p>
        </div>
      )}
      <div className="m-btn-row">
        <button type="button" className="m-btn" disabled={busy !== ""}
          onClick={() => run("details", fileAction(kind, id, "details").then(setDetails))}>
          Details
        </button>
        <button type="button" className="m-btn" disabled={busy !== "" || !url}
          onClick={() => {
            if (kind === "media") {
              run("redownload", getTransport().command("media_download",
                { url, preset: "best", mode: "delegate" }), "Re-download started");
            } else {
              run("redownload", getTransport().command("resume", { id }),
                "Re-download started");
            }
          }}>
          <RetryIcon width={14} height={14} /> Re-download
        </button>
      </div>
      {details && (
        <dl className="m-detail-rows">
          <div><dt>Name</dt><dd className="mono">{details.name || name}</dd></div>
          <div><dt>Location</dt><dd className="mono">{details.location ?? "Downloads/Getrix"}</dd></div>
          <div><dt>Size</dt><dd className="mono">{details.size != null ? formatBytes(details.size) : "—"}</dd></div>
          <div><dt>On device</dt><dd className="mono">{details.exists ? "Yes" : "No — moved or deleted"}</dd></div>
          {url && <div><dt>Link</dt><dd className="mono">{hostOf(url) || url}</dd></div>}
        </dl>
      )}
      {showRemoveDelete && (
        <div className="m-btn-row">
          <button type="button" className="m-btn" onClick={() => askConfirm({
            title: "Remove from history?",
            body: "The entry is removed; the downloaded file stays on this device.",
            confirmLabel: "Remove",
            onConfirm: () => { onClose(); run("remove", fileAction(kind, id, "remove_history")); },
          })}>Remove from history</button>
          <button type="button" className="m-btn m-btn-danger" onClick={() => askConfirm({
            title: "Delete file?",
            body: "The file in Downloads/Getrix and this entry are deleted. This cannot be undone.",
            confirmLabel: "Delete",
            danger: true,
            onConfirm: () => { onClose(); run("delete", fileAction(kind, id, "delete_file")); },
          })}>Delete file</button>
        </div>
      )}
    </div>
  );
}

function DetailSheet({ id, onClose }: { id: string; onClose: () => void }) {
  const d = useStore((s) => s.downloads.find((x) => x.id === id));
  const pause = useStore((s) => s.pause);
  const resume = useStore((s) => s.resume);
  const cancel = useStore((s) => s.cancel);
  const remove = useStore((s) => s.remove);
  const askConfirm = useStore((s) => s.askConfirm);
  const [seeds, setSeeds] = useState<number | null>(null);
  const queues = useStore((s) => s.queues);
  const categories = useStore((s) => s.categories);
  const [assignBusy, setAssignBusy] = useState(false);
  const allSegments = useStore((s) => s.segments);
  const segments = useMemo(() => allSegments.filter((x) => x.download_id === id), [allSegments, id]);
  const setSelected = useStore((s) => s.setSelected);
  const [tfiles, setTfiles] = useState<{index:number;path:string[];length:number;downloaded:number;priority:string}[]>([]);
  const [tfilesLoading, setTfilesLoading] = useState(false);
  // Refresh-address (expired direct links), checksum verify, and the
  // torrent peers/trackers lists — all loaded on open, honest errors.
  const [refreshUrl, setRefreshUrl] = useState("");
  const [refreshBusy, setRefreshBusy] = useState(false);
  const [refreshError, setRefreshError] = useState("");
  const [checksumExpected, setChecksumExpected] = useState<string | null>(null);
  const [checksumBusy, setChecksumBusy] = useState(false);
  const [checksumError, setChecksumError] = useState("");
  const [checksumResult, setChecksumResult] = useState<{
    algorithm: string; actual: string; expected: string | null; match: boolean | null;
  } | null>(null);
  type PeerRow = { address: string; client: string | null; pieces_have: number | null;
    pieces_total: number; down_speed: number | null; up_speed: number | null };
  type TrackerRow = { url: string; tier: number; enabled: boolean; status: string | null;
    seeders: number | null; leechers: number | null; last_announce_unix: number | null };
  const [peers, setPeers] = useState<PeerRow[] | null>(null);
  const [trackers, setTrackers] = useState<TrackerRow[] | null>(null);
  const [peersError, setPeersError] = useState("");
  const [trackersError, setTrackersError] = useState("");
  const [swarmTick, setSwarmTick] = useState(0);
  useEffect(() => { setSelected(id); }, [id, setSelected]);
  useEffect(() => {
    if (!d?.torrent || !isTauriRuntime()) return;
    let live = true;
    setTfilesLoading(true);
    getTransport().command<{files:typeof tfiles}|null>("torrent_metadata",{id})
      .then((m)=>{ if(live) setTfiles(m?.files ?? []); }).catch(()=>{ if(live) setTfiles([]); })
      .finally(()=>{ if(live) setTfilesLoading(false); });
    return ()=>{live=false;};
  },[id, d?.torrent?.state]);

  // Peers + trackers load when the sheet opens (and on Refresh).
  // Seeds are only reported per-tracker by the backend; the summary
  // row shows the highest tracker-reported count, labelled as such.
  const isTorrent = Boolean(d?.torrent);
  useEffect(() => {
    if (!isTorrent) return;
    if (!isTauriRuntime()) {
      setPeersError("Peer list is unavailable in this build.");
      setTrackersError("Tracker list is unavailable in this build.");
      return;
    }
    let live = true;
    setPeersError(""); setTrackersError("");
    getTransport().command<PeerRow[]>("torrent_peers", { id })
      .then((rows) => { if (live) setPeers(Array.isArray(rows) ? rows : []); })
      .catch((e: unknown) => { if (live) { setPeers([]); setPeersError(errText(e)); } });
    getTransport().command<TrackerRow[]>("torrent_trackers", { id })
      .then((rows) => {
        if (!live || !Array.isArray(rows)) return;
        setTrackers(rows);
        const counts = rows.map((r) => r.seeders).filter((n): n is number => n !== null);
        setSeeds(counts.length ? Math.max(...counts) : null);
      })
      .catch((e: unknown) => {
        if (live) { setTrackers([]); setTrackersError(errText(e)); setSeeds(null); }
      });
    return () => { live = false; };
  }, [id, isTorrent, swarmTick]); // eslint-disable-line react-hooks/exhaustive-deps

  if (!d) {
    return (
      <Sheet title="Download" onClose={onClose}>
        <p className="m-note">This download is no longer in the list.</p>
      </Sheet>
    );
  }
  const isActive = ACTIVE.has(d.state);
  const canResume = d.state === "paused" || d.state === "failed" || d.state === "cancelled";
  const act = (p: Promise<void>) => void p.catch((e: unknown) => toast.error(plainErrorLine(e, "That didn't work")));
  const rows: [string, string][] = [
    ["Status", STATE_LABEL[d.state] ?? d.state],
    ["Downloaded", `${formatBytes(d.downloaded)}${d.size !== null ? ` of ${formatBytes(d.size)}` : ""}`],
    ["Speed", isActive ? formatSpeed(d.torrent?.down_speed ?? d.speedBps) : "—"],
    ["ETA", d.etaSeconds !== null && isActive ? formatEta(d.etaSeconds) : "—"],
    ["Source", hostOf(d.final_url ?? d.url) || d.source],
    ["Saved to", "Downloads/Getrix"],
    ["Connections", d.source === "torrent" ? "—" : `${d.connections} segment${d.connections === 1 ? "" : "s"}`],
    ["Speed limit", d.speed_limit_bps > 0 ? formatSpeed(d.speed_limit_bps) : "Unlimited"],
    ["Queue", queues.find((q) => q.id === d.queue_id)?.name ?? "—"],
    ["Category", categories.find((c) => c.id === d.category_id)?.name ?? "None"],
  ];
  if (d.checksum_actual || d.checksum_expected) rows.push(["SHA-256", (d.checksum_actual ?? d.checksum_expected ?? "").slice(0, 16) + "…"]);

  if (d.torrent) {
    rows.push(
      ["Peers", String(d.torrent.peers)],
      ["Seeds (trackers)", seeds === null ? "—" : String(seeds)],
      ["Uploaded", formatBytes(d.torrent.uploaded)],
      ["Upload speed", formatSpeed(d.torrent.up_speed)],
      ["Ratio", d.torrent.downloaded > 0 ? (d.torrent.uploaded / d.torrent.downloaded).toFixed(2) : "—"],
    );
  }
  return (
    <Sheet title="Details" onClose={onClose}>
      <p className="m-detail-name">{d.name} {isPrivateRow(d) && <PrivateBadge />}</p>
      {d.state !== "completed" && <ProgressBar value={d.progress} label={`Progress: ${d.name}`} />}
      <dl className="m-detail-rows">
        {rows.map(([k, v]) => (
          <div key={k}><dt>{k}</dt><dd className="mono">{v}</dd></div>
        ))}
      </dl>
      {segments.length > 1 && (
        <div aria-label="Segment progress">
          <p className="m-setting-label">Segments ({segments.length})</p>
          {[...segments].sort((a,b)=>a.start-b.start).map((s)=>(
            <div key={s.idx} className="m-seg-lane"><span>#{s.idx+1}</span>
              <div className="m-progress"><div className="m-progress-fill" style={{width:`${s.end>s.start?Math.min(100,Math.round(s.downloaded/(s.end-s.start)*100)):0}%`}}/></div>
              <span className="mono">{s.end>s.start?Math.round(s.downloaded/(s.end-s.start)*100):0}%</span></div>
          ))}
        </div>
      )}
      {tfilesLoading && tfiles.length === 0 && <FileListSkeleton label="Loading torrent files" />}
      {tfiles.length > 0 && (
        <div aria-label="Torrent files">
          <p className="m-setting-label">Files ({tfiles.length})</p>
          {tfiles.slice(0,50).map((f)=>(
            <div key={f.index} className="m-seg-lane"><span className="m-file-name">{f.path.at(-1)}</span>
              <span className="mono">{formatBytes(f.downloaded)} / {formatBytes(f.length)}</span>
              <select aria-label={`Priority for ${f.path.at(-1)}`} value={f.priority}
                onChange={(e)=>{const next=tfiles.map((x)=>x.index===f.index?e.target.value:x.priority);
                  if(next.every((v)=>v==="skip")){toast.error("Select at least one file");return;}
                  setTfiles(tfiles.map((x)=>x.index===f.index?{...x,priority:e.target.value}:x));
                  void getTransport().command("torrent_set_files",{id,priorities:next}).catch((err:unknown)=>toast.error(errText(err)));}}>
                <option value="skip">Skip</option><option value="normal">Normal</option><option value="high">High</option>
              </select></div>
          ))}
        </div>
      )}
      {(d.state === "failed" || d.state === "paused") && d.source !== "torrent" && d.source !== "media" && (
        <div className="m-detail-section">
          <p className="m-setting-label">Refresh address</p>
          <p className="m-note">
            Link expired? Paste a fresh address for the same file — the
            part already downloaded is kept and Resume continues from it.
          </p>
          <label className="m-field">
            <span>New link</span>
            <span className="m-input-row">
              <input value={refreshUrl} inputMode="url" autoCapitalize="off" autoCorrect="off"
                placeholder={hostOf(d.final_url ?? d.url) || "https://…"}
                aria-label="New download link"
                onChange={(e) => { setRefreshUrl(e.target.value); setRefreshError(""); }} />
              <button type="button" className="m-btn m-btn-small"
                onClick={() => void pasteFromClipboard().then((t) => { if (t) setRefreshUrl(t); })}>
                Paste
              </button>
            </span>
          </label>
          {refreshError && <p className="m-error" role="alert">{refreshError}</p>}
          <button type="button" className="m-btn m-btn-block"
            disabled={refreshBusy || !/^https?:\/\//i.test(refreshUrl.trim())}
            onClick={() => {
              setRefreshBusy(true); setRefreshError("");
              void getTransport().command("download_refresh_address",
                { id: d.id, url: refreshUrl.trim() })
                .then(() => {
                  toast.success("Address refreshed — tap Resume to continue");
                  setRefreshUrl("");
                })
                .catch((e: unknown) => setRefreshError(errText(e)))
                .finally(() => setRefreshBusy(false));
            }}>
            {refreshBusy ? "Refreshing…" : "Refresh address"}
          </button>
        </div>
      )}
      {d.source !== "torrent" && (d.state === "completed" || d.state === "paused" || d.state === "failed") && d.downloaded > 0 && (
        <div className="m-detail-section">
          <p className="m-setting-label">Checksum</p>
          <p className="m-note">
            Hash the file on this device and compare it with the
            publisher's checksum, if you have one.
          </p>
          <label className="m-field">
            <span>Expected checksum (optional)</span>
            <span className="m-input-row">
              <input value={checksumExpected ?? d.checksum_expected ?? ""}
                autoCapitalize="off" autoCorrect="off" spellCheck={false}
                placeholder="Paste the expected hash"
                aria-label="Expected checksum"
                onChange={(e) => { setChecksumExpected(e.target.value); setChecksumError(""); }} />
            </span>
          </label>
          {checksumError && <p className="m-error" role="alert">{checksumError}</p>}
          <button type="button" className="m-btn m-btn-block" disabled={checksumBusy}
            onClick={() => {
              const expected = (checksumExpected ?? d.checksum_expected ?? "").trim();
              setChecksumBusy(true); setChecksumError(""); setChecksumResult(null);
              void getTransport().command<{
                algorithm: string; actual: string;
                expected: string | null; match: boolean | null;
              }>("checksum_verify", { id: d.id, ...(expected ? { expected } : {}) })
                .then((res) => setChecksumResult(res))
                .catch((e: unknown) => setChecksumError(errText(e)))
                .finally(() => setChecksumBusy(false));
            }}>
            {checksumBusy ? "Verifying…" : "Verify checksum"}
          </button>
          {checksumResult && (
            <div role="status">
              <p className={checksumResult.match === true ? "m-match-ok"
                : checksumResult.match === false ? "m-match-bad" : "m-note"}>
                {checksumResult.match === true
                  ? `${checksumResult.algorithm} matches the expected checksum`
                  : checksumResult.match === false
                    ? `✗ ${checksumResult.algorithm} does not match — the file differs from the expected checksum`
                    : `${checksumResult.algorithm} computed`}
              </p>
              <p className="m-hash mono">{checksumResult.actual}</p>
              <button type="button" className="m-btn m-btn-small"
                onClick={() => void copyText(checksumResult.actual, "Checksum")}>
                <CopyIcon width={14} height={14} /> Copy hash
              </button>
            </div>
          )}
        </div>
      )}
      {d.torrent && (
        <>
          <div className="m-detail-section" aria-label="Torrent peers">
            <div className="m-section-head">
              <p className="m-setting-label">Peers{peers ? ` (${peers.length})` : ""}</p>
              <button type="button" className="m-btn m-btn-small"
                onClick={() => { setPeers(null); setTrackers(null); setSwarmTick((n) => n + 1); }}>
                Refresh
              </button>
            </div>
            {peers === null && <FileListSkeleton label="Loading peers" />}
            {peersError && <p className="m-error" role="alert">{peersError}</p>}
            {peers !== null && peers.length === 0 && !peersError && (
              <p className="m-note">No peers connected right now.</p>
            )}
            {(peers ?? []).slice(0, 50).map((p, i) => (
              <div key={`${p.address}-${i}`} className="m-peer-row">
                <span className="m-file-name mono">{p.address}</span>
                <span className="m-note">
                  {[p.client,
                    p.pieces_have !== null && p.pieces_total > 0
                      ? `${Math.round((p.pieces_have / p.pieces_total) * 100)}%` : null,
                    p.down_speed ? `↓ ${formatSpeed(p.down_speed)}` : null,
                    p.up_speed ? `↑ ${formatSpeed(p.up_speed)}` : null,
                  ].filter(Boolean).join(" · ")}
                </span>
              </div>
            ))}
            {peers !== null && peers.length > 50 && (
              <p className="m-note">Showing 50 of {peers.length} peers.</p>
            )}
          </div>
          <div className="m-detail-section" aria-label="Torrent trackers">
            <p className="m-setting-label">Trackers{trackers ? ` (${trackers.length})` : ""}</p>
            {trackers === null && <FileListSkeleton label="Loading trackers" />}
            {trackersError && <p className="m-error" role="alert">{trackersError}</p>}
            {trackers !== null && trackers.length === 0 && !trackersError && (
              <p className="m-note">No trackers — peers come from DHT / peer exchange.</p>
            )}
            {(trackers ?? []).slice(0, 50).map((t, i) => (
              <div key={`${t.url}-${i}`} className="m-peer-row">
                <span className="m-file-name">{hostOf(t.url) || t.url}</span>
                <span className="m-note">
                  {[t.enabled ? null : "disabled", t.status,
                    t.seeders !== null ? `${t.seeders} seeds` : null,
                    t.leechers !== null ? `${t.leechers} leeches` : null,
                  ].filter(Boolean).join(" · ") || "—"}
                </span>
              </div>
            ))}
            {trackers !== null && trackers.length > 50 && (
              <p className="m-note">Showing 50 of {trackers.length} trackers.</p>
            )}
          </div>
        </>
      )}
      <div className="m-org-times">
        <label className="m-field">
          <span>Move to queue</span>
          <select className="m-select" value={d.queue_id} disabled={assignBusy || isActive}
            aria-label={`Queue for ${d.name}`}
            onChange={(e) => {
              const queueId = e.target.value;
              if (queueId === d.queue_id) return;
              setAssignBusy(true);
              void getTransport().command("move_to_queue", { id: d.id, queue_id: queueId })
                .then(() => toast.success("Moved to queue"))
                .catch((err: unknown) => toast.error(errText(err)))
                .finally(() => setAssignBusy(false));
            }}>
            {queues.length === 0 && <option value={d.queue_id}>Current queue</option>}
            {queues.map((q) => <option key={q.id} value={q.id}>{q.name}</option>)}
          </select>
        </label>
        <label className="m-field">
          <span>Category</span>
          <select className="m-select" value={d.category_id ?? ""} disabled={assignBusy}
            aria-label={`Category for ${d.name}`}
            onChange={(e) => {
              const categoryId = e.target.value || null;
              setAssignBusy(true);
              void getTransport().command("download_set_category",
                { id: d.id, category_id: categoryId })
                .then(() => toast.success(categoryId ? "Category set" : "Category cleared"))
                .catch((err: unknown) => toast.error(errText(err)))
                .finally(() => setAssignBusy(false));
            }}>
            <option value="">None</option>
            {categories.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
          </select>
        </label>
      </div>
      {isActive
        ? <p className="m-note">Pause this download before moving it to another queue.</p>
        : <p className="m-note">Category changes label the download; the file itself isn't moved.</p>}
      {d.error && (
        <div className="m-error" role="alert">
          <p><strong>{plainError(d.error).title}.</strong> {plainError(d.error).detail}</p>
          {isDeveloperDetail() && plainError(d.error).technical && <p className="m-note mono">{plainError(d.error).technical}</p>}
        </div>
      )}
      <FileActionsBlock kind="download" id={d.id} name={d.filename ?? d.name}
        url={d.url} finished={d.state === "completed"} onClose={onClose}
        onChanged={() => {}} showRemoveDelete={false} />
      <div className="m-btn-row">
        {isActive && <button type="button" className="m-btn m-btn-primary" onClick={() => act(pause(d.id))}>Pause</button>}
        {canResume && <button type="button" className="m-btn m-btn-primary" onClick={() => act(resume(d.id))}>Resume</button>}
        {d.state === "completed" && (
          <button type="button" className="m-btn m-btn-primary"
            onClick={() => openFinishedDownload(d, remove, resume)}>Open file</button>
        )}
        <button type="button" className="m-btn"
          onClick={() => void navigator.clipboard.writeText(d.url)
            .then(() => toast.success("Link copied"))
            .catch(() => toast.error("Could not copy the link"))}>
          <CopyIcon width={14} height={14} /> Copy link
        </button>
      </div>
      <div className="m-btn-row">
        {isActive && <button type="button" className="m-btn" onClick={() => act(cancel(d.id))}>Cancel download</button>}
        <button type="button" className="m-btn" onClick={() => askConfirm({
          title: "Remove from history?",
          body: "The entry is removed; the downloaded file stays on this device.",
          confirmLabel: "Remove",
          onConfirm: () => { onClose(); act(remove([d.id], false)); },
        })}>Remove from history</button>
        <button type="button" className="m-btn m-btn-danger" onClick={() => askConfirm({
          title: "Delete file too?",
          body: "The entry and its downloaded file are deleted. This cannot be undone.",
          confirmLabel: "Delete",
          danger: true,
          onConfirm: () => { onClose(); act(remove([d.id], true)); },
        })}>Delete file</button>
      </div>
    </Sheet>
  );
}

// Quality options come from the backend probe (quality_options),
// derived from the formats the site actually offers — the sheet
// renders exactly those, never invented 1080p/720p chips. Each
// option's selector already carries its audio leg (explicit
// video+audio merge pair or a combined file), so "Best" can never
// download a silent video-only stream.
function pickDefaultOption(options: QualityOption[], defaultQuality: string): QualityOption | null {
  if (options.length === 0) return null;
  const exact = options.find((o) => o.preset === defaultQuality);
  if (exact) return exact;
  const cap = defaultQuality === "1080p" ? 1080 : defaultQuality === "720p" ? 720 : null;
  if (cap) {
    const under = options.find((o) => !o.audio_only && (o.quality_height ?? 0) <= cap && (o.quality_height ?? 0) > 0);
    if (under) return under;
  }
  return options.find((o) => !o.audio_only) ?? options[0] ?? null;
}
function optionHint(o: QualityOption): string {
  const size = o.size_bytes ? `${o.size_approx ? "≈ " : ""}${formatBytes(o.size_bytes)}` : null;
  return [o.hint, size].filter(Boolean).join(" · ");
}
const SUB_LANG_CAP = 40;
const PLAYLIST_SHOW_CAP = 100;

function formatLabel(f: MediaFormat): string {
  const dims = f.width && f.height ? `${f.width}×${f.height}`
    : f.height ? `${f.height}p` : f.resolution ?? f.format_note ?? "Format";
  const fps = f.fps && f.fps >= 48 ? `${Math.round(f.fps)}fps` : "";
  const ext = f.ext ? f.ext.toUpperCase() : "";
  const size = f.filesize ?? f.filesize_approx;
  const sizeLabel = size ? `${f.filesize ? "" : "≈ "}${formatBytes(size)}` : "size unknown";
  const kind = f.video_only ? "video only — audio merged in"
    : f.audio_only ? "audio only"
    : f.combined ? "video + audio" : "";
  return [dims, fps, ext, sizeLabel, kind].filter(Boolean).join(" · ");
}

/** Preset/format picker for the smart Add sheet (auto-probes on paste).
 *  sheet. Probe and download go through the real media_probe /
 *  media_download commands; on Android those need the embedded yt-dlp
 *  runtime (Workstream A/C) — until it lands the backend error is shown
 *  honestly rather than simulated. */
function thumbFor(url: string, name?: string | null): string | null {
  const cached = cachedThumbnail(url, name);
  if (cached) return cached;
  // Direct image URL only unsigned https public (no signed-link
  // consumption, no LAN probe from rendering a card).
  if (/\.(png|jpe?g|gif|webp|avif|bmp|ico)$/i.test(url.split(/[?#]/)[0] ?? "")
      && !url.includes("?") && !hasSensitiveQuery(url)) {
    return safeThumbnailUrl(url);
  }
  const yt = url.match(/(?:youtube\.com\/(?:watch\?v=|shorts\/|live\/)|youtu\.be\/)([\w-]{6,})/);
  return yt ? `https://i.ytimg.com/vi/${yt[1]}/hqdefault.jpg` : null;
}
function saveThumb(url: string, thumb: string | null, name?: string | null) {
  saveThumbnail(url, thumb, name);
}
function MediaForm({ initialUrl, onDone, embedded = false, quick = QUICK_DEFAULTS, source = "manual", privateMode = false }: { initialUrl: string; onDone: () => void; embedded?: boolean; quick?: QuickSettings; source?: AddSource; privateMode?: boolean }) {
  const refreshMediaJobs = useStore((s) => s.refreshMediaJobs);
  const [url, setUrl] = useState(initialUrl);
  const [preset, setPreset] = useState<string>(quick.defaultQuality);
  const [splitChapters, setSplitChapters] = useState(false);
  const [embedThumb, setEmbedThumb] = useState(false);
  const [sponsorBlock, setSponsorBlock] = useState(false);
  const [nameTemplate, setNameTemplate] = useState("title_site");
  const [probe, setProbe] = useState<MediaProbeInfo | null>(null);
  const [formatId, setFormatId] = useState<string | null>(null);
  const [busy, setBusy] = useState<"probe" | "download" | "playlist" | null>(null);
  const [error, setError] = useState("");
  const [subsOn, setSubsOn] = useState(false);
  const [subLangs, setSubLangs] = useState<string[]>([]);
  const [entrySel, setEntrySel] = useState<boolean[]>([]);
  const [ffmpegAvailable, setFfmpegAvailable] = useState(true);
  const [qualityOptions, setQualityOptions] = useState<QualityOption[]>([]);
  const [optionId, setOptionId] = useState<string | null>(null);
  const autoStartPending = useRef(false);

  useEffect(() => { setUrl(initialUrl); setProbe(null); setFormatId(null); setError("");
    setSubsOn(false); setSubLangs([]); setEntrySel([]);
    setQualityOptions([]); setOptionId(null);
    // Share-sheet quick download: probe immediately so formats/thumbnail
    // are ready without extra taps.
    setPreset(quick.defaultQuality);
    const wantAutoStart = Boolean(initialUrl.trim() && source !== "manual"
      && quick.enabled && quick.autoStart && !playBlocksUrl(initialUrl));
    if (initialUrl.trim() && !playBlocksUrl(initialUrl) && quick.autoProbe) {
      // Auto-start waits for this probe: starting the download
      // while the probe holds the single yt-dlp run lock queues
      // the job behind it at "Checking link" 0%. The probe also
      // gives the real quality options to start from.
      autoStartPending.current = wantAutoStart;
      void fetchFormatsRef.current(initialUrl.trim());
    } else if (wantAutoStart) {
      const id = window.setTimeout(() => void downloadRef.current(), 400);
      return () => window.clearTimeout(id);
    }
  }, [initialUrl]); // eslint-disable-line react-hooks/exhaustive-deps

  const blocked = playBlocksUrl(url);
  const formats = useMemo(
    () => (probe?.formats ?? [])
      .filter((f) => f.format_id && f.format_note !== "storyboard")
      .slice()
      .sort((a, b) => (Math.min(b.width ?? b.height ?? 0, b.height ?? b.width ?? 0)
        - Math.min(a.width ?? a.height ?? 0, a.height ?? a.width ?? 0)))
      .slice(0, 30),
    [probe],
  );
  const selectedOption = qualityOptions.find((o) => o.id === optionId) ?? null;
  const bestAudioId = useMemo(() => {
    const audios = (probe?.formats ?? []).filter((f) => f.audio_only && f.format_id);
    audios.sort((a, b) => (b.abr ?? b.tbr ?? 0) - (a.abr ?? a.tbr ?? 0));
    return audios[0]?.format_id ?? null;
  }, [probe]);

  const subLangOptions = useMemo(() => {
    if (!probe) return [] as { lang: string; auto: boolean }[];
    const manual = Object.keys(probe.subtitles ?? {});
    const auto = Object.keys(probe.automatic_captions ?? {}).filter((l) => !manual.includes(l));
    return [...manual.map((lang) => ({ lang, auto: false })),
            ...auto.map((lang) => ({ lang, auto: true }))];
  }, [probe]);
  const entries = probe?.entries ?? [];
  const selectedEntries = entries.filter((e, i) => entrySel[i] && e.url);
  const subtitlePayload = () => ({
    write_subtitles: subsOn && subLangs.length > 0,
    embed_subtitles: subsOn && subLangs.length > 0 && ffmpegAvailable,
    subtitle_langs: subsOn ? subLangs.slice(0, 32) : [],
  });
  const subsInvalid = subsOn && subLangs.length === 0;

  const fetchFormatsRef = useRef<(u: string) => Promise<void>>(async () => {});
  const fetchFormats = async (override?: string) => {
    const target = (override ?? url).trim();
    if (!target || busy) return;
    if (playBlocksUrl(target)) { setError(PLAY_YOUTUBE_MESSAGE); return; }
    if (!lastKnownOnline) { setError(OFFLINE_MSG); return; }
    setBusy("probe"); setError("");
    try {
      const res = await getTransport().command<{ probe: MediaProbeInfo; ffmpeg_available?: boolean; quality_options?: QualityOption[] }>("media_probe", {
        url: target, open_picker: true,
      });
      if (!res?.probe || !Array.isArray(res.probe.formats)) {
        throw new Error("The media probe returned no format information. Try again.");
      }
      setProbe(res.probe); saveThumb(target, res.probe.thumbnail, res.probe.title);
      if (typeof res.ffmpeg_available === "boolean") setFfmpegAvailable(res.ffmpeg_available);
      const options = res.quality_options ?? res.probe.quality_options ?? [];
      setQualityOptions(options);
      setOptionId(pickDefaultOption(options, quick.defaultQuality)?.id ?? null);
      setFormatId(null); setSubsOn(false); setSubLangs([]);
      setEntrySel((res.probe.entries ?? []).map((e) => Boolean(e.url)));
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(null);
      if (autoStartPending.current) {
        autoStartPending.current = false;
        // Let the probe state (quality options, busy=null) render
        // first so the start uses the real selected option.
        window.setTimeout(() => void downloadRef.current(), 150);
      }
    }
  };

  fetchFormatsRef.current = fetchFormats;
  const downloadRef = useRef<() => Promise<void>>(async () => {});
  const download = async () => {
    const target = url.trim();
    if (!target || busy) return;
    if (playBlocksUrl(target)) { setError(PLAY_YOUTUBE_MESSAGE); return; }
    if (!lastKnownOnline) { setError(OFFLINE_MSG); return; }
    if (subsInvalid) { setError("Pick at least one subtitle language, or turn subtitles off."); return; }
    setBusy("download"); setError("");
    try {
      // Exact-format pick: a video-only format merges with the
      // best audio format — never a silent download. Quality
      // option: its selector already carries the audio leg.
      // No probe yet (auto-start): the saved default preset.
      const exact = formatId ? formats.find((f) => f.format_id === formatId) : null;
      const payload: Record<string, unknown> = formatId
        ? exact?.video_only && bestAudioId
          ? { url: target, format_selector: `${formatId}+${bestAudioId}`, format_ids: [formatId, bestAudioId], merge_output_format: "mp4" }
          : { url: target, format_selector: formatId, format_ids: [formatId] }
        : selectedOption
          ? { url: target, format_selector: selectedOption.selector, format_ids: selectedOption.format_ids,
              ...(selectedOption.merge ? { merge_output_format: "mp4" } : {}) }
          : { url: target, preset, ...(preset !== "audio" ? { merge_output_format: "mp4" } : {}) };
      await getTransport().command("media_download", {
        ...payload,
        title: probe?.title ?? undefined, thumbnail: probe?.thumbnail ?? undefined,
        embed_thumbnail: embedThumb, split_chapters: splitChapters, sponsorblock: sponsorBlock, output_template: nameTemplate,
        ...subtitlePayload(), mode: "delegate", private: privateMode,
      });
      toast.success("Media download added");
      void refreshMediaJobs();
      onDone();
    } catch (e) {
      setError(`${errText(e)} The request outcome may be unknown; check Downloads before retrying.`);
      void refreshMediaJobs();
    } finally { setBusy(null); }
  };

  downloadRef.current = download;
  const downloadSelected = async () => {
    if (busy || selectedEntries.length === 0) return;
    if (subsInvalid) { setError("Pick at least one subtitle language, or turn subtitles off."); return; }
    setBusy("playlist"); setError("");
    let added = 0; const failures: string[] = [];
    for (const entry of selectedEntries) {
      const entryUrl = entry.url as string;
      if (playBlocksUrl(entryUrl)) { failures.push(PLAY_YOUTUBE_MESSAGE); continue; }
      try {
        await getTransport().command("media_download", {
          url: entryUrl, preset,
          title: entry.title ?? undefined,
          thumbnail: (entry as { thumbnail?: string | null }).thumbnail ?? probe?.thumbnail ?? undefined,
          ...(preset !== "audio" ? { merge_output_format: "mp4" } : {}),
          embed_thumbnail: embedThumb, split_chapters: splitChapters, sponsorblock: sponsorBlock, output_template: nameTemplate,
          ...subtitlePayload(), mode: "delegate", private: privateMode,
        });
        added += 1;
      } catch (e) { failures.push(errText(e)); }
    }
    setBusy(null);
    void refreshMediaJobs();
    if (added > 0) toast.success(`${added} of ${selectedEntries.length} playlist items added`);
    if (failures.length > 0) {
      setError(`${failures.length} item(s) could not be added: ${failures[0]}`);
    } else if (added > 0) onDone();
  };

  return (
    <div className="m-form">
      {!embedded && (<label className="m-field">
        <span className="m-label">Video or audio link</span>
        <span className="m-input-row">
          <input
            value={url} inputMode="url" autoCapitalize="off" autoCorrect="off"
            placeholder="Paste a media page link"
            onChange={(e) => { setUrl(e.target.value); setProbe(null); setFormatId(null); setError(""); setSubsOn(false); setSubLangs([]); setEntrySel([]); }}
          />
          <button type="button" className="m-btn m-btn-small"
            onClick={() => void pasteFromClipboard().then((t) => { if (t) { setUrl(t); setProbe(null); } })}>
            Paste
          </button>
        </span>
      </label>)}
      {blocked && <p className="m-error" role="alert">{PLAY_YOUTUBE_MESSAGE}</p>}
      {probe && (probe.thumbnail || probe.title) && (
        <div className="m-probe-hero">
          {quick.showThumbnail && probe.thumbnail && <Thumb className="m-thumb" src={probe.thumbnail} />}
          {probe.title && <p className="m-format-title">{probe.title}</p>}
        </div>
      )}
      <p className="m-label">Quality</p>
      {qualityOptions.length > 0 ? (
        <div className="m-quality-grid" role="radiogroup" aria-label="Available qualities">
          {qualityOptions.map((o) => (
            <button key={o.id} type="button" role="radio" aria-checked={optionId === o.id && !formatId}
              className={optionId === o.id && !formatId ? "m-quality m-quality-on" : "m-quality"}
              onClick={() => { setOptionId(o.id); setFormatId(null); }}>
              <span className="m-quality-label">{o.label}</span>
              <span className="m-quality-hint">{optionHint(o)}</span>
              {optionId === o.id && !formatId && <CheckIcon width={16} height={16} />}
            </button>
          ))}
        </div>
      ) : probe && entries.length > 0 ? (
        // Playlist entries are not probed individually, so only
        // qualities every item can deliver are offered.
        <div className="m-quality-grid" role="radiogroup" aria-label="Quality for each item">
          {[{ id: "best", label: "Best", hint: "Highest quality with audio, per item" },
            { id: "audio", label: "Audio", hint: "Audio only, per item" }].map((o) => (
            <button key={o.id} type="button" role="radio" aria-checked={preset === o.id && !formatId}
              className={preset === o.id && !formatId ? "m-quality m-quality-on" : "m-quality"}
              onClick={() => { setPreset(o.id); setFormatId(null); }}>
              <span className="m-quality-label">{o.label}</span>
              <span className="m-quality-hint">{o.hint}</span>
              {preset === o.id && !formatId && <CheckIcon width={16} height={16} />}
            </button>
          ))}
        </div>
      ) : (
        <p className="m-note" role="status">
          {busy === "probe" ? "Fetching the qualities this site actually offers…"
            : probe ? "No downloadable video or audio formats were reported for this page."
            : "Fetch formats to see the qualities this site actually offers."}
        </p>
      )}
      <button type="button" className="m-btn" disabled={!url.trim() || blocked || busy !== null}
        onClick={() => void fetchFormats()}>
        {busy === "probe" ? "Fetching formats…" : "Fetch exact formats"}
      </button>
      {busy === "probe" && <ProbeSkeleton />}
      {probe && (
        <div className="m-format-list" role="radiogroup" aria-label="Available formats">
          <p className="m-label">Exact format</p>
          {formats.length === 0 && <p className="m-note">No downloadable formats were reported for this page.</p>}
          {formats.map((f) => (
            <button key={f.format_id} type="button" role="radio" aria-checked={formatId === f.format_id}
              className={formatId === f.format_id ? "m-format-row m-format-on" : "m-format-row"}
              onClick={() => setFormatId(f.format_id)}>
              <span className={formatId === f.format_id ? "m-radio m-radio-on" : "m-radio"} aria-hidden="true" />
              <span className="m-format-main">{formatLabel(f)}</span>
              {formatId === f.format_id && <CheckIcon width={16} height={16} />}
            </button>
          ))}
        </div>
      )}
      {probe && subLangOptions.length > 0 && (
        <div className="m-subs">
          <div className="m-setting-row">
            <div>
              <p>Subtitles</p>
              <p className="m-note">{ffmpegAvailable ? "Embedded into the video file, with sidecar copies next to it." : "Saved as separate subtitle files next to the video — embedding needs ffmpeg, which this device doesn't have."}</p>
            </div>
            <button type="button" className={subsOn ? "m-switch m-switch-on" : "m-switch"}
              role="switch" aria-checked={subsOn} aria-label="Download subtitles"
              onClick={() => setSubsOn((v) => !v)}><span /></button>
          </div>
          {subsOn && (
            <>
              <div className="m-chip-row" role="group" aria-label="Subtitle languages">
                {subLangOptions.slice(0, SUB_LANG_CAP).map(({ lang, auto }) => (
                  <button key={lang} type="button" aria-pressed={subLangs.includes(lang)}
                    className={subLangs.includes(lang) ? "m-chip m-chip-on" : "m-chip"}
                    onClick={() => setSubLangs((prev) => prev.includes(lang)
                      ? prev.filter((l) => l !== lang) : [...prev, lang].slice(0, 32))}>
                    {lang}{auto ? " (auto)" : ""}
                  </button>
                ))}
              </div>
              {subLangOptions.length > SUB_LANG_CAP && (
                <p className="m-note">Showing {SUB_LANG_CAP} of {subLangOptions.length} languages (manual subtitles first).</p>
              )}
              {subsInvalid && <p className="m-note">Pick at least one language.</p>}
            </>
          )}
        </div>
      )}
      {probe && entries.length > 0 && (
        <div className="m-playlist">
          <p className="m-label">Playlist · {selectedEntries.length} of {entries.length} selected</p>
          <div className="m-btn-row">
            <button type="button" className="m-btn m-btn-small"
              onClick={() => setEntrySel(entries.map((e) => Boolean(e.url)))}>Select all</button>
            <button type="button" className="m-btn m-btn-small"
              onClick={() => setEntrySel(entries.map(() => false))}>Select none</button>
          </div>
          {entries.slice(0, PLAYLIST_SHOW_CAP).map((entry, i) => (
            <label key={`${entry.id ?? entry.url ?? i}`} className="m-file-row">
              <input type="checkbox" disabled={!entry.url || busy !== null}
                checked={Boolean(entrySel[i] && entry.url)}
                onChange={(e) => setEntrySel((sel) => sel.map((v, j) => (j === i ? e.target.checked : v)))} />
              <span className="m-file-name">{entry.title ?? entry.url ?? `Item ${i + 1}`}</span>
              {!entry.url && <span className="m-note">no link</span>}
            </label>
          ))}
          {entries.length > PLAYLIST_SHOW_CAP && (
            <p className="m-note">Showing the first {PLAYLIST_SHOW_CAP} of {entries.length} items; Select all/none still applies to every item.</p>
          )}
          <button type="button" className="m-btn m-btn-block"
            disabled={busy !== null || selectedEntries.length === 0}
            onClick={() => void downloadSelected()}>
            {busy === "playlist" ? "Starting…" : `Start download (${selectedEntries.length} selected)`}
          </button>
          <p className="m-note">Selected items use the quality preset{` `}above{subsOn ? " and subtitle choices" : ""}, one download each.</p>
        </div>
      )}
      <p className="m-label">Extras</p>
      <div className="m-chip-row" role="group" aria-label="Media extras">
        {([["SponsorBlock", sponsorBlock, setSponsorBlock],
           ["Split chapters", splitChapters, setSplitChapters],
           ["Embed thumbnail", embedThumb, setEmbedThumb]] as [string, boolean, (f:(v:boolean)=>boolean)=>void][]).map(([label, on, set]) => (
          <button key={label} type="button" aria-pressed={on}
            className={on ? "m-chip m-chip-on" : "m-chip"} onClick={() => set((v) => !v)}>{label}</button>
        ))}
      </div>
      <p className="m-label">File name</p>
      <div className="m-chip-row" role="radiogroup" aria-label="File name template">
        {([["title_site","Title – Website"],["title_id","Title [id]"],["title","Title"],["channel_title","Channel – Title"],["date_title","Date – Title"]] as [string,string][]).map(([id,label]) => (
          <button key={id} type="button" role="radio" aria-checked={nameTemplate === id}
            className={nameTemplate === id ? "m-chip m-chip-on" : "m-chip"}
            onClick={() => setNameTemplate(id)}>{label}</button>
        ))}
      </div>
      {error && !blocked && <p className="m-error" role="alert">{error}</p>}
      <button type="button" className="m-btn m-btn-primary m-btn-block"
        disabled={!url.trim() || blocked || busy !== null} onClick={() => void download()}>
        {busy === "download" ? "Starting…" : "Start download"}
      </button>
    </div>
  );
}

type AddKind = "media" | "torrent" | "direct" | "grab";

/** File-host share links the site grabber resolves to direct files
 *  (MediaFire, Drive, Dropbox, GoFile, Pixeldrain, Catbox, MEGA,
 *  WeTransfer, 1fichier, Uptobox). These are not media pages and not
 *  direct files - pasting one must grab, not probe yt-dlp or save HTML. */
const FILE_HOSTS = /(^|\.)(mediafire\.com|dropbox\.com|dropboxusercontent\.com|drive\.google\.com|docs\.google\.com|gofile\.io|pixeldrain\.com|catbox\.moe|mega\.nz|mega\.co\.nz|wetransfer\.com|1fichier\.com|uptobox\.com)$/i;

/** Smart detection for the one Add sheet (lib/linkKind.ts, mirror
 *  of crates/dm-media link_kind): magnet/.torrent -> torrent,
 *  file-host page -> grab (grabber resolves the file), direct file
 *  URL -> direct, supported media site -> media (real qualities
 *  fetched automatically). Unknown/unsupported links are direct
 *  file downloads — never a media quality picker. In the Full
 *  flavor an unknown host may still upgrade to media when the
 *  backend yt-dlp site list confirms it (maybeMedia). */
function detectKind(text: string, file: File | null): { kind: AddKind; label: string; maybeMedia: boolean } | null {
  if (file) return { kind: "torrent", label: ".torrent file", maybeMedia: false };
  const c = classifyLink(text);
  if (!c) return null;
  if (c.kind !== "torrent" && (FILE_HOSTS.test(c.host) || c.host === "we.tl")) {
    return { kind: "grab", label: `File host · ${c.host.replace(/^www\./, "")} — grabbing the file`, maybeMedia: false };
  }
  return {
    kind: c.kind === "grabber" ? "grab" : c.kind,
    label: c.label,
    maybeMedia: c.maybeMedia,
  };
}

type TorrentPreview = {
  name?: string; total_size?: string; file_count?: number;
  metadata_available: boolean; files_truncated?: boolean;
  files?: { index: number; path: string[]; length: string }[];
};

/** Torrent branch of the smart sheet: auto-inspect (offline for magnets),
 *  optional peer fetch of the file list, per-file selection, sequential. */
function TorrentForm({ text, file, assignParams, onDone, quick = QUICK_DEFAULTS, source = "manual" }: {
  text: string; file: File | null;
  assignParams: Record<string, unknown>; onDone: () => void;
  quick?: QuickSettings; source?: AddSource;
}) {
  const [preview, setPreview] = useState<TorrentPreview | null>(null);
  const [selected, setSelected] = useState<boolean[]>([]);
  const [busy, setBusy] = useState<"inspect" | "resolve" | "add" | null>(null);
  const [error, setError] = useState("");
  const [sequential, setSequential] = useState(false);
  const isMagnet = /^magnet:/i.test(text.trim());
  const isTorrentUrl = !file && !isMagnet && /\.torrent($|[?#])/i.test(text.trim());

  const showPreview = (p: TorrentPreview) => {
    setPreview(p);
    setSelected(p.files && !p.files_truncated ? p.files.map(() => true) : []);
  };
  const inspect = useCallback(async (resolve: boolean) => {
    setError(""); setBusy(resolve ? "resolve" : "inspect");
    try {
      if (file) {
        if (file.size > 512 * 1024) throw new Error("Torrent files are limited to 512 KiB.");
        showPreview(await getTransport().command<TorrentPreview>("torrent_inspect",
          { metainfo_base64: await fileToBase64(file) }));
      } else if (isMagnet) {
        showPreview(await getTransport().command<TorrentPreview>(
          resolve ? "torrent_resolve_magnet" : "torrent_inspect", { magnet: text.trim() }));
      }
    } catch (e) { setError(errText(e)); } finally { setBusy(null); }
  }, [file, isMagnet, text]);

  // Inspect automatically once the link settles — no extra tap.
  const inspectedFor = useRef("");
  useEffect(() => {
    const key = file ? `file:${file.name}:${file.size}` : text.trim();
    if (!key || inspectedFor.current === key || isTorrentUrl) return;
    inspectedFor.current = key;
    if (quick.enabled && quick.autoProbe) void inspect(false);
    if (source !== "manual" && quick.enabled && quick.autoStart) {
      const id = window.setTimeout(() => void addRef.current(), 500);
      return () => window.clearTimeout(id);
    }
  }, [file, text, isTorrentUrl, inspect]); // eslint-disable-line react-hooks/exhaustive-deps

  const addRef = useRef<() => Promise<void>>(async () => {});
  const add = async () => {
    if (busy) return;
    if (selected.length > 0 && selected.every((s) => !s)) { setError("Select at least one file."); return; }
    setError(""); setBusy("add");
    try {
      const params: Record<string, unknown> = file
        ? { metainfo_base64: await fileToBase64(file) }
        : isMagnet ? { magnet: text.trim() } : { url: text.trim() };
      if (selected.length > 0) {
        params["torrent_file_priorities"] = selected.map((s) => (s ? "normal" : "skip"));
      }
      if (sequential) params["torrent_sequential"] = true;
      Object.assign(params, assignParams);
      await getTransport().command(
        file ? "torrent_add_file" : isMagnet ? "torrent_add_magnet" : "torrent_add_url", params);
      toast.success("Torrent added");
      onDone();
    } catch (e) {
      setError(`${errText(e)} The outcome may be unknown; check Downloads before retrying.`);
    } finally { setBusy(null); }
  };

  addRef.current = add;
  return (
    <div className="m-form">
      <p className="m-note">Peers and trackers can see your IP address. Inspecting a magnet doesn't connect; fetching its file list or starting it does.</p>
      {(busy === "inspect" || busy === "resolve") && (
        <FileListSkeleton label={busy === "resolve" ? "Fetching file list from peers" : "Inspecting torrent"} />
      )}
      {preview && (
        <div className="m-format-list">
          <p className="m-format-title">{preview.name ?? "Torrent"}</p>
          <p className="m-note mono">
            {preview.total_size ? formatBytes(Number(preview.total_size)) : "Size unknown"}
            {preview.file_count !== undefined ? ` · ${preview.file_count} file(s)` : ""}
            {!preview.metadata_available ? " · file list not fetched yet" : ""}
          </p>
          {preview.files_truncated && <p className="m-note">Too many files to pick individually; all files will download.</p>}
          {(preview.files ?? []).length > 0 && selected.length > 0 && (
            <p className="m-note mono" role="status">
              Selected: {selected.filter(Boolean).length} of {preview.files?.length} file(s) ·{" "}
              {formatBytes((preview.files ?? []).reduce((n, f, i) => n + (selected[i] ? Number(f.length) : 0), 0))}
            </p>
          )}
          {(preview.files ?? []).map((f, i) => (
            <label key={f.index} className="m-file-row">
              <input type="checkbox" disabled={selected.length === 0}
                checked={selected[i] ?? true}
                onChange={(e) => setSelected((s) => s.map((v, j) => (j === i ? e.target.checked : v)))} />
              <span className="m-file-name">{f.path.join(" / ")}</span>
              <span className="mono m-note">{formatBytes(Number(f.length))}</span>
            </label>
          ))}
        </div>
      )}
      {!preview && busy === null && !isTorrentUrl && (
        <button type="button" className="m-btn" onClick={() => void inspect(false)}>Inspect torrent</button>
      )}
      {isMagnet && !preview?.metadata_available && (
        <button type="button" className="m-btn" disabled={busy !== null}
          onClick={() => void inspect(true)}>
          {busy === "resolve" ? "Fetching file list…" : "Fetch file list from peers"}
        </button>
      )}
      <label className="m-file-row">
        <input type="checkbox" checked={sequential} disabled={busy !== null}
          onChange={(e) => setSequential(e.target.checked)} />
        <span className="m-file-name">Prefer sequential pieces</span>
        <span className="m-note">start sooner, may be slower</span>
      </label>
      {error && <p className="m-error" role="alert">{error}</p>}
      <button type="button" className="m-btn m-btn-primary m-btn-block"
        disabled={busy !== null} onClick={() => void add()}>
        {busy === "add" ? "Starting…" : "Start download"}
      </button>
    </div>
  );
}


type DirectProbe = {
  final_url: string; total: number | null; accepts_ranges: boolean;
  filename_hint: string | null; content_type: string | null;
};

/** Save-location row for the Add sheet: shows the real destination
 *  (SAF picked folder or Downloads/Getrix) and opens the system folder
 *  picker. This is the app-wide destination — completed files publish
 *  there — so changing it here changes it everywhere, honestly. */
function SaveLocationRow() {
  const [storage, setStorage] = useState<AndroidStorageStatus | null>(null);
  const [picking, setPicking] = useState(false);
  const refresh = useCallback(async () => {
    if (!isTauriRuntime()) return;
    const st = await invoke<AndroidStorageStatus>("android_storage_status").catch(() => null);
    if (st && typeof st === "object") setStorage(st);
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);
  const pick = async () => {
    setPicking(true);
    try {
      const launched = await invoke<boolean>("android_pick_storage_folder");
      if (!launched) { toast.error("Folder picker isn't available right now"); return; }
      const before = storage?.uri ?? null;
      for (let i = 0; i < 240; i += 1) {
        await new Promise((r) => window.setTimeout(r, 500));
        const st = await invoke<AndroidStorageStatus>("android_storage_status").catch(() => null);
        if (st && typeof st === "object") {
          setStorage(st);
          if ((st.uri ?? null) !== before) {
            toast.success(`Downloads will save to ${st.name ?? "the selected folder"}`);
            break;
          }
          if (st.lastError) break;
        }
      }
    } catch (e) { toast.error(errText(e)); } finally { setPicking(false); }
  };
  const label = !isTauriRuntime() ? "Downloads/Getrix"
    : storage?.mode === "saf" ? (storage.name ?? "Selected folder")
    : "Downloads/Getrix";
  return (
    <div className="m-save-row">
      <FolderIcon width={18} height={18} />
      <div className="m-save-main">
        <span className="m-save-label">Save to</span>
        <span className="m-save-value">{label}</span>
      </div>
      <button type="button" className="m-btn m-btn-small" disabled={picking || !isTauriRuntime()}
        onClick={() => void pick()}>
        {picking ? "Choosing…" : "Change"}
      </button>
    </div>
  );
}

/** Direct https preview: probes the file (HEAD/range) and shows its
 *  real name, size and type before anything downloads. Batch/pattern
 *  links list each file name instead of probing every one. */
function DirectPreview({ urls, autoProbe = true }: { urls: string[]; autoProbe?: boolean }) {
  const [probe, setProbe] = useState<DirectProbe | null>(null);
  const [state, setState] = useState<"idle" | "loading" | "error">("idle");
  const single = urls.length === 1 ? urls[0] : null;
  useEffect(() => {
    setProbe(null);
    if (!single || !autoProbe || !/^https?:\/\//i.test(single)) { setState("idle"); return; }
    let live = true;
    setState("loading");
    const id = window.setTimeout(() => {
      getTransport().command<DirectProbe>("probe_url", { url: single })
        .then((r) => { if (live) { setProbe(r); setState("idle"); } })
        .catch(() => { if (live) setState("error"); });
    }, 350);
    return () => { live = false; window.clearTimeout(id); };
  }, [single]);
  const nameOf = (u: string) => {
    try {
      const seg = new URL(u).pathname.split("/").filter(Boolean).pop();
      return seg ? decodeURIComponent(seg) : hostOf(u) || u;
    } catch { return u; }
  };
  if (urls.length === 0) return null;
  if (urls.length > 1) {
    return (
      <div className="m-format-list" aria-label="Files to download">
        <p className="m-label">{urls.length} files</p>
        {urls.slice(0, 20).map((u) => (
          <div key={u} className="m-file-row m-file-static">
            <span className="m-file-name">{nameOf(u)}</span>
            <span className="mono m-note">{hostOf(u)}</span>
          </div>
        ))}
        {urls.length > 20 && <p className="m-note">…and {urls.length - 20} more. Sizes are fetched as each download starts.</p>}
      </div>
    );
  }
  const name = probe?.filename_hint || nameOf(single as string);
  return (
    <div className="m-format-list" aria-label="File to download">
      <p className="m-label">File</p>
      <div className="m-file-row m-file-static">
        <span className="m-card-kind" aria-hidden="true"><DownloadIcon width={18} height={18} /></span>
        <span className="m-file-name">{name}</span>
        {state === "loading"
          ? <span role="status" aria-label="Checking file size"><Skel w={64} h={13} className="m-skel-inline" /></span>
          : <span className="mono m-note">
              {probe?.total ? formatBytes(probe.total)
                : state === "error" ? "Size unavailable" : "Size unknown"}
            </span>}
      </div>
      {probe && (
        <p className="m-note">
          {[probe.content_type, probe.accepts_ranges ? "resumable · multi-connection" : "single connection",
            hostOf(probe.final_url)].filter(Boolean).join(" · ")}
        </p>
      )}
      {probe?.content_type?.includes("text/html") && (
        <p className="m-note">This link is a web page, not a media site Getrix supports — use the site grabber below to pick its files, or Start to save the page itself.</p>
      )}
      {state === "error" && <p className="m-note">Couldn't check this file's size — you can still start the download.</p>}
    </div>
  );
}

type GrabItem = {
  url: string; kind: string; ext: string | null; name: string;
  size?: number | null; host?: string | null;
  headers?: Record<string, string> | null;
};

/** Site grabber for page links: fetch the page's downloadable links
 *  (site_grab), pick with checkboxes, add the selection in one batch.
 *  Keyed by URL in the Add sheet so a new link resets the list. */
function SiteGrabPanel({ url, assignParams, onDone, autoStart = false }: {
  url: string; assignParams: Record<string, unknown>; onDone: () => void;
  autoStart?: boolean;
}) {
  const addDownload = useStore((s) => s.addDownload);
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<GrabItem[] | null>(null);
  const [selected, setSelected] = useState<boolean[]>([]);
  const [busy, setBusy] = useState<"grab" | "add" | null>(null);
  const [error, setError] = useState("");
  const selectedItems = (items ?? []).filter((_, i) => selected[i]);

  const grab = async () => {
    if (busy) return;
    setOpen(true); setBusy("grab"); setError(""); setItems(null);
    try {
      const res = await getTransport().command<{ items: GrabItem[]; count: number }>(
        "site_grab", { url });
      const list = Array.isArray(res?.items) ? res.items : [];
      setItems(list);
      setSelected(list.map(() => true));
      if (list.length === 0) setError("No downloadable links were found on this page.");
    } catch (e) {
      setItems([]);
      setError(errText(e));
    } finally { setBusy(null); }
  };
  const autoGrabbedFor = useRef("");
  useEffect(() => {
    if (!autoStart || autoGrabbedFor.current === url) return;
    autoGrabbedFor.current = url;
    void grab();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoStart, url]);

  const addSelected = async () => {
    if (busy || selectedItems.length === 0) return;
    const urls = selectedItems.map((item) => item.url);
    if (urls.some((u) => playBlocksUrl(u))) { setError(PLAY_YOUTUBE_MESSAGE); return; }
    setBusy("add"); setError("");
    try {
      // Per item, so a resolved filename and any headers the direct
      // link needs (e.g. GoFile's cookie) are stored with it.
      let added = 0;
      const failures: string[] = [];
      for (const item of selectedItems) {
        try {
          await addDownload({
            url: item.url,
            ...(item.name && /\.[a-z0-9]{1,10}$/i.test(item.name)
              ? { filename: item.name } : {}),
            ...(item.headers && Object.keys(item.headers).length > 0
              ? { headers: item.headers } : {}),
            ...assignParams,
          });
          added += 1;
        } catch (e) {
          failures.push(plainErrorLine(errText(e), "Something went wrong — check the link and retry."));
        }
      }
      if (added > 0) toast.success(`${added} of ${urls.length} downloads added`);
      if (failures.length > 0) {
        setError(`${failures.length} link(s) could not be added: ${failures[0]}`);
        return;
      }
      onDone();
    } catch (e) {
      setError(errText(e));
    } finally { setBusy(null); }
  };

  return (
    <div className="m-detail-section m-grab">
      <div className="m-setting-row">
        <div>
          <p>Site grabber</p>
          <p className="m-note">List every downloadable link on this page and add the ones you pick.</p>
        </div>
        <button type="button" className={open ? "m-switch m-switch-on" : "m-switch"}
          role="switch" aria-checked={open} aria-label="Site grabber"
          onClick={() => { if (open) setOpen(false); else void grab(); }}>
          <span />
        </button>
      </div>
      {open && (
        <>
          {busy === "grab" && <FileListSkeleton label="Grabbing links from the page" />}
          {error && <p className="m-error" role="alert">{error}</p>}
          {items !== null && items.length > 0 && (
            <>
              <p className="m-label">
                {selectedItems.length} of {items.length} selected
              </p>
              <div className="m-btn-row">
                <button type="button" className="m-btn m-btn-small"
                  onClick={() => setSelected(items.map(() => true))}>Select all</button>
                <button type="button" className="m-btn m-btn-small"
                  onClick={() => setSelected(items.map(() => false))}>Select none</button>
                <button type="button" className="m-btn m-btn-small" disabled={busy !== null}
                  onClick={() => void grab()}>Grab again</button>
              </div>
              <div className="m-grab-list">
                {items.slice(0, 200).map((item, i) => (
                  <label key={`${item.url}-${i}`} className="m-file-row">
                    <input type="checkbox" disabled={busy !== null}
                      checked={Boolean(selected[i])}
                      onChange={(e) => setSelected((sel) =>
                        sel.map((v, j) => (j === i ? e.target.checked : v)))} />
                    <span className="m-file-name">{item.name || item.url}</span>
                    <span className="m-grab-kind mono">
                      {[item.host, item.kind !== "other" ? item.kind : null,
                        item.size ? formatBytes(item.size) : null]
                        .filter(Boolean).join(" · ")}
                    </span>
                  </label>
                ))}
              </div>
              {items.length > 200 && (
                <p className="m-note">
                  Showing the first 200 of {items.length} links; Select all/none still applies to every link.
                </p>
              )}
              <button type="button" className="m-btn m-btn-primary m-btn-block"
                disabled={busy !== null || selectedItems.length === 0}
                onClick={() => void addSelected()}>
                {busy === "add" ? "Starting…"
                  : selectedItems.length === 1 ? "Start download"
                  : `Start ${selectedItems.length} selected downloads`}
              </button>
            </>
          )}
          {items !== null && items.length === 0 && busy === null && (
            <button type="button" className="m-btn" onClick={() => void grab()}>
              Grab links again
            </button>
          )}
        </>
      )}
      {!open && (
        <button type="button" className="m-btn m-btn-block" onClick={() => void grab()}>
          Grab links from this page
        </button>
      )}
    </div>
  );
}

/** The one smart Add sheet (center + and share quick-download alike):
 *  paste anything — magnet, .torrent, YouTube/yt-dlp page, https file —
 *  and the right options appear automatically. */
function AddSheet({ initialUrl, initialFile, onClose, quick = QUICK_DEFAULTS, source = "manual", guidance = null, onOpenPlatforms }: {
  initialUrl: string; initialFile: File | null; onClose: () => void;
  quick?: QuickSettings; source?: AddSource;
  guidance?: Platform | null; onOpenPlatforms?: () => void;
}) {
  const addDownload = useStore((s) => s.addDownload);
  const addBatch = useStore((s) => s.addBatch);
  const closeAdd = useStore((s) => s.closeAdd);
  const [text, setText] = useState(initialUrl);
  const [file, setFile] = useState<File | null>(initialFile);
  const [override, setOverride] = useState<AddKind | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const queues = useStore((s) => s.queues);
  const categories = useStore((s) => s.categories);
  const [queueId, setQueueId] = useState("__default__");
  const [categoryId, setCategoryId] = useState("__auto__");
  // Private toggle: defaults from the ui_private_mode setting
  // (Settings → Privacy), changeable per download here.
  const [privateMode, setPrivateMode] = useState(false);
  const privateTouched = useRef(false);
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let live = true;
    getTransport().getUiSettings()
      .then((ui) => {
        if (live && !privateTouched.current) setPrivateMode(ui["ui_private_mode"] === "1");
      })
      .catch(() => { /* default stays off; the toggle still works */ });
    return () => { live = false; };
  }, []);
  const assignParams: Record<string, unknown> = {
    ...(queueId === "__default__" ? {} : { queue_id: queueId }),
    ...(categoryId === "__auto__" ? {} : { category_id: categoryId }),
    private: privateMode,
  };

  // Let the link settle before probing/inspecting, so typing or a
  // half-pasted link never fires network work.
  const [settled, setSettled] = useState(initialUrl);
  useEffect(() => {
    const id = window.setTimeout(() => setSettled(text), initialUrl && text === initialUrl ? 0 : 650);
    return () => window.clearTimeout(id);
  }, [text, initialUrl]);

  const detected = detectKind(settled, file);
  // Full flavor: an unknown host starts as direct; the backend
  // yt-dlp site list (media_supported, list-only — no generic page
  // probe) may upgrade it to the media quality flow.
  const [upgradedFor, setUpgradedFor] = useState("");
  useEffect(() => {
    if (!detected?.maybeMedia || override || !settled.trim()) return;
    let live = true;
    getTransport().command<{ supported?: boolean; kind?: string }>("media_supported", { url: settled.trim() })
      .then((res) => { if (live && res?.kind === "media") setUpgradedFor(settled); })
      .catch(() => { /* stays direct */ });
    return () => { live = false; };
  }, [settled, detected?.maybeMedia, override]);
  const detectedKind: AddKind | null = detected
    ? (upgradedFor === settled && detected.kind === "direct" ? "media" : detected.kind)
    : null;
  const kind: AddKind | null = override ?? detectedKind;
  const expanded = useMemo(
    () => (kind === "direct" ? expandPatterns(settled) : { urls: [] as string[], error: null }),
    [kind, settled],
  );
  // A single http(s) page link (not a direct file / magnet / .torrent)
  // can also be site-grabbed for its downloadable links.
  const pageUrl = (() => {
    const t = settled.trim();
    if (file || !/^https?:\/\//i.test(t) || /\s/.test(t)) return null;
    if (/\.torrent($|[?#])/i.test(t)) return null;
    try {
      if (DIRECT_EXT.test(new URL(t).pathname)) return null;
    } catch { return null; }
    return t;
  })();
  const done = () => {
    if (quick.closeAfterStart || source === "manual" && !initialUrl) { closeAdd(); onClose(); }
    else toast.success("Added — sheet stays open (Quick download setting)");
  };
  const closeSheet = () => { closeAdd(); onClose(); };
  const blocked = kind !== "torrent" && playBlocksUrl(settled);

  const submitDirect = async () => {
    if (busy) return;
    setError("");
    if (blocked) { setError(PLAY_YOUTUBE_MESSAGE); return; }
    setBusy(true);
    try {
      if (expanded.error) throw new Error(expanded.error);
      const urls = expanded.urls;
      if (urls.length === 0) throw new Error("Paste a download link first.");
      if (urls.some((u) => playBlocksUrl(u))) throw new Error(PLAY_YOUTUBE_MESSAGE);
      if (urls.some((u) => !/^https?:\/\//i.test(u))) {
        throw new Error("Links must start with http:// or https://.");
      }
      if (urls.length === 1) {
        await addDownload({ url: urls[0], ...assignParams });
        toast.success("Download added");
      } else {
        const result = await addBatch(urls, assignParams);
        toast.success(`${result.added.length} of ${urls.length} downloads added`);
        if (result.failed.length > 0) {
          setError(`${result.failed.length} link(s) could not be added: ${result.failed[0] ? plainErrorLine(result.failed[0]) : "Something went wrong — check the links and retry."}`);
          setBusy(false);
          return;
        }
      }
      done();
    } catch (e) {
      setError(errText(e));
    } finally { setBusy(false); }
  };

  const autoStartedFor = useRef("");
  useEffect(() => {
    if (source === "manual" || !quick.enabled || !quick.autoStart) return;
    if (kind !== "direct" || !settled.trim() || autoStartedFor.current === settled) return;
    autoStartedFor.current = settled;
    const id = window.setTimeout(() => void submitDirect(), 500);
    return () => window.clearTimeout(id);
  }, [kind, settled]); // eslint-disable-line react-hooks/exhaustive-deps

  return (
    <Sheet title={source !== "manual" && quick.enabled ? "Quick download" : "Add download"} onClose={closeSheet}>
      {guidance && (
        <p className="m-detected" role="status">
          {platformIcon(guidance.category)}
          <span>Paste a {guidance.name} link ({guidance.domain}) below — Getrix fetches the quality options. Only download content you own or have permission to save.</span>
        </p>
      )}
      <div className="m-form">
        <label className="m-field">
          <span>Paste any link</span>
          <span className="m-input-row">
            <textarea
              value={text} rows={2} autoCapitalize="off" autoCorrect="off"
              placeholder={IS_IOS_SAFE ? "Direct link or public archive media…" : IS_PLAY_SAFE ? "Social media, magnet, .torrent or https://…/file.zip" : "YouTube, magnet, .torrent or https://…/file.zip"}
              onChange={(e) => { setText(e.target.value); setFile(null); setOverride(null); setError(""); }}
            />
            <button type="button" className="m-btn m-btn-small"
              onClick={() => void pasteFromClipboard().then((t) => {
                if (t) { setText(t); setFile(null); setOverride(null); }
              })}>
              Paste
            </button>
          </span>
        </label>
        {!IS_IOS_SAFE && (
        <label className="m-field">
          <span>…or a .torrent file</span>
          <input type="file" accept=".torrent,application/x-bittorrent"
            onChange={(e) => { setFile(e.target.files?.[0] ?? null); setOverride(null); setError(""); }} />
          {file && <span className="m-note">{file.name} · {formatBytes(file.size)}</span>}
        </label>
        )}
        {detected && (
          <p className="m-detected" role="status">
            {detected.kind === "media" ? <FilmIcon width={16} height={16} />
              : detected.kind === "torrent" ? <MagnetIcon width={16} height={16} />
              : <DownloadIcon width={16} height={16} />}
            <span>{override ? `Treating as ${override}` : detected.label}</span>
          </p>
        )}
        {!detected && !file && (
          <p className="m-note">{IS_IOS_SAFE ? "Paste a direct file link, or a public archive media page — Getrix fetches its thumbnail, title and format options." : "One link is all it takes — Getrix works out whether it's a video, a torrent or a file, and fetches the quality options for you."}</p>
        )}
        {onOpenPlatforms && (
          <button type="button" className="m-btn m-btn-block" onClick={onOpenPlatforms}>
            <GridIcon width={16} height={16} /> {IS_IOS_SAFE ? "Supported sources" : "Supported platforms"}
          </button>
        )}
        {detected && (detectedKind === "media" || detectedKind === "torrent") && (
          <div className="m-segmented" role="tablist" aria-label="Download type">
            {(detectedKind === "media"
              ? [["media", "Media"], ["direct", "Direct"]] as [AddKind, string][]
              : [["torrent", "Torrent"], ["direct", "Direct"]] as [AddKind, string][]).map(([k, label]) => (
              <button key={k} type="button" role="tab" aria-selected={kind === k}
                className={kind === k ? "m-seg m-seg-on" : "m-seg"}
                onClick={() => { setOverride(k === detectedKind ? null : k); setError(""); }}>
                {label}
              </button>
            ))}
          </div>
        )}
      </div>

      {kind === "media" && (
        <>
          <MediaForm key={settled} initialUrl={settled} embedded onDone={done} quick={quick} source={source} privateMode={privateMode} />
          <button type="button" className="m-btn m-btn-block"
            onClick={() => setOverride("direct")}>
            Not a video? Download as a direct file
          </button>
        </>
      )}
      {kind === "torrent" && (
        <TorrentForm text={settled} file={file} assignParams={assignParams} onDone={done} quick={quick} source={source} />
      )}
      {kind === "direct" && (
        <div className="m-form">
          {expanded.error && settled.trim() && (
            <p className="m-error" role="alert">{plainErrorLine(expanded.error, "Couldn't read that page")}</p>
          )}
          {!expanded.error && expanded.urls.length > 1 && (
            <p className="m-note" role="status">
              Expands to {expanded.urls.length} downloads: {expanded.urls[0]} … {expanded.urls[expanded.urls.length - 1]}
            </p>
          )}
          {!expanded.error && <DirectPreview urls={expanded.urls} autoProbe={quick.enabled && quick.autoProbe} />}
          <p className="m-note">Tip: file[01-20].zip adds a numbered series (up to {PATTERN_CAP} links).</p>
          {blocked && <p className="m-error" role="alert">{PLAY_YOUTUBE_MESSAGE}</p>}
          {error && !blocked && <p className="m-error" role="alert">{error}</p>}
          <button type="button" className="m-btn m-btn-primary m-btn-block"
            disabled={busy || blocked || Boolean(expanded.error)}
            onClick={() => void submitDirect()}>
            {busy ? "Starting…"
              : expanded.urls.length > 1 ? `Start ${expanded.urls.length} downloads`
              : "Start download"}
          </button>
        </div>
      )}

      {!IS_IOS_SAFE && pageUrl && kind === "grab" && (
        <SiteGrabPanel key={pageUrl} url={pageUrl} assignParams={assignParams} onDone={done} autoStart />
      )}
      {!IS_IOS_SAFE && pageUrl && kind !== "torrent" && kind !== "grab" && (
        <SiteGrabPanel key={pageUrl} url={pageUrl} assignParams={assignParams} onDone={done} />
      )}
      {kind && (
        <div className="m-setting-row">
          <div>
            <p>Private download {privateMode && <PrivateBadge />}</p>
            <p className="m-note">Marked private on this device. Default comes from Settings → Privacy.</p>
          </div>
          <button type="button" className={privateMode ? "m-switch m-switch-on" : "m-switch"}
            role="switch" aria-checked={privateMode} aria-label="Private download"
            onClick={() => { privateTouched.current = true; setPrivateMode((v) => !v); }}>
            <span />
          </button>
        </div>
      )}
      {kind && <SaveLocationRow />}
      {(kind === "direct" || kind === "torrent" || kind === "grab") && (
        <div className="m-org-times">
          <label className="m-field">
            <span>Queue</span>
            <select className="m-select" value={queueId} disabled={busy}
              aria-label="Queue for the new download"
              onChange={(e) => setQueueId(e.target.value)}>
              <option value="__default__">Default queue</option>
              {queues.filter((q, i) => i > 0).map((q) => (
                <option key={q.id} value={q.id}>{q.name}</option>
              ))}
            </select>
          </label>
          <label className="m-field">
            <span>Category</span>
            <select className="m-select" value={categoryId} disabled={busy}
              aria-label="Category for the new download"
              onChange={(e) => setCategoryId(e.target.value)}>
              <option value="__auto__">Auto by file type</option>
              {categories.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
            </select>
          </label>
        </div>
      )}
    </Sheet>
  );
}

const MEDIA_STAGE: Record<string, string> = {
  queued: "Queued", extracting: "Extracting info", downloading_video: "Downloading video",
  downloading_audio: "Downloading audio", merging: "Merging", post_processing: "Finishing",
  paused: "Paused", done: "Done", failed: "Failed", cancelled: "Cancelled",
};
const MEDIA_ACTIVE = new Set(["queued", "extracting", "downloading_video", "downloading_audio", "merging", "post_processing"]);
/** Honest phase label: once bytes are flowing it is downloading,
 *  never "Checking link" (stale stage from a fallback path). */
function mediaPhase(job: MediaJobRow): string {
  const phase = job.progress.phase ?? MEDIA_STAGE[job.state] ?? job.state;
  if ((job.progress.downloaded_bytes ?? 0) > 0
    && MEDIA_ACTIVE.has(job.state)
    && (phase === "Checking link" || phase === "Extracting info" || phase === "Queued")) {
    return "Downloading";
  }
  return phase;
}

type MediaJobRow = ReturnType<typeof useStore.getState>["mediaJobs"][number];

function MediaJobCard({ job, index = 0, showThumbs = true, onOpen }: {
  job: MediaJobRow; index?: number; showThumbs?: boolean;
  onOpen?: (id: string) => void;
}) {
  const online = useOnline();
  const refresh = useStore((s) => s.refreshMediaJobs);
  const p = job.progress;
  // Weighted overall % from the core (video+audio+merge, monotonic);
  // raw per-stream bytes jumped ~50% -> complete (1.0.4 fix).
  const pct = job.state === "done" ? 1
    : p.overall_percent != null ? Math.min(1, Math.max(0, p.overall_percent / 100))
    : p.downloaded_bytes !== null && p.total_bytes
      ? Math.min(1, p.downloaded_bytes / p.total_bytes)
      : p.fragment_index !== null && p.fragment_count
        ? Math.min(1, p.fragment_index / p.fragment_count) : null;
  const fileName = job.final_path?.split(/[\\/]/).pop() || null;
  const title = job.title || fileName || p.filename?.split(/[\\/]/).pop()
    || hostOf(job.url) || "Media";
  const active = MEDIA_ACTIVE.has(job.state);
  const remoteThumb = showThumbs ? (job.thumbnail ?? thumbFor(job.url, title)) : null;
  const thumb = useFileThumb("media", job.id,
    showThumbs && job.state === "done", remoteThumb, job.url);
  useEffect(() => {
    if (job.thumbnail) saveThumb(job.url, job.thumbnail, title);
  }, [job.url, job.thumbnail, title]);
  const longTimer = useRef<number | undefined>(undefined);
  const longFired = useRef(false);
  const act = (cmd: string) => void getTransport().command(cmd, { id: job.id })
    .catch((e: unknown) => toast.error(plainErrorLine(e, "That didn't work")))
    .finally(() => void refresh());
  const phase = mediaPhase(job);
  return (
    <article className="m-card m-card-static" style={{ "--m-delay": `${Math.min(index, 5) * 0.04}s` } as CSSProperties}
      onPointerDown={() => {
        longFired.current = false;
        longTimer.current = window.setTimeout(() => {
          longFired.current = true;
          onOpen?.(job.id);
        }, 550);
      }}
      onPointerUp={() => { if (longTimer.current) window.clearTimeout(longTimer.current); }}
      onPointerCancel={() => { if (longTimer.current) window.clearTimeout(longTimer.current); }}
      onContextMenu={(e) => { e.preventDefault(); onOpen?.(job.id); }}
      onClick={() => {
        if (longFired.current) return;
        if (job.state === "done") openFinishedMedia(job);
        else onOpen?.(job.id);
      }}
      role="button"
      aria-label={job.state === "done" ? `Open ${title}` : `Details for ${title}`}>
      <div className="m-card-top">
        {thumb
          ? <Thumb className="m-card-thumb" src={thumb} />
          : <span className="m-card-kind" aria-hidden="true">
              <FilmIcon width={18} height={18} />
              {extOf(p.filename, job.final_path) && (
                <span className="m-card-ext">{extOf(p.filename, job.final_path).toUpperCase().slice(0, 4)}</span>
              )}
            </span>}
        <div className="m-card-main">
          <p className="m-card-name">{title}</p>
          <p className="m-card-sub">
            {(p.total_bytes ?? p.downloaded_bytes) !== null
              ? `${formatBytes(p.total_bytes ?? p.downloaded_bytes)} · ` : ""}
            {job.site_name ?? "Media"} · {!online && (active || job.state === "paused") ? "Waiting for connection" : phase}
            {hostOf(job.url) ? ` · ${hostOf(job.url)}` : ""}
          </p>
        </div>
        <ProgressRing value={pct} done={job.state === "done"} />
        {(active || job.state === "paused") && (
          <button type="button" className="m-card-toggle"
            aria-label={active ? `Pause ${title}` : `Resume ${title}`}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => { e.stopPropagation(); act(active ? "media_pause" : "media_resume"); }}>
            {active ? <PauseIcon width={15} height={15} /> : <PlayIcon width={15} height={15} />}
          </button>
        )}
        <button type="button" className="m-icon-btn m-card-dots" aria-label={`Details for ${title}`}
          onPointerDown={(e) => e.stopPropagation()}
          onClick={(e) => { e.stopPropagation(); onOpen?.(job.id); }}>
          <DotsIcon width={18} height={18} />
        </button>
      </div>
      {(active || job.state === "paused" || job.state === "done") && (
        <ProgressBar value={pct} label={`Progress: ${title}`} done={job.state === "done"} />
      )}
      <p className="m-card-meta mono">
        {job.state === "done"
          ? <span className="m-meta-done"><CheckIcon width={13} height={13} /> Completed · Tap to open</span>
          : !online && (active || job.state === "paused")
          ? <span>Waiting for connection — resumes automatically</span>
          : <>
              {p.downloaded_bytes !== null && (
                <span>{formatBytes(p.downloaded_bytes)}{p.total_bytes ? ` / ${formatBytes(p.total_bytes)}` : ""}</span>
              )}
              {pct !== null && (active || job.state === "paused") && <span>{Math.round(pct * 100)}%</span>}
              {active && <span>{phase}</span>}
              {active && p.speed ? <span>{formatSpeed(p.speed)}</span> : null}
              {active && p.eta_seconds ? <span>ETA {formatEta(p.eta_seconds)}</span> : null}
            </>}
        {(active || job.state === "paused") && (
          <button type="button" className="m-meta-action"
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => { e.stopPropagation(); act("media_cancel"); }}>Cancel</button>
        )}
        {(job.state === "failed" || job.state === "cancelled") && (
          <button type="button" className="m-meta-action"
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              void getTransport().command("media_download",
                { url: job.url, preset: "best", mode: "delegate",
                  title: job.title ?? undefined, thumbnail: job.thumbnail ?? undefined })
                .then(() => toast.success("Download started again"))
                .catch((err: unknown) => toast.error(plainErrorLine(err, "Couldn't retry")))
                .finally(() => void refresh());
            }}>Retry</button>
        )}
      </p>
      {job.state === "failed" && job.error_message && <p className="m-card-error">{plainErrorLine({ code: job.error_kind ?? "media_failed", message: job.error_message.split("\n")[0] })}</p>}
    </article>
  );
}

/** Media detail sheet: thumbnail, phase/progress, and every finished
 *  file action (Open/Share/Rename/Delete/Remove/Copy/Re-download). */
function MediaDetailSheet({ id, onClose }: { id: string; onClose: () => void }) {
  const job = useStore((s) => s.mediaJobs.find((j) => j.id === id));
  const refresh = useStore((s) => s.refreshMediaJobs);
  const fileName = job?.final_path?.split(/[\\/]/).pop() ?? "";
  const title = job?.title || fileName || "Media download";
  const thumb = useFileThumb("media", id, job?.state === "done",
    job?.thumbnail ?? (job ? thumbFor(job.url, title) : null), job?.url ?? id);
  if (!job) {
    return (
      <Sheet title="Download" onClose={onClose}>
        <p className="m-note">This download is no longer in the list.</p>
      </Sheet>
    );
  }
  const p = job.progress;
  const active = MEDIA_ACTIVE.has(job.state);
  const pct = job.state === "done" ? 1
    : p.overall_percent != null ? p.overall_percent / 100 : null;
  const act = (cmd: string) => void getTransport().command(cmd, { id: job.id })
    .catch((e: unknown) => toast.error(plainErrorLine(e, "That didn't work")))
    .finally(() => void refresh());
  return (
    <Sheet title="Details" onClose={onClose}>
      {thumb && <Thumb className="m-thumb" src={thumb} />}
      <p className="m-detail-name">{title}</p>
      {job.state !== "done" && (
        <ProgressBar value={pct} label={`Progress: ${title}`} />
      )}
      <dl className="m-detail-rows">
        <div><dt>Status</dt><dd className="mono">{mediaPhase(job)}
          {pct !== null && active ? ` · ${Math.round(pct * 100)}%` : ""}</dd></div>
        <div><dt>Website</dt><dd className="mono">{job.site_name ?? hostOf(job.url) ?? "—"}</dd></div>
        <div><dt>Downloaded</dt><dd className="mono">
          {p.downloaded_bytes !== null ? formatBytes(p.downloaded_bytes) : "—"}
          {p.total_bytes ? ` of ${formatBytes(p.total_bytes)}` : ""}</dd></div>
        <div><dt>Speed</dt><dd className="mono">{active && p.speed ? formatSpeed(p.speed) : "—"}</dd></div>
        <div><dt>ETA</dt><dd className="mono">{active && p.eta_seconds ? formatEta(p.eta_seconds) : "—"}</dd></div>
        <div><dt>Saved to</dt><dd className="mono">Downloads/Getrix</dd></div>
        {fileName && <div><dt>File</dt><dd className="mono">{fileName}</dd></div>}
      </dl>
      {job.state === "failed" && job.error_message && (
        <p className="m-card-error">{plainErrorLine({ code: job.error_kind ?? "media_failed", message: job.error_message.split("\n")[0] })}</p>
      )}
      <div className="m-btn-row">
        {active && <button type="button" className="m-btn m-btn-primary" onClick={() => act("media_pause")}>Pause</button>}
        {job.state === "paused" && <button type="button" className="m-btn m-btn-primary" onClick={() => act("media_resume")}>Resume</button>}
        {job.state === "done" && (
          <button type="button" className="m-btn m-btn-primary"
            onClick={() => openFinishedMedia(job)}>Open file</button>
        )}
        <button type="button" className="m-btn"
          onClick={() => void navigator.clipboard.writeText(job.url)
            .then(() => toast.success("Link copied"))
            .catch(() => toast.error("Could not copy the link"))}>
          <CopyIcon width={14} height={14} /> Copy link
        </button>
      </div>
      <FileActionsBlock kind="media" id={job.id} name={fileName || title}
        url={job.url} finished={job.state === "done"} onClose={onClose}
        onChanged={() => void refresh()} />
      {(active || job.state === "paused") && (
        <div className="m-btn-row">
          <button type="button" className="m-btn" onClick={() => act("media_cancel")}>Cancel download</button>
        </div>
      )}
      {(job.state === "failed" || job.state === "cancelled") && (
        <div className="m-btn-row">
          <button type="button" className="m-btn m-btn-primary"
            onClick={() => {
              void getTransport().command("media_download",
                { url: job.url, preset: "best", mode: "delegate",
                  title: job.title ?? undefined, thumbnail: job.thumbnail ?? undefined })
                .then(() => { toast.success("Download started again"); onClose(); })
                .catch((e: unknown) => toast.error(plainErrorLine(e, "Couldn't retry")))
                .finally(() => void refresh());
            }}>
            <RetryIcon width={14} height={14} /> Retry download
          </button>
          <button type="button" className="m-btn"
            onClick={() => {
              onClose();
              void getTransport().command("media_remove", { id: job.id })
                .finally(() => void refresh());
            }}>Remove from history</button>
        </div>
      )}
    </Sheet>
  );
}

type ListFilter = "all" | "media" | "torrents" | "direct" | "active" | "done";

/** Home: the one screen for everything — active downloads on top,
 *  history (completed / failed / cancelled) below, compact totals.
 *  Direct files, media jobs and torrents share the list; adding
 *  happens only via the center + smart sheet. */
function HomeTab({ onOpen, onOpenMedia, onAdd, showThumbs = true }: {
  onOpen: (id: string) => void;
  onOpenMedia?: (id: string) => void;
  onAdd: (initial?: string, source?: AddSource) => void;
  showThumbs?: boolean;
}) {
  const downloads = useStore((s) => s.downloads);
  const jobs = useStore((s) => s.mediaJobs);
  const removeDownloads = useStore((s) => s.remove);
  const askConfirmHome = useStore((s) => s.askConfirm);
  const jobsStatus = useStore((s) => s.mediaJobsStatus);
  const refreshJobs = useStore((s) => s.refreshMediaJobs);
  const ready = useStore((s) => s.ready);
  const snapshotUnavailable = useStore((s) => s.snapshotUnavailable || s.snapshotListenerFailed);
  const [filter, setFilter] = useState<ListFilter>("all");
  const [cat, setCat] = useState<CatFilter>("all");
  const [query, setQuery] = useState("");
  const diskFree = useStore((s) => s.diskFreeBytes);
  const refreshDiskFree = useStore((s) => s.refreshDiskFree);
  const [sort, setSort] = useState<"newest" | "name" | "size" | "progress">("newest");
  const queues = useStore((s) => s.queues);
  const categories = useStore((s) => s.categories);
  const [queueFilter, setQueueFilter] = useState("__all__");
  const [categoryFilter, setCategoryFilter] = useState("__all__");
  const [filterOpen, setFilterOpen] = useState(false);
  const [historyFilter, setHistoryFilter] = useState<"all" | "completed" | "failed">("all");

  useEffect(() => { void refreshJobs(); }, [refreshJobs]);

  // Storage stat is the real free space on the download storage.
  useEffect(() => {
    void refreshDiskFree();
    const t = window.setInterval(() => void refreshDiskFree(), 60_000);
    return () => window.clearInterval(t);
  }, [refreshDiskFree]);

  const kindOf = (d: ViewDownload): "media" | "torrents" | "direct" =>
    d.source === "torrent" ? "torrents" : d.source === "media" ? "media" : "direct";
  const counts = useMemo(() => ({
    all: downloads.length + jobs.length,
    media: jobs.length + downloads.filter((d) => kindOf(d) === "media").length,
    torrents: downloads.filter((d) => kindOf(d) === "torrents").length,
    direct: downloads.filter((d) => kindOf(d) === "direct").length,
    active: downloads.filter((d) => ACTIVE.has(d.state)).length
      + jobs.filter((j) => MEDIA_ACTIVE.has(j.state)).length,
    done: downloads.filter((d) => d.state === "completed").length
      + jobs.filter((j) => j.state === "done").length,
  }), [downloads, jobs]);

  const q = query.trim().toLowerCase();
  const orgFiltered = queueFilter !== "__all__" || categoryFilter !== "__all__";
  const catOfDownload = (d: ViewDownload): Exclude<CatFilter, "all"> | null =>
    catOfExt(extOf(d.name, d.filename, d.final_url, d.url))
    ?? (d.source === "media" ? "video" : null);
  const catOfJob = (j: (typeof jobs)[number]): Exclude<CatFilter, "all"> =>
    catOfExt(extOf(j.progress.filename, j.final_path))
    ?? ((j.mode ?? "").toLowerCase().includes("audio") ? "music" : "video");

  const shownDownloads = useMemo(() => {
    const rows = downloads.filter((d) =>
      (cat === "all" || catOfDownload(d) === cat)
      && (filter === "all" ? true
      : filter === "active" ? ACTIVE.has(d.state)
      : filter === "done" ? d.state === "completed"
      : kindOf(d) === filter)
      && (queueFilter === "__all__" || d.queue_id === queueFilter)
      && (categoryFilter === "__all__"
        || (categoryFilter === "__none__" ? d.category_id === null : d.category_id === categoryFilter))
      && (!q || d.name.toLowerCase().includes(q) || d.url.toLowerCase().includes(q)
          || (d.final_url ?? "").toLowerCase().includes(q)));
    const by: Record<typeof sort, (a: ViewDownload, b: ViewDownload) => number> = {
      newest: (a, b) => b.created_at - a.created_at,
      name: (a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base" }),
      size: (a, b) => (b.size ?? b.downloaded) - (a.size ?? a.downloaded),
      progress: (a, b) => (b.progress ?? -1) - (a.progress ?? -1),
    };
    return [...rows].sort(by[sort]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [downloads, filter, cat, q, sort, queueFilter, categoryFilter]);

  const shownJobs = useMemo(() => {
    if (orgFiltered) return [];
    const rows = jobs.filter((j) =>
      (cat === "all" || catOfJob(j) === cat)
      && (filter === "all" || filter === "media" ? true
      : filter === "active" ? MEDIA_ACTIVE.has(j.state)
      : filter === "done" ? j.state === "done"
      : false)
      && (!q || j.url.toLowerCase().includes(q)
          || (j.title ?? "").toLowerCase().includes(q)
          || (j.site_name ?? "").toLowerCase().includes(q)
          || (j.final_path ?? "").toLowerCase().includes(q)
          || (j.progress.filename ?? "").toLowerCase().includes(q)));
    if (sort === "name") {
      return [...rows].sort((a, b) =>
        (a.final_path ?? a.url).localeCompare(b.final_path ?? b.url));
    }
    if (sort === "size") {
      return [...rows].sort((a, b) =>
        (b.progress.total_bytes ?? b.progress.downloaded_bytes ?? 0)
        - (a.progress.total_bytes ?? a.progress.downloaded_bytes ?? 0));
    }
    return rows;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [jobs, filter, cat, q, sort, orgFiltered]);

  // Home sections: everything still in flight (incl. paused) first,
  // finished rows under History with their own completed/failed filter.
  const finishedD = (d: ViewDownload) => ["completed", "failed", "cancelled"].includes(d.state);
  const finishedJ = (j: (typeof jobs)[number]) => ["done", "failed", "cancelled"].includes(j.state);
  const activeDownloads = shownDownloads.filter((d) => !finishedD(d));
  const activeJobs = shownJobs.filter((j) => !finishedJ(j));
  const historyDownloads = shownDownloads.filter((d) => finishedD(d)
    && (historyFilter === "all" ? true
      : historyFilter === "completed" ? d.state === "completed" : d.state !== "completed"));
  const historyJobs = shownJobs.filter((j) => finishedJ(j)
    && (historyFilter === "all" ? true
      : historyFilter === "completed" ? j.state === "done" : j.state !== "done"));
  const allFinishedD = downloads.filter(finishedD);
  const allFinishedJ = jobs.filter(finishedJ);
  const activeTotal = activeDownloads.length + activeJobs.length;
  const historyTotal = historyDownloads.length + historyJobs.length;
  const hasHistory = allFinishedD.length + allFinishedJ.length > 0;

  // Concept stat cards, all real: live total speed, free space on the
  // download storage (no device total is exposed, so no invented %),
  // and the active count against the whole library.
  const speedParts: (number | null)[] = [
    ...downloads.filter((d) => ACTIVE.has(d.state)).map((d) => d.torrent?.down_speed ?? d.speedBps),
    ...jobs.filter((j) => MEDIA_ACTIVE.has(j.state)).map((j) => j.progress.speed),
  ];
  const totalSpeed = speedParts.length === 0 ? 0
    : speedParts.every((v) => v === null) ? null
    : speedParts.reduce<number>((n, v) => n + (v ?? 0), 0);
  const loading = !ready && isTauriRuntime() && downloads.length === 0 && jobs.length === 0;
  const splitUnit = (text: string): [string, string] => {
    const at = text.lastIndexOf(" ");
    return at > 0 ? [text.slice(0, at), text.slice(at + 1)] : [text, ""];
  };
  const [speedValue, speedUnit] = loading || totalSpeed === null
    ? ["—", ""] : splitUnit(formatSpeed(totalSpeed));
  const [storageValue, storageUnit] = diskFree === null
    ? ["—", ""] : splitUnit(formatBytes(diskFree));
  const statCards = [
    { id: "speed", label: "Speed", Icon: GaugeIcon, value: speedValue, unit: speedUnit,
      sub: counts.active > 0 ? "downloading now" : "nothing downloading" },
    { id: "storage", label: "Storage", Icon: LayersIcon, value: storageValue, unit: storageUnit,
      sub: diskFree === null ? "free space unknown" : "free space" },
    { id: "active", label: "Active", Icon: DownloadIcon,
      value: loading ? "—" : String(counts.active), unit: "",
      sub: `of ${downloads.length + jobs.length} total` },
  ];

  const chips: [ListFilter, string][] = IS_IOS_SAFE
    ? [["all", "All"], ["media", "Media"], ["direct", "Direct"], ["active", "Active"], ["done", "Done"]]
    : [["all", "All"], ["media", "Media"], ["torrents", "Torrents"],
       ["direct", "Direct"], ["active", "Active"], ["done", "Done"]];
  const catChips: [CatFilter, string][] = [
    ["all", "All"], ["video", "Video"], ["music", "Music"], ["docs", "Docs"], ["images", "Images"],
  ];
  const empty = activeTotal === 0 && historyTotal === 0;
  const filtersActive = filter !== "all" || sort !== "newest" || orgFiltered;
  const anyFilter = filtersActive || cat !== "all" || q !== "";
  const resetFilters = () => {
    setFilter("all"); setSort("newest"); setCat("all"); setQuery("");
    setQueueFilter("__all__"); setCategoryFilter("__all__");
  };
  return (
    <>
      <div className="m-search-wrap">
        <div className="m-search-row">
          <SearchIcon width={17} height={17} />
          <input type="search" value={query} placeholder="Search downloads…"
            aria-label="Search downloads by name or link" autoCapitalize="off" autoCorrect="off"
            onChange={(e) => setQuery(e.target.value)} />
          {query && (
            <button type="button" className="m-icon-btn" aria-label="Clear search"
              onClick={() => setQuery("")}><XIcon width={16} height={16} /></button>
          )}
        </div>
        <button type="button" className="m-filter-btn"
          aria-label={filtersActive ? "Filter and sort (active)" : "Filter and sort"}
          aria-haspopup="dialog" onClick={() => setFilterOpen(true)}>
          <SlidersIcon width={19} height={19} />
          {filtersActive && <span className="m-filter-dot" aria-hidden="true" />}
        </button>
      </div>
      <div className="m-stats-strip" aria-label="Download statistics">
        {statCards.map(({ id, label, Icon, value, unit, sub }) => (
          <span key={id} className="m-stat-item" title={`${label}: ${value}${unit ? ` ${unit}` : ""} — ${sub}`}>
            <Icon width={14} height={14} aria-hidden="true" />
            <strong>{value}{unit && <span className="m-stat-unit"> {unit}</span>}</strong>
            <span className="m-stat-label">{label}</span>
          </span>
        ))}
      </div>
      {filterOpen && (
        <Sheet title="Filter & sort" onClose={() => setFilterOpen(false)}>
          <div className="m-filter-group">
            <p className="m-label">Show</p>
            <div className="m-filter-opts" role="radiogroup" aria-label="Filter downloads">
              {chips.map(([f, label]) => (
                <button key={f} type="button" role="radio" aria-checked={filter === f}
                  className={filter === f ? "m-chip m-chip-on" : "m-chip"} onClick={() => setFilter(f)}>
                  {label} <span className="mono">{counts[f]}</span>
                </button>
              ))}
            </div>
          </div>
          <div className="m-filter-group">
            <p className="m-label">Sort by</p>
            <div className="m-filter-opts" role="radiogroup" aria-label="Sort downloads">
              {([["newest", "Newest"], ["name", "Name"], ["size", "Size"], ["progress", "Progress"]] as const).map(([id, label]) => (
                <button key={id} type="button" role="radio" aria-checked={sort === id}
                  className={sort === id ? "m-chip m-chip-on" : "m-chip"} onClick={() => setSort(id)}>
                  {label}
                </button>
              ))}
            </div>
          </div>
          {(queues.length > 1 || categories.length > 0) && (
            <div className="m-org-times">
              <label className="m-field">
                <span>Queue</span>
                <select className="m-select" value={queueFilter} aria-label="Filter by queue"
                  onChange={(e) => setQueueFilter(e.target.value)}>
                  <option value="__all__">All queues</option>
                  {queues.map((qq) => <option key={qq.id} value={qq.id}>{qq.name}</option>)}
                </select>
              </label>
              <label className="m-field">
                <span>Category</span>
                <select className="m-select" value={categoryFilter} aria-label="Filter by category"
                  onChange={(e) => setCategoryFilter(e.target.value)}>
                  <option value="__all__">All categories</option>
                  <option value="__none__">No category</option>
                  {categories.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                </select>
              </label>
            </div>
          )}
          <div className="m-btn-row">
            <button type="button" className="m-btn" disabled={!filtersActive} onClick={resetFilters}>
              Reset
            </button>
            <button type="button" className="m-btn m-btn-primary" onClick={() => setFilterOpen(false)}>
              Done
            </button>
          </div>
        </Sheet>
      )}
      {snapshotUnavailable && (
        <p className="m-banner" role="status">Download updates are unavailable right now; this list may be out of date.</p>
      )}
      {jobsStatus === "unavailable" && (filter === "all" || filter === "media") && (
        <p className="m-banner" role="status">Media status is unavailable right now.</p>
      )}
      {loading ? (
        <HomeSkeleton />
      ) : activeTotal > 0 ? (
        <section aria-label="Active downloads">
          <div className="m-home-section-row">
            <h2 className="m-home-section">Active Now</h2>
            {anyFilter
              ? <button type="button" className="m-see-all" onClick={resetFilters}>See all</button>
              : <span className="m-section-count mono">{activeTotal}</span>}
          </div>
          <div className="m-card-list">
            {activeJobs.map((job, i) => <MediaJobCard key={job.id} job={job} index={i} showThumbs={showThumbs} onOpen={onOpenMedia} />)}
            {activeDownloads.map((d, i) => <DownloadCard key={d.id} d={d} index={i} onOpen={onOpen} showThumbs={showThumbs} />)}
          </div>
        </section>
      ) : null}
      <div className="m-chip-row m-chip-scroll m-cat-chips" role="group" aria-label="Filter by category">
        {catChips.map(([c, label]) => (
          <button key={c} type="button" aria-pressed={cat === c}
            className={cat === c ? "m-chip m-chip-on" : "m-chip"} onClick={() => setCat(c)}>
            {label}
          </button>
        ))}
      </div>
      {!loading && empty ? (
        <div className="m-empty">
          <DownloadIcon width={28} height={28} />
          <p>{q ? `No downloads match “${query.trim()}”.`
            : cat !== "all" ? `No ${catChips.find(([c]) => c === cat)?.[1].toLowerCase() ?? cat} downloads yet.`
            : orgFiltered ? "No downloads in this queue/category selection."
            : filter === "all" ? "No downloads yet." : `No ${filter} downloads.`}</p>
          <p className="m-note">{IS_IOS_SAFE ? "Tap the + button and paste a direct link or public archive media — or share one to Getrix from another app." : "Tap the + button and paste any link — video, torrent or file — or share one to Getrix from another app."}</p>
          {anyFilter && (
            <button type="button" className="m-btn" onClick={resetFilters}>Clear filters</button>
          )}
        </div>
      ) : !loading && (historyTotal > 0 || (hasHistory && filter !== "active")) ? (
        <section aria-label="History">
          <div className="m-home-section-row">
            <h2 className="m-home-section">History <span className="mono">{historyTotal}</span></h2>
            {(allFinishedD.length + allFinishedJ.length) > 0 && (
              <button type="button" className="m-see-all"
                onClick={() => askConfirmHome({
                  title: "Clear all history?",
                  body: "All finished entries are removed from this list. Your downloaded files stay on this device.",
                  confirmLabel: "Clear history",
                  onConfirm: () => {
                    void (async () => {
                      try {
                        for (const d of allFinishedD) await removeDownloads([d.id], false);
                        for (const j of allFinishedJ) {
                          await getTransport().command("media_remove", { id: j.id });
                        }
                        clearThumbnailCache(); toast.success("History cleared — files kept");
                      } catch (e) {
                        toast.error(plainErrorLine(e, "Couldn't clear all history"));
                      } finally { void refreshJobs(); }
                    })();
                  },
                })}>
                Clear
              </button>
            )}
            <div className="m-chip-row" role="tablist" aria-label="Filter history">
              {([["all", "All"], ["completed", "Completed"], ["failed", "Failed"]] as const).map(([f, label]) => (
                <button key={f} type="button" role="tab" aria-selected={historyFilter === f}
                  className={historyFilter === f ? "m-chip m-chip-small m-chip-on" : "m-chip m-chip-small"}
                  onClick={() => setHistoryFilter(f)}>
                  {label}
                </button>
              ))}
            </div>
          </div>
          {historyTotal === 0 ? (
            <p className="m-note">Nothing {historyFilter} here yet.</p>
          ) : (
            <div className="m-card-list">
              {historyJobs.map((job, i) => <MediaJobCard key={job.id} job={job} index={i} showThumbs={showThumbs} onOpen={onOpenMedia} />)}
              {historyDownloads.map((d, i) => <DownloadCard key={d.id} d={d} index={i} onOpen={onOpen} showThumbs={showThumbs} />)}
            </div>
          )}
          <p className="m-note m-gesture-hint">Swipe a card for quick actions · long-press for details</p>
        </section>
      ) : null}
    </>
  );
}


type AppUpdateStatus = {
  available?: boolean; currentVersion?: string; latestVersion?: string;
  updateAvailable?: boolean; changelog?: string; htmlUrl?: string;
  apkSize?: number; autoCheck?: boolean; playFlavor?: boolean;
  lastCheckAt?: number; lastError?: string | null; installerOpened?: boolean;
};

/** GitHub release updates: auto-check on open + daily background job,
 *  notification on new version, changelog, Full-flavor APK install.
 *  Play flavor updates through Google Play. */
function AppUpdatePanel() {
  const [st, setSt] = useState<AppUpdateStatus | null>(null);
  const [busy, setBusy] = useState<"check" | "download" | null>(null);
  const refresh = useCallback(async () => {
    if (!isTauriRuntime()) return;
    const r = await invoke<AppUpdateStatus>("android_app_update_status").catch(() => null);
    if (r && typeof r === "object") setSt(r);
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);
  const run = async (kind: "check" | "download") => {
    setBusy(kind);
    try {
      const r = await invoke<AppUpdateStatus>(
        kind === "check" ? "android_app_update_check" : "android_app_update_download");
      setSt(r);
      if (kind === "check") {
        if (r.updateAvailable && r.latestVersion) {
          pushNotification("update", `Getrix ${r.latestVersion} available`,
            r.playFlavor ? "Update through Google Play when it reaches your device."
              : "Open Settings → Updates to download and install it.",
            `app-update:${r.latestVersion}`);
        }
        toast.success(r.updateAvailable
          ? `Getrix ${r.latestVersion} is available` : "You're on the latest version");
      } else if (r.installerOpened) toast.success("Installer opened");
      else if (r.lastError) toast.error(plainErrorLine(r.lastError, "Update failed"));
    } catch (e) { toast.error(errText(e)); } finally { setBusy(null); }
  };
  const toggleAuto = async () => {
    const next = !(st?.autoCheck ?? true);
    const r = await invoke<AppUpdateStatus>("android_app_update_set_auto", { enabled: next })
      .catch(() => null);
    if (r) setSt(r);
  };
  return (
    <div className="m-update-panel">
      <p className="m-setting-label">App updates</p>
      {st === null && isTauriRuntime() ? <SettingsSkeleton label="Loading app update status" rows={2} /> : (<>
      <p className="m-note">
        {st?.currentVersion ? `Version ${st.currentVersion}` : "Version —"}
        {st?.latestVersion ? ` · latest ${st.latestVersion}` : ""}
        {st?.updateAvailable ? " · update available" : st?.latestVersion ? " · up to date" : ""}
      </p>
      {st?.updateAvailable && st.changelog && (
        <div className="m-changelog" aria-label="Release notes">
          {st.changelog.split("\n").slice(0, 14).map((line, i) => (
            <p key={i} className="m-note">{line.replace(/^#+\s*/, "")}</p>
          ))}
        </div>
      )}
      {st?.lastError && <p className="m-note" role="status">Last check: {plainErrorLine(st.lastError, "Update check failed")}</p>}
      <div className="m-setting-row">
        <div>
          <p>Check automatically</p>
          <p className="m-note">On every app open and once a day in the background. You'll get a notification when a new version lands.</p>
        </div>
        <button type="button" className={(st?.autoCheck ?? true) ? "m-switch m-switch-on" : "m-switch"}
          role="switch" aria-checked={st?.autoCheck ?? true} aria-label="Check for updates automatically"
          disabled={!isTauriRuntime()} onClick={() => void toggleAuto()}><span /></button>
      </div>
      <div className="m-btn-row">
        <button type="button" className="m-btn" disabled={busy !== null || !isTauriRuntime()}
          onClick={() => void run("check")}>
          {busy === "check" ? "Checking…" : "Check now"}
        </button>
        {st?.updateAvailable && !st.playFlavor && (
          <button type="button" className="m-btn m-btn-primary" disabled={busy !== null}
            onClick={() => void run("download")}>
            {busy === "download" ? "Downloading…"
              : `Download & install${st.apkSize ? ` · ${formatBytes(st.apkSize)}` : ""}`}
          </button>
        )}
      </div>
      {st?.playFlavor && st.updateAvailable && (
        <p className="m-note">This Play version updates through Google Play.</p>
      )}
      </>)}
    </div>
  );
}

type AndroidSystemStatus = {
  connected?: boolean; wifi?: boolean; metered?: boolean;
  batteryOptimized?: boolean; notifications?: boolean;
};

/** android_storage_status: SAF picked folder vs MediaStore default. */
type AndroidStorageStatus = {
  available?: boolean;
  mode?: "saf" | "mediastore";
  name?: string | null;
  uri?: string | null;
  writable?: boolean;
  defaultLabel?: string;
  lastError?: string | null;
};

/** Same ids/labels/swatches as desktop SettingsView ACCENT_PRESETS
 *  (tokens.css); light variants keep swatch contrast on paper. */
const ACCENT_PRESETS = [
  { id: "default", label: "Amber", swatch: "oklch(72% 0.17 45)", swatchLight: "oklch(52% 0.17 45)" },
  { id: "blue", label: "Blue", swatch: "oklch(68% 0.14 255)", swatchLight: "oklch(50% 0.17 255)" },
  { id: "green", label: "Green", swatch: "oklch(70% 0.15 150)", swatchLight: "oklch(48% 0.15 150)" },
  { id: "purple", label: "Purple", swatch: "oklch(70% 0.14 300)", swatchLight: "oklch(51% 0.16 300)" },
  { id: "rose", label: "Rose", swatch: "oklch(70% 0.15 15)", swatchLight: "oklch(51% 0.18 15)" },
  { id: "teal", label: "Teal", swatch: "oklch(70% 0.12 190)", swatchLight: "oklch(48% 0.13 190)" },
] as const;

type RemoteDevice = {
  id: string; name: string; expires_in_secs: number; last_seen_secs_ago: number;
};
type RemoteStatus = {
  enabled: boolean; url: string | null; pairing_open: boolean; devices: RemoteDevice[];
};
function agoLabel(secs: number): string {
  if (secs < 60) return "just now";
  if (secs < 3600) return `${Math.floor(secs / 60)} min ago`;
  if (secs < 86_400) return `${Math.floor(secs / 3600)} h ago`;
  return `${Math.floor(secs / 86_400)} d ago`;
}
function untilLabel(secs: number): string {
  if (secs < 3600) return `${Math.max(1, Math.floor(secs / 60))} min`;
  if (secs < 86_400) return `${Math.floor(secs / 3600)} h`;
  return `${Math.floor(secs / 86_400)} d`;
}

/** Remote control (LAN dashboard + paired devices). Payloads mirror
 *  crates/dm-api/src/remote_listener.rs: remote_status →
 *  {enabled,url,pairing_open,devices[{id,name,expires_in_secs,
 *  last_seen_secs_ago}]}, remote_pair_begin → {pairing_url,
 *  expires_in_secs} (code rides in the #p= fragment), remote_revoke
 *  {device_id}. QR codes render locally — the pairing code is a
 *  secret and never goes to an external QR service. */
function RemoteControlPanel() {
  const askConfirm = useStore((s) => s.askConfirm);
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [loadError, setLoadError] = useState("");
  const [busy, setBusy] = useState<"toggle" | "pair" | "revoke" | null>(null);
  const [pairing, setPairing] = useState<{ url: string; code: string; expiresAt: number } | null>(null);
  const [now, setNow] = useState(() => Date.now());

  const refresh = useCallback(async () => {
    try {
      const res = await getTransport().command<RemoteStatus>("remote_status", {});
      setStatus({
        enabled: Boolean(res?.enabled),
        url: res?.url ?? null,
        pairing_open: Boolean(res?.pairing_open),
        devices: Array.isArray(res?.devices) ? res.devices : [],
      });
      setLoadError("");
    } catch (e) {
      setLoadError(errText(e));
    }
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);
  // While on (or pairing), keep devices/pairing state fresh; tick the
  // pairing countdown every second.
  useEffect(() => {
    if (!status?.enabled && !pairing) return;
    const poll = window.setInterval(() => void refresh(), 5000);
    const tick = window.setInterval(() => setNow(Date.now()), 1000);
    return () => { window.clearInterval(poll); window.clearInterval(tick); };
  }, [status?.enabled, pairing, refresh]);

  const toggle = async (on: boolean) => {
    if (busy) return;
    setBusy("toggle");
    try {
      await getTransport().command("remote_set", { enabled: on });
      if (!on) setPairing(null);
      await refresh();
      toast.success(on ? "Remote control is on" : "Remote control is off");
    } catch (e) {
      toast.error(errText(e));
      await refresh();
    } finally { setBusy(null); }
  };
  const pair = async () => {
    if (busy) return;
    setBusy("pair");
    try {
      const res = await getTransport().command<{ pairing_url: string; expires_in_secs: number }>(
        "remote_pair_begin", {});
      const code = res.pairing_url.split("#p=")[1] ?? "";
      setPairing({
        url: res.pairing_url,
        code,
        expiresAt: Date.now() + (res.expires_in_secs ?? 600) * 1000,
      });
      setNow(Date.now());
      await refresh();
    } catch (e) {
      toast.error(errText(e));
    } finally { setBusy(null); }
  };
  const revoke = (device: RemoteDevice | null) => {
    askConfirm({
      title: device ? `Revoke ${device.name}?` : "Revoke all devices?",
      body: device
        ? "This device will no longer be able to see or control downloads. It can pair again with a fresh code."
        : "Every paired device loses access immediately. They can pair again with a fresh code.",
      confirmLabel: "Revoke",
      danger: true,
      onConfirm: () => {
        setBusy("revoke");
        void getTransport().command("remote_revoke",
          device ? { id: device.id } : { id: "" })
          .then(async () => {
            toast.success(device ? `${device.name} revoked` : "All devices revoked");
            await refresh();
          })
          .catch((e: unknown) => toast.error(errText(e)))
          .finally(() => setBusy(null));
      },
    });
  };
  const pairingSecsLeft = pairing
    ? Math.max(0, Math.round((pairing.expiresAt - now) / 1000)) : 0;
  const pairingLive = Boolean(pairing && pairingSecsLeft > 0 && status?.pairing_open !== false);

  return (
    <section className="m-panel" data-category="network">
      <h2 className="m-panel-title">Remote control</h2>
      <p className="m-note">
        Control downloads from another device on the same Wi-Fi network.
        Off by default; paired devices can be revoked any time, and
        turning this off disconnects everyone.
      </p>
      {status === null && !loadError && <SettingsSkeleton rows={2} />}
      {loadError && (
        <>
          <p className="m-error" role="alert">{loadError}</p>
          <button type="button" className="m-btn" onClick={() => void refresh()}>Retry</button>
        </>
      )}
      {status !== null && (
        <>
          <div className="m-setting-row">
            <div>
              <p>Remote control</p>
              <p className="m-note">
                {status.enabled
                  ? `On${status.url ? ` · ${hostOf(status.url) || status.url}` : ""} · ${status.devices.length} paired device${status.devices.length === 1 ? "" : "s"}`
                  : "Off — nothing is listening on your network."}
              </p>
            </div>
            <button type="button" className={status.enabled ? "m-switch m-switch-on" : "m-switch"}
              role="switch" aria-checked={status.enabled} aria-label="Remote control"
              disabled={busy !== null}
              onClick={() => void toggle(!status.enabled)}>
              <span />
            </button>
          </div>
          {status.enabled && status.url && (
            <div className="m-detail-section">
              <p className="m-setting-label">Dashboard link</p>
              <p className="m-note">
                Read-only status page. The link includes its access
                token — keep it private.
              </p>
              <QrCode value={status.url} label="QR code for the remote dashboard link" />
              <p className="m-hash mono">{status.url}</p>
              <button type="button" className="m-btn m-btn-small"
                onClick={() => void copyText(status.url as string, "Dashboard link")}>
                <CopyIcon width={14} height={14} /> Copy link
              </button>
            </div>
          )}
          {status.enabled && (
            <div className="m-detail-section">
              <p className="m-setting-label">Pair a device</p>
              <p className="m-note">
                Scan the QR code with the other device, or open the
                pairing link there. Codes are single-use and expire in
                10 minutes.
              </p>
              {pairing && pairingLive ? (
                <>
                  <QrCode value={pairing.url} label="QR code to pair a device" />
                  {pairing.code && (
                    <p className="m-pair-code mono" aria-label={`Pairing code ${pairing.code}`}>
                      {pairing.code}
                    </p>
                  )}
                  <p className="m-hash mono">{pairing.url}</p>
                  <p className="m-note" role="status">
                    Expires in {Math.floor(pairingSecsLeft / 60)}:
                    {String(pairingSecsLeft % 60).padStart(2, "0")}
                    {status.pairing_open ? " · waiting for the device…" : ""}
                  </p>
                  <div className="m-btn-row">
                    <button type="button" className="m-btn"
                      onClick={() => void copyText(pairing.url, "Pairing link")}>
                      <CopyIcon width={14} height={14} /> Copy pairing link
                    </button>
                    <button type="button" className="m-btn" disabled={busy !== null}
                      onClick={() => void pair()}>
                      New code
                    </button>
                  </div>
                </>
              ) : (
                <>
                  {pairing && (
                    <p className="m-note" role="status">
                      That pairing code expired or was used. Generate a fresh one to pair another device.
                    </p>
                  )}
                  <button type="button" className="m-btn m-btn-primary m-btn-block"
                    disabled={busy !== null} onClick={() => void pair()}>
                    {busy === "pair" ? "Creating code…" : "Pair device"}
                  </button>
                </>
              )}
            </div>
          )}
          {status.enabled && (
            <div className="m-detail-section">
              <p className="m-setting-label">Paired devices ({status.devices.length})</p>
              {status.devices.length === 0 && (
                <p className="m-note">No devices paired yet.</p>
              )}
              {status.devices.map((device) => (
                <div key={device.id} className="m-device-row">
                  <div className="m-device-main">
                    <p>{device.name}</p>
                    <p className="m-note">
                      Last seen {agoLabel(device.last_seen_secs_ago)} ·
                      access expires in {untilLabel(device.expires_in_secs)}
                    </p>
                  </div>
                  <button type="button" className="m-btn m-btn-small m-btn-danger"
                    disabled={busy !== null}
                    aria-label={`Revoke ${device.name}`}
                    onClick={() => revoke(device)}>
                    Revoke
                  </button>
                </div>
              ))}
              {status.devices.length > 1 && (
                <button type="button" className="m-btn m-btn-block" disabled={busy !== null}
                  onClick={() => revoke(null)}>
                  Revoke all devices
                </button>
              )}
            </div>
          )}
        </>
      )}
    </section>
  );
}

function SettingsTab({ quick, onQuick, onOpenPlatforms, category, onCategoryChange }: { quick: QuickSettings | null; onQuick: (q: QuickSettings) => void; onOpenPlatforms: () => void; category: SettingsCategory; onCategoryChange: (c: SettingsCategory) => void }) {
  const settings = useStore((s) => s.settings);
  const settingsStatus = useStore((s) => s.settingsStatus);
  const diskFree = useStore((s) => s.diskFreeBytes);
  const updateSettings = useStore((s) => s.updateSettings);
  const notifications = useStore((s) => s.notifications);
  const setNotifications = useStore((s) => s.setNotifications);
  const clipboardWatch = useStore((s) => s.clipboardWatch);
  const setClipboardWatch = useStore((s) => s.setClipboardWatch);
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const accent = useStore((s) => s.accent);
  const setAccent = useStore((s) => s.setAccent);
  const setOnboardingOpen = useStore((s) => s.setOnboardingOpen);
  const [savePath, setSavePath] = useState<string | null>(null);
  const [proxyUrl, setProxyUrl] = useState<string | null>(null);
  const [loginSite, setLoginSite] = useState("");
  const [loginStatus, setLoginStatus] = useState<{
    signed_in: boolean; hosts: string[]; cookie_count: number;
  } | null>(null);
  // Wi-Fi-only lives in the ui_wifi_only UI setting (backend gate reads it
  // before starting downloads); null = not loaded / unavailable.
  const [wifiOnly, setWifiOnly] = useState<boolean | null>(null);
  // Private-mode default for new downloads (ui_private_mode UI setting).
  const [privateDefault, setPrivateDefault] = useState<boolean | null>(null);
  const [sysStatus, setSysStatus] = useState<AndroidSystemStatus | null>(null);
  const [settingsQuery, setSettingsQuery] = useState("");
  const openCategory = (c: SettingsCategory) => {
    onCategoryChange(c);
    window.scrollTo({ top: 0 });
  };
  const [storage, setStorage] = useState<AndroidStorageStatus | null>(null);
  const [picking, setPicking] = useState(false);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let live = true;
    getTransport().getUiSettings()
      .then((ui) => {
        if (!live) return;
        setWifiOnly(ui["ui_wifi_only"] === "1");
        setPrivateDefault(ui["ui_private_mode"] === "1");
      })
      .catch(() => { if (live) { setWifiOnly(null); setPrivateDefault(null); } });
    invoke<AndroidSystemStatus>("android_system_status")
      .then((st) => { if (live && st && typeof st === "object") setSysStatus(st); })
      .catch(() => { if (live) setSysStatus(null); });
    const refreshStorage = () => {
      invoke<AndroidStorageStatus>("android_storage_status")
        .then((st) => { if (live && st && typeof st === "object") setStorage(st); })
        .catch(() => { if (live) setStorage(null); });
    };
    refreshStorage();
    const refreshLogin = () => {
      invoke<{ signed_in: boolean; hosts: string[]; cookie_count: number }>(
        "android_login_status",
      )
        .then((st) => { if (live) setLoginStatus(st); })
        .catch(() => { if (live) setLoginStatus(null); });
    };
    refreshLogin();
    const refresh = () => { refreshStorage(); refreshLogin(); };
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      live = false;
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, []);

  const pickFolder = async () => {
    setPicking(true);
    try {
      const launched = await invoke<boolean>("android_pick_storage_folder");
      if (!launched) {
        toast.error("Folder picker isn't available right now");
        setPicking(false);
        return;
      }
      // The system picker runs outside the webview; poll the status
      // until the persisted folder changes (or give up quietly — the
      // focus listener above still refreshes on return).
      const before = storage?.uri ?? null;
      for (let i = 0; i < 240; i += 1) {
        await new Promise((r) => window.setTimeout(r, 500));
        const st = await invoke<AndroidStorageStatus>("android_storage_status")
          .catch(() => null);
        if (st && typeof st === "object") {
          setStorage(st);
          if ((st.uri ?? null) !== before) {
            toast.success(`Downloads will save to ${st.name ?? "the selected folder"}`);
            break;
          }
          if (st.lastError) break;
        }
      }
    } catch (e) {
      toast.error(errText(e));
    } finally {
      setPicking(false);
    }
  };

  const clearFolder = async () => {
    try {
      const st = await invoke<AndroidStorageStatus>("android_clear_storage_folder");
      if (st && typeof st === "object") setStorage(st);
      toast.success("Downloads will save to Downloads/Getrix");
    } catch (e) {
      toast.error(errText(e));
    }
  };

  const openLogin = (url: string) => {
    void invoke("android_login_open", { url })
      .then(() => toast.info("Sign in, then tap Save & done"))
      .catch((e: unknown) => toast.error(errText(e)));
  };
  const clearLogin = () => {
    void invoke("android_login_clear")
      .then(() => {
        setLoginStatus({ signed_in: false, hosts: [], cookie_count: 0 });
        toast.success("Signed out — saved cookies deleted");
      })
      .catch((e: unknown) => toast.error(errText(e)));
  };

  const toggleWifiOnly = () => {
    if (wifiOnly === null) return;
    const next = !wifiOnly;
    setWifiOnly(next);
    void getTransport().setUiSetting("ui_wifi_only", next ? "1" : "0")
      .catch((e: unknown) => { setWifiOnly(!next); toast.error(errText(e)); });
  };

  const togglePrivateDefault = () => {
    if (privateDefault === null) return;
    const next = !privateDefault;
    setPrivateDefault(next);
    void getTransport().setUiSetting("ui_private_mode", next ? "1" : "0")
      .catch((e: unknown) => { setPrivateDefault(!next); toast.error(errText(e)); });
  };
  const saveQuick = (patch: Partial<QuickSettings>) => {
    if (!quick) return;
    const next = { ...quick, ...patch };
    onQuick(next);
    try { localStorage.setItem("getrix-quick-settings", JSON.stringify(next)); } catch { /* ignore */ }
    for (const [k, v] of Object.entries(patch)) {
      const key = QUICK_KEYS[k as keyof QuickSettings];
      void getTransport().setUiSetting(key, typeof v === "boolean" ? (v ? "1" : "0") : String(v))
        .catch((e: unknown) => toast.error(errText(e)));
    }
  };
  const save = (values: Record<string, unknown>) =>
    void updateSettings(values).catch((e: unknown) => toast.error(errText(e)));
  const speedPresets: [string, number][] = [
    ["Unlimited", 0], ["1 MB/s", 1024 * 1024], ["5 MB/s", 5 * 1024 * 1024], ["10 MB/s", 10 * 1024 * 1024],
  ];
  const chipGroup = <T extends number>(
    label: string, value: T | undefined, options: [string, T][], onPick: (v: T) => void,
  ) => (
    <div className="m-chip-row" role="radiogroup" aria-label={label}>
      {options.map(([text, v]) => (
        <button key={text} type="button" role="radio" aria-checked={value === v}
          className={value === v ? "m-chip m-chip-on" : "m-chip"}
          disabled={!settings}
          onClick={() => onPick(v)}>
          {text}
        </button>
      ))}
    </div>
  );
  const switchRow = (
    label: string, note: string, checked: boolean | null, onToggle: () => void,
  ) => (
    <div className="m-setting-row">
      <div>
        <p>{label}</p>
        <p className="m-note">{note}</p>
      </div>
      <button type="button" className={checked ? "m-switch m-switch-on" : "m-switch"}
        role="switch" aria-checked={Boolean(checked)} aria-label={label}
        disabled={checked === null}
        onClick={onToggle}>
        <span />
      </button>
    </div>
  );
  const resolvedLight = resolveThemePref(theme) === "light";
  const netNote = sysStatus
    ? sysStatus.connected === false
      ? "Currently offline."
      : `Currently on ${sysStatus.wifi ? "Wi-Fi" : "mobile data"}${sysStatus.metered ? " (metered)" : ""}.`
    : "";

  const menu: {
    id: SettingsCategory | "platforms"; label: string; sub: string;
    Icon: (p: { width?: number; height?: number }) => ReactNode; keywords: string;
  }[] = [
    { id: "downloads", label: "Downloads", sub: "Storage, folder, privacy, background", Icon: DownloadIcon, keywords: "storage folder save privacy background battery" },
    { id: "quick", label: "Quick download", sub: "Share sheet, quality, clipboard", Icon: LinkIcon, keywords: "share seal clipboard quality autostart" },
    { id: "network", label: "Network", sub: IS_IOS_SAFE ? "Speed and connections" : "Speed, connections, proxy, remote", Icon: GlobeIcon, keywords: IS_IOS_SAFE ? "wifi speed limit parallel connections" : "wifi speed limit proxy remote parallel connections" },
    { id: "media", label: "Media", sub: IS_IOS_SAFE ? "Public archives and quality" : "Sign-in, media tools, quality", Icon: FilmIcon, keywords: IS_IOS_SAFE ? "video audio archive quality" : "video audio sign in cookies yt-dlp ffmpeg subtitles" },
    { id: "platforms", label: IS_IOS_SAFE ? "Supported sources" : "Supported platforms", sub: IS_IOS_SAFE ? "Direct links and public archives" : "Sites that work in this version", Icon: GridIcon, keywords: IS_IOS_SAFE ? "archive commons direct sources" : "facebook instagram tiktok sites platforms social" },
    ...(IS_IOS_SAFE ? [] : [{ id: "torrents" as const, label: "Torrents", sub: "Peer discovery", Icon: MagnetIcon, keywords: "dht peers magnet" }]),
    { id: "appearance", label: "Appearance", sub: "Theme and accent color", Icon: SlidersIcon, keywords: "theme dark light accent color" },
    { id: "organize", label: "Organize", sub: "Queues, schedule, categories, rules", Icon: LayersIcon, keywords: "queue schedule category rules" },
    { id: "notifications", label: "Notifications", sub: IS_IOS_SAFE ? "Download alerts" : "Download and update alerts", Icon: BellIcon, keywords: "alerts bell notify" },
    ...(IS_IOS_SAFE ? [] : [{ id: "updates" as const, label: "Updates", sub: "App and media-tool updates", Icon: RetryIcon, keywords: "version upgrade yt-dlp" }]),
    { id: "about", label: "About", sub: "Version and licenses", Icon: CheckCircleIcon, keywords: "version license copyright" },
  ];
  const menuQuery = settingsQuery.trim().toLowerCase();
  const visibleMenu = menu.filter((m) => !menuQuery
    || m.label.toLowerCase().includes(menuQuery)
    || m.sub.toLowerCase().includes(menuQuery)
    || m.keywords.includes(menuQuery));
  const activeLabel = menu.find((m) => m.id === category)?.label;
  return (
    <div className={`m-settings-grid m-settings-show-${category}`}>
      {settingsStatus === "loading" && (
        <section className="m-panel" aria-label="Loading settings">
          <SettingsSkeleton rows={4} />
        </section>
      )}
      {category === "all" ? (
        <nav className="m-settings-menu" aria-label="Settings">
          <label className="m-field">
            <span>Search settings</span>
            <span className="m-input-row">
              <input value={settingsQuery} autoCapitalize="off" autoCorrect="off"
                placeholder={IS_IOS_SAFE ? "Search — e.g. theme, folder" : "Search — e.g. proxy, theme, folder"}
                aria-label="Search settings"
                onChange={(e) => setSettingsQuery(e.target.value)} />
            </span>
          </label>
          {visibleMenu.length === 0 && (
            <p className="m-note" role="status">No settings match “{settingsQuery}”.</p>
          )}
          <div className="m-platform-list">
            {visibleMenu.map(({ id, label, sub, Icon }) => (
              <button key={id} type="button" className="m-platform-row"
                aria-label={`Open ${label} settings`}
                onClick={() => id === "platforms" ? onOpenPlatforms() : openCategory(id)}>
                <span className="m-platform-icon" aria-hidden="true"><Icon width={20} height={20} /></span>
                <span className="m-platform-main">
                  <span className="m-platform-name">{label}</span>
                  <span className="m-platform-sub">{sub}</span>
                </span>
                <ChevronRightIcon width={18} height={18} />
              </button>
            ))}
          </div>
        </nav>
      ) : (
        <div className="m-settings-back">
          <button type="button" className="m-btn m-btn-small"
            aria-label="Back to all settings"
            onClick={() => openCategory("all")}>
            <ChevronLeftIcon width={16} height={16} /> Settings
          </button>
          <h2 className="m-settings-screen-title">{activeLabel}</h2>
        </div>
      )}
      <section className="m-panel" data-category="downloads">
        <h2 className="m-panel-title">Storage</h2>
        {settingsStatus === "unavailable" ? (
          <p className="m-note" role="status">Settings are unavailable right now.</p>
        ) : (
          <>
            <label className="m-field">
              <span>Download folder</span>
              <span className="m-input-row">
                <input value={savePath ?? settings?.default_save_path ?? ""} autoCapitalize="off" autoCorrect="off"
                  placeholder={settingsStatus === "loading" ? "Loading…" : "Download folder"}
                  onChange={(e) => setSavePath(e.target.value)} />
                <button type="button" className="m-btn m-btn-small"
                  disabled={savePath === null || !savePath.trim() || savePath === settings?.default_save_path}
                  onClick={() => {
                    if (savePath !== null && savePath.trim()) {
                      save({ default_save_path: savePath.trim() });
                      setSavePath(null);
                      toast.success("Download folder saved");
                    }
                  }}>
                  Save
                </button>
              </span>
            </label>
            <p className="m-note">
              {diskFree !== null ? `${formatBytes(diskFree)} free on this storage. ` : ""}
              Downloads finish in the app folder above, then a copy is
              saved to the destination below so other apps can open it.
              Videos and audio also appear in your gallery and music apps.
            </p>
            <div className="m-setting-row">
              <div>
                <p>Save completed downloads to</p>
                <p className="m-note">
                  {!storage || storage.available === false
                    ? "Unavailable in this build."
                    : storage.mode === "saf"
                      ? storage.writable
                        ? `${storage.name ?? "Selected folder"} (picked folder)`
                        : `${storage.name ?? "Selected folder"} is no longer writable — ` +
                          "completed downloads fall back to Downloads/Getrix. Pick it again to restore access."
                      : "Downloads/Getrix"}
                </p>
                {storage?.lastError ? (
                  <p className="m-note" role="status">{plainErrorLine(storage.lastError, "That folder isn't available")}</p>
                ) : null}
              </div>
            </div>
            <div className="m-btn-row">
              <button type="button" className="m-btn m-btn-small"
                disabled={!isTauriRuntime() || picking || storage?.available === false}
                onClick={() => void pickFolder()}>
                {picking ? "Picking…" : storage?.mode === "saf" ? "Change folder" : "Choose folder"}
              </button>
              {storage?.mode === "saf" ? (
                <button type="button" className="m-btn m-btn-small"
                  disabled={!isTauriRuntime() || picking}
                  onClick={() => void clearFolder()}>
                  Use Downloads/Getrix
                </button>
              ) : null}
            </div>
          </>
        )}
      </section>

      <section className="m-panel" data-category="quick">
        <h2 className="m-panel-title">Quick download</h2>
        <p className="m-note">Seal-style: share a link to Getrix and it lands ready to start.</p>
        {quick === null ? <SettingsSkeleton rows={3} /> : (<>
        {switchRow("Quick download sheet",
          "Sharing a link opens the quick sheet with formats and thumbnail ready. Off: links open the regular add sheet, nothing auto-fetches.",
          quick.enabled, () => saveQuick({ enabled: !quick.enabled }))}
        <p className="m-setting-label">Default quality</p>
        <p className="m-note">A cap, not a promise: each download offers only the qualities the site actually has, at or under this.</p>
        <div className="m-chip-row" role="radiogroup" aria-label="Quick download default quality">
          {([["best","Best"],["1080p","1080p"],["720p","720p"],["audio","Audio"]] as [string,string][]).map(([id,label]) => (
            <button key={id} type="button" role="radio" aria-checked={quick.defaultQuality === id}
              className={quick.defaultQuality === id ? "m-chip m-chip-on" : "m-chip"}
              onClick={() => saveQuick({ defaultQuality: id })}>{label}</button>
          ))}
        </div>
        {switchRow("Auto-fetch formats & file list",
          IS_IOS_SAFE ? "Fetch archive thumbnail, title, formats and direct file size as soon as a link arrives." : "Probe media quality, torrent files and direct file size as soon as a link arrives.",
          quick.autoProbe, () => saveQuick({ autoProbe: !quick.autoProbe }))}
        {switchRow("Auto-start download",
          IS_IOS_SAFE ? "Shared or clipboard links start immediately with the default quality — no tap needed." : "Shared or clipboard links start immediately with the default quality — no tap needed. Careful with torrents: peers see your IP.",
          quick.autoStart, () => saveQuick({ autoStart: !quick.autoStart }))}
        {switchRow("Show thumbnail",
          "Video thumbnail in the quick sheet and download cards.",
          quick.showThumbnail, () => saveQuick({ showThumbnail: !quick.showThumbnail }))}
        {switchRow("Close sheet after starting",
          "Off keeps the sheet open so you can add another link.",
          quick.closeAfterStart, () => saveQuick({ closeAfterStart: !quick.closeAfterStart }))}
        {switchRow("Clipboard quick add",
          "When you return to Getrix with a link copied, offer one-tap Add.",
          clipboardWatch, () => void setClipboardWatch(!clipboardWatch).catch((e: unknown) => toast.error(errText(e))))}
        </>)}
      </section>

      <section className="m-panel" data-category="network">
        <h2 className="m-panel-title">Network &amp; speed</h2>
        {switchRow(
          "Wi-Fi only",
          wifiOnly === null
            ? "Unavailable right now — the setting could not be loaded."
            : `Pause new downloads while you're on mobile data. ${netNote}`,
          wifiOnly, toggleWifiOnly,
        )}
        <p className="m-setting-label">Speed limit</p>
        <p className="m-note">{IS_IOS_SAFE ? "Shared limit for direct downloads; archive media has its own limit below." : "Shared limit for direct and torrent downloads; media downloads have their own limit below."}</p>
        {chipGroup("Global speed limit", settings?.global_speed_limit_bps, speedPresets,
          (bps) => save({ global_speed_limit_bps: bps }))}
        <p className="m-setting-label">Media speed limit</p>
        <p className="m-note">Cap for video/audio (media) downloads only, separate from the limit above.</p>
        {chipGroup("Media speed limit",
          (settings as { media_speed_limit_bps?: number } | null)?.media_speed_limit_bps,
          [["Unlimited", 0], ["512 KB/s", 512 * 1024], ["1 MB/s", 1024 * 1024],
           ["2 MB/s", 2 * 1024 * 1024], ["5 MB/s", 5 * 1024 * 1024], ["10 MB/s", 10 * 1024 * 1024]],
          (bps) => save({ media_speed_limit_bps: bps }))}
        <p className="m-setting-label">Max parallel downloads</p>
        {chipGroup("Max parallel downloads", settings?.max_parallel,
          [["1", 1], ["2", 2], ["3", 3], ["4", 4], ["6", 6], ["8", 8], ["Unlimited", 0]],
          (n) => save({ max_parallel: n }))}
        <p className="m-setting-label">Connections per download</p>
        <p className="m-note">More connections help when the server allows ranges.</p>
        {chipGroup("Default connections", settings?.default_connections,
          [["1", 1], ["2", 2], ["4", 4], ["8", 8], ["16", 16], ["32", 32]],
          (n) => save({ default_connections: n }))}
        {switchRow(
          "Auto-resume after restart",
          "Pick unfinished downloads back up when Getrix reopens.",
          settings ? settings.auto_resume : null,
          () => save({ auto_resume: !settings?.auto_resume }),
        )}
      </section>

      <section className="m-panel" data-category="downloads">
        <h2 className="m-panel-title">Privacy</h2>
        {switchRow(
          "Private mode by default",
          privateDefault === null
            ? "Unavailable right now — the setting could not be loaded."
            : "New downloads start marked private. You can still change it per download in the Add sheet.",
          privateDefault, togglePrivateDefault,
        )}
      </section>

      {!IS_IOS_SAFE && <RemoteControlPanel />}

      {!IS_IOS_SAFE && (
      <section className="m-panel" data-category="network">
        <h2 className="m-panel-title">Proxy</h2>
        <label className="m-field">
          <span>Proxy address</span>
          <span className="m-input-row">
            <input value={proxyUrl ?? settings?.proxy_url ?? ""} autoCapitalize="off" autoCorrect="off"
              inputMode="url" placeholder="socks5://127.0.0.1:1080"
              onChange={(e) => setProxyUrl(e.target.value)} />
            <button type="button" className="m-btn m-btn-small"
              disabled={!settings || proxyUrl === null || proxyUrl.trim() === (settings?.proxy_url ?? "")}
              onClick={() => {
                if (proxyUrl !== null) {
                  save({ proxy_url: proxyUrl.trim() });
                  setProxyUrl(null);
                }
              }}>
              Save
            </button>
          </span>
        </label>
        <p className="m-note">
          Applies to direct downloads and media (yt-dlp) right away, and to
          torrents when the torrent engine restarts. Torrents need a
          socks5:// or socks5h:// proxy — with an http proxy they are
          blocked rather than connecting directly. Leave empty for no proxy.
        </p>
        {settings?.proxy_url ? (
          <button type="button" className="m-btn"
            onClick={() => { save({ proxy_url: "" }); setProxyUrl(null); }}>
            Turn proxy off
          </button>
        ) : null}
      </section>
      )}

      <section className="m-panel" data-category="media">
        <h2 className="m-panel-title">{IS_IOS_SAFE ? "Supported sources" : "Supported platforms"}</h2>
        <p className="m-note">
          {IS_IOS_SAFE
            ? "Direct file links, plus media pages from Archive.org and Wikimedia Commons."
            : IS_PLAY_SAFE
              ? `${SUPPORTED_PLATFORMS.length} media platforms work in this version, plus direct links and torrents.`
              : "Featured platforms, plus the full yt-dlp site list in this Full version."}
        </p>
        <button type="button" className="m-btn m-btn-block" onClick={onOpenPlatforms}>
          <GridIcon width={16} height={16} /> {IS_IOS_SAFE ? "View supported sources" : "View all platforms"}
        </button>
      </section>

      {!IS_IOS_SAFE && (
      <section className="m-panel" data-category="media">
        <h2 className="m-panel-title">Sign-in for downloads</h2>
        <p className="m-note">
          {loginStatus?.signed_in
            ? `Signed in for ${loginStatus.hosts.join(", ") || "saved sites"} (${loginStatus.cookie_count} cookies). Media downloads use this session automatically.`
            : "Sign in inside Getrix so age-restricted, members-only or bot-checked media can download. Cookies stay in app-private storage on this phone."}
        </p>
        {!IS_PLAY_SAFE && (
          <button type="button" className="m-btn" disabled={!isTauriRuntime()}
            onClick={() => openLogin("https://www.youtube.com/")}>
            Sign in to YouTube
          </button>
        )}
        <label className="m-field">
          <span>Other site</span>
          <span className="m-input-row">
            <input value={loginSite} autoCapitalize="off" autoCorrect="off"
              inputMode="url" placeholder="https://example.com/login"
              onChange={(e) => setLoginSite(e.target.value)} />
            <button type="button" className="m-btn m-btn-small"
              disabled={!isTauriRuntime() || !loginSite.trim()}
              onClick={() => {
                const raw = loginSite.trim();
                openLogin(/^https?:\/\//i.test(raw) ? raw : `https://${raw}`);
              }}>
              Sign in
            </button>
          </span>
        </label>
        {loginStatus?.signed_in && (
          <button type="button" className="m-btn" onClick={clearLogin}>
            Sign out and delete cookies
          </button>
        )}
      </section>
      )}

      {!IS_IOS_SAFE && (
      <section className="m-panel" data-category="torrents">
        <h2 className="m-panel-title">Torrents</h2>
        {switchRow(
          "DHT peer discovery",
          "Find peers without a tracker. Peers and trackers can see your IP address either way. Takes effect when the torrent engine restarts.",
          settings ? settings.torrent_dht_enabled : null,
          () => save({ torrent_dht_enabled: !settings?.torrent_dht_enabled }),
        )}
      </section>
      )}

      <section className="m-panel" data-category="downloads">
        <h2 className="m-panel-title">Background downloads</h2>
        <p className="m-note">
          {IS_IOS_SAFE
            ? "iOS may pause transfers while Getrix is in the background. They resume automatically when you return to the app."
            : sysStatus?.batteryOptimized
              ? "Android battery optimisation is on for Getrix, so long downloads may be paused when the screen is off. Allow unrestricted battery use to keep them running."
              : sysStatus
                ? "Battery optimisation is off for Getrix — downloads can keep running with the screen off."
                : "If downloads stall with the screen off, Android battery optimisation is the usual cause. Allow unrestricted battery use for Getrix to keep them running."}
        </p>
        {!IS_IOS_SAFE && (
        <button type="button" className="m-btn" disabled={!isTauriRuntime()}
          onClick={() => void invoke("android_open_battery_settings")
            .catch((e: unknown) => toast.error(errText(e)))}>
          Open battery settings
        </button>
        )}
        {sysStatus?.notifications === false && (
          <>
            <p className="m-note" role="status">
              Notifications are turned off for Getrix, so download
              progress and finish alerts won't show. Downloads still run.
            </p>
            <button type="button" className="m-btn" disabled={!isTauriRuntime()}
              onClick={() => void invoke("android_open_notification_settings")
                .catch((e: unknown) => toast.error(errText(e)))}>
              Open notification settings
            </button>
          </>
        )}
      </section>

      <section className="m-panel" data-category="notifications">
        <h2 className="m-panel-title">Notifications</h2>
        {switchRow(
          "Download alerts",
          "Tell me when downloads finish or fail — system notification plus the bell panel in Getrix.",
          notifications,
          () => void setNotifications(!notifications)
            .catch((e: unknown) => toast.error(errText(e))),
        )}
        {!IS_IOS_SAFE && <p className="m-note">App and media-tool updates are checked automatically and appear under the bell at the top of Home.</p>}
      </section>

      <section className="m-panel" data-category="appearance">
        <h2 className="m-panel-title">Appearance</h2>
        <p className="m-setting-label">Theme</p>
        <div className="m-chip-row" role="radiogroup" aria-label="Theme">
          {(["system", "dark", "light"] as ThemePref[]).map((t) => (
            <button key={t} type="button" role="radio" aria-checked={theme === t}
              className={theme === t ? "m-chip m-chip-on" : "m-chip"}
              onClick={() => void setTheme(t).catch((e: unknown) => toast.error(errText(e)))}>
              {t[0]?.toUpperCase()}{t.slice(1)}
            </button>
          ))}
        </div>
        <p className="m-setting-label">Accent color</p>
        <div className="m-accent-row" role="radiogroup" aria-label="Accent color">
          {ACCENT_PRESETS.map((preset) => (
            <button key={preset.id} type="button" role="radio" aria-checked={accent === preset.id}
              aria-label={`${preset.label} accent`}
              className={accent === preset.id ? "m-accent-swatch m-accent-on" : "m-accent-swatch"}
              onClick={() => void setAccent(preset.id).catch((e: unknown) => toast.error(errText(e)))}>
              <span className="m-accent-dot" aria-hidden="true"
                style={{ background: resolvedLight ? preset.swatchLight : preset.swatch }} />
              {preset.label}
            </button>
          ))}
        </div>
        <button type="button" className="m-btn" onClick={() => setOnboardingOpen(true)}>
          Replay welcome tour
        </button>
      </section>

      <section className="m-panel" data-category="organize">
        <h2 className="m-panel-title">Organize</h2>
        <p className="m-note">Queues, weekly schedule, categories and routing rules.</p>
        <OrganizeView initialSection="queues" />
      </section>

      {!IS_IOS_SAFE && (
        <>
          <section className="m-panel" data-category="updates">
            <h2 className="m-panel-title">Updates</h2>
            <p className="m-note">Getrix and yt-dlp, kept current automatically.</p>
            <AppUpdatePanel />
          </section>
          <MediaToolsPanel />
        </>
      )}

      <section className="m-panel m-about" data-category="about">
        <LogoMark size={34} />
        <p className="m-about-name">Getrix</p>
        <p className="m-note">
          {IS_IOS_SAFE ? "App Store version" : IS_PLAY_SAFE ? "Google Play version" : "Full version"} · flavor: {GETRIX_FLAVOR}
        </p>
        <p className="m-note">🍍 Made in Love with Pineapple</p>
        <p className="m-note">© 2026 Orin Developers</p>
        <div className="m-licenses">
          <p className="m-setting-label">Open-source licenses</p>
          {IS_IOS_SAFE ? (
            <p className="m-note">
              Getrix is built with open-source libraries. Their license
              texts are included with the app source at
              github.com/orindevs/Getrix.
            </p>
          ) : (<>
          <p className="m-note">
            This app uses libraries from the FFmpeg project under the
            GNU Lesser General Public License (LGPL) version 2.1 or
            later. FFmpeg is used as a separate component to merge
            media streams. The corresponding FFmpeg source code is
            available from the FFmpeg project (ffmpeg.org); on request,
            Orin Developers will also provide the source for the exact
            FFmpeg version bundled with this app, as the LGPL requires.
          </p>
          <p className="m-note">
            Media extraction uses yt-dlp, dedicated to the public
            domain under the Unlicense. Its JavaScript challenge solver
            runs on QuickJS, © Fabrice Bellard and Charlie Gordon,
            under the MIT License.
          </p>
          </>)}
        </div>
      </section>
    </div>
  );
}

function Onboarding() {
  const open = useStore((s) => s.onboardingOpen);
  const finish = useStore((s) => s.finishOnboarding);
  const setOpen = useStore((s) => s.setOnboardingOpen);
  const savePath = useStore((s) => s.settings?.default_save_path);
  const [step, setStep] = useState(0);
  const close = useCallback(() => {
    if (isTauriRuntime()) finish(); else setOpen(false);
    setStep(0);
  }, [finish, setOpen]);
  // Hooks must run before the early return; the layer is only modal
  // while open, so gate registration on `open` via a wrapper below.
  if (!open) return null;
  return <OnboardingSteps step={step} setStep={setStep} close={close} savePath={savePath} />;
}

function OnboardingSteps({ step, setStep, close, savePath }: {
  step: number; setStep: (n: number) => void; close: () => void;
  savePath: string | undefined;
}) {
  const ref = useModalLayer<HTMLDivElement>(close);
  const titleId = useId();
  const touchX = useRef<number | null>(null);
  // Announce each step to assistive tech by moving focus to its heading.
  useEffect(() => {
    ref.current?.querySelector<HTMLElement>("[data-modal-heading]")?.focus();
  }, [step, ref]);
  const steps = [
    {
      Icon: DownloadIcon,
      title: "Welcome to Getrix",
      body: IS_IOS_SAFE ? "Fast, resumable downloads for direct links and public archive media — all on this device, no account." : "Fast, resumable downloads for direct links, media pages and torrents — all on this device, no account.",
    },
    {
      Icon: LinkIcon,
      title: "Share to Getrix",
      body: IS_IOS_SAFE ? "In Safari or another app, tap Share and choose Getrix. The link lands here ready to review — thumbnail and details fetch in the app before you start." : "In your browser or video app, tap Share and choose Getrix. The link lands here ready to download — pick a format and go.",
    },
    {
      Icon: FolderIcon,
      title: "Where files land",
      body: savePath
        ? `Downloads are saved to ${savePath}. You can change the folder any time in Settings → Storage.`
        : "Downloads are saved to the folder shown in Settings → Storage, where you can also see how much space is free.",
    },
    IS_IOS_SAFE ? {
      Icon: ArchiveIcon,
      title: "Public archives",
      body: "Archive.org and Wikimedia Commons media pages resolve in the app with thumbnail and title. Only save content you own or have permission to keep.",
    } : {
      Icon: MagnetIcon,
      title: "Torrents and your IP",
      body: "Torrents connect directly to other people: peers and trackers can see your IP address while a torrent runs. Direct and media downloads only talk to the site you're downloading from.",
    },
    {
      Icon: CheckIcon,
      title: "Downloads keep going",
      body: IS_IOS_SAFE ? "Downloads pause and resume in the app. iOS may pause transfers while Getrix is in the background — they resume when you return." : "Active downloads show in a notification with pause and resume, so you can leave the app while files finish. Android may ask permission to show notifications when your first download starts — if you decline, downloads still run and progress stays in the app.",
    },
  ];
  const last = step === steps.length - 1;
  const current = steps[step] ?? steps[0]!;
  const go = useCallback((n: number) => {
    setStep(Math.min(steps.length - 1, Math.max(0, n)));
  }, [setStep, steps.length]);
  const next = useCallback(() => { if (last) close(); else go(step + 1); }, [last, close, go, step]);
  // Arrow keys mirror swipe; Escape/Tab stay with the modal layer.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "ArrowRight") next();
      else if (e.key === "ArrowLeft") go(step - 1);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [next, go, step]);
  return (
    <div ref={ref} className="m-onboard" role="dialog" aria-modal="true" aria-labelledby={titleId}>
      <div className="m-onboard-top">
        <LogoMark size={26} />
        <div className="m-onboard-progress" role="progressbar"
          aria-valuemin={1} aria-valuemax={steps.length} aria-valuenow={step + 1}
          aria-label={`Step ${step + 1} of ${steps.length}`}>
          <div className="m-onboard-progress-fill"
            style={{ width: `${((step + 1) / steps.length) * 100}%` }} />
        </div>
        {!last && (
          <button type="button" className="m-onboard-skip" onClick={close}>Skip</button>
        )}
      </div>
      <div key={step} className="m-onboard-card"
        onTouchStart={(e) => { touchX.current = e.touches[0]?.clientX ?? null; }}
        onTouchEnd={(e) => {
          const startX = touchX.current;
          touchX.current = null;
          const endX = e.changedTouches[0]?.clientX;
          if (startX === null || endX === undefined) return;
          if (startX - endX > 48) next();
          else if (endX - startX > 48) go(step - 1);
        }}>
        <div className="m-onboard-icon" aria-hidden="true">
          <current.Icon width={28} height={28} />
        </div>
        <p className="m-onboard-count">Step {step + 1} of {steps.length}</p>
        <h2 id={titleId} tabIndex={-1} data-modal-heading>{current.title}</h2>
        <p>{current.body}</p>
        {IS_PLAY_SAFE && !IS_IOS_SAFE && step === 1 && (
          <p className="m-note">Note: YouTube links can't be downloaded in the Google Play version.</p>
        )}
      </div>
      <div className="m-onboard-foot">
        <div className="m-onboard-dots">
          {steps.map((s, i) => (
            <button key={s.title} type="button" onClick={() => go(i)}
              aria-label={`Go to step ${i + 1}: ${s.title}`}
              aria-current={i === step ? "step" : undefined}>
              <span className={i === step ? "m-dot m-dot-on" : "m-dot"} aria-hidden="true" />
            </button>
          ))}
        </div>
        <div className="m-onboard-actions">
          {step > 0 && (
            <button type="button" className="m-btn m-btn-ghost" onClick={() => go(step - 1)}>
              Back
            </button>
          )}
          <button type="button" className="m-btn m-btn-primary m-btn-block" onClick={next}>
            {last ? "Start downloading" : "Next"}
          </button>
        </div>
      </div>
    </div>
  );
}

const NAV_LEFT: { tab: Tab; label: string; Icon: typeof DownloadIcon }[] = [
  { tab: "home", label: "Home", Icon: HomeIcon },
];
const NAV_RIGHT: { tab: Tab; label: string; Icon: typeof DownloadIcon }[] = [
  { tab: "settings", label: "Settings", Icon: SlidersIcon },
];
const TITLES: Record<Tab, string> = {
  home: "Home", settings: "Settings",
};
const SUBTITLES: Record<Tab, string> = {
  home: IS_IOS_SAFE ? "Direct links and public archives — one list" : "Video, torrents and files — one list",
  settings: "Make Getrix yours",
};

export default function MobileApp() {
  const init = useStore((s) => s.init);
  const theme = useStore((s) => s.theme);
  const startupError = useStore((s) => s.startupError);
  const confirm = useStore((s) => s.confirm);
  const askConfirm = useStore((s) => s.askConfirm);
  const addDialog = useStore((s) => s.addDialog);
  const closeAdd = useStore((s) => s.closeAdd);
  const externalTorrent = useStore((s) => s.externalTorrent);
  const pendingExternal = useStore((s) => s.pendingExternalTorrents.length);
  const reviewExternal = useStore((s) => s.reviewPendingExternalTorrent);
  const pendingLinks = useStore((s) => s.pendingDeepLinks.length);
  const reviewLink = useStore((s) => s.reviewPendingDeepLink);
  const mediaDraft = useStore((s) => s.mediaUrlDraft);
  const setMediaDraft = useStore((s) => s.setMediaUrlDraft);
  const clearExternal = useStore((s) => s.clearExternalTorrent);
  const onboardingOpen = useStore((s) => s.onboardingOpen);
  const finishOnboarding = useStore((s) => s.finishOnboarding);
  const setOnboardingOpen = useStore((s) => s.setOnboardingOpen);
  const clipboardUrl = useStore((s) => s.clipboardUrl);
  const dismissClipboard = useStore((s) => s.dismissClipboard);
  const clipboardWatch = useStore((s) => s.clipboardWatch);
  const [clipSuggestion, setClipSuggestion] = useState<string | null>(null);
  const clipDismissedRef = useRef<string | null>(
    (() => { try { return localStorage.getItem("getrix-clip-dismissed"); } catch { return null; } })(),
  );
  const online = useOnline();
  const [tab, setTab] = useState<Tab>("home");
  const [settingsCategory, setSettingsCategory] = useState<SettingsCategory>("all");
  const settingsSubOpen = tab === "settings" && settingsCategory !== "all";
  const [notifOpen, setNotifOpen] = useState(false);
  const { unread: notifUnread } = useNotifications();
  const [addOpen, setAddOpen] = useState(false);
  const [addInitial, setAddInitial] = useState("");
  const [addFile, setAddFile] = useState<File | null>(null);
  const [addSource, setAddSource] = useState<AddSource>("manual");
  const [platformsOpen, setPlatformsOpen] = useState(false);
  const [platformGuidance, setPlatformGuidance] = useState<Platform | null>(null);
  const [quick, setQuick] = useState<QuickSettings | null>(null);
  useEffect(() => {
    document.documentElement.classList.add("getrix-mobile");
    return () => document.documentElement.classList.remove("getrix-mobile");
  }, []);
  // Light haptic tick on touch press (buttons/tabs/rows), throttled so
  // scrolling or rapid taps never buzz. Visual press feedback is CSS.
  useEffect(() => {
    let last = 0;
    const onDown = (e: PointerEvent) => {
      if (e.pointerType !== "touch") return;
      const el = (e.target as HTMLElement | null)?.closest?.(
        "button:not(:disabled), .m-card, .m-platform-row",
      );
      if (!el) return;
      const now = performance.now();
      if (now - last < 90) return;
      last = now;
      try { navigator.vibrate?.(6); } catch { /* no haptics: fine */ }
    };
    document.addEventListener("pointerdown", onDown, { passive: true });
    return () => document.removeEventListener("pointerdown", onDown);
  }, []);
  // Android connectivity poll: airplane mode / no-network may not fire
  // WebView online/offline events, so ask the system directly.
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let alive = true;
    const poll = async () => {
      const st = await invoke<{ connected?: boolean }>("android_system_status").catch(() => null);
      if (!alive || typeof st?.connected !== "boolean") return;
      window.dispatchEvent(new CustomEvent("getrix-connectivity", { detail: st.connected }));
    };
    void poll();
    const id = setInterval(() => void poll(), 4000);
    return () => { alive = false; clearInterval(id); };
  }, []);
  useEffect(() => { void loadQuickSettings().then(setQuick).catch(() => setQuick(QUICK_DEFAULTS)); }, []);
  // Media progress poll at the root (~500ms): Home-only polling
  // froze the card whenever Home unmounted (Settings, sheets).
  const refreshMediaJobsRoot = useStore((s) => s.refreshMediaJobs);
  useEffect(() => {
    void refreshMediaJobsRoot();
    const t = window.setInterval(() => void refreshMediaJobsRoot(), 500);
    return () => window.clearInterval(t);
  }, [refreshMediaJobsRoot]);
  // Bell feed: app auto-checks on open (+ daily background job posts the
  // system notification); mirror any update into the in-app panel.
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let alive = true;
    const check = async () => {
      const st = await invoke<AppUpdateStatus>("android_app_update_status").catch(() => null);
      if (!alive || !st?.updateAvailable || !st.latestVersion) return;
      pushNotification("update", `Getrix ${st.latestVersion} available`,
        st.playFlavor ? "Update through Google Play when it reaches your device."
          : "Open Settings → Updates to download and install it.",
        `app-update:${st.latestVersion}`);
    };
    void check();
    const id = setInterval(() => void check(), 60_000);
    return () => { alive = false; clearInterval(id); };
  }, []);
  const [detailId, setDetailId] = useState<string | null>(null);
  const [mediaDetailId, setMediaDetailId] = useState<string | null>(null);
  // Animated splash: overlays the already-rendering app (never blocks
  // init), fades out <1s; skipped entirely for reduced-motion.
  const [splash, setSplash] = useState(() =>
    typeof matchMedia === "undefined" || !matchMedia("(prefers-reduced-motion: reduce)").matches);
  useEffect(() => {
    if (!splash) return;
    const id = setTimeout(() => setSplash(false), 950);
    return () => clearTimeout(id);
  }, [splash]);

  useEffect(() => {
    // Browser preview (no Tauri): render the shell with honest empty /
    // unavailable states; never simulate backend data.
    if (isTauriRuntime()) void init();
  }, [init]);

  // Share / deep-link intake opens the same smart sheet as the center +:
  // magnet and .torrent files land pre-inspected, media links pre-probed.
  useEffect(() => {
    if (!externalTorrent) return;
    if (externalTorrent.kind === "magnet") { setAddInitial(externalTorrent.url); setAddFile(null); }
    else {
      setAddInitial("");
      setAddFile(new File([new Uint8Array(externalTorrent.bytes)], externalTorrent.name,
        { type: "application/x-bittorrent" }));
    }
    setTab("home"); setAddSource("share"); setAddOpen(true); clearExternal();
  }, [externalTorrent, clearExternal]);
  // Mobile has no review banner: promote queued share/deep-link
  // inputs straight into their flow.
  useEffect(() => { if (pendingExternal > 0) reviewExternal(); }, [pendingExternal, reviewExternal]);
  useEffect(() => { if (pendingLinks > 0) reviewLink(); }, [pendingLinks, reviewLink]);
  useEffect(() => {
    if (!mediaDraft) return;
    setAddInitial(mediaDraft); setAddFile(null);
    setTab("home"); setAddSource("share"); setAddOpen(true); setMediaDraft(null);
  }, [mediaDraft, setMediaDraft]);
  useEffect(() => {
    if (addDialog?.initialUrl) { setAddInitial(addDialog.initialUrl); setAddFile(null); setAddSource("share"); setAddOpen(true); }
  }, [addDialog]);

  const openAdd = useCallback((initial = "", source: AddSource = "manual") => { setPlatformGuidance(null); setAddInitial(initial); setAddFile(null); setAddSource(source); setAddOpen(true); }, []);
  const pickPlatform = useCallback((platform: Platform) => {
    setPlatformGuidance(platform);
    setPlatformsOpen(false);
    setAddOpen((wasOpen) => {
      if (!wasOpen) { setAddInitial(""); setAddFile(null); setAddSource("manual"); }
      return true;
    });
  }, []);

  // Clipboard suggestion on returning to the app. Only when the user left
  // clipboard watching on (null = unknown, so don't read), only a fresh
  // http(s)/magnet link, never one already dismissed. Android WebView may
  // refuse clipboard reads without focus/permission — that stays silent;
  // the backend clipboard event above remains the other source.
  useEffect(() => {
    if (clipboardWatch !== true) { setClipSuggestion(null); return; }
    const check = () => {
      if (document.visibilityState !== "visible") return;
      const read = isTauriRuntime()
        ? invoke<string>("android_clipboard_text").catch(() => "")
        : (navigator.clipboard?.readText() ?? Promise.resolve(""));
      void read.then((text) => {
        const found = text?.match(/(magnet:\?[^\s]+|https?:\/\/[^\s]+)/)?.[1]
          ?.replace(/[).,\]]+$/, "");
        if (!found || dismissedLinkHash(found) === clipDismissedRef.current) return;
        setClipSuggestion((cur) => (cur === found ? cur : found));
      }).catch(() => { /* clipboard unavailable: stay silent */ });
    };
    document.addEventListener("visibilitychange", check);
    return () => document.removeEventListener("visibilitychange", check);
  }, [clipboardWatch]);
  const dismissClipSuggestion = useCallback(() => {
    setClipSuggestion((cur) => {
      if (cur) {
        // Store only a hash — the dismissed URL may be signed.
        clipDismissedRef.current = dismissedLinkHash(cur);
        try { localStorage.setItem("getrix-clip-dismissed", clipDismissedRef.current ?? ""); } catch { /* ignore */ }
      }
      return null;
    });
  }, []);

  // Status-bar / browser-chrome colour follows the resolved theme via
  // meta theme-color. (No native status-bar command exists yet; the
  // Kotlin layer still owns light-status-bar icon flags on Android.)
  useEffect(() => {
    const color = resolveThemePref(theme) === "light" ? "#f7f4ee" : "#121216";
    let meta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]:not([media])');
    if (!meta) {
      meta = document.createElement("meta");
      meta.name = "theme-color";
      document.head.appendChild(meta);
    }
    meta.content = color;
  }, [theme]);

  // Android Back closes the topmost layer instead of exiting: one history
  // entry per open layer (onboarding > confirm > add/detail). Closing via
  // UI consumes its entry silently; Back (popstate) closes topmost-first.
  const layerDepth = (onboardingOpen ? 1 : 0) + (confirm ? 1 : 0)
    + (platformsOpen ? 1 : 0) + (addOpen ? 1 : 0) + (detailId ? 1 : 0) + (mediaDetailId ? 1 : 0)
    + (notifOpen ? 1 : 0) + (settingsSubOpen ? 1 : 0);
  const depthRef = useRef(0);
  const suppressPopRef = useRef(0);
  const closeTopRef = useRef<() => void>(() => undefined);
  closeTopRef.current = () => {
    if (onboardingOpen) { if (isTauriRuntime()) finishOnboarding(); else setOnboardingOpen(false); }
    else if (confirm) askConfirm(null);
    else if (platformsOpen) setPlatformsOpen(false);
    else if (addOpen) { setAddOpen(false); closeAdd(); }
    else if (mediaDetailId) setMediaDetailId(null);
    else if (detailId) setDetailId(null);
    else if (notifOpen) setNotifOpen(false);
    else if (settingsSubOpen) setSettingsCategory("all");
  };
  useEffect(() => {
    const prev = depthRef.current;
    if (layerDepth > prev) {
      for (let i = prev; i < layerDepth; i += 1) {
        window.history.pushState({ getrixLayer: i + 1 }, "");
      }
    } else if (layerDepth < prev) {
      suppressPopRef.current += 1;
      window.history.go(-(prev - layerDepth));
    }
    depthRef.current = layerDepth;
  }, [layerDepth]);
  useEffect(() => {
    const onPop = () => {
      if (suppressPopRef.current > 0) { suppressPopRef.current -= 1; return; }
      if (depthRef.current === 0) return;
      // The entry is already gone; pre-decrement so the depth effect
      // doesn't consume another one when the layer closes.
      depthRef.current -= 1;
      closeTopRef.current();
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  return (
    <div className={settingsSubOpen ? "m-app m-app-subscreen" : "m-app"}>
      {splash && (
        <div className="m-splash" aria-hidden="true">
          <div className="m-splash-glass">
            <div className="m-splash-logo"><LogoMark size={88} /></div>
            <div className="m-splash-word">Getrix</div>
            <div className="m-splash-pineapple">🍍 Made in Love with Pineapple</div>
          </div>
        </div>
      )}
      {!settingsSubOpen && !onboardingOpen && (<header className="m-header">
        <div className="m-brand-row">
          <span className="m-brand-logo" aria-hidden="true"><LogoMark size={26} /></span>
          <span className="m-brand-name">Getrix</span>
          {IS_PLAY_SAFE && !IS_IOS_SAFE && <span className="m-flavor-badge">Play</span>}
          <span className="spacer" />
          <button type="button" className="m-bell"
            aria-label={notifUnread > 0 ? `Notifications, ${notifUnread} unread` : "Notifications"}
            onClick={() => setNotifOpen(true)}>
            <BellIcon width={20} height={20} />
            {notifUnread > 0 && <span className="m-bell-badge" aria-hidden="true">{notifUnread > 9 ? "9+" : notifUnread}</span>}
          </button>
        </div>
        {tab !== "home" && (
          <div className="m-header-text">
            <h1>{TITLES[tab]}</h1>
            <p className="m-header-sub">{SUBTITLES[tab]}</p>
          </div>
        )}
      </header>)}

      <main className="m-main">
        {!isTauriRuntime() && (
          <p className="m-banner" role="status">
            <AlertIcon width={14} height={14} /> Browser preview — the Getrix backend isn't
            connected, so lists are empty and actions will report unavailable.
          </p>
        )}
        {!online && (
          <p className="m-banner m-banner-offline" role="status">
            <AlertIcon width={14} height={14} /> You're offline. Your downloads and history
            are here — tap a finished file to open it. Active downloads resume
            automatically when you're back online.
          </p>
        )}
        {startupError && <p className="m-banner m-banner-error" role="alert">{plainErrorLine(startupError, "Getrix couldn't start")}</p>}
        {clipSuggestion && clipSuggestion !== clipboardUrl && !addOpen && quick?.enabled !== false && (
          <div className="m-banner m-clipboard" role="status">
            <LinkIcon width={14} height={14} />
            <span className="m-clipboard-url">{displayUrlHost(clipSuggestion)}</span>
            <button type="button" className="m-btn m-btn-small m-btn-primary"
              onClick={() => { const u = clipSuggestion; dismissClipSuggestion(); openAdd(u, "clipboard"); }}>Add</button>
            <button type="button" className="m-icon-btn" aria-label="Dismiss link suggestion"
              onClick={dismissClipSuggestion}><XIcon width={16} height={16} /></button>
          </div>
        )}
        {clipboardUrl && (
          <div className="m-banner m-clipboard" role="status">
            <LinkIcon width={14} height={14} />
            <span className="m-clipboard-url">{displayUrlHost(clipboardUrl)}</span>
            <button type="button" className="m-btn m-btn-small m-btn-primary"
              onClick={() => { dismissClipboard(); openAdd(clipboardUrl, "clipboard"); }}>Add</button>
            <button type="button" className="m-icon-btn" aria-label="Dismiss link suggestion"
              onClick={dismissClipboard}><XIcon width={16} height={16} /></button>
          </div>
        )}
        {tab === "home" && (
          <HomeTab onOpen={setDetailId} onOpenMedia={setMediaDetailId}
            onAdd={(initial = "", source = "manual") => openAdd(initial, source)}
            showThumbs={quick?.showThumbnail !== false} />
        )}
        {tab === "settings" && <SettingsTab quick={quick} onQuick={setQuick} onOpenPlatforms={() => setPlatformsOpen(true)} category={settingsCategory} onCategoryChange={setSettingsCategory} />}
      </main>

      {!settingsSubOpen && (<nav className="m-nav" aria-label="Main">
        {NAV_LEFT.map(({ tab: t, label, Icon }) => (
          <button key={t} type="button" aria-current={tab === t ? "page" : undefined}
            className={tab === t ? "m-nav-btn m-nav-on" : "m-nav-btn"} onClick={() => { setTab(t); if (t !== "settings") setSettingsCategory("all"); }}>
            <span className="m-nav-icon"><Icon width={20} height={20} /></span><span>{label}</span>
          </button>
        ))}
        <span className="m-fab-slot">
          <button type="button" className="m-fab" aria-label="Add download — paste any link" onClick={() => openAdd()}>
            <PlusIcon width={24} height={24} />
          </button>
          <span className="m-fab-label" aria-hidden="true">Add</span>
        </span>
        {NAV_RIGHT.map(({ tab: t, label, Icon }) => (
          <button key={t} type="button" aria-current={tab === t ? "page" : undefined}
            className={tab === t ? "m-nav-btn m-nav-on" : "m-nav-btn"} onClick={() => { setTab(t); if (t !== "settings") setSettingsCategory("all"); }}>
            <span className="m-nav-icon"><Icon width={20} height={20} /></span><span>{label}</span>
          </button>
        ))}
      </nav>)}

      {notifOpen && <NotificationPanel mobile onClose={() => setNotifOpen(false)} />}
      {addOpen && (
        <AddSheet initialUrl={addInitial} initialFile={addFile}
          quick={quick ?? QUICK_DEFAULTS} source={addSource}
          guidance={platformGuidance}
          onOpenPlatforms={() => setPlatformsOpen(true)}
          onClose={() => { setAddOpen(false); setPlatformGuidance(null); closeAdd(); }} />
      )}
      {platformsOpen && (
        <PlatformsSheet onClose={() => setPlatformsOpen(false)} onPick={pickPlatform} />
      )}
      {detailId && <DetailSheet id={detailId} onClose={() => setDetailId(null)} />}
      {mediaDetailId && <MediaDetailSheet id={mediaDetailId} onClose={() => setMediaDetailId(null)} />}
      {confirm && (
        <Sheet title={confirm.title} onClose={() => askConfirm(null)}>
          <p className="m-note">{confirm.body}</p>
          <div className="m-btn-row">
            <button type="button" className="m-btn" onClick={() => askConfirm(null)}>Cancel</button>
            <button type="button"
              className={confirm.danger ? "m-btn m-btn-danger" : "m-btn m-btn-primary"}
              onClick={() => { const fn = confirm.onConfirm; askConfirm(null); fn(); }}>
              {confirm.confirmLabel}
            </button>
          </div>
        </Sheet>
      )}
      <Onboarding />
      <GetrixToaster position="bottom-center" aboveBottomNav theme={resolveThemePref(theme)} />
    </div>
  );
}
